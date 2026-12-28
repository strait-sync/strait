// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One queue per destination, side by side, each at its own budget's pace (ENG-22, ENG-23).
//!
//! A queue is a [`Run`] of its own: its own connections to the state and the sync log, its
//! own connectors, and the time it has, past which it waits for no budget and no backoff.
//! The queues run together on the cycle's own task, so that what one does between two
//! requests is never seen half done by another. In a cycle they run three times: each
//! destination's probe before its source is swept; its narrowings, and what comes with
//! them, before any source is read, for a fifth of the cycle at most; and its drain, until
//! the cycle's end.
//!
//! A drain whose write under way outlasts its cycle, such as the push of a large repository,
//! is left running beside the next cycles, which take that destination up again once it is
//! done: the source and the other destinations never wait for it.
//!
//! The destinations of several syncs in one namespace share a queue: they share its budget,
//! its paths and the replicas handed over between them, and are written to one at a time.

use std::borrow::Borrow;
use std::collections::BTreeSet;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::Poll;

use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use jiff::{SignedDuration, Timestamp};
use strait_sdk::protocol::{NamespaceKind, Outcome, Side};

use super::backlog::Until;
use super::connect::Reach;
use super::sweep::Sweep;
use super::{Destination, Report, Run};
use crate::config::Config;
use crate::pacing::clock::Clock;
use crate::pacing::patience::Patience;
use crate::store::{DestinationId, NamespaceOf, Sqlite, Work};
use crate::sync_log::SyncLog;
use crate::{ConnectorError, Error, NamespaceError};

/// The namespace a queue writes to: its instance, and the kind and login it is configured
/// by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct QueueKey {
    instance: String,
    user: bool,
    login: String,
}

impl QueueKey {
    pub(super) fn of(config: &Config, sync: &str, destination: &str) -> Self {
        let destination = &config.syncs[sync].destinations[destination];
        let (instance, _, _) = config.instance_of(&destination.credential);
        let namespace = destination.namespace();
        QueueKey {
            instance: instance.to_string(),
            user: namespace.kind == NamespaceKind::User,
            login: namespace.login.to_lowercase(),
        }
    }

    /// The namespace's login, which no other namespace of its instance has.
    pub(super) fn namespace(&self) -> &str {
        &self.login
    }
}

/// The destinations a queue serves, in the order of this cycle's syncs: each by its sync's
/// place among the sweeps, and its own among the sync's destinations.
struct Served {
    key: QueueKey,
    destinations: Vec<(usize, usize)>,
}

/// The queues of the sweeps' destinations that take part in the cycle.
fn served(config: &Config, sweeps: &[impl Borrow<Sweep>]) -> Vec<Served> {
    let mut queues: Vec<Served> = Vec::new();
    for (sweep, swept) in sweeps.iter().map(Borrow::borrow).enumerate() {
        for (place, destination) in swept.destinations.iter().enumerate() {
            if matches!(
                destination.reach,
                Reach::Away | Reach::Busy { probed: false }
            ) {
                continue;
            }
            let key = QueueKey::of(config, &swept.key, &destination.id.destination);
            match queues.iter_mut().find(|queue| queue.key == key) {
                Some(queue) => queue.destinations.push((sweep, place)),
                None => queues.push(Served {
                    key,
                    destinations: vec![(sweep, place)],
                }),
            }
        }
    }
    queues
}

/// One destination a queue drains, and where to start.
pub(super) struct Share {
    pub(super) sweep: Rc<Sweep>,
    destination: usize,
    from: Option<String>,
    /// What the drain leaves for the next one to start with.
    resume: Option<String>,
}

impl Share {
    pub(super) fn destination(&self) -> &Destination {
        &self.sweep.destinations[self.destination]
    }
}

/// How far a destination came in what comes before any other write to it.
enum First {
    Done,
    /// The time ran out before all of it was written: the drain starts with the rest.
    Left,
    /// It failed, which is logged and counted: nothing more this cycle.
    Failed,
    /// Its account can't push to a replica it has (FJ-6).
    Refused(Error),
}

/// A queue done with its cycle.
struct Ended<'a> {
    key: QueueKey,
    run: Run<'a>,
    shares: Vec<Share>,
}

/// The drains under way, which outlive the cycle that started them when a write of theirs
/// does.
#[derive(Default)]
pub(crate) struct Queues<'a> {
    running: FuturesUnordered<Pin<Box<dyn Future<Output = Ended<'a>> + 'a>>>,
    /// The queues of `running`.
    busy: BTreeSet<QueueKey>,
    ended: Vec<Ended<'a>>,
}

/// The part of a cycle past its end that its queues have for the writes under way, before
/// the next one starts without them.
const GRACE: i32 = 10;

/// The part of a cycle its probes and its narrowings may each take, waits included, before
/// the sources are read; and the least that is left for what comes after them.
const FRONT: i32 = 5;

/// The least a destination has to answer its probe in, however short the cycle.
const PROBE: SignedDuration = SignedDuration::from_secs(30);

impl<'a> Queues<'a> {
    pub(super) fn busy(&self) -> &BTreeSet<QueueKey> {
        &self.busy
    }

    fn start(&mut self, key: QueueKey, queue: impl Future<Output = Ended<'a>> + 'a) {
        self.busy.insert(key);
        self.running.push(Box::pin(queue));
    }

    /// Does `work` while the queues left running go on.
    pub(crate) async fn beside<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        std::future::poll_fn(|context| {
            while let Poll::Ready(Some(ended)) = self.running.poll_next_unpin(context) {
                self.busy.remove(&ended.key);
                self.ended.push(ended);
            }
            work.as_mut().poll(context)
        })
        .await
    }

    /// Waits for the queues of `keys`, or for all of them where there are none, until
    /// `deadline` at the latest.
    async fn finish(&mut self, keys: Option<&BTreeSet<QueueKey>>, deadline: impl Future) {
        let mut deadline = pin!(deadline);
        let waits = |busy: &BTreeSet<QueueKey>| match keys {
            Some(keys) => !keys.is_disjoint(busy),
            None => !busy.is_empty(),
        };
        while waits(&self.busy) {
            tokio::select! {
                biased;
                Some(ended) = self.running.next() => {
                    self.busy.remove(&ended.key);
                    self.ended.push(ended);
                }
                _ = &mut deadline => return,
            }
        }
    }
}

impl Queues<'_> {
    /// Waits for every queue to be done, however long the write it is at takes.
    pub(super) async fn finish_all(&mut self) {
        self.finish(None, std::future::pending::<()>()).await;
    }
}

impl Until {
    /// When the probes, or the narrowings, that start now are to be over: they wait for no
    /// budget past it.
    pub(super) fn front(self, now: Timestamp, config: &Config) -> Option<Timestamp> {
        match self {
            Until::Done => None,
            Until::Deadline(_) => Some(now + config.cycle() / FRONT),
        }
    }

    /// The same end, or a later one that leaves what starts now a part of a cycle.
    pub(super) fn leaving_time(self, now: Timestamp, config: &Config) -> Until {
        match (self, self.front(now, config)) {
            (Until::Deadline(end), Some(front)) => Until::Deadline(end.max(front)),
            _ => self,
        }
    }

    fn end(self) -> Option<Timestamp> {
        match self {
            Until::Done => None,
            Until::Deadline(end) => Some(end),
        }
    }

    async fn past(self, clock: &dyn Clock, config: &Config) {
        match self {
            Until::Done => std::future::pending().await,
            Until::Deadline(end) => clock.deadline(end + config.cycle() / GRACE).await,
        }
    }
}

/// Whether a destination's failure may pass by itself: its forge failing or limiting.
fn passes(error: &Error) -> bool {
    let outcome = match error {
        Error::Namespace(NamespaceError::NotProbed(_, outcome)) => outcome,
        Error::Connector(ConnectorError { outcome, .. }) => outcome,
        _ => return false,
    };
    matches!(outcome, Outcome::Unavailable | Outcome::RateLimited { .. })
}

impl<'a> Run<'a> {
    /// A run beside this one, for one destination's queue, which ends at `until`.
    fn fork(&self, until: Option<Timestamp>) -> Result<Run<'a>, Error> {
        Ok(Run {
            config: self.config,
            registry: self.registry,
            pacing: self.pacing,
            clock: self.clock,
            git: self.git.clone(),
            store: Sqlite::open(&self.state_file)?,
            log: SyncLog::open(&self.log_file).map_err(Error::Log)?,
            cache_root: self.cache_root.clone(),
            http: self.http.clone(),
            report: Report::default(),
            ledger: Default::default(),
            stop: self.stop.clone(),
            patience: until.map(Patience::until),
            lfs_turn: self.lfs_turn.clone(),
            batch: None,
            taking_content: BTreeSet::new(),
            attributing: None,
            attachments_waiting: BTreeSet::new(),
            source_ids: self.source_ids.clone(),
            container_probes: Default::default(),
            technique_probes: self.technique_probes.clone(),
            expiry_warnings: self.expiry_warnings.clone(),
            state_file: self.state_file.clone(),
            log_file: self.log_file.clone(),
        })
    }

    /// Hands a queue the container probes' last rounds of its destinations.
    fn hand_over<'d>(&mut self, queue: &mut Run<'a>, ids: impl Iterator<Item = &'d DestinationId>) {
        for id in ids {
            if let Some((id, round)) = self.container_probes.remove_entry(id) {
                queue.container_probes.insert(id, round);
            }
        }
    }

    /// Takes in what a queue did.
    fn take_in(&mut self, queue: Run<'a>) {
        self.report.add(queue.report);
        self.container_probes.extend(queue.container_probes);
    }

    /// Probes a sync's destinations side by side, and says what part each takes in the
    /// cycle, with why each refused one is. One that fails is logged and counted, and holds
    /// back no other, nor does one that takes too long to answer; one whose probe would wait
    /// past `front` waits for a later cycle. The sync fails only when all of them do, for
    /// what doesn't pass by itself.
    pub(super) async fn probe_destinations(
        &mut self,
        sync: &str,
        busy: &BTreeSet<QueueKey>,
        front: Option<Timestamp>,
    ) -> Result<(Vec<Destination>, Vec<Error>), Error> {
        let config = self.config;
        let mut probes = Vec::new();
        let (mut destinations, mut refused, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        let mut passing = false;
        for name in config.syncs[sync].destinations.keys() {
            let mut destination = match self.destination(sync, name) {
                Ok(destination) => destination,
                Err(error) => {
                    failed.push(error);
                    continue;
                }
            };
            let busy = busy.contains(&QueueKey::of(config, sync, name));
            if busy {
                tracing::info!(
                    sync,
                    destination = %name,
                    "the destination is still at work on an earlier cycle's writes: it gets \
                     what narrows alone"
                );
            }
            let mut queue = self.fork(front)?;
            destination.connected.paced.lend(queue.patience.clone());
            let late = self.late(front);
            probes.push(async move {
                let probed = tokio::select! {
                    biased;
                    probed = queue.probe_destination(&mut destination) => Some(probed),
                    () = late => None,
                };
                let probed = probed.unwrap_or_else(|| {
                    // Its instance backs off, for the other syncs that write to it too.
                    destination.connected.unreadable();
                    let late = NamespaceError::NotProbed(destination.named(), Outcome::Unavailable);
                    Err(Error::Namespace(late))
                });
                destination.proves = probed.is_ok();
                (queue, destination, busy, probed)
            });
        }
        let mut changed = None;
        for (queue, mut destination, busy, probed) in join_all(probes).await {
            let waits = queue.patience.as_ref().is_some_and(Patience::is_spent);
            self.take_in(queue);
            let probed = match probed {
                Err(error @ Error::AccountChanged { .. }) => {
                    changed.get_or_insert(error);
                    continue;
                }
                probed => probed,
            };
            let reach = match probed {
                Ok(()) => Reach::Ready,
                Err(
                    error @ Error::Namespace(
                        NamespaceError::NoRole { .. } | NamespaceError::NoOwner { .. },
                    ),
                ) => {
                    refused.push(error);
                    Reach::Refused
                }
                Err(error) if waits => {
                    tracing::warn!(
                        sync,
                        destination = %destination.id.destination,
                        "the destination waits for its instance: {error}"
                    );
                    passing = true;
                    Reach::Away
                }
                Err(error) => {
                    passing |= passes(&error);
                    failed.push(error);
                    Reach::Away
                }
            };
            passing |= busy;
            destination.reach = if busy {
                let probed = reach != Reach::Away;
                Reach::Busy { probed }
            } else {
                reach
            };
            destinations.push(destination);
        }
        // It stops the run, whatever the others answered (CLI-14).
        if let Some(changed) = changed {
            return Err(changed);
        }
        let taken = passing || !refused.is_empty() || {
            let ready = |destination: &Destination| destination.reach == Reach::Ready;
            destinations.iter().any(ready)
        };
        // The sync's own failure is the last one's; each of the others is counted here.
        let last = if taken { None } else { failed.pop() };
        for error in failed {
            tracing::error!(sync, "the destination gets nothing this cycle: {error}");
            self.failure();
        }
        match last {
            Some(error) => Err(error),
            None => Ok((destinations, refused)),
        }
    }

    /// Ends once a destination takes too long to answer the probes that go before the rest of
    /// a cycle's work: never without a `front`, where nothing waits for them.
    fn late(&self, front: Option<Timestamp>) -> impl Future<Output = ()> + use<'a> {
        let answer = front.map(|_| self.clock.now() + PROBE.max(self.config.cycle() / FRONT));
        let clock = self.clock;
        async move {
            match answer {
                Some(answer) => clock.deadline(answer).await,
                None => std::future::pending().await,
            }
        }
    }

    /// Proves the techniques of every destination whose probe passed, side by side. A proof
    /// may write in a scratch namespace (NEU-19), so it waits until each sync's accounts are
    /// checked (CLI-14); and it comes before any text is rendered, a narrowing's included. A
    /// destination it fails gets nothing this cycle.
    pub(super) async fn prove_first(
        &mut self,
        sweeps: &mut [Sweep],
        front: Option<Timestamp>,
    ) -> Result<(), Error> {
        let mut proofs = Vec::new();
        for (sweep, swept) in sweeps.iter().enumerate() {
            for (place, destination) in swept.destinations.iter().enumerate() {
                if !destination.proves {
                    continue;
                }
                let mut queue = self.fork(front)?;
                destination.connected.paced.lend(queue.patience.clone());
                let late = self.late(front);
                proofs.push(async move {
                    let proved = tokio::select! {
                        biased;
                        proved = queue.prove(destination) => Some(proved),
                        () = late => None,
                    };
                    let proved = proved
                        .unwrap_or_else(|| queue.unprobed(destination, &Outcome::Unavailable));
                    (queue, (sweep, place), proved)
                });
            }
        }
        for (queue, (sweep, place), proved) in join_all(proofs).await {
            self.take_in(queue);
            if let Err(error) = proved {
                let destination = &mut sweeps[sweep].destinations[place];
                destination.reach = destination.reach.failed();
                self.failed(&sweeps[sweep].key, &error);
            }
        }
        Ok(())
    }

    /// Probes one destination's namespace, and records its capabilities for each scope the
    /// probe read (ENG-35, ENG-36).
    async fn probe_destination(&mut self, destination: &mut Destination) -> Result<(), Error> {
        let of = NamespaceOf::Destination(destination.id.clone());
        let named = destination.named();
        let (_, declared) = self.probe(&destination.connected, &named, of).await?;
        let probe = declared.probe.clone();
        destination.declared(declared);
        self.probed(destination, &probe)?;
        self.record_account(&destination.connected, Side::Destination, &probe)
    }

    /// What comes before any read of a source and any other write (ENG-7, ENG-61): each
    /// queue's narrowings, then the writes its orphaned replicas take, then its container
    /// probes. What a queue didn't get to by `front`, its drain starts with.
    pub(super) async fn narrow_first(
        &mut self,
        sweeps: &mut [Sweep],
        front: Option<Timestamp>,
    ) -> Result<(), Error> {
        let mut queues = Vec::new();
        for served in served(self.config, sweeps) {
            let mut queue = self.fork(front)?;
            let ids = served
                .destinations
                .iter()
                .map(|(sweep, place)| &sweeps[*sweep].destinations[*place].id);
            self.hand_over(&mut queue, ids);
            queues.push((queue, served.destinations));
        }
        let swept: &[Sweep] = sweeps;
        let narrowed = join_all(queues.into_iter().map(|(mut queue, places)| async move {
            let shares: Vec<(&Sweep, &Destination)> = places
                .iter()
                .map(|(sweep, place)| (&swept[*sweep], &swept[*sweep].destinations[*place]))
                .collect();
            let first = queue.first(&shares).await;
            (queue, places.into_iter().zip(first).collect::<Vec<_>>())
        }))
        .await;
        for (queue, first) in narrowed {
            self.take_in(queue);
            for ((sweep, place), first) in first {
                let destination = &mut sweeps[sweep].destinations[place];
                match first {
                    First::Done => {}
                    First::Left => destination.unsettled = true,
                    First::Failed => destination.reach = Reach::Away,
                    First::Refused(error) => {
                        destination.reach = Reach::Refused;
                        sweeps[sweep].refused.push(error);
                    }
                }
            }
        }
        Ok(())
    }

    /// Narrows the replicas of one queue's destinations, then tends its orphaned ones and
    /// probes its containers: how far each destination came.
    async fn first(&mut self, shares: &[(&Sweep, &Destination)]) -> Vec<First> {
        for (_, destination) in shares {
            destination.connected.paced.lend(self.patience.clone());
        }
        for (sweep, destination) in shares {
            let repositories = &sweep.detection.repositories;
            if let Err(error) = self.narrow(destination, repositories).await {
                self.failed(&sweep.key, &error);
            }
        }
        let mut first = Vec::new();
        for (sweep, destination) in shares {
            if destination.reach != Reach::Ready {
                first.push(First::Done);
                continue;
            }
            // An orphaned replica's writes come after every narrowing (ENG-61).
            if let Err(error) = self.tend_orphans(&sweep.source, destination).await {
                self.failed(&sweep.key, &error);
            }
            let probed = self.probe_containers(destination).await;
            first.push(match probed {
                Err(error @ Error::Namespace(NamespaceError::NoPush { .. })) => {
                    First::Refused(error)
                }
                _ if self.stopping() => First::Left,
                Ok(()) => First::Done,
                Err(error) => {
                    self.failed(&sweep.key, &error);
                    First::Failed
                }
            });
        }
        first
    }

    /// Drains the destinations of the syncs read this cycle, side by side, as far as
    /// `until` lets each go. Those whose write under way outlasts it are left running in
    /// `queues`.
    pub(super) async fn drain_all(
        &mut self,
        sweeps: Vec<Rc<Sweep>>,
        from: impl Fn(&DestinationId) -> Option<String>,
        until: Until,
        queues: &mut Queues<'a>,
    ) -> Result<(), Error> {
        let mut started = BTreeSet::new();
        for served in served(self.config, &sweeps) {
            let mut queue = self.fork(until.end())?;
            let shares: Vec<Share> = served
                .destinations
                .into_iter()
                .map(|(sweep, destination)| {
                    let sweep = sweeps[sweep].clone();
                    let id = &sweep.destinations[destination].id;
                    Share {
                        from: from(id),
                        resume: None,
                        sweep,
                        destination,
                    }
                })
                .filter(|share| share.destination().reach == Reach::Ready)
                .collect();
            if shares.is_empty() {
                continue;
            }
            self.hand_over(
                &mut queue,
                shares.iter().map(|share| &share.destination().id),
            );
            for share in &shares {
                let destination = &share.destination().id.destination;
                share.sweep.reads.issues.join(destination);
            }
            let key = served.key;
            // Told before any of them starts: their pace is the instance's.
            let since = queue.attribution_waiting(&key, &shares);
            let since = since.unwrap_or_else(|error| {
                tracing::error!("how late the copies of renamed Actors are isn't known: {error}");
                queue.failure();
                None
            });
            started.insert(key.clone());
            queues.start(key.clone(), async move {
                let mut shares = shares;
                queue.drain_shares(&mut shares, since).await;
                Ended {
                    key,
                    run: queue,
                    shares,
                }
            });
        }
        let past = until.past(self.clock, self.config);
        queues.finish(Some(&started), past).await;
        Ok(())
    }

    /// Drains one queue: what its narrowing phase left first, then each destination's
    /// writes, then the copies that name an Actor as they were, then the gradual queues of
    /// those with no other write left (ENG-7). The Actors' come first where their deadline is
    /// too close (ENG-8), the change of the first having been found at `since`. A destination that
    /// fails is logged and counted, and the next goes on.
    async fn drain_shares(&mut self, shares: &mut [Share], since: Option<Timestamp>) {
        let mut ready = vec![true; shares.len()];
        if shares.iter().any(|share| share.destination().unsettled) {
            let left: Vec<(&Sweep, &Destination)> = shares
                .iter()
                .map(|share| (&*share.sweep, share.destination()))
                .collect();
            for (place, first) in self.first(&left).await.into_iter().enumerate() {
                ready[place] = matches!(first, First::Done);
                if let First::Refused(error) = first {
                    self.failed(&left[place].0.key, &error);
                }
            }
        }
        let mut order = vec![Work::Changes, Work::Attribution, Work::Gradual];
        let waiting = since.zip(shares.first());
        let presses = waiting
            .is_some_and(|(since, share)| self.attribution_presses(since, share.destination()));
        if presses {
            order.insert(0, Work::Attribution);
        }
        for (step, work) in order.into_iter().enumerate() {
            let before_changes = presses && step == 0;
            for (share, ready) in shares.iter_mut().zip(&mut ready) {
                // Gradual work reads the source too: it spends nothing a change waits for.
                if !*ready || (work == Work::Gradual && share.sweep.budget_waits) {
                    continue;
                }
                match self.drain_share(share, work, before_changes).await {
                    // It has a share of the cycle: the source's changes go on.
                    Ok(_) if before_changes => {}
                    Ok(resume) => {
                        // What the source changed comes first, next cycle too.
                        *ready = resume.is_none();
                        share.resume = resume;
                    }
                    Err(error) => {
                        *ready = false;
                        self.failed(&share.sweep.key, &error);
                    }
                }
            }
        }
        for share in &*shares {
            // Nothing more is kept for it of what the others read again (ENG-24).
            let destination = &share.destination().id.destination;
            share.sweep.reads.issues.leave(destination);
        }
        if self.patience.as_ref().is_some_and(Patience::is_spent) {
            tracing::info!("the queue waits for its instance's budget, and goes on next cycle");
        }
    }

    async fn drain_share(
        &mut self,
        share: &Share,
        work: Work,
        before_changes: bool,
    ) -> Result<Option<String>, Error> {
        let (sweep, destination, from) =
            (&*share.sweep, share.destination(), share.from.as_deref());
        destination.connected.paced.lend(self.patience.clone());
        // The queue's reads of the source wait no longer than its writes do.
        let source = self.reconnect(&sweep.source)?;
        source.paced.lend(self.patience.clone());
        let resume = match work {
            Work::Changes => self.drain(&source, sweep, destination, from).await?,
            Work::Attribution => {
                self.drain_attribution(&source, sweep, destination, (from, before_changes))
                    .await?
            }
            Work::Gradual => {
                self.drain_gradual(&source, sweep, destination, from)
                    .await?
            }
        };
        self.record_pacing()?;
        Ok(resume)
    }

    /// Takes in what the queues that ended did, and says where each destination's next
    /// drain starts.
    pub(super) fn gather(
        &mut self,
        queues: &mut Queues<'a>,
        mut resume: impl FnMut(&DestinationId, Option<String>),
    ) {
        for ended in queues.ended.drain(..) {
            self.take_in(ended.run);
            for share in ended.shares {
                resume(&share.destination().id, share.resume.clone());
            }
        }
    }
}
