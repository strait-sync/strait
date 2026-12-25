// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a sync's queues share of the source: an object one of them reads again is read once
//! for every destination behind on it, and dropped once each took it (ENG-24). Nothing of
//! it is ever stored.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use tokio::sync::{Mutex, OnceCell};

use super::copies::Fetched;
use crate::Error;

/// How much text of one kind the queues of a sync keep for each other, in bytes: a queue
/// further ahead of another than this leaves it to read again what it dropped.
const KEPT: usize = 64 << 20;

/// What an object weighs besides its text.
const OBJECT: usize = 1 << 10;

/// The objects of one kind a sync's queues read again, each kept until every queue took it.
pub(super) struct Rereads<T> {
    /// How long an object's text is.
    text: fn(&T) -> usize,
    kept: RefCell<Kept<T>>,
}

struct Kept<T> {
    /// The destinations whose queues are still at work.
    queues: BTreeSet<String>,
    objects: BTreeMap<String, Entry<T>>,
    /// The keys of `objects` that were read, oldest first, and what they weigh.
    order: VecDeque<String>,
    weight: usize,
}

struct Entry<T> {
    /// The first queue to need it reads it; one that needs it meanwhile waits for that.
    read: Rc<OnceCell<Fetched<T>>>,
    taken: BTreeSet<String>,
    /// What it weighs, once read.
    weight: Option<usize>,
}

impl<T: Clone> Rereads<T> {
    pub(super) fn new(text: fn(&T) -> usize) -> Self {
        Rereads {
            text,
            kept: RefCell::new(Kept {
                queues: BTreeSet::new(),
                objects: BTreeMap::new(),
                order: VecDeque::new(),
                weight: 0,
            }),
        }
    }

    /// The queue of `destination` joins those the objects are kept for.
    pub(super) fn join(&self, destination: &str) {
        let mut kept = self.kept.borrow_mut();
        kept.queues.insert(destination.to_string());
    }

    /// The queue of `destination` is done: nothing is kept for it any more.
    pub(super) fn leave(&self, destination: &str) {
        let mut kept = self.kept.borrow_mut();
        kept.queues.remove(destination);
        let done: Vec<String> = kept
            .objects
            .keys()
            .filter(|key| kept.taken_by_all(key))
            .cloned()
            .collect();
        for key in done {
            kept.drop_object(&key);
        }
    }

    /// The object `key` for `destination`'s queue: what another queue read of it, or what
    /// `read` reads now. A read that fails is every queue's own to try again.
    pub(super) async fn take(
        &self,
        destination: &str,
        key: &str,
        read: impl Future<Output = Result<Fetched<T>, Error>>,
    ) -> Result<Fetched<T>, Error> {
        // A queue alone reads for itself, but for what another left it.
        let alone = {
            let kept = self.kept.borrow();
            kept.queues.len() < 2 && !kept.objects.contains_key(key)
        };
        if alone {
            return read.await;
        }
        let shared = {
            let mut kept = self.kept.borrow_mut();
            let entry = kept
                .objects
                .entry(key.to_string())
                .or_insert_with(|| Entry {
                    read: Rc::default(),
                    taken: BTreeSet::new(),
                    weight: None,
                });
            entry.read.clone()
        };
        let fetched = shared.get_or_try_init(|| read).await?.clone();
        let text = match &fetched {
            Fetched::Found(object) => (self.text)(object),
            Fetched::Gone | Fetched::Unread => 0,
        };
        self.kept
            .borrow_mut()
            .taken(destination, key, text + OBJECT);
        Ok(fetched)
    }
}

impl<T> Kept<T> {
    fn taken_by_all(&self, key: &str) -> bool {
        let entry = self.objects.get(key);
        entry.is_some_and(|entry| self.queues.is_subset(&entry.taken))
    }

    /// `destination` took the object `key`, which weighs `weight`: it is dropped once no
    /// queue is left to take it, and the oldest go past what is kept.
    fn taken(&mut self, destination: &str, key: &str, weight: usize) {
        let Some(entry) = self.objects.get_mut(key) else {
            return;
        };
        entry.taken.insert(destination.to_string());
        if entry.weight.is_none() {
            entry.weight = Some(weight);
            self.weight += weight;
            self.order.push_back(key.to_string());
        }
        if self.taken_by_all(key) {
            self.drop_object(key);
        }
        while self.weight > KEPT
            && let Some(oldest) = self.order.front().cloned()
        {
            self.drop_object(&oldest);
        }
    }

    fn drop_object(&mut self, key: &str) {
        if let Some(entry) = self.objects.remove(key)
            && let Some(weight) = entry.weight
        {
            self.weight -= weight;
            // The queues take them in much the same order: it is mostly the oldest.
            if self.order.front().is_some_and(|oldest| oldest == key) {
                self.order.pop_front();
            } else {
                self.order.retain(|kept| kept != key);
            }
        }
    }
}

/// The objects of a kind with no read of their own, labels, milestones or releases, that a cycle
/// read, by key, with the repositories whose objects it listed whole.
pub(super) struct Listings<T> {
    objects: RefCell<BTreeMap<String, T>>,
    /// The keys of those a listing had, that couldn't be read whole.
    unread: RefCell<BTreeSet<String>>,
    listed: RefCell<BTreeSet<String>>,
    turns: RefCell<BTreeMap<String, Rc<Mutex<()>>>>,
}

impl<T: Clone> Listings<T> {
    pub(super) fn new() -> Self {
        Listings {
            objects: RefCell::default(),
            unread: RefCell::default(),
            listed: RefCell::default(),
            turns: RefCell::default(),
        }
    }

    pub(super) fn insert(&self, key: String, object: T) {
        self.objects.borrow_mut().insert(key, object);
    }

    /// Every object read this cycle that `of` picks.
    pub(super) fn all(&self, of: impl Fn(&T) -> bool) -> Vec<T> {
        let objects = self.objects.borrow();
        objects
            .values()
            .filter(|object| of(object))
            .cloned()
            .collect()
    }

    pub(super) fn holds(&self, key: &str) -> bool {
        self.objects.borrow().contains_key(key)
    }

    pub(super) fn listed(&self, repository: &str) -> bool {
        self.listed.borrow().contains(repository)
    }

    pub(super) fn set_listed(&self, repository: &str) {
        self.listed.borrow_mut().insert(repository.to_string());
    }

    pub(super) fn set_unread(&self, key: &str) {
        self.unread.borrow_mut().insert(key.to_string());
    }

    /// The object `key` of `repository`, as this cycle read it: gone when its repository's
    /// listing doesn't hold it.
    pub(super) fn find(&self, repository: &str, key: &str) -> Fetched<T> {
        match self.objects.borrow().get(key) {
            Some(object) => Fetched::Found(object.clone()),
            None if self.listed(repository) && !self.unread.borrow().contains(key) => Fetched::Gone,
            None => Fetched::Unread,
        }
    }

    /// Whose turn it is to list `repository`: a queue that waited for another's listing
    /// finds it done.
    pub(super) fn turn(&self, repository: &str) -> Rc<Mutex<()>> {
        let mut turns = self.turns.borrow_mut();
        turns.entry(repository.to_string()).or_default().clone()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use futures_util::future::join;

    use super::*;

    async fn read(reads: &Cell<usize>, text: &str) -> Result<Fetched<String>, Error> {
        reads.set(reads.get() + 1);
        tokio::task::yield_now().await;
        Ok(Fetched::Found(text.to_string()))
    }

    fn rereads(queues: &[&str]) -> Rereads<String> {
        let rereads = Rereads::new(String::len);
        for queue in queues {
            rereads.join(queue);
        }
        rereads
    }

    #[tokio::test]
    async fn an_object_two_queues_need_is_read_once_and_dropped_once_both_took_it() {
        let rereads = rereads(&["home", "spare"]);
        let reads = Cell::new(0);
        let (home, spare) = join(
            rereads.take("home", "1", read(&reads, "one")),
            rereads.take("spare", "1", read(&reads, "one")),
        )
        .await;
        assert_eq!(home.unwrap(), Fetched::Found("one".into()));
        assert_eq!(spare.unwrap(), Fetched::Found("one".into()));
        assert_eq!(reads.get(), 1);
        let kept = rereads.kept.borrow();
        assert!(kept.objects.is_empty() && kept.order.is_empty());
        assert_eq!(kept.weight, 0);
    }

    #[tokio::test]
    async fn an_object_is_kept_for_the_queues_still_at_work_alone() {
        let rereads = rereads(&["home", "spare", "third"]);
        let reads = Cell::new(0);
        for destination in ["home", "spare"] {
            let taken = rereads.take(destination, "1", read(&reads, "one")).await;
            assert_eq!(taken.unwrap(), Fetched::Found("one".into()));
        }
        assert_eq!(reads.get(), 1);
        rereads.leave("home");
        rereads.leave("spare");
        // The last at work still gets what the others read before they were done.
        let taken = rereads.take("third", "1", read(&reads, "one")).await;
        assert_eq!(taken.unwrap(), Fetched::Found("one".into()));
        assert_eq!(reads.get(), 1);
        assert!(rereads.kept.borrow().objects.is_empty());
        // One queue left: it reads for itself, and nothing is kept.
        rereads
            .take("third", "2", read(&reads, "two"))
            .await
            .unwrap();
        assert!(rereads.kept.borrow().objects.is_empty());
        assert_eq!(reads.get(), 2);
    }

    #[tokio::test]
    async fn a_read_that_fails_is_tried_again_by_the_next_queue() {
        let rereads = rereads(&["home", "spare"]);
        let failed = async {
            Err(crate::replicate::outcome_error(
                crate::ConnectorOperation::Read,
                strait_sdk::protocol::Outcome::Unavailable,
            ))
        };
        assert!(rereads.take("home", "1", failed).await.is_err());
        let reads = Cell::new(0);
        let taken = rereads.take("spare", "1", read(&reads, "one")).await;
        assert_eq!(taken.unwrap(), Fetched::Found("one".into()));
        assert_eq!(reads.get(), 1);
    }

    #[tokio::test]
    async fn past_what_is_kept_the_oldest_go() {
        let rereads = rereads(&["home", "spare"]);
        let reads = Cell::new(0);
        let long = "x".repeat(KEPT / 2);
        for key in ["1", "2", "3"] {
            rereads
                .take("home", key, read(&reads, &long))
                .await
                .unwrap();
        }
        let kept = rereads.kept.borrow();
        assert_eq!(kept.order, ["3"]);
        assert!(kept.weight <= KEPT);
    }
}
