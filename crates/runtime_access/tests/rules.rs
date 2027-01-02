use std::collections::{BTreeMap, BTreeSet};

use runtime_access::{
    ChatAccess, ChatPolicy, Move, OwnedChat, Refusal, Rules, Setting, StoredSettings,
};
use runtime_protocol::{
    app::Kind,
    id::{
        AccountId, ChatId, CommandSetId, GroupId, HarnessId, MachineId, McpServerId, ModelId,
        PolicyId, RouteId, Term,
    },
    log::{AgentChoice, ChatFolder},
    raw::RawJson,
    settings::{
        CommandRule, CommandSet, Environment, Files, FolderUse, Group, GroupPolicy, Internet,
        Limit, LimitChoices, Limits, Machine, OtherSites, PlaceChoice, Policy, Role, Route,
        RouteChoice, RouteStep, Rule, Runner,
    },
};
use serde::Serialize;

fn machine(name: &str) -> MachineId {
    MachineId::new(name)
}

fn json(value: &impl Serialize) -> RawJson {
    RawJson::of(value).expect("settings are JSON")
}

fn with_unknown_field(value: &impl Serialize) -> RawJson {
    let mut value = serde_json::to_value(value).expect("settings are JSON");
    value["from_the_future"] = true.into();
    json(&value)
}

fn a_machine(role: Role, can_change_settings: bool) -> Machine {
    Machine {
        name: "A machine".to_owned(),
        role,
        can_change_settings,
        vnc: false,
    }
}

fn a_group(machines: &[&str]) -> Group {
    Group {
        name: "A group".to_owned(),
        icon: "folder".to_owned(),
        colour: "blue".to_owned(),
        machines: machines.iter().map(|name| machine(name)).collect(),
        move_when_offline: true,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::None,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

fn a_choice(harness: &str, model: &str) -> RouteChoice {
    RouteChoice {
        harness: HarnessId::new(harness),
        model: ModelId::new(model),
        account: AccountId::generate(),
        effort: None,
    }
}

fn a_route(choices: &[RouteChoice]) -> Route {
    let steps = choices
        .iter()
        .map(|choice| RouteStep {
            choices: vec![choice.clone()],
        })
        .collect();
    Route {
        name: "A route".to_owned(),
        steps,
    }
}

fn fixed<T>(value: T) -> Limit<T> {
    Limit {
        value,
        choices: Vec::new(),
    }
}

fn a_policy() -> Policy {
    Policy {
        name: "Standard".to_owned(),
        limits: Limits {
            web_search: Limit {
                value: true,
                choices: vec![false],
            },
            internet: Limit {
                value: Internet::Listed,
                choices: vec![Internet::Off],
            },
            local_network: fixed(false),
            files: fixed(Files::FolderOnly),
            change_files: fixed(true),
            extra_folders: fixed(BTreeMap::new()),
            open_ports: fixed(true),
            containers: fixed(false),
            graphics_card: fixed(false),
            environment: fixed(Environment::Basic),
            memory_megabytes: fixed(Some(4096)),
            processes: fixed(Some(500)),
        },
        sites: BTreeMap::new(),
        other_sites: OtherSites::Deny,
        command_sets: BTreeSet::new(),
    }
}

fn a_command_set(command: &str) -> CommandSet {
    let rule = CommandRule {
        program: None,
        run_by: [Runner::Agent].into(),
        chat_folder: Some(FolderUse::Read),
        folders: BTreeMap::new(),
        sites: BTreeSet::new(),
        environment: BTreeSet::new(),
        login: None,
    };
    CommandSet {
        name: format!("Rules for {command}"),
        commands: [(command.to_owned(), rule)].into(),
    }
}

/// atlas and orion are control plane nodes, willow is a worker.
struct Network {
    settings: StoredSettings,
}

impl Network {
    fn new() -> Self {
        let mut network = Self {
            settings: StoredSettings::default(),
        };
        network.set_machine("atlas", &a_machine(Role::ControlPlane, true));
        network.set_machine("orion", &a_machine(Role::ControlPlane, true));
        network.set_machine("willow", &a_machine(Role::Worker, false));
        network.set_machine("phone", &a_machine(Role::Viewer, false));
        network.set_machine("arbiter", &a_machine(Role::Arbiter, false));
        network
    }

    fn set_machine(&mut self, name: &str, value: &Machine) {
        self.settings.machines.insert(machine(name), json(value));
    }

    fn add_group(&mut self, group: &Group) -> Option<GroupId> {
        let id = Some(GroupId::generate());
        self.settings.groups.insert(id, json(group));
        id
    }

    fn add_route(&mut self, route: &Route) -> RouteId {
        let id = RouteId::generate();
        self.settings.routes.insert(id, json(route));
        id
    }

    fn add_policy(&mut self, policy: &Policy) -> PolicyId {
        let id = PolicyId::generate();
        self.settings.policies.insert(id, json(policy));
        id
    }

    fn add_command_set(&mut self, set: &CommandSet) -> CommandSetId {
        let id = CommandSetId::generate();
        self.settings.command_sets.insert(id, json(set));
        id
    }

    fn rules(&self) -> Rules {
        Rules::read(&self.settings)
    }
}

fn a_chat_on(owner: &str, group: Option<GroupId>) -> OwnedChat {
    OwnedChat {
        chat: ChatId::generate(),
        group,
        owner: machine(owner),
        term: Term(3),
    }
}

fn identify<'a>(rules: &'a Rules, chat: &OwnedChat) -> ChatAccess<'a> {
    rules
        .identify(&chat.owner, chat, chat.term)
        .expect("the owner runs the chat")
}

#[test]
fn a_group_runs_only_on_the_machines_it_allows() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "willow", "phone", "arbiter", "gone"]));
    let rules = network.rules();

    let cases = [
        ("atlas", Ok(())),
        ("willow", Ok(())),
        ("orion", Err(Refusal::MachineNotAllowed(machine("orion")))),
        ("phone", Err(Refusal::CannotRunChats(machine("phone")))),
        ("arbiter", Err(Refusal::CannotRunChats(machine("arbiter")))),
        (
            "gone",
            Err(Refusal::Missing(Setting::Machine(machine("gone")))),
        ),
    ];
    for (name, expected) in cases {
        assert_eq!(rules.may_host(group, &machine(name)), expected, "{name}");
    }

    assert_eq!(
        rules.hosts(group, None, Move::ByPerson).unwrap(),
        [machine("atlas"), machine("willow")]
    );
}

#[test]
fn a_chat_moves_as_its_group_says() {
    let mut network = Network::new();
    let moves = network.add_group(&a_group(&["atlas", "orion"]));
    let stays = network.add_group(&Group {
        move_when_offline: false,
        ..a_group(&["atlas", "orion"])
    });
    let rules = network.rules();
    let orion = machine("orion");
    let used_up = |keep_working_offline| Move::OutOfUsage {
        machine: &orion,
        keep_working_offline,
    };
    let lost = |keep_working_offline| Move::MachineLost {
        keep_working_offline,
    };

    let both = &["atlas", "orion"][..];
    let cases = [
        ("moves, by a person", moves, Move::ByPerson, both),
        ("moves, out of usage", moves, used_up(false), both),
        ("moves, machine lost", moves, lost(false), both),
        (
            "kept offline, out of usage",
            moves,
            used_up(true),
            &["orion"],
        ),
        ("kept offline, machine lost", moves, lost(true), &[]),
        ("stays, by a person", stays, Move::ByPerson, both),
        ("stays, out of usage", stays, used_up(false), &["orion"]),
        ("stays, machine lost", stays, lost(false), &[]),
    ];
    for (name, group, reason, expected) in cases {
        let expected: Vec<MachineId> = expected.iter().map(|name| machine(name)).collect();
        assert_eq!(
            rules.hosts(group, None, reason).unwrap(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn a_machine_speaks_only_for_the_chats_it_runs() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "willow"]));
    let elsewhere = network.add_group(&a_group(&["atlas"]));
    let rules = network.rules();
    let willow = machine("willow");

    let own = a_chat_on("willow", group);
    let taken_over = a_chat_on("atlas", group);
    let no_longer_allowed = a_chat_on("willow", elsewhere);
    let cases = [
        ("its own chat", &own, Term(3), None),
        ("an old term", &own, Term(2), Some(Refusal::WrongTerm)),
        (
            "a term not given yet",
            &own,
            Term(4),
            Some(Refusal::WrongTerm),
        ),
        (
            "another machine's chat",
            &taken_over,
            Term(3),
            Some(Refusal::NotTheOwner(willow.clone())),
        ),
        (
            "a group that stopped allowing it",
            &no_longer_allowed,
            Term(3),
            None,
        ),
    ];
    for (name, chat, term, expected) in cases {
        assert_eq!(
            rules.identify(&willow, chat, term).err(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn an_mcp_tool_follows_its_groups_rule_and_a_new_one_is_denied() {
    let mut network = Network::new();
    let notes = McpServerId::generate();
    let rules_for_notes = [
        ("search".to_owned(), Rule::Allow),
        ("edit".to_owned(), Rule::Ask),
        ("delete".to_owned(), Rule::Deny),
    ];
    let group = network.add_group(&Group {
        tools: [(notes, rules_for_notes.into())].into(),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let chat = a_chat_on("atlas", group);
    let access = identify(&rules, &chat);

    assert_eq!(access.tool(notes, "search", None, false), Rule::Allow);
    assert_eq!(access.tool(notes, "edit", None, false), Rule::Ask);
    assert_eq!(access.tool(notes, "delete", None, false), Rule::Deny);
    assert_eq!(access.tool(notes, "added_later", None, false), Rule::Deny);
    assert_eq!(
        access.tool(McpServerId::generate(), "search", None, false),
        Rule::Deny
    );

    let answered_before = [
        ("search", Rule::Allow),
        ("edit", Rule::Allow),
        ("delete", Rule::Deny),
    ];
    for (tool, expected) in answered_before {
        assert_eq!(access.tool(notes, tool, None, true), expected, "{tool}");
    }
}

#[test]
fn transcripts_are_open_only_to_the_groups_they_name() {
    let mut network = Network::new();
    let work = GroupId::generate();
    let private = GroupId::generate();
    let open_to_no_group = GroupId::generate();
    let groups: [(Option<GroupId>, BTreeSet<Option<GroupId>>); 4] = [
        (Some(work), [Some(work), Some(private)].into()),
        (Some(private), [Some(private)].into()),
        (Some(open_to_no_group), [None].into()),
        (None, BTreeSet::new()),
    ];
    for (id, readers) in groups {
        let group = Group {
            readers,
            ..a_group(&["atlas"])
        };
        network.settings.groups.insert(id, json(&group));
    }

    let rules = network.rules();
    let cases = [
        ("its own group", Some(work), Some(work), true),
        ("a group that names it", Some(private), Some(work), true),
        ("not the other way round", Some(work), Some(private), false),
        ("No Group, not named", None, Some(work), false),
        ("No Group, named", None, Some(open_to_no_group), true),
        ("No Group's other chats", None, None, false),
        ("No Group's chats from a group", Some(work), None, false),
    ];
    for (name, reader, target, allowed) in cases {
        let chat = a_chat_on("atlas", reader);
        let access = identify(&rules, &chat);
        let one_chat = access.may_read(ChatId::generate(), target);
        assert_eq!(one_chat.is_ok(), allowed, "{name}");
        assert_eq!(access.may_read_group(target), one_chat, "{name}");
    }

    let chat = a_chat_on("atlas", None);
    assert_eq!(identify(&rules, &chat).may_read(chat.chat, None), Ok(()));
}

#[test]
fn a_chat_uses_only_the_routes_and_accounts_of_its_group() {
    let mut network = Network::new();
    let claude = a_choice("claude", "opus");
    let codex = a_choice("codex", "sol");
    let secret = a_choice("opencode", "kimi");
    let everyday = network.add_route(&a_route(&[claude.clone(), codex.clone()]));
    let private = network.add_route(&a_route(std::slice::from_ref(&secret)));
    let group = network.add_group(&Group {
        routes: [everyday].into(),
        default_route: Some(everyday),
        ..a_group(&["atlas"])
    });
    let no_default = network.add_group(&Group {
        routes: [everyday].into(),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let agent = |harness: &str, model: Option<&str>| AgentChoice {
        harness: HarnessId::new(harness),
        model: model.map(ModelId::new),
    };
    let choices = |route, agent: Option<AgentChoice>| {
        let steps = rules.route_steps(group, route, agent.as_ref())?;
        let choices: Vec<_> = steps
            .into_iter()
            .flatten()
            .flat_map(|step| step.choices)
            .collect();
        Ok(choices)
    };

    let both = vec![claude.clone(), codex.clone()];
    assert_eq!(choices(None, None), Ok(both.clone()));
    assert_eq!(choices(Some(everyday), None), Ok(both));
    assert_eq!(
        choices(Some(private), None),
        Err(Refusal::RouteNotAllowed(private))
    );
    assert_eq!(
        choices(None, Some(agent("codex", None))),
        Ok(vec![codex.clone()])
    );
    assert_eq!(
        choices(None, Some(agent("codex", Some("opus")))),
        Err(Refusal::NotInRoute)
    );
    assert_eq!(
        rules.route_steps(no_default, None, None),
        Err(Refusal::NoDefaultRoute)
    );

    let chat = a_chat_on("atlas", group);
    let access = identify(&rules, &chat);
    assert_eq!(access.may_use_model(codex.account, &codex.model), Ok(()));
    let not_allowed = [
        ("another account", secret.account, &secret.model),
        ("another model", codex.account, &claude.model),
    ];
    for (name, account, model) in not_allowed {
        let answer = access.may_use_model(account, model);
        assert_eq!(answer, Err(Refusal::ModelNotAllowed), "{name}");
    }
}

#[test]
fn an_isolated_chat_may_turn_only_web_search_off() {
    let mut network = Network::new();
    let group = network.add_group(&Group {
        folder_policy: GroupPolicy::Isolated,
        throwaway_policy: GroupPolicy::Isolated,
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let no_web_search = LimitChoices {
        web_search: Some(false),
        ..LimitChoices::default()
    };
    let internet = LimitChoices {
        internet: Some(Internet::Any),
        ..LimitChoices::default()
    };

    let chosen = ChatFolder::Chosen("/srv/project".to_owned());
    for folder in [chosen, ChatFolder::Throwaway] {
        let policy = rules.policy(group, &folder, None, &no_web_search);

        let policy = policy.unwrap().unwrap();
        assert!(!policy.web_search, "{folder:?}");
        assert_eq!(policy.internet, Internet::Off, "{folder:?}");
        assert_eq!(policy.files, Files::FolderOnly, "{folder:?}");
        let refused = rules.may_choose(group, &folder, None, &internet);
        assert_eq!(refused, Err(Refusal::LimitNotOffered("internet")));
    }
}

#[test]
fn a_group_saved_before_folders_could_be_isolated_keeps_its_policies() {
    let mut network = Network::new();
    let policy = network.add_policy(&a_policy());
    let mut policies_of = |folder: serde_json::Value, throwaway: serde_json::Value| {
        let stored = serde_json::json!({
            "name": "A group", "icon": "folder", "colour": "blue",
            "machines": ["atlas"], "move_when_offline": true,
            "folder_policy": folder, "throwaway_policy": throwaway,
            "routes": [], "default_route": null, "tools": {}, "readers": [],
        });
        let group = Some(GroupId::generate());
        network.settings.groups.insert(group, json(&stored));
        let rules = network.rules();
        let chosen = ChatFolder::Chosen("/srv/project".to_owned());
        [chosen, ChatFolder::Throwaway].map(|folder| {
            let policy = rules.policy(group, &folder, None, &LimitChoices::default());
            policy.unwrap().map(|policy| policy.memory_megabytes)
        })
    };
    let id = serde_json::json!(policy);
    let null = serde_json::Value::Null;

    let isolated = policies_of(null.clone(), "isolated".into());
    let free = policies_of(null, "none".into());
    let limited = policies_of(id.clone(), serde_json::json!({ "policy": id }));

    let of_isolated = ChatPolicy::isolated().memory_megabytes;
    assert_eq!(isolated, [None, Some(of_isolated)]);
    assert_eq!(free, [None, None]);
    assert_eq!(limited, [Some(Some(4096)), Some(Some(4096))]);
}

#[test]
fn a_chat_gets_the_policy_for_its_kind_of_folder() {
    let mut network = Network::new();
    let policy = network.add_policy(&a_policy());
    let group = network.add_group(&Group {
        throwaway_policy: GroupPolicy::Policy(policy),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let chosen = ChatFolder::Chosen("/srv/project".to_owned());
    let policy_for = |folder| {
        rules
            .policy(group, folder, None, &LimitChoices::default())
            .unwrap()
    };

    assert_eq!(policy_for(&chosen), None);
    let isolated = policy_for(&ChatFolder::Throwaway).unwrap();
    assert_eq!(isolated.files, Files::FolderOnly);
    assert_eq!(isolated.internet, Internet::Listed);
    assert_eq!(isolated.memory_megabytes, Some(4096));
}

#[test]
fn a_chat_changes_a_limit_only_within_what_its_policy_offers() {
    let mut network = Network::new();
    let policy = network.add_policy(&a_policy());
    let group = network.add_group(&Group {
        folder_policy: GroupPolicy::Policy(policy),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let folder = ChatFolder::Chosen("/srv/project".to_owned());
    let internet = |internet| LimitChoices {
        internet: Some(internet),
        ..LimitChoices::default()
    };
    let no_memory_limit = LimitChoices {
        memory_megabytes: Some(None),
        ..LimitChoices::default()
    };

    let off = internet(Internet::Off);
    assert_eq!(rules.may_choose(group, &folder, None, &off), Ok(()));
    let applied = rules.policy(group, &folder, None, &off).unwrap().unwrap();
    assert_eq!(applied.internet, Internet::Off);

    let any = internet(Internet::Any);
    assert_eq!(
        rules.may_choose(group, &folder, None, &any),
        Err(Refusal::LimitNotOffered("internet"))
    );
    let applied = rules.policy(group, &folder, None, &any).unwrap().unwrap();
    assert_eq!(applied.internet, Internet::Listed);

    assert_eq!(
        rules.may_choose(group, &folder, None, &no_memory_limit),
        Err(Refusal::LimitNotOffered("memory"))
    );
    assert_eq!(
        rules.may_choose(group, &ChatFolder::Throwaway, None, &off),
        Err(Refusal::NoPolicy)
    );
}

#[test]
fn choosing_no_maximum_survives_being_stored() {
    let choices = LimitChoices {
        memory_megabytes: Some(None),
        ..LimitChoices::default()
    };

    assert_eq!(json(&choices).read::<LimitChoices>().unwrap(), choices);
}

#[test]
fn a_rule_from_a_newer_version_refuses_what_needs_it_and_nothing_else() {
    let mut network = Network::new();
    let policy = PolicyId::generate();
    network
        .settings
        .policies
        .insert(policy, with_unknown_field(&a_policy()));
    let sandboxed = network.add_group(&Group {
        folder_policy: GroupPolicy::Policy(policy),
        ..a_group(&["atlas"])
    });
    let newer = Some(GroupId::generate());
    network
        .settings
        .groups
        .insert(newer, with_unknown_field(&a_group(&["atlas"])));
    network.settings.machines.insert(
        machine("orion"),
        with_unknown_field(&a_machine(Role::ControlPlane, true)),
    );
    let rules = network.rules();
    let atlas = machine("atlas");
    let policy_for = |folder| rules.policy(sandboxed, &folder, None, &LimitChoices::default());

    assert_eq!(
        policy_for(ChatFolder::Chosen("/srv/project".to_owned())),
        Err(Refusal::Unreadable(Setting::Policy(policy)))
    );
    assert_eq!(policy_for(ChatFolder::Throwaway), Ok(None));
    assert_eq!(
        rules.may_host(newer, &atlas),
        Err(Refusal::Unreadable(Setting::Group(newer)))
    );
    assert_eq!(
        rules.may_change_settings(&machine("orion")),
        Err(Refusal::Unreadable(Setting::Machine(machine("orion"))))
    );
    assert_eq!(rules.may_host(sandboxed, &atlas), Ok(()));
}

#[test]
fn a_policy_chosen_for_one_chat_comes_before_the_groups() {
    let mut network = Network::new();
    let policy = network.add_policy(&a_policy());
    let group = network.add_group(&Group {
        folder_policy: GroupPolicy::Isolated,
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let folder = ChatFolder::Chosen("/srv/project".to_owned());
    let internet_with = |chosen| {
        let policy = rules.policy(group, &folder, chosen, &LimitChoices::default());
        policy.unwrap().map(|policy| policy.internet)
    };

    assert_eq!(internet_with(None), Some(Internet::Off));
    let own = Some(GroupPolicy::Policy(policy));
    assert_eq!(internet_with(own), Some(Internet::Listed));
    assert_eq!(internet_with(Some(GroupPolicy::None)), None);
}

#[test]
fn a_chat_with_an_unknown_kind_of_folder_gets_the_stricter_policy_of_its_group() {
    let mut network = Network::new();
    let one = GroupPolicy::Policy(network.add_policy(&a_policy()));
    let other = GroupPolicy::Policy(network.add_policy(&a_policy()));
    let (free, isolated) = (GroupPolicy::None, GroupPolicy::Isolated);

    let cases = [
        (free, free, free),
        (one, one, one),
        (free, one, one),
        (free, isolated, isolated),
        (one, isolated, isolated),
        (one, other, isolated),
    ];
    for (first, second, expected) in cases {
        for (folder_policy, throwaway_policy) in [(first, second), (second, first)] {
            let group = network.add_group(&Group {
                folder_policy,
                throwaway_policy,
                ..a_group(&["atlas"])
            });
            let stricter = network.rules().stricter_policy(group);
            assert_eq!(
                stricter,
                Ok(expected),
                "{folder_policy:?}, {throwaway_policy:?}"
            );
        }
    }

    let gone = Some(GroupId::generate());
    let refused = network.rules().stricter_policy(gone);
    assert_eq!(refused, Err(Refusal::Missing(Setting::Group(gone))));
}

#[test]
fn a_chat_without_a_sandbox_leaves_its_isolated_group_as_it_is() {
    let mut network = Network::new();
    let group = network.add_group(&Group {
        folder_policy: GroupPolicy::Isolated,
        throwaway_policy: GroupPolicy::Isolated,
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let limits = LimitChoices::default();

    let chosen = ChatFolder::Chosen("/srv/project".to_owned());
    for folder in [chosen, ChatFolder::Throwaway] {
        let free = rules.policy(group, &folder, Some(GroupPolicy::None), &limits);
        let neighbour = rules.policy(group, &folder, None, &limits);

        assert_eq!(free, Ok(None), "{folder:?}");
        assert_eq!(neighbour, Ok(Some(ChatPolicy::isolated())), "{folder:?}");
    }
}

#[test]
fn a_chat_without_a_policy_may_turn_only_web_search_off() {
    let mut network = Network::new();
    let free = network.add_group(&a_group(&["atlas"]));
    let isolated = network.add_group(&Group {
        folder_policy: GroupPolicy::Isolated,
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let folder = ChatFolder::Chosen("/srv/project".to_owned());
    let no_web_search = LimitChoices {
        web_search: Some(false),
        ..LimitChoices::default()
    };
    let also_offline = LimitChoices {
        internet: Some(Internet::Off),
        ..no_web_search.clone()
    };

    for (group, chosen) in [(free, None), (isolated, Some(GroupPolicy::None))] {
        let may_choose = |limits| rules.may_choose(group, &folder, chosen, limits);
        assert_eq!(may_choose(&no_web_search), Ok(()), "{chosen:?}");
        assert_eq!(may_choose(&also_offline), Err(Refusal::NoPolicy));
    }
}

#[test]
fn a_machine_that_cannot_change_settings_changes_a_policy_only_for_chats_that_stay_on_it() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "orion"]));
    network.set_machine("orion", &a_machine(Role::Worker, false));
    let rules = network.rules();
    let place = |on: Option<&str>, policy| PlaceChoice {
        machine: on.map(machine),
        policy,
    };
    let free = Some(GroupPolicy::None);
    let isolated = Some(GroupPolicy::Isolated);
    let new = place(None, None);
    let refused = Err(Refusal::PolicyNeedsThisMachine);

    let cases = [
        ("a new chat", &new, place(None, free), refused.clone()),
        (
            "elsewhere",
            &new,
            place(Some("atlas"), free),
            refused.clone(),
        ),
        ("only here", &new, place(Some("orion"), free), Ok(false)),
        ("machine alone", &new, place(Some("atlas"), None), Ok(false)),
        (
            "taken elsewhere",
            &place(Some("orion"), free),
            place(None, free),
            refused.clone(),
        ),
        (
            "back to the group",
            &place(Some("orion"), free),
            place(None, None),
            Ok(false),
        ),
        (
            "another machine's policy removed",
            &place(None, isolated),
            place(None, None),
            refused.clone(),
        ),
        (
            "another machine's policy changed",
            &place(None, isolated),
            place(None, free),
            refused,
        ),
        (
            "another machine's policy kept",
            &place(None, isolated),
            place(Some("atlas"), isolated),
            Ok(false),
        ),
    ];
    for (name, before, after, expected) in cases {
        let answer = rules.may_place(&machine("orion"), group, before, false, &after);
        assert_eq!(answer, expected, "{name}");
        let from_atlas = rules.may_place(&machine("atlas"), group, before, false, &after);
        assert_eq!(from_atlas, Ok(after.policy.is_some()), "{name}, from atlas");
    }
}

#[test]
fn a_policy_chosen_where_settings_can_change_is_replaced_only_from_there() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "orion", "willow"]));
    network.set_machine("orion", &a_machine(Role::Worker, false));
    let rules = network.rules();
    let place = |on: Option<&str>, policy| PlaceChoice {
        machine: on.map(machine),
        policy,
    };
    let free = Some(GroupPolicy::None);
    let isolated = Some(GroupPolicy::Isolated);
    let change = |caller: &str, before: &PlaceChoice, is_protected, after: &PlaceChoice| {
        rules.may_place(&machine(caller), group, before, is_protected, after)
    };

    let anywhere = place(None, isolated);
    let on_orion = place(Some("orion"), isolated);
    let chosen = change("atlas", &PlaceChoice::default(), false, &anywhere);
    assert_eq!(chosen, Ok(true));
    let limited = change("orion", &anywhere, true, &on_orion);
    assert_eq!(limited, Ok(true));

    for before in [&anywhere, &on_orion] {
        for on in [None, Some("orion")] {
            for policy in [None, free] {
                let after = place(on, policy);
                let case = format!("{before:?} to {after:?}");
                let by_orion = change("orion", before, true, &after);
                assert_eq!(by_orion, Err(Refusal::PolicyProtected), "{case}");
                let by_atlas = change("atlas", before, true, &after);
                assert_eq!(by_atlas, Ok(policy.is_some()), "{case}, from atlas");
            }
        }
    }

    let free_on_atlas = place(Some("atlas"), free);
    let taken_here = change("orion", &free_on_atlas, true, &place(Some("orion"), free));
    assert_eq!(taken_here, Ok(true));
    let free_on_orion = place(Some("orion"), free);
    for on in [None, Some("willow")] {
        let taken_along = change("orion", &free_on_orion, true, &place(on, free));
        assert_eq!(taken_along, Err(Refusal::PolicyProtected), "{on:?}");
    }
}

#[test]
fn a_policy_that_a_worker_chose_stays_its_own_to_replace() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["orion"]));
    network.set_machine("orion", &a_machine(Role::Worker, false));
    let rules = network.rules();
    let on_orion = |policy| PlaceChoice {
        machine: Some(machine("orion")),
        policy,
    };
    let steps = [
        PlaceChoice::default(),
        on_orion(Some(GroupPolicy::None)),
        on_orion(Some(GroupPolicy::Isolated)),
        PlaceChoice::default(),
    ];

    for change in steps.windows(2) {
        let answer = rules.may_place(&machine("orion"), group, &change[0], false, &change[1]);
        assert_eq!(answer, Ok(false), "{change:?}");
    }
}

#[test]
fn a_chat_is_not_given_a_place_it_could_never_run_in() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas"]));
    let deleted = PolicyId::generate();
    let rules = network.rules();
    let answer = |after| {
        let before = PlaceChoice::default();
        rules.may_place(&machine("atlas"), group, &before, false, &after)
    };

    let on_willow = PlaceChoice {
        machine: Some(machine("willow")),
        policy: None,
    };
    let free = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::None),
    };
    let removed = machine("gone");
    let by_removed = rules.may_place(&removed, group, &PlaceChoice::default(), false, &free);
    assert_eq!(
        by_removed,
        Err(Refusal::Missing(Setting::Machine(removed.clone())))
    );
    let without_its_policy = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::Policy(deleted)),
    };
    assert_eq!(
        answer(on_willow),
        Err(Refusal::MachineNotAllowed(machine("willow")))
    );
    assert_eq!(
        answer(without_its_policy),
        Err(Refusal::Missing(Setting::Policy(deleted)))
    );
}

#[test]
fn a_chat_with_a_chosen_machine_goes_nowhere_else() {
    let mut network = Network::new();
    let group = network.add_group(&Group {
        move_when_offline: false,
        ..a_group(&["atlas", "orion"])
    });
    for name in ["atlas", "orion"] {
        network.set_machine(name, &a_machine(Role::Worker, false));
    }
    let rules = network.rules();
    let orion = machine("orion");
    let hosts = |only, reason| rules.hosts(group, Some(only), reason).unwrap();
    let from_atlas = Move::OutOfUsage {
        machine: &machine("atlas"),
        keep_working_offline: false,
    };

    assert_eq!(hosts(&orion, Move::ByPerson), std::slice::from_ref(&orion));
    assert_eq!(hosts(&orion, from_atlas), std::slice::from_ref(&orion));
    assert!(hosts(&machine("willow"), Move::ByPerson).is_empty());
}

#[test]
fn a_chat_whose_machine_is_lost_may_only_go_to_the_one_chosen_for_it() {
    let mut network = Network::new();
    let moves = network.add_group(&a_group(&["atlas", "orion"]));
    let stays = network.add_group(&Group {
        move_when_offline: false,
        ..a_group(&["atlas", "orion"])
    });
    let rules = network.rules();
    let orion = machine("orion");
    let hosts = |group, keep_working_offline| {
        let lost = Move::MachineLost {
            keep_working_offline,
        };
        rules.hosts(group, Some(&orion), lost).unwrap()
    };

    assert_eq!(hosts(moves, false), std::slice::from_ref(&orion));
    assert!(hosts(moves, true).is_empty());
    assert!(hosts(stays, false).is_empty());
}

#[test]
fn an_apps_tool_starts_with_the_rule_of_its_kind() {
    let mut network = Network::new();
    let notes = McpServerId::generate();
    let group = network.add_group(&Group {
        tools: [(notes, [("start".to_owned(), Rule::Allow)].into())].into(),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let chat = a_chat_on("atlas", group);
    let access = identify(&rules, &chat);
    let rule = |tool, kind| access.tool(notes, tool, kind, false);

    assert_eq!(rule("read", Some(Kind::Read)), Rule::Allow);
    assert_eq!(rule("begin", Some(Kind::Start)), Rule::Ask);
    assert_eq!(rule("erase", Some(Kind::Delete)), Rule::Deny);
    assert_eq!(rule("start", Some(Kind::Start)), Rule::Allow);
    assert_eq!(rule("read", None), Rule::Deny);
}

#[test]
fn a_policy_that_is_gone_never_means_no_policy() {
    let mut network = Network::new();
    let deleted = PolicyId::generate();
    let group = network.add_group(&Group {
        folder_policy: GroupPolicy::Policy(deleted),
        ..a_group(&["atlas"])
    });

    let answer = network.rules().policy(
        group,
        &ChatFolder::Chosen("/srv/project".to_owned()),
        None,
        &LimitChoices::default(),
    );

    assert_eq!(answer, Err(Refusal::Missing(Setting::Policy(deleted))));
}

#[test]
fn only_no_group_without_routes_uses_the_logins_on_its_machines() {
    let mut network = Network::new();
    let everyday = network.add_route(&a_route(&[a_choice("claude", "opus")]));
    let private = network.add_group(&a_group(&["atlas"]));
    let agent = AgentChoice {
        harness: HarnessId::new("claude"),
        model: None,
    };
    let mut answer = |no_group: Group, group, route, agent| {
        network.settings.groups.insert(None, json(&no_group));
        network.rules().route_steps(group, route, agent)
    };
    let without_routes = || a_group(&["atlas"]);
    let with_a_route = Group {
        routes: [everyday].into(),
        ..without_routes()
    };
    let with_a_default_it_does_not_allow = Group {
        default_route: Some(everyday),
        ..without_routes()
    };

    assert_eq!(answer(without_routes(), None, None, None), Ok(None));
    assert_eq!(answer(without_routes(), None, None, Some(&agent)), Ok(None));
    assert_eq!(
        answer(without_routes(), private, None, Some(&agent)),
        Err(Refusal::NoDefaultRoute)
    );
    assert_eq!(
        answer(with_a_route, None, None, Some(&agent)),
        Err(Refusal::NoDefaultRoute)
    );
    assert_eq!(
        answer(without_routes(), None, Some(everyday), None),
        Err(Refusal::RouteNotAllowed(everyday))
    );
    assert_eq!(
        answer(with_a_default_it_does_not_allow, None, None, None),
        Err(Refusal::RouteNotAllowed(everyday))
    );
}

#[test]
fn people_open_chats_from_allowed_machines_control_plane_nodes_and_viewers() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["orion"]));
    let rules = network.rules();

    let cases = [
        ("atlas", true),
        ("orion", true),
        ("phone", true),
        ("willow", false),
        ("arbiter", false),
        ("stranger", false),
    ];
    for (name, allowed) in cases {
        let answer = rules.may_open(group, &machine(name));
        assert_eq!(answer.is_ok(), allowed, "{name}");
    }
}

#[test]
fn a_machine_that_its_group_stopped_allowing_opens_only_the_chats_it_runs() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas"]));
    let rules = network.rules();
    let (atlas, willow) = (machine("atlas"), machine("willow"));

    assert_eq!(rules.may_open_chat(group, &willow, &willow), Ok(()));
    assert_eq!(
        rules.may_open_chat(group, &atlas, &willow),
        Err(Refusal::MachineNotAllowed(willow))
    );
}

#[test]
fn a_chat_leaves_a_machine_that_its_group_stopped_allowing_although_chats_stay() {
    let mut network = Network::new();
    let group = network.add_group(&Group {
        move_when_offline: false,
        ..a_group(&["atlas", "orion"])
    });
    let willow = machine("willow");
    let reason = Move::OutOfUsage {
        machine: &willow,
        keep_working_offline: true,
    };

    let hosts = network.rules().hosts(group, None, reason);

    assert_eq!(hosts, Ok(vec![machine("atlas"), machine("orion")]));
}

#[test]
fn only_a_control_plane_node_instructs_a_worker() {
    let rules = Network::new().rules();

    let cases = [
        ("atlas", true),
        ("willow", false),
        ("arbiter", false),
        ("phone", false),
        ("stranger", false),
    ];
    for (name, allowed) in cases {
        let answer = rules.may_instruct(&machine(name));
        assert_eq!(answer.is_ok(), allowed, "{name}");
    }
}

#[test]
fn a_worker_that_may_open_a_chat_gives_no_instructions() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "willow"]));
    let rules = network.rules();
    let willow = machine("willow");

    assert_eq!(rules.may_open(group, &willow), Ok(()));
    assert_eq!(
        rules.may_instruct(&willow),
        Err(Refusal::NotControlPlane(willow))
    );
}

#[test]
fn a_removed_machine_may_do_nothing_even_if_a_group_still_names_it() {
    let mut network = Network::new();
    let group = network.add_group(&a_group(&["atlas", "orion"]));
    let orion = machine("orion");
    network.settings.machines.remove(&orion);
    let rules = network.rules();
    let gone = Refusal::Missing(Setting::Machine(orion.clone()));

    assert_eq!(rules.may_open(group, &orion), Err(gone.clone()));
    assert_eq!(rules.may_instruct(&orion), Err(gone.clone()));
    assert_eq!(rules.may_change_settings(&orion), Err(gone.clone()));
    let chat = a_chat_on("orion", group);
    let identified = rules.identify(&orion, &chat, chat.term).map(|_| ());
    assert_eq!(identified, Err(gone));
    assert_eq!(
        rules.hosts(group, None, Move::ByPerson),
        Ok(vec![machine("atlas")])
    );
}

#[test]
fn settings_change_only_from_a_machine_with_the_switch_on() {
    let network = Network::new();
    let rules = network.rules();

    assert_eq!(rules.may_save(&machine("atlas"), &rules), Ok(()));
    assert_eq!(
        rules.may_save(&machine("willow"), &rules),
        Err(Refusal::CannotChangeSettings(machine("willow")))
    );
}

#[test]
fn the_last_machine_that_can_change_settings_keeps_the_switch() {
    let mut network = Network::new();
    network.set_machine("orion", &a_machine(Role::ControlPlane, false));
    let before = network.rules();
    let atlas = machine("atlas");

    network.set_machine("atlas", &a_machine(Role::ControlPlane, false));
    let switched_off = network.rules();
    network.settings.machines.remove(&atlas);
    let removed = network.rules();
    network.set_machine("arbiter", &a_machine(Role::Arbiter, true));
    let only_the_arbiter = network.rules();

    for after in [switched_off, removed, only_the_arbiter] {
        assert_eq!(
            before.may_save(&atlas, &after),
            Err(Refusal::NobodyCanChangeSettings)
        );
    }
}

#[test]
fn two_sets_that_cover_one_command_cannot_be_saved_in_one_policy() {
    let mut network = Network::new();
    let first = network.add_command_set(&a_command_set("git"));
    let second = network.add_command_set(&a_command_set("git"));
    let before = network.rules();
    let policy = network.add_policy(&Policy {
        command_sets: [first, second].into(),
        ..a_policy()
    });
    let after = network.rules();
    let atlas = machine("atlas");

    let expected = Refusal::CommandInTwoSets {
        policy: Setting::Policy(policy),
        command: "git".to_owned(),
        first: Setting::CommandSet(first),
        second: Setting::CommandSet(second),
    };
    assert_eq!(before.may_save(&atlas, &after), Err(expected));
}

#[test]
fn a_setting_that_would_break_a_chat_cannot_be_saved() {
    let atlas = machine("atlas");
    let mut network = Network::new();
    let route = network.add_route(&a_route(&[]));
    let policy = network.add_policy(&a_policy());
    let without_folder = network.add_policy(&a_policy());
    let group = network.add_group(&Group {
        routes: [route].into(),
        folder_policy: GroupPolicy::Policy(policy),
        throwaway_policy: GroupPolicy::Policy(without_folder),
        ..a_group(&["atlas"])
    });
    let before = network.rules();
    let refused_after = |change: &dyn Fn(&mut StoredSettings)| {
        let mut settings = network.settings.clone();
        change(&mut settings);
        before.may_save(&atlas, &Rules::read(&settings)).err()
    };

    let route_deleted = refused_after(&|settings| {
        settings.routes.remove(&route);
    });
    let policy_deleted = refused_after(&|settings| {
        settings.policies.remove(&policy);
    });
    let other_policy_deleted = refused_after(&|settings| {
        settings.policies.remove(&without_folder);
    });
    let default_not_allowed = refused_after(&|settings| {
        let changed = Group {
            default_route: Some(route),
            ..a_group(&["atlas"])
        };
        settings.groups.insert(group, json(&changed));
    });
    let from_a_newer_version = refused_after(&|settings| {
        settings
            .policies
            .insert(policy, with_unknown_field(&a_policy()));
    });

    let policy = Setting::Policy(policy);
    assert_eq!(route_deleted, Some(Refusal::Missing(Setting::Route(route))));
    assert_eq!(policy_deleted, Some(Refusal::Missing(policy.clone())));
    let other = Setting::Policy(without_folder);
    assert_eq!(other_policy_deleted, Some(Refusal::Missing(other)));
    assert_eq!(
        default_not_allowed,
        Some(Refusal::DefaultRouteNotAllowed(Setting::Group(group)))
    );
    assert_eq!(from_a_newer_version, Some(Refusal::Unreadable(policy)));
}

#[test]
fn a_problem_that_was_already_there_does_not_block_another_change() {
    let mut network = Network::new();
    let deleted = PolicyId::generate();
    let uses_deleted_policy = Group {
        folder_policy: GroupPolicy::Policy(deleted),
        ..a_group(&["atlas"])
    };
    network.add_group(&uses_deleted_policy);
    let before = network.rules();
    network.add_group(&a_group(&["orion"]));

    let atlas = machine("atlas");
    assert_eq!(before.may_save(&atlas, &network.rules()), Ok(()));

    network.add_group(&uses_deleted_policy);
    assert_eq!(
        before.may_save(&atlas, &network.rules()),
        Err(Refusal::Missing(Setting::Policy(deleted)))
    );
}

#[test]
fn a_missing_policy_or_limit_is_not_read_as_none() {
    let without = |value: serde_json::Value, path: &[&str]| {
        let mut value = value;
        let (field, parents) = path.split_last().unwrap();
        let parent = parents.iter().fold(&mut value, |at, key| &mut at[*key]);
        assert!(parent.as_object_mut().unwrap().remove(*field).is_some());
        json(&value)
    };
    let group = serde_json::to_value(a_group(&["atlas"])).unwrap();
    let policy = serde_json::to_value(a_policy()).unwrap();

    for field in ["folder_policy", "throwaway_policy"] {
        assert!(without(group.clone(), &[field]).read::<Group>().is_err());
    }

    let no_maximum = without(policy, &["limits", "memory_megabytes", "value"]);
    assert!(no_maximum.read::<Policy>().is_err());
}

#[test]
fn a_servers_rule_covers_later_tools_and_gives_way_to_a_tools_own() {
    let mut network = Network::new();
    let notes = McpServerId::generate();
    let rules_for_notes = [
        ("search".to_owned(), Rule::Allow),
        ("delete".to_owned(), Rule::Deny),
    ];
    let group = network.add_group(&Group {
        tools: [(notes, rules_for_notes.into())].into(),
        server_rules: [(notes, Rule::Ask)].into(),
        ..a_group(&["atlas"])
    });
    let rules = network.rules();
    let chat = a_chat_on("atlas", group);
    let access = identify(&rules, &chat);

    assert_eq!(access.tool(notes, "search", None, false), Rule::Allow);
    assert_eq!(access.tool(notes, "delete", None, false), Rule::Deny);
    assert_eq!(access.tool(notes, "added_later", None, false), Rule::Ask);
    assert_eq!(access.tool(notes, "added_later", None, true), Rule::Allow);
    assert_eq!(
        access.tool(McpServerId::generate(), "search", None, false),
        Rule::Deny
    );
}
