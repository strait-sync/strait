// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Budgets: what Strait may spend against one bucket of one forge instance as one account
//! or installation, less a reserve it never spends (ENG-1 to ENG-5).
//!
//! A bucket is a set of windows, each a limit over a period. Its configured windows are
//! sliding: no period-long stretch holds more than the window lets through. The forge's own
//! figures, as the connector reports them from a response, are a window too, until the
//! reset they name. 20% of every window is a reserve by default.
//!
//! The engine counts every request it sends, one each, a floor no connector can lower, and
//! adds what the connector reports a request cost beyond that. Each response's remaining is
//! trusted as the forge's, never a difference between two counters. A `429` or a
//! `Retry-After` blocks the bucket until the time it names. A serial bucket has at most one
//! request in flight.
//!
//! Credentials of one account share its budgets (ADR 0010). An account is keyed by its kind
//! and id, `user:<id>` or `installation:<id>`, so a user and an installation never share
//! one. Before its first probe a credential's account isn't known: its requests count on
//! budgets of its own, which fold into the account's at the probe.
//!
//! What each budget spent in its current windows is kept in the sync state between runs
//! ([`Saved`]), with the account each credential was last probed as, so that consecutive
//! `strait run --once` from cron share one window instead of each starting it full (ST-18).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use strait_sdk::transport::Cost;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::pacing::clock::Clock;
use crate::pacing::patience::Held;

mod headroom;

/// One window of a bucket: at most `limit` in any `period`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The most that may be spent in any `period`.
    pub limit: u64,
    pub period: SignedDuration,
}

impl Window {
    /// What may be spent of the window: its limit less the reserve, in whole requests.
    fn spendable(&self, reserve: Reserve) -> u64 {
        spendable(self.limit, reserve)
    }
}

/// What may be spent of a limit: never more than `1 - reserve` of it, and never nothing, so
/// that a window of one still lets its one request through.
fn spendable(limit: u64, reserve: Reserve) -> u64 {
    limit.saturating_sub(reserve.of(limit)).max(1)
}

/// The share of every window never spent, in `[0, 1)`: `0.2` by default (ENG-3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reserve(f64);

impl Reserve {
    pub const DEFAULT: Reserve = Reserve(0.2);

    /// A reserve of `share` of every window, refused outside `[0, 1)`.
    pub fn new(share: f64) -> Result<Reserve, String> {
        if (0.0..1.0).contains(&share) {
            Ok(Reserve(share))
        } else {
            Err(format!("a reserve is a share in [0, 1), not {share}"))
        }
    }

    /// The share reserved.
    pub fn share(&self) -> f64 {
        self.0
    }

    /// The reserve of a limit, in whole requests, rounded up: at least the share.
    fn of(&self, limit: u64) -> u64 {
        ((limit as f64) * self.0).ceil() as u64
    }
}

impl Default for Reserve {
    fn default() -> Self {
        Reserve::DEFAULT
    }
}

/// The limits of one bucket of an instance, beyond what the forge reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BucketLimits {
    /// The configured windows; none where the forge's headers say.
    pub windows: Vec<Window>,
    /// At most one request in flight.
    pub serial: bool,
}

/// The budgets of one instance: its reserve, and its buckets' configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct InstanceBudgets {
    pub(crate) reserve: Reserve,
    pub(crate) buckets: BTreeMap<String, BucketLimits>,
}

/// The account or installation a credential is, by its kind and id: what budgets are
/// shared by (ENG-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Account {
    /// A user, whose tokens all share its budgets: `user:<id>`.
    User(u64),
    /// A GitHub App installation, with budgets of its own: `installation:<id>`.
    Installation(u64),
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Account::User(id) => write!(f, "user:{id}"),
            Account::Installation(id) => write!(f, "installation:{id}"),
        }
    }
}

impl FromStr for Account {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (kind, id) = text.split_once(':').ok_or(())?;
        let id = id.parse().map_err(|_| ())?;
        match kind {
            "user" => Ok(Account::User(id)),
            "installation" => Ok(Account::Installation(id)),
            _ => Err(()),
        }
    }
}

/// Who a budget belongs to on its instance.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    Account(Account),
    /// A credential not yet probed, by its configuration key: `credential:<key>`.
    Credential(String),
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Holder::Account(account) => account.fmt(f),
            Holder::Credential(key) => write!(f, "credential:{key}"),
        }
    }
}

impl FromStr for Holder {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        match text.strip_prefix("credential:") {
            Some(key) => Ok(Holder::Credential(key.to_string())),
            None => text.parse().map(Holder::Account),
        }
    }
}

/// The budgets as the sync state keeps them between runs (ST-18).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Saved {
    pub(crate) budgets: Vec<SavedBudget>,
    /// `(instance, credential key, account)`: the account each credential was last probed
    /// as, written as [`Account`] writes it.
    pub(crate) accounts: Vec<(String, String, String)>,
}

/// One budget as the sync state keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SavedBudget {
    pub(crate) instance: String,
    /// `user:<id>`, `installation:<id>` or `credential:<key>`.
    pub(crate) holder: String,
    pub(crate) bucket: String,
    /// What it spent that a window still holds, summed per second and dated at the end of
    /// its second, so that nothing leaves a window sooner than it did.
    pub(crate) spends: Vec<(Timestamp, u64)>,
    pub(crate) blocked_until: Option<Timestamp>,
    /// The forge's latest figures still in force: `(limit, remaining, reset)`, the
    /// remaining less what was spent after them.
    pub(crate) reported: Option<(u64, u64, Timestamp)>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    instance: String,
    holder: Holder,
    bucket: String,
}

/// Something spent against a budget.
#[derive(Debug, Clone, Copy)]
struct Spend {
    at: Timestamp,
    /// The request it belongs to, in the order the engine sent them.
    request: u64,
    cost: u64,
}

/// The forge's own figures for a bucket, from the latest response that gave them.
#[derive(Debug, Clone, Copy)]
struct Reported {
    limit: u64,
    remaining: u64,
    reset: Timestamp,
    /// The request whose response gave them: what was sent after it isn't in them.
    request: u64,
}

#[derive(Debug, Default)]
struct State {
    spends: VecDeque<Spend>,
    reported: Option<Reported>,
    blocked_until: Option<Timestamp>,
    /// Requests sent, for as long as the process runs.
    sent: u64,
    /// What was spent, requests and the costs reported beyond them, for as long as the
    /// process runs: what a pass actually cost (ENG-6).
    spent: u64,
}

impl State {
    /// When a request costing one may be sent, if not now.
    fn wait(&self, now: Timestamp, budget: &BucketLimits, reserve: Reserve) -> Option<Timestamp> {
        let mut until = self.blocked_until.filter(|blocked| *blocked > now);
        for window in &budget.windows {
            let start = now - window.period;
            let within = self.spends.iter().filter(|spend| spend.at > start);
            let used: u64 = within.clone().map(|spend| spend.cost).sum();
            let spendable = window.spendable(reserve);
            if used < spendable {
                continue;
            }
            // The oldest spends must leave the window until one more request fits.
            let mut excess = used + 1 - spendable;
            for spend in within {
                excess = excess.saturating_sub(spend.cost);
                if excess == 0 {
                    until = until.max(Some(spend.at + window.period));
                    break;
                }
            }
        }
        if let Some(reported) = self.reported.filter(|reported| reported.reset > now) {
            let since: u64 = self
                .spends
                .iter()
                .filter(|spend| spend.request > reported.request)
                .map(|spend| spend.cost)
                .sum();
            let used = reported.limit.saturating_sub(reported.remaining) + since;
            if used >= spendable(reported.limit, reserve) {
                until = until.max(Some(reported.reset));
            }
        }
        until
    }

    /// Forgets the spends no window and no report needs any more.
    fn prune(&mut self, now: Timestamp, budget: &BucketLimits) {
        let longest = budget
            .windows
            .iter()
            .map(|window| window.period)
            .max()
            .unwrap_or(SignedDuration::ZERO);
        let reported = self.reported.map(|reported| reported.request);
        while let Some(oldest) = self.spends.front() {
            let in_window = oldest.at > now - longest;
            let after_report = reported.is_some_and(|request| oldest.request > request);
            if in_window || after_report {
                break;
            }
            self.spends.pop_front();
        }
    }

    fn absorb(&mut self, other: State) {
        self.spends.extend(other.spends);
        self.spends
            .make_contiguous()
            .sort_by_key(|spend| spend.request);
        self.reported = match (self.reported, other.reported) {
            (Some(mine), Some(theirs)) if theirs.request > mine.request => Some(theirs),
            (None, theirs) => theirs,
            (mine, _) => mine,
        };
        self.blocked_until = self.blocked_until.max(other.blocked_until);
        self.sent += other.sent;
        self.spent += other.spent;
    }
}

/// One budget.
pub(crate) struct Budget {
    state: Mutex<State>,
    /// The one request in flight of a serial bucket.
    serial: Arc<Semaphore>,
}

impl Budget {
    fn new() -> Self {
        Budget {
            state: Mutex::default(),
            serial: Arc::new(Semaphore::new(1)),
        }
    }
}

#[derive(Default)]
struct Inner {
    instances: BTreeMap<String, InstanceBudgets>,
    /// The account each probed credential is, by (instance, credential key).
    accounts: BTreeMap<(String, String), Account>,
    budgets: BTreeMap<Key, Arc<Budget>>,
}

impl Inner {
    fn key(&self, instance: &str, credential: &str, bucket: &str) -> Key {
        let holder = match self
            .accounts
            .get(&(instance.to_string(), credential.to_string()))
        {
            Some(account) => Holder::Account(*account),
            None => Holder::Credential(credential.to_string()),
        };
        Key {
            instance: instance.to_string(),
            holder,
            bucket: bucket.to_string(),
        }
    }

    fn limits(&self, instance: &str, bucket: &str) -> (BucketLimits, Reserve) {
        let instance = self.instances.get(instance);
        let bucket = instance
            .and_then(|instance| instance.buckets.get(bucket))
            .cloned()
            .unwrap_or_default();
        let reserve = instance
            .map(|instance| instance.reserve)
            .unwrap_or_default();
        (bucket, reserve)
    }
}

/// Every budget of the deployment.
pub(crate) struct Budgets {
    clock: Arc<dyn Clock>,
    requests: AtomicU64,
    inner: Mutex<Inner>,
}

/// A request the budget let through: it is counted, and a serial bucket holds no other
/// request until the ticket is dropped.
pub(crate) struct Ticket {
    budget: Arc<Budget>,
    request: u64,
    _serial: Option<OwnedSemaphorePermit>,
}

impl Budgets {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Budgets {
            clock,
            requests: AtomicU64::new(0),
            inner: Mutex::default(),
        }
    }

    /// Sets an instance's reserve and its buckets' configuration, from the configuration.
    pub(crate) fn configure(&self, instance: &str, budgets: InstanceBudgets) {
        self.inner
            .lock()
            .unwrap()
            .instances
            .insert(instance.to_string(), budgets);
    }

    /// Records the account a credential is, from its probe: its requests now count on the
    /// account's budgets, and what it spent before is folded in.
    pub(crate) fn bind(&self, instance: &str, credential: &str, account: Account) {
        let mut inner = self.inner.lock().unwrap();
        inner
            .accounts
            .insert((instance.to_string(), credential.to_string()), account);
        let provisional: Vec<Key> = inner
            .budgets
            .keys()
            .filter(|key| {
                key.instance == instance && key.holder == Holder::Credential(credential.into())
            })
            .cloned()
            .collect();
        for key in provisional {
            let budget = inner.budgets.remove(&key).expect("listed above");
            let state = std::mem::take(&mut *budget.state.lock().unwrap());
            let shared = inner
                .budgets
                .entry(Key {
                    holder: Holder::Account(account),
                    ..key
                })
                .or_insert_with(|| Arc::new(Budget::new()))
                .clone();
            shared.state.lock().unwrap().absorb(state);
        }
    }

    fn budget(
        &self,
        instance: &str,
        credential: &str,
        bucket: &str,
    ) -> (Arc<Budget>, BucketLimits, Reserve) {
        let mut inner = self.inner.lock().unwrap();
        let key = inner.key(instance, credential, bucket);
        let (limits, reserve) = inner.limits(instance, bucket);
        let budget = inner
            .budgets
            .entry(key)
            .or_insert_with(|| Arc::new(Budget::new()))
            .clone();
        (budget, limits, reserve)
    }

    /// Waits until the budget lets one more request through, then counts it.
    #[cfg(test)]
    pub(crate) async fn acquire(&self, instance: &str, credential: &str, bucket: &str) -> Ticket {
        self.acquire_within(instance, credential, bucket, |_| Ok(()))
            .await
            .expect("it waits as long as it takes")
    }

    /// Waits until the budget lets one more request through, then counts it, unless
    /// `may_wait` says that this is too long to wait: nothing is counted then.
    pub(crate) async fn acquire_within(
        &self,
        instance: &str,
        credential: &str,
        bucket: &str,
        may_wait: impl Fn(Timestamp) -> Result<(), Held>,
    ) -> Result<Ticket, Held> {
        loop {
            let (budget, limits, _) = self.budget(instance, credential, bucket);
            let serial = if limits.serial {
                Some(
                    budget
                        .serial
                        .clone()
                        .acquire_owned()
                        .await
                        .expect("the semaphore is never closed"),
                )
            } else {
                None
            };
            // A probe may have moved the credential to its account's budget meanwhile.
            let (current, limits, reserve) = self.budget(instance, credential, bucket);
            if !Arc::ptr_eq(&budget, &current) {
                continue;
            }
            let now = self.clock.now();
            let wait = {
                let mut state = budget.state.lock().unwrap();
                match state.wait(now, &limits, reserve) {
                    Some(until) => Some(until),
                    None => {
                        let request = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
                        state.prune(now, &limits);
                        state.spends.push_back(Spend {
                            at: now,
                            request,
                            cost: 1,
                        });
                        state.sent += 1;
                        state.spent += 1;
                        return Ok(Ticket {
                            budget: budget.clone(),
                            request,
                            _serial: serial,
                        });
                    }
                }
            };
            drop(serial);
            if let Some(until) = wait {
                tracing::debug!(instance, bucket, %until, "the budget waits");
                may_wait(until)?;
                self.clock.sleep_until(until).await;
            }
        }
    }

    /// What every budget spent in its current windows, for the sync state.
    pub(crate) fn save(&self) -> Saved {
        let now = self.clock.now();
        let inner = self.inner.lock().unwrap();
        let mut saved = Saved {
            accounts: inner
                .accounts
                .iter()
                .map(|((instance, credential), account)| {
                    (instance.clone(), credential.clone(), account.to_string())
                })
                .collect(),
            budgets: Vec::new(),
        };
        let second = TimestampRound::new()
            .smallest(Unit::Second)
            .mode(RoundMode::Ceil);
        for (key, budget) in &inner.budgets {
            let (limits, _) = inner.limits(&key.instance, &key.bucket);
            let mut state = budget.state.lock().unwrap();
            state.prune(now, &limits);
            // Spends kept only for the forge's figures are in their remaining below.
            let longest = limits
                .windows
                .iter()
                .map(|window| window.period)
                .max()
                .unwrap_or(SignedDuration::ZERO);
            let mut spends: Vec<(Timestamp, u64)> = Vec::new();
            for spend in state.spends.iter().filter(|spend| spend.at > now - longest) {
                let at = spend.at.round(second).unwrap_or(spend.at);
                match spends.last_mut() {
                    Some((last, cost)) if *last == at => *cost += spend.cost,
                    _ => spends.push((at, spend.cost)),
                }
            }
            let reported = state
                .reported
                .filter(|reported| reported.reset > now)
                .map(|reported| {
                    let since: u64 = state
                        .spends
                        .iter()
                        .filter(|spend| spend.request > reported.request)
                        .map(|spend| spend.cost)
                        .sum();
                    (
                        reported.limit,
                        reported.remaining.saturating_sub(since),
                        reported.reset,
                    )
                });
            let blocked_until = state.blocked_until.filter(|until| *until > now);
            if spends.is_empty() && reported.is_none() && blocked_until.is_none() {
                continue;
            }
            saved.budgets.push(SavedBudget {
                instance: key.instance.clone(),
                holder: key.holder.to_string(),
                bucket: key.bucket.clone(),
                spends,
                blocked_until,
                reported,
            });
        }
        saved
    }

    /// Takes up what a previous run saved. What this process already holds, a budget or a
    /// credential's account, is newer and is kept.
    pub(crate) fn restore(&self, saved: Saved) {
        let mut inner = self.inner.lock().unwrap();
        for (instance, credential, account) in saved.accounts {
            if let Ok(account) = account.parse() {
                inner
                    .accounts
                    .entry((instance, credential))
                    .or_insert(account);
            }
        }
        for budget in saved.budgets {
            let Ok(holder) = budget.holder.parse() else {
                continue;
            };
            let key = Key {
                instance: budget.instance,
                holder,
                bucket: budget.bucket,
            };
            if inner.budgets.contains_key(&key) {
                continue;
            }
            // Request 0 comes before any request of this process.
            let state = State {
                spends: budget
                    .spends
                    .into_iter()
                    .map(|(at, cost)| Spend {
                        at,
                        request: 0,
                        cost,
                    })
                    .collect(),
                reported: budget.reported.map(|(limit, remaining, reset)| Reported {
                    limit,
                    remaining,
                    reset,
                    request: 0,
                }),
                blocked_until: budget.blocked_until,
                sent: 0,
                spent: 0,
            };
            let restored = Budget::new();
            *restored.state.lock().unwrap() = state;
            inner.budgets.insert(key, Arc::new(restored));
        }
    }

    /// Requests sent on an instance's bucket, every account's together, while the process
    /// runs.
    pub(crate) fn sent(&self, instance: &str, bucket: &str) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner
            .budgets
            .iter()
            .filter(|(key, _)| key.instance == instance && key.bucket == bucket)
            .map(|(_, budget)| budget.state.lock().unwrap().sent)
            .sum()
    }
}

/// What a ticket's request may change in its budget, once answered.
#[derive(Clone)]
pub(crate) struct Charge {
    budget: Arc<Budget>,
    request: u64,
}

impl Ticket {
    pub(crate) fn charge(&self) -> Charge {
        Charge {
            budget: self.budget.clone(),
            request: self.request,
        }
    }
}

impl Charge {
    /// Nothing more is sent to the bucket before `until`: a `429` or a `Retry-After`.
    pub(crate) fn block_until(&self, until: Timestamp) {
        let mut state = self.budget.state.lock().unwrap();
        state.blocked_until = state.blocked_until.max(Some(until));
    }

    /// What the connector read of the request's cost: its spend beyond the one request the
    /// engine counted, and the forge's own figures for the bucket.
    pub(crate) fn report(&self, cost: &Cost, now: Timestamp) {
        let mut state = self.budget.state.lock().unwrap();
        if let Some(extra) = cost.spent.and_then(|spent| spent.checked_sub(1))
            && extra > 0
        {
            state.spent += extra;
            state.spends.push_back(Spend {
                at: now,
                request: self.request,
                cost: extra,
            });
        }
        if let (Some(limit), Some(remaining), Some(reset)) =
            (cost.limit, cost.remaining, cost.reset)
        {
            let newer = state
                .reported
                .is_none_or(|reported| self.request > reported.request || reported.reset <= now);
            if newer {
                state.reported = Some(Reported {
                    limit,
                    remaining,
                    reset,
                    request: self.request,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing::clock::FakeClock;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    const T0: i64 = 1_000_000;

    fn budgets(clock: &FakeClock, reserve: f64, buckets: &[(&str, BucketLimits)]) -> Budgets {
        let budgets = Budgets::new(Arc::new(clock.clone()));
        budgets.configure(
            "alpha",
            InstanceBudgets {
                reserve: Reserve::new(reserve).unwrap(),
                buckets: buckets
                    .iter()
                    .map(|(name, bucket)| (name.to_string(), bucket.clone()))
                    .collect(),
            },
        );
        budgets
    }

    fn hourly(limit: u64, serial: bool) -> BucketLimits {
        BucketLimits {
            windows: vec![Window {
                limit,
                period: SignedDuration::from_hours(1),
            }],
            serial,
        }
    }

    /// The most requests in any `period`-long stretch of `times`, half-open on the left.
    fn busiest(times: &[Timestamp], period: SignedDuration) -> usize {
        times
            .iter()
            .map(|end| {
                times
                    .iter()
                    .filter(|t| **t > *end - period && *t <= end)
                    .count()
            })
            .max()
            .unwrap_or(0)
    }

    /// ENG-A1: a bucket of 100 a window, two credentials on one account, at most 80 spent
    /// in any window across both.
    #[tokio::test]
    async fn two_credentials_of_one_account_spend_at_most_80_of_100_in_any_window() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.2, &[("api", hourly(100, false))]);
        budgets.bind("alpha", "first", Account::User(7));
        budgets.bind("alpha", "second", Account::User(7));

        let mut times = Vec::new();
        for n in 0..300 {
            let credential = if n % 2 == 0 { "first" } else { "second" };
            budgets.acquire("alpha", credential, "api").await;
            times.push(clock.now());
            clock.advance(SignedDuration::from_secs(10));
        }
        assert_eq!(busiest(&times, SignedDuration::from_hours(1)), 80);
        assert_eq!(budgets.sent("alpha", "api"), 300);
        // The 81st waited for the first to leave the window.
        assert_eq!(times[80], times[0] + SignedDuration::from_hours(1));
    }

    #[tokio::test]
    async fn the_reserve_is_configurable() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[("api", hourly(100, false))]);
        for _ in 0..100 {
            budgets.acquire("alpha", "c", "api").await;
        }
        assert_eq!(clock.now(), at(T0), "all 100 spendable at once");
        budgets.acquire("alpha", "c", "api").await;
        assert_eq!(clock.now(), at(T0 + 3_600));
    }

    #[tokio::test]
    async fn a_credential_not_yet_probed_counts_on_its_own_then_on_its_accounts() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[("api", hourly(10, false))]);
        for _ in 0..6 {
            budgets.acquire("alpha", "first", "api").await;
        }
        for _ in 0..4 {
            budgets.acquire("alpha", "second", "api").await;
        }
        budgets.bind("alpha", "first", Account::User(7));
        budgets.bind("alpha", "second", Account::User(7));
        assert_eq!(clock.now(), at(T0));
        budgets.acquire("alpha", "second", "api").await;
        assert_eq!(clock.now(), at(T0 + 3_600), "the account had spent all 10");
    }

    #[tokio::test]
    async fn accounts_and_instances_and_buckets_have_budgets_apart() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(
            &clock,
            0.0,
            &[("api", hourly(1, false)), ("git", hourly(1, false))],
        );
        budgets.bind("alpha", "first", Account::User(7));
        budgets.bind("alpha", "second", Account::User(8));
        budgets.acquire("alpha", "first", "api").await;
        budgets.acquire("alpha", "second", "api").await;
        budgets.acquire("alpha", "first", "git").await;
        budgets.acquire("beta", "first", "api").await;
        assert_eq!(clock.now(), at(T0));
    }

    /// ENG-5: on a `429` with `Retry-After`, nothing goes to the bucket until the time
    /// passes.
    #[tokio::test]
    async fn a_blocked_bucket_sends_nothing_until_the_time_passes() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.2, &[]);
        let ticket = budgets.acquire("alpha", "c", "api").await;
        ticket.charge().block_until(at(T0 + 120));
        drop(ticket);
        budgets.acquire("alpha", "c", "git").await;
        assert_eq!(clock.now(), at(T0), "another bucket isn't blocked");
        budgets.acquire("alpha", "c", "api").await;
        assert_eq!(clock.now(), at(T0 + 120));
    }

    /// FJ-A1 (part): with an `api` budget of 10 an hour, the eleventh API request waits and
    /// API requests are serial, while a Git push in progress on `git` delays no API request.
    /// The budgets are a Forgejo instance's, from its configuration and its defaults.
    #[tokio::test]
    async fn on_forgejo_the_eleventh_api_request_waits_one_at_a_time_and_git_holds_none_back() {
        let config = crate::config::Config::parse(
            r#"
            [instances.home]
            kind = "forgejo"
            url = "https://forgejo.example/"
            reserve = 0.0
            budgets.api = { windows = [{ limit = 10, period = "1h" }] }
            "#,
        )
        .unwrap();
        let clock = FakeClock::at(at(T0));
        let budgets = Arc::new(Budgets::new(Arc::new(clock.clone())));
        let buckets = ["api".to_string(), "git".to_string()];
        budgets.configure("home", config.instances["home"].budgets(&buckets));

        // A push in progress on `git` holds no API request back.
        let push = budgets.acquire("home", "c", "git").await;
        for _ in 0..10 {
            drop(budgets.acquire("home", "c", "api").await);
        }
        assert_eq!(clock.now(), at(T0));
        drop(push);

        // The eleventh waits for the window.
        budgets.acquire("home", "c", "api").await;
        assert_eq!(clock.now(), at(T0 + 3_600));

        // Serial by Forgejo's default: one API request in flight, the next waits for its
        // ticket, and Git goes meanwhile.
        let in_flight = budgets.acquire("home", "c", "api").await;
        let next = tokio::spawn({
            let budgets = budgets.clone();
            async move {
                budgets.acquire("home", "c", "api").await;
            }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!next.is_finished(), "a second API request isn't sent");
        drop(budgets.acquire("home", "c", "git").await);
        drop(in_flight);
        next.await.unwrap();
    }

    /// GIT-7: GitHub's `git` bucket holds Git under 15 reads a second, its reserve kept,
    /// even with commands in parallel.
    #[tokio::test]
    async fn githubs_git_bucket_lets_12_commands_a_second_through_however_they_run() {
        let config = crate::config::Config::parse(
            r#"
            [instances.github]
            kind = "github"
            url = "https://github.com"
            "#,
        )
        .unwrap();
        let clock = FakeClock::at(at(T0));
        let budgets = Arc::new(Budgets::new(Arc::new(clock.clone())));
        budgets.configure(
            "github",
            config.instances["github"].budgets(&["git".to_string()]),
        );
        let commands: Vec<_> = (0..24)
            .map(|_| {
                let budgets = budgets.clone();
                let clock = clock.clone();
                tokio::spawn(async move {
                    budgets.acquire("github", "c", "git").await;
                    clock.now()
                })
            })
            .collect();
        let mut times = Vec::new();
        for command in commands {
            times.push(command.await.unwrap());
        }
        times.sort();
        assert_eq!(busiest(&times, SignedDuration::from_secs(1)), 12);
        assert_eq!(times[23], at(T0 + 1));
    }

    #[tokio::test]
    async fn the_forges_remaining_holds_requests_back_until_its_reset() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.2, &[]);
        let ticket = budgets.acquire("alpha", "c", "rest").await;
        // 5,000 an hour, 1,000 of them reserved: 1,001 left is one more request.
        ticket.charge().report(
            &Cost {
                limit: Some(5_000),
                remaining: Some(1_001),
                reset: Some(at(T0 + 600)),
                ..Cost::default()
            },
            clock.now(),
        );
        drop(ticket);
        budgets.acquire("alpha", "c", "rest").await;
        assert_eq!(clock.now(), at(T0));
        budgets.acquire("alpha", "c", "rest").await;
        assert_eq!(clock.now(), at(T0 + 600), "waits for the reset");
        // After the reset the old figures say nothing.
        budgets.acquire("alpha", "c", "rest").await;
        assert_eq!(clock.now(), at(T0 + 600));
    }

    #[tokio::test]
    async fn an_older_response_never_overrides_a_newer_ones_remaining() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[]);
        let first = budgets.acquire("alpha", "c", "graphql").await;
        let second = budgets.acquire("alpha", "c", "graphql").await;
        let figures = |remaining| Cost {
            limit: Some(100),
            remaining: Some(remaining),
            reset: Some(at(T0 + 600)),
            ..Cost::default()
        };
        // GitHub's figures can arrive out of order: the newer request's are kept.
        second.charge().report(&figures(0), clock.now());
        first.charge().report(&figures(99), clock.now());
        drop((first, second));
        budgets.acquire("alpha", "c", "graphql").await;
        assert_eq!(clock.now(), at(T0 + 600));
    }

    #[tokio::test]
    async fn a_reported_cost_adds_to_the_count_and_never_lowers_it() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[("graphql", hourly(10, false))]);
        let ticket = budgets.acquire("alpha", "c", "graphql").await;
        ticket.charge().report(
            &Cost {
                spent: Some(5),
                ..Cost::default()
            },
            clock.now(),
        );
        for _ in 0..3 {
            let ticket = budgets.acquire("alpha", "c", "graphql").await;
            // A cost of zero lowers nothing: the request still counts one.
            ticket.charge().report(
                &Cost {
                    spent: Some(0),
                    ..Cost::default()
                },
                clock.now(),
            );
        }
        // 5 + 3 spent: two more fit.
        budgets.acquire("alpha", "c", "graphql").await;
        budgets.acquire("alpha", "c", "graphql").await;
        assert_eq!(clock.now(), at(T0));
        budgets.acquire("alpha", "c", "graphql").await;
        assert_eq!(clock.now(), at(T0 + 3_600));
    }

    #[tokio::test]
    async fn a_reported_remaining_never_lifts_a_configured_window() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[("api", hourly(2, false))]);
        for _ in 0..2 {
            let ticket = budgets.acquire("alpha", "c", "api").await;
            ticket.charge().report(
                &Cost {
                    limit: Some(5_000),
                    remaining: Some(5_000),
                    reset: Some(at(T0 + 60)),
                    ..Cost::default()
                },
                clock.now(),
            );
        }
        budgets.acquire("alpha", "c", "api").await;
        assert_eq!(clock.now(), at(T0 + 3_600));
    }

    /// ST-18: what one run spent, and the account its credential was, carry to the next
    /// through the state, so that runs from cron share one window.
    #[tokio::test]
    async fn the_next_process_takes_up_the_saved_windows_accounts_and_figures() {
        let clock = FakeClock::at(at(T0));
        let first = budgets(
            &clock,
            0.0,
            &[
                ("api", hourly(10, false)),
                ("rest", BucketLimits::default()),
            ],
        );
        first.bind("alpha", "c", Account::User(7));
        for _ in 0..6 {
            first.acquire("alpha", "c", "api").await;
        }
        let ticket = first.acquire("alpha", "c", "rest").await;
        ticket.charge().report(
            &Cost {
                limit: Some(10),
                remaining: Some(3),
                reset: Some(at(T0 + 600)),
                ..Cost::default()
            },
            clock.now(),
        );
        drop(ticket);
        // Two more after the figures: 1 left of the 10.
        for _ in 0..2 {
            first.acquire("alpha", "c", "rest").await;
        }
        let blocked = first.acquire("alpha", "c", "git").await;
        blocked.charge().block_until(at(T0 + 120));
        drop(blocked);
        let saved = first.save();

        let next = budgets(
            &clock,
            0.0,
            &[
                ("api", hourly(10, false)),
                ("rest", BucketLimits::default()),
            ],
        );
        next.restore(saved.clone());
        assert_eq!(next.save(), saved, "a restore keeps everything");
        // The credential is still the account's: its 6 count, 4 are left.
        for _ in 0..4 {
            next.acquire("alpha", "c", "api").await;
        }
        assert_eq!(clock.now(), at(T0));
        next.acquire("alpha", "c", "rest").await;
        assert_eq!(clock.now(), at(T0), "the one left of the forge's figures");
        next.acquire("alpha", "c", "git").await;
        assert_eq!(clock.now(), at(T0 + 120), "still blocked");
        next.acquire("alpha", "c", "rest").await;
        assert_eq!(clock.now(), at(T0 + 600), "waits for the reset");
        next.acquire("alpha", "c", "api").await;
        assert_eq!(
            clock.now(),
            at(T0 + 3_600),
            "waits for the first run's spends"
        );
    }

    #[test]
    fn a_save_sums_spends_per_second_at_the_seconds_end() {
        let clock = FakeClock::at(Timestamp::new(T0, 250_000_000).unwrap());
        let budgets = budgets(&clock, 0.0, &[("api", hourly(10, false))]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            budgets.acquire("alpha", "c", "api").await;
            budgets.acquire("alpha", "c", "api").await;
            clock.advance(SignedDuration::from_secs(1));
            budgets.acquire("alpha", "c", "api").await;
        });
        let saved = budgets.save();
        assert_eq!(saved.budgets.len(), 1);
        assert_eq!(saved.budgets[0].holder, "credential:c");
        assert_eq!(saved.budgets[0].spends, [(at(T0 + 1), 2), (at(T0 + 2), 1)]);
    }

    #[test]
    fn accounts_are_keyed_by_kind_and_id() {
        for (account, text) in [
            (Account::User(7), "user:7"),
            (Account::Installation(7), "installation:7"),
        ] {
            assert_eq!(account.to_string(), text);
            assert_eq!(text.parse(), Ok(account));
            assert_eq!(text.parse(), Ok(Holder::Account(account)));
        }
        assert_eq!(
            "credential:ada:2".parse(),
            Ok(Holder::Credential("ada:2".into()))
        );
        for refused in ["7", "org:7", "user:x", "user:"] {
            assert_eq!(refused.parse::<Account>(), Err(()), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_user_and_an_installation_of_one_id_have_budgets_apart() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, 0.0, &[("api", hourly(1, false))]);
        budgets.bind("alpha", "pat", Account::User(7));
        budgets.bind("alpha", "app", Account::Installation(7));
        budgets.acquire("alpha", "pat", "api").await;
        budgets.acquire("alpha", "app", "api").await;
        assert_eq!(clock.now(), at(T0));
    }

    #[test]
    fn a_reserve_is_a_share_below_one() {
        assert!(Reserve::new(0.0).is_ok());
        assert!(Reserve::new(0.99).is_ok());
        for refused in [1.0, -0.1, f64::NAN] {
            assert!(Reserve::new(refused).is_err(), "{refused}");
        }
        assert_eq!(Reserve::DEFAULT.of(5_000), 1_000);
        assert_eq!(spendable(100, Reserve::DEFAULT), 80);
        // Rounded up: never less than 20% kept, but a window of one keeps its one.
        assert_eq!(spendable(4, Reserve::DEFAULT), 3);
        assert_eq!(spendable(9, Reserve::DEFAULT), 7);
        assert_eq!(spendable(1, Reserve::DEFAULT), 1);
    }
}
