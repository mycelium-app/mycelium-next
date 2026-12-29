#![allow(clippy::unwrap_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use runtime_log::{Batch, Error, SessionBatch};
use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, Mark, Term},
    log::{Entry, Event},
};
use support::*;

const MACHINES: usize = 3;

#[derive(Clone, Debug)]
enum Step {
    /// A machine writes in the term it last owned, whether or not that is over.
    Write {
        machine: usize,
        entries: usize,
    },
    TakeOver {
        machine: usize,
    },
    /// Saves session files that cover all this machine has.
    SaveSession {
        machine: usize,
    },
    /// Puts a message on the way. It may never arrive.
    Send {
        from: usize,
        to: usize,
    },
    /// Delivers any message sent so far, perhaps again.
    Deliver {
        message: prop::sample::Index,
    },
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0..MACHINES, 1..4_usize).prop_map(|(machine, entries)| Step::Write { machine, entries }),
        1 => (0..MACHINES).prop_map(|machine| Step::TakeOver { machine }),
        2 => (0..MACHINES).prop_map(|machine| Step::SaveSession { machine }),
        4 => (0..MACHINES, 0..MACHINES).prop_map(|(from, to)| Step::Send { from, to }),
        5 => any::<prop::sample::Index>().prop_map(|message| Step::Deliver { message }),
    ]
}

enum Message {
    Entries(Batch),
    Session(SessionBatch),
}

struct Network {
    machines: Vec<TestLog>,
    chat: ChatId,
    current: Term,
    owned: BTreeMap<usize, Term>,
    messages: Vec<(usize, Message)>,
    written: BTreeMap<(u64, u64), Entry>,
}

impl Network {
    fn new() -> Self {
        let machines: Vec<_> = (0..MACHINES).map(|_| TestLog::new()).collect();
        let chat = machines[0].new_chat();
        let mut network = Self {
            machines,
            chat,
            current: Term::FIRST,
            owned: BTreeMap::from([(0, Term::FIRST)]),
            messages: Vec::new(),
            written: BTreeMap::new(),
        };
        network.remember(network.machines[0].read_all(chat));
        network
    }

    fn remember(&mut self, entries: Vec<Entry>) {
        for entry in entries {
            self.written.insert((entry.term.0, entry.position.0), entry);
        }
    }

    fn has_chat(&self, machine: usize) -> bool {
        let held = self.machines[machine].log.held(self.chat).unwrap();
        held.newest().is_some()
    }

    fn take(&mut self, step: Step) {
        match step {
            Step::Write { machine, entries } => {
                let Some(term) = self.owned.get(&machine) else {
                    return;
                };
                let events = vec![text_chunk(&format!("{machine}")); entries];
                match self.machines[machine]
                    .log
                    .append(self.chat, *term, NOW, &events, None)
                {
                    Ok(entries) => self.remember(entries),
                    Err(Error::OlderTerm { .. }) => self.write_late(machine, *term, &events),
                    Err(error) => panic!("{error}"),
                }
            }
            Step::SaveSession { machine } if self.has_chat(machine) => {
                let log = &self.machines[machine].log;
                let covers = log.held(self.chat).unwrap().newest().unwrap();
                let content = format!("{covers:?}");
                let copy = session(covers, &[("log", content.as_bytes())]);
                log.save_session(self.chat, &copy).unwrap();
            }
            Step::TakeOver { machine } if self.has_chat(machine) => {
                self.current = self.current.next();
                self.owned.insert(machine, self.current);
            }
            Step::Send { from, to } if self.has_chat(from) => {
                let held = self.machines[to].log.held(self.chat).unwrap();
                let batch = self.machines[from]
                    .log
                    .missing(self.chat, self.current, &held)
                    .unwrap();
                self.messages
                    .extend(batch.map(|batch| (to, Message::Entries(batch))));
                let held = self.machines[to].log.held_session(self.chat).unwrap();
                let batch = self.machines[from]
                    .log
                    .missing_session(self.chat, self.current, &held)
                    .unwrap();
                self.messages
                    .extend(batch.map(|batch| (to, Message::Session(batch))));
            }
            Step::Deliver { message } if !self.messages.is_empty() => {
                let (to, message) = message.get(&self.messages);
                let log = &self.machines[*to].log;
                let result = match message {
                    Message::Entries(batch) => {
                        log.receive(self.chat, self.current, batch).map(drop)
                    }
                    Message::Session(batch) => log
                        .receive_session(self.chat, self.current, batch)
                        .map(drop),
                };
                match result {
                    Ok(()) | Err(Error::OlderTerm { .. }) => {}
                    Err(error) => panic!("{error}"),
                }
            }
            Step::TakeOver { .. }
            | Step::SaveSession { .. }
            | Step::Send { .. }
            | Step::Deliver { .. } => {}
        }
    }

    fn write_late(&mut self, machine: usize, term: Term, events: &[Event]) {
        let log = &self.machines[machine].log;
        match log.append_late(self.chat, term, NOW, events, None) {
            Ok(entries) => self.remember(entries),
            Err(Error::OlderTerm { .. }) => {}
            Err(error) => panic!("{error}"),
        }
    }

    fn session_ends(&self) -> Vec<Option<Mark>> {
        self.machines
            .iter()
            .map(|machine| machine.log.newest_session(self.chat).unwrap())
            .map(|copy| copy.map(|copy| copy.covers))
            .collect()
    }

    fn connect_everyone_for_sessions(&self) {
        for from in &self.machines {
            for to in &self.machines {
                copy_session(from, to, self.chat, self.current);
            }
        }
    }

    fn connect_everyone(&self) {
        for _ in 0..2 {
            for from in &self.machines {
                for to in &self.machines {
                    if from.log.held(self.chat).unwrap().newest().is_some() {
                        copy(from, to, self.chat, self.current);
                    }
                }
            }
        }
    }

    fn everything_on(&self, machine: &TestLog) -> BTreeMap<(u64, u64), Entry> {
        let mut found = machine.read_all(self.chat);
        for branch in machine.log.branches(self.chat).unwrap() {
            let from = branch.after.map_or(FollowFrom::Start, FollowFrom::After);
            let page = machine
                .log
                .read_branch(self.chat, branch.newest, from, 1_000)
                .unwrap();
            assert_eq!(page.after, branch.after);
            found.extend(page.entries);
        }

        found
            .into_iter()
            .map(|entry| ((entry.term.0, entry.position.0), entry))
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn copies_agree_in_the_end_and_nothing_written_is_lost(
        steps in prop::collection::vec(step(), 1..50),
    ) {
        let mut network = Network::new();
        for step in steps {
            network.take(step);
            for machine in &network.machines {
                if machine.log.held(network.chat).unwrap().newest().is_some() {
                    machine.state(network.chat);
                }
            }
        }

        network.connect_everyone();

        let furthest = network.session_ends().into_iter().max_by_key(|end| end.map(|mark| mark.position)).flatten();
        network.connect_everyone_for_sessions();
        prop_assert!(network.session_ends().iter().all(|end| *end == furthest));

        let expected = network.machines[0].read_all(network.chat);
        let newest_term = expected.iter().map(|entry| entry.term).max();
        prop_assert_eq!(newest_term, network.written.keys().map(|(term, _)| Term(*term)).max());
        for machine in &network.machines {
            let entries = machine.read_all(network.chat);
            prop_assert!(entries.iter().map(|entry| entry.position.0).eq(1..=entries.len() as u64));
            prop_assert_eq!(&entries, &expected);
            prop_assert_eq!(&network.everything_on(machine), &network.written);
            prop_assert_eq!(machine.state(network.chat).newest, entries[entries.len() - 1].mark());
        }

        let terms: BTreeSet<Term> = expected.iter().map(|entry| entry.term).collect();
        prop_assert!(terms.contains(&Term::FIRST));
    }
}
