use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    account::ChoiceState,
    id::{AccountId, HarnessId, MachineId, ModelId, Timestamp},
    settings::{Account, AccountKind, ApiFormat, Handover, Percent, RouteChoice, RouteStep},
    usage::{RefusalReason, UsageReading, UsageRefusal, UsageWindow},
};
use runtime_router::{
    Current, HarnessState, MachineState, Network, Obstacle, Placement, Request, Router,
    RunningChat, Usage, Verdict, Wait, When,
};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const NOW: u64 = 1000 * DAY;

/// Two Claude accounts and one Codex account on atlas and orion, and an API
/// key that OpenCode can use.
struct World {
    network: Network,
    usage: Usage,
    handover: Handover,
    cannot_enforce: BTreeMap<(MachineId, HarnessId), String>,
    machines: Vec<MachineId>,
    now: u64,
    work: AccountId,
    personal: AccountId,
    codex: AccountId,
    api: AccountId,
}

impl World {
    fn new() -> Self {
        let [work, personal, codex, api] = [(); 4].map(|()| AccountId::generate());
        let subscription = |name: &str, harness: &str| Account {
            name: name.to_owned(),
            kind: AccountKind::Subscription {
                harness: HarnessId::new(harness),
            },
            monthly_limit: None,
        };
        let accounts = BTreeMap::from([
            (work, subscription("Work", "claude")),
            (personal, subscription("Personal", "claude")),
            (codex, subscription("Codex", "codex")),
            (
                api,
                Account {
                    name: "API".to_owned(),
                    kind: AccountKind::ApiKey {
                        address: "https://api.example.com/v1".to_owned(),
                        formats: [ApiFormat::OpenaiChatCompletions].into(),
                    },
                    monthly_limit: None,
                },
            ),
        ]);
        let harness = |formats: &[ApiFormat], signed_in: &[AccountId]| HarnessState {
            formats: formats.iter().copied().collect(),
            signed_in: signed_in.iter().copied().collect(),
            ..HarnessState::default()
        };
        let machine = MachineState {
            online: true,
            harnesses: BTreeMap::from([
                (
                    HarnessId::new("claude"),
                    harness(&[ApiFormat::AnthropicMessages], &[work, personal]),
                ),
                (
                    HarnessId::new("codex"),
                    harness(&[ApiFormat::OpenaiResponses], &[codex]),
                ),
                (
                    HarnessId::new("opencode"),
                    harness(&[ApiFormat::OpenaiChatCompletions], &[]),
                ),
            ]),
        };
        let machines = vec![MachineId::new("atlas"), MachineId::new("orion")];
        Self {
            network: Network {
                machines: machines
                    .iter()
                    .map(|id| (id.clone(), machine.clone()))
                    .collect(),
                accounts,
                models: BTreeMap::new(),
                refused_keys: BTreeSet::new(),
                running: Vec::new(),
            },
            usage: Usage::default(),
            handover: Handover::default(),
            cannot_enforce: BTreeMap::new(),
            machines,
            now: NOW,
            work,
            personal,
            codex,
            api,
        }
    }

    fn choice(&self, account: AccountId) -> RouteChoice {
        let (harness, model) = match account {
            account if account == self.codex => ("codex", "sol"),
            account if account == self.api => ("opencode", "kimi"),
            _ => ("claude", "opus"),
        };
        RouteChoice {
            harness: HarnessId::new(harness),
            model: ModelId::new(model),
            account,
            effort: None,
        }
    }

    /// One step for each list of accounts.
    fn route(&self, steps: &[&[AccountId]]) -> Vec<RouteStep> {
        steps
            .iter()
            .map(|accounts| RouteStep {
                choices: accounts
                    .iter()
                    .map(|account| self.choice(*account))
                    .collect(),
            })
            .collect()
    }

    fn at(&self, machine: &str, account: AccountId) -> Placement {
        Placement {
            machine: MachineId::new(machine),
            choice: self.choice(account),
        }
    }

    fn current(&self, machine: &str, account: AccountId) -> Current {
        Current {
            placement: self.at(machine, account),
            last_active: Timestamp(self.now),
            waiting_for_answer: false,
        }
    }

    fn read(&mut self, account: AccountId, windows: Vec<UsageWindow>) {
        self.usage.record_reading(UsageReading {
            account,
            at: Timestamp(self.now),
            windows,
        });
    }

    fn read_five_hours(&mut self, account: AccountId, used: f64) {
        let resets_at = self.now + 2 * HOUR;
        self.read(account, vec![five_hours(used, resets_at)]);
    }

    fn refuse(&mut self, account: AccountId, reason: RefusalReason, until: Option<u64>) {
        self.usage.record_refusal(UsageRefusal {
            account,
            model: None,
            at: Timestamp(self.now),
            reason,
            until: until.map(Timestamp),
        });
    }

    fn router(&self) -> Router<'_> {
        Router {
            network: &self.network,
            usage: &self.usage,
            handover: self.handover,
        }
    }

    fn request<'a>(&'a self, steps: &'a [RouteStep]) -> Request<'a> {
        Request {
            steps,
            machines: &self.machines,
            cannot_enforce: &self.cannot_enforce,
            now: Timestamp(self.now),
        }
    }

    fn choose(&self, steps: &[RouteStep], current: Option<&Current>) -> Result<Placement, Wait> {
        self.router().choose(&self.request(steps), current)
    }

    fn review(&self, steps: &[RouteStep], current: &Current) -> Verdict {
        self.router().review(&self.request(steps), current)
    }

    fn chosen_account(&self, steps: &[RouteStep], current: Option<&Current>) -> AccountId {
        self.choose(steps, current)
            .expect("something fits")
            .choice
            .account
    }

    fn state_of(&self, account: AccountId) -> ChoiceState {
        let choice = self.choice(account);
        self.router()
            .state_of(&choice, &self.machines, Timestamp(self.now))
    }

    fn sign_out(&mut self, machine: &str) {
        let claude = HarnessId::new("claude");
        let harness = self.machine(machine).harnesses.get_mut(&claude);
        harness.expect("claude is installed").signed_in.clear();
    }

    fn withdraw_opus(&mut self) {
        let models = [ModelId::new("sonnet")].into();
        self.network.models.insert(self.work, models);
    }

    /// Leaves the account's login on this machine with another model only.
    fn offer_other_model(&mut self, machine: &str, account: AccountId) {
        let models = [ModelId::new("other")].into();
        self.harness(machine, account)
            .models
            .insert(account, models);
    }

    fn refuse_model(&mut self, machine: &str, account: AccountId) {
        let model = self.choice(account).model;
        self.harness(machine, account)
            .refused_models
            .insert((account, model));
    }

    fn harness(&mut self, machine: &str, account: AccountId) -> &mut HarnessState {
        let harness = self.choice(account).harness;
        let harness = self.machine(machine).harnesses.get_mut(&harness);
        harness.expect("the harness is installed")
    }

    fn machine(&mut self, name: &str) -> &mut MachineState {
        self.network
            .machines
            .get_mut(&MachineId::new(name))
            .expect("the machine exists")
    }
}

fn window(name: &str, length: Option<u64>, used: f64, resets_at: Option<u64>) -> UsageWindow {
    UsageWindow {
        name: name.to_owned(),
        label: None,
        length_ms: length,
        model: None,
        used: Percent((used * 100.0).round() as u32),
        resets_at: resets_at.map(Timestamp),
    }
}

fn five_hours(used: f64, resets_at: u64) -> UsageWindow {
    window("five_hours", Some(5 * HOUR), used, Some(resets_at))
}

fn week(used: f64, resets_at: u64) -> UsageWindow {
    window("week", Some(7 * DAY), used, Some(resets_at))
}

fn hand_over(to: Placement, when: When) -> Verdict {
    Verdict::HandOver { to, when }
}

#[test]
fn a_route_is_tried_in_order_and_falls_through() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex], &[world.api]]);
    assert_eq!(world.chosen_account(&steps, None), world.work);

    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + HOUR));
    assert_eq!(world.chosen_account(&steps, None), world.codex);

    world.refuse(world.codex, RefusalReason::UsedUp, Some(NOW + HOUR));
    assert_eq!(world.chosen_account(&steps, None), world.api);
}

#[test]
fn a_shared_step_uses_the_account_with_the_most_left_for_each_chat() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work, world.personal]]);
    world.read_five_hours(world.work, 20.0);
    world.read_five_hours(world.personal, 70.0);
    assert_eq!(world.chosen_account(&steps, None), world.work);

    let busy = RunningChat {
        machine: MachineId::new("atlas"),
        account: world.work,
    };
    world.network.running = vec![busy; 3];

    assert_eq!(world.chosen_account(&steps, None), world.personal);
}

#[test]
fn a_new_chat_goes_to_the_machine_with_the_fewest_chats() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.network.running = vec![RunningChat {
        machine: MachineId::new("atlas"),
        account: world.codex,
    }];

    let chosen = world.choose(&steps, None).unwrap();

    assert_eq!(chosen, world.at("orion", world.work));
}

#[test]
fn a_chat_that_changes_account_stays_on_its_machine_if_it_can() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work, world.personal]]);
    let current = world.current("orion", world.work);
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + HOUR));
    assert_eq!(
        world.review(&steps, &current),
        hand_over(world.at("orion", world.personal), When::Now)
    );

    let claude = HarnessId::new("claude");
    let harness = world.machine("orion").harnesses.get_mut(&claude).unwrap();
    harness.signed_in = BTreeSet::new();

    assert_eq!(
        world.review(&steps, &current),
        hand_over(world.at("atlas", world.personal), When::Now)
    );
}

#[test]
fn a_chat_keeps_its_account_for_an_hour_so_caches_help() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = world.current("atlas", world.codex);

    world.now = NOW + HOUR - 1;
    assert_eq!(world.chosen_account(&steps, Some(&current)), world.codex);

    world.now = NOW + HOUR;
    assert_eq!(world.chosen_account(&steps, Some(&current)), world.work);
}

#[test]
fn a_chat_hands_over_before_a_limit() {
    let reset = NOW + 2 * HOUR;
    let cases = [
        ("97% of 5 hours", vec![five_hours(97.0, reset)], false),
        ("98% of 5 hours", vec![five_hours(98.0, reset)], true),
        ("98% of a week", vec![week(98.0, reset)], false),
        ("99% of a week", vec![week(99.0, reset)], true),
        (
            "99% of a balance",
            vec![window("credit", None, 99.0, None)],
            true,
        ),
        (
            "either window",
            vec![five_hours(10.0, reset), week(99.0, reset)],
            true,
        ),
    ];
    for (name, windows, hands_over) in cases {
        let mut world = World::new();
        let steps = world.route(&[&[world.work], &[world.codex]]);
        world.read(world.work, windows);

        let verdict = world.review(&steps, &world.current("atlas", world.work));

        let expected = if hands_over {
            hand_over(world.at("atlas", world.codex), When::AfterThisStep)
        } else {
            Verdict::CarryOn
        };
        assert_eq!(verdict, expected, "{name}");
    }
}

#[test]
fn a_chat_hands_over_earlier_if_its_largest_step_would_not_fit() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = world.current("atlas", world.work);
    for used in [60.0, 72.0, 75.0, 87.0] {
        world.now += MINUTE;
        world.read_five_hours(world.work, used);
        assert_eq!(world.review(&steps, &current), Verdict::CarryOn, "{used}%");
    }

    world.now += MINUTE;
    world.read_five_hours(world.work, 89.0);
    assert_eq!(
        world.review(&steps, &current),
        hand_over(world.at("atlas", world.codex), When::AfterThisStep)
    );

    world.handover.if_next_step_may_not_fit = false;
    assert_eq!(world.review(&steps, &current), Verdict::CarryOn);
}

#[test]
fn with_nowhere_to_go_a_chat_carries_on_until_it_must_stop() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    let current = world.current("atlas", world.work);
    world.read_five_hours(world.work, 99.4);
    assert_eq!(world.review(&steps, &current), Verdict::CarryOn);

    world.now += MINUTE;
    let reset = NOW + 2 * HOUR;
    world.read(world.work, vec![five_hours(99.5, reset)]);

    let Verdict::Pause(wait) = world.review(&steps, &current) else {
        panic!("expected a pause");
    };
    assert_eq!(wait.until, Some(Timestamp(reset)));
}

#[test]
fn an_account_near_its_limit_is_the_last_resort() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex], &[world.api]]);
    world.read_five_hours(world.work, 100.0);
    world.read_five_hours(world.codex, 98.5);
    assert_eq!(world.chosen_account(&steps, None), world.api);

    world.refuse(world.api, RefusalReason::UsedUp, None);
    assert_eq!(world.chosen_account(&steps, None), world.codex);
}

#[test]
fn a_chat_never_bounces_between_two_used_up_accounts() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.personal]]);
    let accounts = [world.work, world.personal];
    let mut current = world.current("atlas", world.work);
    let mut moves = 0;
    let mut paused = false;
    for _ in 0..120 {
        world.now += MINUTE;
        for account in accounts {
            world.read_five_hours(account, 60.0);
        }

        if !paused {
            let reset = NOW + 4 * HOUR;
            world.refuse(
                current.placement.choice.account,
                RefusalReason::UsedUp,
                Some(reset),
            );
        }

        match world.review(&steps, &current) {
            Verdict::HandOver { to, .. } => {
                assert!(!paused, "resumed on an account that had refused");
                current.placement = to;
                moves += 1;
            }
            Verdict::Pause(wait) => {
                assert_eq!(wait.until, Some(Timestamp(NOW + 4 * HOUR)));
                paused = true;
            }
            Verdict::CarryOn => panic!("carried on without usage"),
        }
    }

    assert_eq!(moves, 1);
    assert!(paused);
}

#[test]
fn a_chat_does_not_wait_once_usage_is_seen_to_come_back() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.read_five_hours(world.work, 97.0);
    world.now += MINUTE;
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + 5 * DAY));

    world.now += MINUTE;
    world.read_five_hours(world.work, 97.0);
    assert!(world.choose(&steps, None).is_err());

    world.now += MINUTE;
    world.read_five_hours(world.work, 3.0);
    assert_eq!(world.chosen_account(&steps, None), world.work);
}

#[test]
fn a_refusal_and_a_reading_that_disagree_are_settled_by_their_times() {
    let refused_at = NOW + 10 * MINUTE;
    type MinuteAndUsed = (u64, f64);
    let cases: [(&str, &[MinuteAndUsed], bool); 6] = [
        ("no reading", &[], false),
        ("a reading from before it", &[(9, 40.0)], false),
        ("the first reading after it", &[(11, 40.0)], false),
        ("the same before and after", &[(9, 40.0), (11, 40.0)], false),
        ("a fall seen after it", &[(11, 100.0), (12, 5.0)], true),
        ("a fall from before it", &[(9, 96.0), (11, 5.0)], true),
    ];
    for (name, readings, usable) in cases {
        let mut in_order = World::new();
        let mut out_of_order = World::new();
        out_of_order.work = in_order.work;
        out_of_order.network = in_order.network.clone();
        let refuse = |world: &mut World| {
            world.now = refused_at;
            world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + 3 * HOUR));
        };
        let read = |world: &mut World, (minute, used): MinuteAndUsed| {
            world.now = NOW + minute * MINUTE;
            world.read(world.work, vec![five_hours(used, NOW + 4 * HOUR)]);
        };

        refuse(&mut in_order);
        for reading in readings {
            read(&mut in_order, *reading);
        }

        for reading in readings.iter().rev() {
            read(&mut out_of_order, *reading);
        }

        refuse(&mut out_of_order);
        for (order, mut world) in [("in order", in_order), ("out of order", out_of_order)] {
            world.now = NOW + 15 * MINUTE;
            let steps = world.route(&[&[world.work]]);
            let answer = world.choose(&steps, None);
            assert_eq!(answer.is_ok(), usable, "{name}, {order}");
        }
    }
}

#[test]
fn everything_resumes_at_the_earliest_reset_of_any_account() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex], &[world.api]]);
    let current = world.current("atlas", world.work);
    world.read(world.work, vec![week(100.0, NOW + 3 * DAY)]);
    world.refuse(world.codex, RefusalReason::UsedUp, Some(NOW + 40 * MINUTE));
    world.refuse(world.api, RefusalReason::UsedUp, None);

    let Verdict::Pause(wait) = world.review(&steps, &current) else {
        panic!("expected a pause");
    };
    let resumes = Timestamp(NOW + 40 * MINUTE);
    assert_eq!(wait.until, Some(resumes));
    assert_eq!(wait.obstacles.len(), steps.len() * world.machines.len());

    world.now = resumes.0;
    assert_eq!(world.chosen_account(&steps, Some(&current)), world.codex);
}

#[test]
fn an_account_that_gives_no_reset_time_is_tried_again_after_an_hour() {
    let used_up_credit = |world: &mut World| {
        let credit = window("credit", None, 100.0, None);
        world.read(world.api, vec![credit]);
    };
    let refused = |world: &mut World| world.refuse(world.api, RefusalReason::UsedUp, None);
    type UseUp<'a> = &'a dyn Fn(&mut World);
    let cases: [(&str, UseUp); 2] = [("reading", &used_up_credit), ("refusal", &refused)];
    for (name, use_up) in cases {
        let mut world = World::new();
        let steps = world.route(&[&[world.api]]);
        use_up(&mut world);

        let wait = world.choose(&steps, None).unwrap_err();
        assert_eq!(wait.until, Some(Timestamp(NOW + HOUR)), "{name}");

        world.now = NOW + HOUR;
        assert!(world.choose(&steps, None).is_ok(), "{name}");
    }
}

#[test]
fn a_window_that_has_reset_no_longer_counts() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.read(world.work, vec![five_hours(100.0, NOW + HOUR)]);
    assert!(world.choose(&steps, None).is_err());

    world.now = NOW + HOUR;
    let current = world.current("atlas", world.work);

    assert_eq!(world.review(&steps, &current), Verdict::CarryOn);
}

#[test]
fn a_short_rate_limit_is_waited_out_on_the_same_account() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = world.current("atlas", world.work);
    let ends = NOW + 2 * MINUTE;
    world.refuse(world.work, RefusalReason::TooFast, Some(ends));

    let expected = Wait {
        until: Some(Timestamp(ends)),
        obstacles: vec![(
            world.at("atlas", world.work),
            Obstacle::RateLimited {
                until: Timestamp(ends),
            },
        )],
    };
    assert_eq!(
        world.review(&steps, &current),
        Verdict::Pause(expected.clone())
    );
    assert_eq!(world.choose(&steps, Some(&current)), Err(expected));
    assert_eq!(world.chosen_account(&steps, None), world.codex);

    world.now = ends;
    assert_eq!(world.chosen_account(&steps, Some(&current)), world.work);
}

#[test]
fn a_long_rate_limit_moves_the_chat() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = world.current("atlas", world.work);
    world.refuse(world.work, RefusalReason::TooFast, Some(NOW + HOUR));

    assert_eq!(
        world.review(&steps, &current),
        hand_over(world.at("atlas", world.codex), When::Now)
    );
}

#[test]
fn a_limit_on_one_model_leaves_the_others() {
    let mut world = World::new();
    let mut steps = world.route(&[&[world.work], &[world.work]]);
    steps[1].choices[0].model = ModelId::new("sonnet");
    let only_opus = UsageWindow {
        model: Some(ModelId::new("opus")),
        ..week(100.0, NOW + DAY)
    };
    world.read(world.work, vec![five_hours(10.0, NOW + HOUR), only_opus]);

    let chosen = world.choose(&steps, None).unwrap();

    assert_eq!(chosen.choice.model, ModelId::new("sonnet"));
}

#[test]
fn a_chat_that_waits_for_an_answer_does_not_move() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = Current {
        waiting_for_answer: true,
        ..world.current("atlas", world.work)
    };
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + HOUR));

    assert_eq!(world.review(&steps, &current), Verdict::CarryOn);
}

#[test]
fn an_option_that_cannot_work_is_skipped_and_says_why() {
    let claude = HarnessId::new("claude");
    type Break = fn(&mut World, &HarnessId);
    let cases: [(&str, Break, Obstacle); 6] = [
        (
            "offline",
            |world, _| world.machine("atlas").online = false,
            Obstacle::MachineOffline,
        ),
        (
            "not installed",
            |world, claude| {
                world.machine("atlas").harnesses.remove(claude);
            },
            Obstacle::HarnessMissing,
        ),
        (
            "signed out",
            |world, claude| {
                let harness = world.machine("atlas").harnesses.get_mut(claude).unwrap();
                harness.signed_in.clear();
            },
            Obstacle::SignedOut,
        ),
        (
            "account deleted",
            |world, _| world.network.accounts.clear(),
            Obstacle::AccountMissing,
        ),
        (
            "model withdrawn",
            |world, _| {
                let models = [ModelId::new("sonnet")].into();
                world.network.models.insert(world.work, models);
            },
            Obstacle::ModelNotOffered,
        ),
        (
            "policy",
            |world, claude| {
                let place = (MachineId::new("atlas"), claude.clone());
                world.cannot_enforce.insert(place, "web search".to_owned());
            },
            Obstacle::CannotEnforce("web search".to_owned()),
        ),
    ];
    for (name, break_it, obstacle) in cases {
        let mut world = World::new();
        world.machines = vec![MachineId::new("atlas")];
        let steps = world.route(&[&[world.work]]);
        break_it(&mut world, &claude);

        let expected = Wait {
            until: None,
            obstacles: vec![(world.at("atlas", world.work), obstacle)],
        };
        assert_eq!(world.choose(&steps, None), Err(expected), "{name}");
    }
}

#[test]
fn a_chat_limited_to_one_machine_waits_for_it_and_never_moves() {
    let mut world = World::new();
    world.machines = vec![MachineId::new("atlas")];
    let steps = world.route(&[&[world.work], &[world.personal]]);
    let here = world.current("atlas", world.work);
    world.machine("atlas").online = false;

    let offline = |account| (world.at("atlas", account), Obstacle::MachineOffline);
    let wait = Wait {
        until: None,
        obstacles: vec![offline(world.work), offline(world.personal)],
    };
    assert_eq!(world.choose(&steps, None), Err(wait.clone()));
    assert_eq!(world.choose(&steps, Some(&here)), Err(wait.clone()));
    assert_eq!(world.review(&steps, &here), Verdict::Pause(wait));

    world.machine("atlas").online = true;
    assert_eq!(world.choose(&steps, Some(&here)), Ok(here.placement));
}

#[test]
fn a_chat_limited_to_one_machine_changes_only_its_account_there() {
    let mut world = World::new();
    world.machines = vec![MachineId::new("atlas")];
    let steps = world.route(&[&[world.work], &[world.personal]]);
    let here = world.current("atlas", world.work);
    let on_orion = world.current("orion", world.work);
    assert_eq!(
        world.choose(&steps, Some(&on_orion)),
        Ok(here.placement.clone())
    );

    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + HOUR));
    let other_account = world.at("atlas", world.personal);
    assert_eq!(world.choose(&steps, Some(&here)), Ok(other_account));

    world.refuse(world.personal, RefusalReason::UsedUp, Some(NOW + 2 * HOUR));
    let wait = world.choose(&steps, Some(&here)).unwrap_err();
    assert_eq!(wait.until, Some(Timestamp(NOW + HOUR)));
}

#[test]
fn a_model_that_one_login_lacks_is_used_on_another_machine() {
    let mut world = World::new();
    for account in [world.work, world.api] {
        let steps = world.route(&[&[account]]);
        let current = world.current("atlas", account);
        let on_orion = world.at("orion", account);
        world.offer_other_model("atlas", account);

        assert_eq!(world.choose(&steps, None), Ok(on_orion.clone()));
        assert_eq!(world.choose(&steps, Some(&current)), Ok(on_orion));
        assert_eq!(world.state_of(account), ChoiceState::Available);
    }
}

#[test]
fn a_model_refused_on_every_machine_leaves_the_next_step() {
    let mut world = World::new();
    for (account, next) in [(world.work, world.codex), (world.api, world.personal)] {
        let steps = world.route(&[&[account], &[next]]);
        let current = world.current("atlas", account);
        world.refuse_model("atlas", account);
        assert_eq!(
            world.review(&steps, &current),
            hand_over(world.at("orion", account), When::Now)
        );

        world.refuse_model("orion", account);

        assert_eq!(world.chosen_account(&steps, None), next);
        assert_eq!(world.state_of(account), ChoiceState::NoLongerOffered);
    }
}

#[test]
fn a_refused_model_leaves_the_other_models_and_accounts() {
    let mut world = World::new();
    let mut steps = world.route(&[&[world.work], &[world.work]]);
    steps[1].choices[0].model = ModelId::new("sonnet");
    for machine in ["atlas", "orion"] {
        world.refuse_model(machine, world.work);
    }

    let chosen = world.choose(&steps, None).unwrap();

    assert_eq!(chosen.choice.model, ModelId::new("sonnet"));
    assert_eq!(world.state_of(world.personal), ChoiceState::Available);
}

#[test]
fn a_signed_out_login_says_so_before_what_it_offers() {
    let mut world = World::new();
    world.machines = vec![MachineId::new("atlas")];
    let steps = world.route(&[&[world.work]]);
    world.offer_other_model("atlas", world.work);
    world.refuse_model("atlas", world.work);
    world.sign_out("atlas");

    let wait = world.choose(&steps, None).unwrap_err();

    let expected = vec![(world.at("atlas", world.work), Obstacle::SignedOut)];
    assert_eq!(wait.obstacles, expected);
}

#[test]
fn an_account_whose_key_was_refused_is_skipped_until_the_key_works() {
    let mut world = World::new();
    let steps = world.route(&[&[world.api], &[world.work]]);
    world.network.refused_keys.insert(world.api);

    assert_eq!(world.chosen_account(&steps, None), world.work);
    assert_eq!(world.state_of(world.api), ChoiceState::SignedOut);
    let wait = world.choose(&steps[..1], None).unwrap_err();
    let why = wait.obstacles.iter().map(|(_, obstacle)| obstacle);
    assert!(why.clone().count() > 0 && why.clone().all(|it| *it == Obstacle::KeyRefused));

    world.network.refused_keys.clear();

    assert_eq!(world.chosen_account(&steps, None), world.api);
    assert_eq!(world.state_of(world.api), ChoiceState::Available);
}

#[test]
fn a_harness_is_offered_only_accounts_it_can_use() {
    let world = World::new();
    let with_harness = |account, harness: &str| {
        let mut steps = world.route(&[&[account]]);
        steps[0].choices[0].harness = HarnessId::new(harness);
        world.choose(&steps, None)
    };
    let cases = [
        ("its own plan", world.work, "claude", true),
        ("another harness's plan", world.work, "opencode", false),
        ("a format it accepts", world.api, "opencode", true),
        ("a format it does not accept", world.api, "claude", false),
    ];
    for (name, account, harness, fits) in cases {
        assert_eq!(with_harness(account, harness).is_ok(), fits, "{name}");
    }
}

#[test]
fn a_choice_removed_from_the_route_is_left() {
    let world = World::new();
    let steps = world.route(&[&[world.codex]]);
    let current = world.current("atlas", world.work);

    assert_eq!(world.chosen_account(&steps, Some(&current)), world.codex);
    assert_eq!(
        world.review(&steps, &current),
        hand_over(world.at("atlas", world.codex), When::Now)
    );
}

#[test]
fn a_refusal_that_was_settled_does_not_come_back() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    let read = |world: &mut World, used: f64| {
        world.now += MINUTE;
        world.read(world.work, vec![five_hours(used, NOW + 5 * HOUR)]);
    };
    read(&mut world, 97.0);
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + DAY));
    read(&mut world, 3.0);
    for _ in 0..30 {
        read(&mut world, 3.0);
    }

    read(&mut world, 93.0);

    assert!(world.choose(&steps, None).is_ok());
}

#[test]
fn a_five_hour_reset_does_not_settle_a_refusal_for_the_week() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.read(
        world.work,
        vec![five_hours(60.0, NOW + HOUR), week(97.0, NOW + DAY)],
    );
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + DAY));

    world.now = NOW + HOUR + MINUTE;
    world.read(
        world.work,
        vec![five_hours(0.0, NOW + 6 * HOUR), week(97.0, NOW + DAY)],
    );

    let wait = world.choose(&steps, None).unwrap_err();
    assert_eq!(wait.until, Some(Timestamp(NOW + DAY)));
}

#[test]
fn a_refusal_without_a_time_keeps_the_time_of_the_one_before() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.refuse(world.work, RefusalReason::UsedUp, Some(NOW + DAY));
    world.now += MINUTE;
    world.refuse(world.work, RefusalReason::UsedUp, None);

    let wait = world.choose(&steps, None).unwrap_err();

    assert_eq!(wait.until, Some(Timestamp(NOW + DAY)));
}

#[test]
fn a_refusal_without_a_time_does_not_wait_for_a_window_that_is_not_full() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.read(world.work, vec![week(99.0, NOW + 6 * DAY)]);
    world.refuse(world.work, RefusalReason::UsedUp, None);

    let wait = world.choose(&steps, None).unwrap_err();

    assert_eq!(wait.until, Some(Timestamp(NOW + HOUR)));
}

#[test]
fn reading_a_full_balance_again_does_not_postpone_the_retry() {
    let mut world = World::new();
    let steps = world.route(&[&[world.api]]);
    for _ in 0..60 {
        world.read(world.api, vec![window("credit", None, 100.0, None)]);
        assert!(world.choose(&steps, None).is_err());
        world.now += MINUTE;
    }

    world.read(world.api, vec![window("credit", None, 100.0, None)]);

    assert!(world.choose(&steps, None).is_ok());
}

#[test]
fn a_full_window_with_a_reset_in_the_past_is_still_full() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    world.read(world.work, vec![five_hours(100.0, NOW - MINUTE)]);

    let wait = world.choose(&steps, None).unwrap_err();

    assert_eq!(wait.until, Some(Timestamp(NOW + HOUR)));
}

#[test]
fn windows_with_one_name_for_two_models_are_kept_apart() {
    let mut world = World::new();
    let opus = ModelId::new("opus");
    let mut steps = world.route(&[&[world.work]]);
    let weeks = |opus_used, sonnet_used| {
        let for_model = |model: &str, used| UsageWindow {
            model: Some(ModelId::new(model)),
            ..week(used, NOW + DAY)
        };
        vec![
            for_model("opus", opus_used),
            for_model("sonnet", sonnet_used),
        ]
    };
    world.read(world.work, weeks(90.0, 97.0));
    for model in ["opus", "sonnet"] {
        world.usage.record_refusal(UsageRefusal {
            account: world.work,
            model: Some(ModelId::new(model)),
            at: Timestamp(NOW),
            reason: RefusalReason::UsedUp,
            until: Some(Timestamp(NOW + DAY)),
        });
    }

    world.now += MINUTE;
    world.read(world.work, weeks(90.0, 5.0));

    assert_eq!(steps[0].choices[0].model, opus);
    assert!(world.choose(&steps, None).is_err());
    steps[0].choices[0].model = ModelId::new("sonnet");
    assert!(world.choose(&steps, None).is_ok());
}

#[test]
fn a_chat_does_not_leave_an_account_for_one_with_less_left() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work], &[world.codex]]);
    let current = world.current("atlas", world.work);
    world.read_five_hours(world.work, 70.0);
    world.read_five_hours(world.codex, 97.0);
    world.now += MINUTE;
    world.read_five_hours(world.work, 90.0);
    world.read_five_hours(world.codex, 97.0);

    assert_eq!(world.review(&steps, &current), Verdict::CarryOn);
}

#[test]
fn impossible_percentages_do_not_overflow() {
    let mut world = World::new();
    let steps = world.route(&[&[world.work]]);
    for used in [0, u32::MAX, 1] {
        world.now += MINUTE;
        let reading = UsageWindow {
            used: Percent(used),
            ..five_hours(0.0, NOW + HOUR)
        };
        world.read(world.work, vec![reading]);
    }

    assert!(world.choose(&steps, None).is_ok());
    assert_eq!(Percent::whole(u32::MAX), Percent(u32::MAX));
}

#[test]
fn a_choice_says_what_keeps_chats_from_using_it() {
    type Change = fn(&mut World);
    let cases: [(&str, Change, ChoiceState); 9] = [
        ("nothing", |_| {}, ChoiceState::Available),
        (
            "98% used",
            |world| world.read_five_hours(world.work, 98.0),
            ChoiceState::NearLimit,
        ),
        (
            "full",
            |world| world.read_five_hours(world.work, 100.0),
            ChoiceState::UsedUp,
        ),
        (
            "rate limit",
            |world| world.refuse(world.work, RefusalReason::TooFast, None),
            ChoiceState::UsedUp,
        ),
        (
            "signed out everywhere",
            |world| {
                world.sign_out("atlas");
                world.sign_out("orion");
            },
            ChoiceState::SignedOut,
        ),
        (
            "model withdrawn",
            World::withdraw_opus,
            ChoiceState::NoLongerOffered,
        ),
        (
            "account deleted",
            |world| world.network.accounts.clear(),
            ChoiceState::NoLongerOffered,
        ),
        (
            "every machine offline",
            |world| {
                world.machine("atlas").online = false;
                world.machine("orion").online = false;
            },
            ChoiceState::NoMachine,
        ),
        (
            "no machines",
            |world| world.machines.clear(),
            ChoiceState::NoMachine,
        ),
    ];
    for (name, change, expected) in cases {
        let mut world = World::new();
        change(&mut world);

        assert_eq!(world.state_of(world.work), expected, "{name}");
    }
}

#[test]
fn a_choice_is_as_usable_as_on_its_best_machine() {
    let mut world = World::new();
    world.machine("atlas").online = false;
    assert_eq!(world.state_of(world.work), ChoiceState::Available);

    world.sign_out("orion");
    assert_eq!(world.state_of(world.work), ChoiceState::SignedOut);

    world.machine("atlas").online = true;
    assert_eq!(world.state_of(world.work), ChoiceState::Available);

    world.withdraw_opus();
    assert_eq!(world.state_of(world.work), ChoiceState::NoLongerOffered);
}

#[test]
fn a_choice_whose_harness_cannot_use_its_account_has_no_machine() {
    let world = World::new();
    let choice = RouteChoice {
        harness: HarnessId::new("claude"),
        ..world.choice(world.api)
    };

    let state = world
        .router()
        .state_of(&choice, &world.machines, Timestamp(NOW));

    assert_eq!(state, ChoiceState::NoMachine);
}

#[test]
fn an_account_without_usage_counts_before_a_machine_that_is_signed_out() {
    let cases = [(98.0, ChoiceState::NearLimit), (100.0, ChoiceState::UsedUp)];
    for (used, expected) in cases {
        let mut world = World::new();
        world.sign_out("orion");
        world.read_five_hours(world.work, used);

        assert_eq!(world.state_of(world.work), expected, "{used}%");
    }
}

#[test]
fn a_choice_that_is_gone_says_so_even_if_no_machine_could_use_it() {
    type Change = fn(&mut World);
    let gone: [Change; 2] = [World::withdraw_opus, |world| world.network.accounts.clear()];
    let unusable: [Change; 2] = [
        |world| {
            world.sign_out("atlas");
            world.sign_out("orion");
        },
        |world| {
            world.machine("atlas").online = false;
            world.machine("orion").online = false;
        },
    ];
    for remove in gone {
        for make_unusable in unusable {
            let mut world = World::new();
            remove(&mut world);
            make_unusable(&mut world);

            assert_eq!(world.state_of(world.work), ChoiceState::NoLongerOffered);
        }
    }
}
