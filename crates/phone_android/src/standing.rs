//! Which of the two apps connects to the network. They are one machine in it, and a machine
//! that connects twice loses its first connection, so at most one of them may ever connect.

use runtime_protocol::{
    id::{ChatId, MachineId},
    notifications::Show,
};
use serde::{Deserialize, Serialize};

/// What one app says about its place in the network.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Login {
    /// It connects. Of two that do, the one with the higher term is right, because it took the
    /// place over while the other could not be asked.
    Holds { machine: MachineId, term: u64 },
    /// It has a copy, and uses the connection of the other.
    Copied { machine: MachineId, term: u64 },
    /// `left` is what this phone was until it was removed from the network.
    None { left: Option<MachineId> },
}

impl Login {
    /// The login of an app that starts, from what it `kept` and the `machine` whose place it
    /// still has. A place that it was about to forget counts as forgotten.
    pub fn opened(kept: Option<Self>, machine: Option<&MachineId>) -> Self {
        let Some(machine) = machine.cloned() else {
            return match kept {
                Some(Self::None { left }) => Self::None { left },
                _ => Self::None { left: None },
            };
        };

        match kept {
            Some(Self::Copied { term, .. }) => Self::Copied { machine, term },
            Some(Self::Holds { term, .. }) => Self::Holds { machine, term },
            Some(Self::None { left }) if left.as_ref() == Some(&machine) => Self::None { left },
            _ => Self::Holds { machine, term: 0 },
        }
    }

    pub fn machine(&self) -> Option<&MachineId> {
        match self {
            Self::Holds { machine, .. } | Self::Copied { machine, .. } => Some(machine),
            Self::None { .. } => None,
        }
    }
}

/// What one app asks the other, which answers `Unknown` to what it does not know.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// `mine` is the one of the app that asks.
    Login {
        mine: Login,
    },
    /// Comes with one half of a socket pair.
    Stream,
    WhenUsed,
    Show(Box<Show>),
    Withdraw(ChatId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Other {
    /// Not installed, disabled, or a foreign app with its name.
    Gone,
    /// From before the apps shared a login.
    Old,
    /// Installed, but it did not answer.
    Silent,
    Says(Login),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// Connect, with this term. Nothing else holds the login then.
    Hold { machine: MachineId, term: u64 },
    /// Take the other's copy and use its connection.
    Copy { machine: MachineId, term: u64 },
    /// The phone was removed from the network.
    Leave { left: MachineId },
    /// Neither app has a login.
    Scan,
    /// The other app has to be updated first.
    Update,
    /// Ask again.
    Wait,
}

/// What an app does with what it knows. `is_first` is true for one of the two, for when nothing
/// else decides.
pub fn step(mine: &Login, other: &Other, is_first: bool) -> Step {
    if let (Some(machine), Other::Says(Login::None { left: Some(left) })) = (mine.machine(), other)
        && machine == left
    {
        return Step::Leave { left: left.clone() };
    }

    match (mine, other) {
        (_, Other::Silent) => Step::Wait,
        (Login::None { .. }, Other::Gone | Other::Says(Login::None { .. })) => Step::Scan,
        (Login::None { left: Some(left) }, Other::Says(others))
            if others.machine() == Some(left) =>
        {
            Step::Wait
        }
        (Login::None { .. } | Login::Copied { .. }, Other::Old) => Step::Update,
        (
            Login::None { .. },
            Other::Says(Login::Holds { machine, term } | Login::Copied { machine, term }),
        ) => Step::Copy {
            machine: machine.clone(),
            term: *term,
        },

        (
            Login::Holds { term, .. },
            Other::Says(Login::Holds {
                machine,
                term: others,
            }),
        ) if (others, !is_first) > (term, is_first) => Step::Copy {
            machine: machine.clone(),
            term: *others,
        },
        (Login::Holds { .. }, Other::Says(Login::Holds { .. })) => Step::Wait,
        (Login::Holds { machine, term }, _) => Step::Hold {
            machine: machine.clone(),
            term: *term,
        },

        (Login::Copied { .. }, Other::Says(Login::Holds { machine, term })) => Step::Copy {
            machine: machine.clone(),
            term: *term,
        },
        (Login::Copied { .. }, Other::Says(Login::Copied { .. })) if !is_first => Step::Wait,
        (Login::Copied { machine, term }, Other::Gone | Other::Says(_)) => Step::Hold {
            machine: machine.clone(),
            term: term + 1,
        },
    }
}

/// What an app does once the network removed the machine that it was connected as. By then it may
/// have joined as another one, which stays.
pub fn after_removal(mine: &Login, removed: MachineId) -> Step {
    if mine.machine() == Some(&removed) {
        Step::Leave { left: removed }
    } else {
        Step::Wait
    }
}

/// Whether an app may join a network by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joins {
    Yes,
    /// The other app has a login, which this one takes.
    TakesLogin,
    /// The other app may have a login, and a second one would be a second phone.
    CannotAsk,
}

pub fn joins(other: &Other) -> Joins {
    match other {
        Other::Gone | Other::Says(Login::None { .. }) => Joins::Yes,
        Other::Says(Login::Holds { .. } | Login::Copied { .. }) => Joins::TakesLogin,
        Other::Silent | Other::Old => Joins::CannotAsk,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn phone() -> MachineId {
        MachineId::new("phone-id")
    }

    fn holds(term: u64) -> Login {
        Login::Holds {
            machine: phone(),
            term,
        }
    }

    fn copied(term: u64) -> Login {
        Login::Copied {
            machine: phone(),
            term,
        }
    }

    fn copy(term: u64) -> Step {
        Step::Copy {
            machine: phone(),
            term,
        }
    }

    fn hold(term: u64) -> Step {
        Step::Hold {
            machine: phone(),
            term,
        }
    }

    const NEW: Login = Login::None { left: None };

    fn removed() -> Login {
        Login::None {
            left: Some(phone()),
        }
    }

    /// What both end up with if they ask each other in turns, or `None` if they never settle.
    fn settled(mut logins: [Login; 2]) -> Option<[Login; 2]> {
        for _ in 0..8 {
            let before = logins.clone();
            for asks in [0, 1] {
                let other = Other::Says(logins[1 - asks].clone());
                let step = step(&logins[asks], &other, asks == 0);
                logins[asks] = match step {
                    Step::Hold { machine, term } => Login::Holds { machine, term },
                    Step::Copy { machine, term } => Login::Copied { machine, term },
                    Step::Leave { left } => Login::None { left: Some(left) },
                    Step::Scan | Step::Update | Step::Wait => continue,
                };
            }

            if logins == before {
                return Some(logins);
            }
        }

        None
    }

    #[test]
    fn two_apps_that_ask_each_other_settle_with_one_connection() {
        let all = [NEW, removed(), holds(0), holds(1), copied(0), copied(1)];
        for first in &all {
            for second in &all {
                let both = [first.clone(), second.clone()];
                let settled = settled(both).unwrap_or_else(|| panic!("{first:?} {second:?}"));
                let holders = settled
                    .iter()
                    .filter(|login| matches!(login, Login::Holds { .. }))
                    .count();
                let has_login = settled.iter().any(|login| login.machine().is_some());
                assert_eq!(holders, usize::from(has_login), "{first:?} {second:?}");
            }
        }
    }

    #[test]
    fn a_new_app_takes_the_login_of_the_other_one_and_not_its_connection() {
        for is_first in [true, false] {
            assert_eq!(step(&NEW, &Other::Says(holds(3)), is_first), copy(3));
        }
    }

    #[test]
    fn a_holder_that_was_replaced_while_it_was_away_does_not_connect() {
        assert_eq!(step(&holds(0), &Other::Says(holds(1)), true), copy(1));
        assert_eq!(
            step(&holds(1), &Other::Says(holds(0)), false),
            Step::Wait,
            "the other may still be connected"
        );
        assert_eq!(step(&holds(1), &Other::Says(copied(1)), false), hold(1));
    }

    /// An app as `share` runs it: it asks, and only later does what follows from the answer.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct Running {
        login: Login,
        is_connected: bool,
        next: Option<Step>,
    }

    /// The other app answers, and decides at once what follows for its own login.
    fn ask(apps: &mut [Running; 2], asks: usize) {
        let mine = apps[asks].login.clone();
        let asked = &mut apps[1 - asks];
        match step(&asked.login, &Other::Says(mine.clone()), asks == 1) {
            Step::Hold { machine, term } => asked.login = Login::Holds { machine, term },
            Step::Leave { left } => asked.login = Login::None { left: Some(left) },
            _ => {}
        }
        let answer = Other::Says(asked.login.clone());
        apps[asks].next = Some(step(&mine, &answer, asks == 0));
    }

    fn act(app: &mut Running) {
        match app.next.take() {
            Some(Step::Hold { machine, term }) => {
                app.login = Login::Holds { machine, term };
                app.is_connected = true;
            }
            Some(Step::Copy { machine, term }) => {
                app.is_connected = false;
                app.login = Login::Copied { machine, term };
            }
            Some(Step::Leave { left }) => {
                app.is_connected = false;
                app.login = Login::None { left: Some(left) };
            }
            Some(Step::Scan) => app.is_connected = false,
            _ => {}
        }
    }

    #[test]
    fn two_apps_are_never_connected_at_once_whatever_comes_first() {
        let all = [NEW, removed(), holds(0), holds(1), copied(0), copied(1)];
        let mut open = Vec::new();
        for (first, second) in all
            .iter()
            .flat_map(|first| all.iter().map(move |it| (first, it)))
        {
            for connected in [[false, false], [true, false], [false, true]] {
                let apps = [(first, connected[0]), (second, connected[1])];
                let is_possible = apps
                    .iter()
                    .all(|(login, is)| !is || matches!(login, Login::Holds { .. }));
                if is_possible {
                    open.push(apps.map(|(login, is_connected)| Running {
                        login: login.clone(),
                        is_connected,
                        next: None,
                    }));
                }
            }
        }

        let mut seen = HashSet::new();
        while let Some(apps) = open.pop() {
            assert!(
                !(apps[0].is_connected && apps[1].is_connected),
                "both are connected: {apps:?}"
            );
            if !seen.insert(apps.clone()) {
                continue;
            }

            assert!(seen.len() < 100_000, "the terms grow without an end");
            for app in [0, 1] {
                let mut asked = apps.clone();
                ask(&mut asked, app);
                open.push(asked);
                let mut acted = apps.clone();
                act(&mut acted[app]);
                open.push(acted);
                let mut restarted = apps.clone();
                restarted[app].is_connected = false;
                restarted[app].next = None;
                open.push(restarted);
                if apps[app].is_connected {
                    let mut refused = apps.clone();
                    refused[app].next = Some(after_removal(&refused[app].login, phone()));
                    act(&mut refused[app]);
                    open.push(refused);
                }
            }
        }
    }

    #[test]
    fn an_app_joins_only_if_the_other_surely_has_no_login() {
        assert_eq!(joins(&Other::Gone), Joins::Yes);
        assert_eq!(joins(&Other::Says(NEW)), Joins::Yes);
        assert_eq!(joins(&Other::Says(removed())), Joins::Yes);
        assert_eq!(joins(&Other::Says(holds(0))), Joins::TakesLogin);
        assert_eq!(joins(&Other::Says(copied(0))), Joins::TakesLogin);
        assert_eq!(joins(&Other::Silent), Joins::CannotAsk);
        assert_eq!(joins(&Other::Old), Joins::CannotAsk);
    }

    #[test]
    fn an_app_with_a_copy_connects_only_if_the_other_is_gone_or_has_no_login() {
        for is_first in [true, false] {
            assert_eq!(step(&copied(0), &Other::Gone, is_first), hold(1));
            assert_eq!(step(&copied(0), &Other::Says(NEW), is_first), hold(1));
            assert_eq!(step(&copied(0), &Other::Silent, is_first), Step::Wait);
            assert_eq!(step(&copied(0), &Other::Old, is_first), Step::Update);
        }
    }

    #[test]
    fn an_app_that_cannot_ask_does_not_offer_to_scan() {
        assert_eq!(step(&NEW, &Other::Silent, false), Step::Wait);
        assert_eq!(step(&NEW, &Other::Old, false), Step::Update);
        assert_eq!(step(&NEW, &Other::Gone, false), Step::Scan);
    }

    #[test]
    fn a_removed_phone_leaves_both_apps() {
        for mine in [holds(2), copied(2)] {
            assert_eq!(
                step(&mine, &Other::Says(removed()), true),
                Step::Leave { left: phone() }
            );
        }
        assert_eq!(
            settled([removed(), copied(0)]),
            Some([removed(), removed()])
        );
        assert_eq!(settled([holds(0), removed()]), Some([removed(), removed()]));
    }

    #[test]
    fn a_login_that_was_not_fully_forgotten_does_not_come_back() {
        let other = MachineId::new("phone-id-2");

        assert_eq!(Login::opened(Some(removed()), Some(&phone())), removed());
        assert_eq!(
            Login::opened(Some(removed()), Some(&other)),
            Login::Holds {
                machine: other,
                term: 0
            },
            "it ended while it joined again"
        );
    }

    #[test]
    fn a_removal_counts_only_for_the_machine_that_was_connected() {
        let joined_since = Login::Holds {
            machine: MachineId::new("phone-id-2"),
            term: 1_767_000_000,
        };

        assert_eq!(after_removal(&joined_since, phone()), Step::Wait);
        assert_eq!(after_removal(&removed(), phone()), Step::Wait);
        for mine in [holds(3), copied(3)] {
            let leaves = Step::Leave { left: phone() };
            assert_eq!(after_removal(&mine, phone()), leaves);
        }
    }

    #[test]
    fn the_login_of_a_new_network_wins_over_an_older_one() {
        let new = Login::Holds {
            machine: MachineId::new("phone-id-2"),
            term: 1_767_000_000,
        };
        for is_first in [true, false] {
            assert!(matches!(
                step(&holds(3), &Other::Says(new.clone()), is_first),
                Step::Copy { machine, .. } if machine != phone()
            ));
            assert_eq!(step(&new, &Other::Says(holds(3)), is_first), Step::Wait);
        }
    }

    #[test]
    fn what_a_newer_app_asks_is_not_taken_for_something_else() {
        assert!(serde_json::from_str::<Question>(r#"{"fly":{"to":"willow"}}"#).is_err());
        let login = Question::Login { mine: holds(4) };
        let sent = serde_json::to_string(&login).unwrap();
        let heard: Question = serde_json::from_str(&sent).unwrap();
        assert!(matches!(heard, Question::Login { mine } if mine == holds(4)));
    }
}
