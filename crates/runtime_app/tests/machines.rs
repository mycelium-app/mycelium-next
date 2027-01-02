#![allow(clippy::unwrap_used)]

mod screen;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    Bounds, Pixels, Role as ElementRole, TestAppContext, VisualTestContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    machines::connections,
    network::{Changes, relays_id, set},
    relays::reorder,
    window::Page,
};
use runtime_client::Update;
use runtime_protocol::{
    account::{AccountStatus, LoginState, LoginStatus},
    client::RequestError,
    command::{
        Command, FromServer, HarnessState, HarnessSummary, MachineChat, MachineLink,
        MachineSummary, Picture, RelayStatus, Reply,
    },
    id::{ChatId, HarnessId, MachineId, Timestamp},
    log::Status,
    node_looks::{NodeLook, NodeLooks},
    raw::RawJson,
    settings::{Group, Machine, Relays, Role, SettingId},
    updates::{Installed, UpdateState, UpdateStatus, Updates},
};
use screen::{
    CHANGED_ELSEWHERE, Screen, atlas, atlas_summary, new_network, no_group, read, refused,
    subscription,
};
use ui_appearance::{TextSize, Times};

const RELAY: &str = "https://relay.example.com";
const OTHER_RELAY: &str = "https://second.example.com";
const DAY: u64 = 24 * 60 * 60 * 1000;

fn id(name: &str) -> MachineId {
    MachineId::new(format!("{name}-id"))
}

fn summary(name: &str) -> MachineSummary {
    MachineSummary {
        machine: id(name),
        name: name.to_owned(),
        is_this_machine: false,
        chats: Some(Vec::new()),
        ..atlas_summary()
    }
}

fn link(to: &str, relay: Option<&str>, took_ms: Option<u64>) -> MachineLink {
    MachineLink {
        to: id(to),
        relay: relay.map(str::to_owned),
        took_ms,
    }
}

fn joined(name: &str, role: Role) -> Changes {
    let machine = Machine {
        name: name.to_owned(),
        role,
        can_change_settings: role != Role::Arbiter,
        vnc: false,
    };
    vec![set(SettingId::Machine(id(name)), &machine)]
}

fn relays(addresses: &[&str]) -> Relays {
    Relays {
        addresses: addresses
            .iter()
            .map(|address| (*address).to_owned())
            .collect(),
        use_public: true,
    }
}

/// atlas is a control plane node, orion an arbiter, and willow a worker that
/// reaches atlas through a relay.
fn three_machines(cx: &mut TestAppContext) -> Screen {
    let settings = [
        new_network(),
        joined("orion", Role::Arbiter),
        joined("willow", Role::Worker),
        vec![set(relays_id(), &relays(&[RELAY]))],
    ]
    .concat();
    let mut screen = Screen::open(Page::Network, settings, cx);
    screen.runtime.machines = vec![
        MachineSummary {
            chats: Some(Vec::new()),
            links: vec![link("orion", None, Some(9))],
            ..atlas_summary()
        },
        MachineSummary {
            chats: None,
            ..summary("orion")
        },
        MachineSummary {
            version: Some("0.1.4".to_owned()),
            links: vec![link("atlas", Some(RELAY), Some(31))],
            ..summary("willow")
        },
    ];
    screen.runtime.relays = vec![RelayStatus {
        address: RELAY.to_owned(),
        is_online: true,
    }];
    screen.read_again(cx);
    screen
}

/// Has willow say this about new versions, and opens its page.
fn willow_says(updates: UpdateStatus, cx: &mut TestAppContext) -> Screen {
    let mut screen = three_machines(cx);
    screen.runtime.machines[2].version = Some("0.8.1".to_owned());
    screen.click("willow, Worker, Online, No chats", cx);
    screen.runtime.machines[2].updates = Some(updates);
    screen.read_again(cx);
    screen
}

fn downloaded(newer: Option<&str>, state: UpdateState) -> UpdateStatus {
    UpdateStatus {
        installed: Installed::Download,
        newer: newer.map(str::to_owned),
        state,
    }
}

fn updating() -> UpdateState {
    UpdateState::Updating {
        to: "0.9.0".to_owned(),
    }
}

fn waiting() -> UpdateState {
    UpdateState::Waiting {
        to: "0.9.0".to_owned(),
    }
}

fn did_not_start() -> UpdateState {
    UpdateState::Failed {
        version: "0.9.0".to_owned(),
        reason: "0.9.0 did not start".to_owned(),
    }
}

fn not_downloaded(again_at: Timestamp) -> UpdateState {
    let version = "0.9.0".to_owned();
    UpdateState::NotDownloaded { version, again_at }
}

fn update_willow() -> Command {
    Command::UpdateMachine {
        machine: id("willow"),
    }
}

fn invite(screen: &mut Screen, code: &str, cx: &mut TestAppContext) {
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Invite);
    let reply = Reply::Invitation {
        code: code.to_owned(),
        expires_at: Timestamp(u64::MAX / 2_000_000),
    };
    answer.send(Ok(reply)).unwrap();
    cx.run_until_parked();
}

fn machine_joins(screen: &Screen, name: Option<&str>) {
    screen.tell(Update::Message(FromServer::MachineJoining {
        machine: id("cedar"),
        name: name.map(str::to_owned),
        pictures: vec![Picture {
            number: 0,
            name: "Dog".to_owned(),
        }],
    }));
}

#[gpui_kit::test]
fn the_map_says_how_each_machine_and_relay_is_doing(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    for label in [
        "atlas, Control plane, Online, No chats",
        "orion, Arbiter, Online, Votes only",
        "willow, Worker, Online, No chats",
        "relay.example.com, Relay, Online",
    ] {
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.runtime.relays[0].is_online = false;
    screen.runtime.machines[2].is_online = false;
    screen.runtime.machines[2].chats = None;
    screen.read_again(cx);
    assert!(screen.sees("relay.example.com, Relay, Can't be reached", cx));
    assert!(screen.sees("willow, Worker, Offline, Chats unknown", cx));
}

/// Where the boxes and the labels of the map are.
fn map_of_three(
    screen: &Screen,
    labels: [&str; 5],
    cx: &mut TestAppContext,
) -> Vec<Bounds<Pixels>> {
    screen.act(cx, |window, _| {
        let places = labels.map(|label| window.find_by_label(label).bounds());
        places.to_vec()
    })
}

#[gpui_kit::test]
fn a_map_moves_nothing_for_a_delay_or_a_node_that_goes_offline(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let relay = "relay.example.com, Relay, Online";
    let orion = "orion, Arbiter, Online, Votes only";
    let direct = "atlas to orion: Direct, 9 ms";
    let relayed = "atlas to willow: through relay.example.com, 31 ms";
    assert!(screen.sees(relayed, cx));
    let before = map_of_three(&screen, [ATLAS, WILLOW, relay, orion, direct], cx);

    screen.runtime.machines[0].links[0].took_ms = Some(1250);
    screen.runtime.machines.reverse();
    screen.read_again(cx);
    let direct = "atlas to orion: Direct, 1250 ms";
    let after = map_of_three(&screen, [ATLAS, WILLOW, relay, orion, direct], cx);
    assert_eq!(after, before);

    screen.runtime.machines[0].is_online = false;
    screen.read_again(cx);
    assert!(!screen.sees(relayed, cx));
    let willow = "willow, Worker, Offline, No chats";
    let after = map_of_three(&screen, [ATLAS, willow, relay, orion, direct], cx);
    assert_eq!(after, before);
}

#[gpui_kit::test]
fn a_node_page_shows_what_the_node_runs(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.runtime.machines[2].chats = Some(vec![MachineChat {
        chat: ChatId::generate(),
        group: None,
        harness: HarnessId::new("claude"),
        account: None,
        status: Status::Working,
    }]);
    screen.read_again(cx);

    screen.click("willow, Worker, Online, 1 chat", cx);
    for label in [
        "Online",
        "Role: Worker",
        "Version: 0.1.4",
        "Connected through: atlas, through relay.example.com",
        "No Group, claude, The harness's own login, Working",
    ] {
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.click("Back to Network", cx);
    assert!(screen.sees("Add node", cx));
}

#[gpui_kit::test]
fn a_node_page_offers_the_sign_ins_that_are_missing(cx: &mut TestAppContext) {
    let (account_id, account) = subscription("Personal");
    let mut screen = three_machines(cx);
    let account = account.into_iter();
    let account = account.map(|(id, value)| (id, value.unwrap()));
    screen.runtime.settings.extend(account);
    screen.read_again(cx);

    screen.click("willow, Worker, Online, No chats", cx);
    assert!(screen.sees("claude, Personal, Signed out", cx));
    let logins = [true, false].map(|sandboxed| LoginStatus {
        machine: id("willow"),
        sandboxed,
        state: LoginState::HarnessLogin,
    });
    screen.runtime.accounts = vec![AccountStatus {
        account: account_id,
        logins: logins.to_vec(),
        key_works: None,
        usage: Vec::new(),
        usage_read_at: None,
        spending: None,
        credits_left: None,
        through_runtime: None,
    }];
    screen.read_again(cx);
    assert!(screen.sees("claude, Personal, Uses willow's claude login", cx));
    screen.runtime.accounts[0].logins[1].state = LoginState::Expired;
    screen.read_again(cx);
    assert!(screen.sees("claude, Personal, Expired", cx));

    let states = [LoginState::SignedIn, LoginState::SignedOut].into_iter();
    let logins = &mut screen.runtime.accounts[0].logins;
    for (login, state) in logins.iter_mut().zip(states) {
        login.state = state;
    }

    screen.read_again(cx);
    let only = "claude, Personal, Signed in: sandbox only";
    assert!(screen.sees(only, cx));
    screen.click("Sign in: claude, Personal", cx);
    screen.click("Sign in: Chats without a sandbox", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::StartSignIn(login) if login.machine == Some(id("willow"))));
}

#[gpui_kit::test]
fn a_node_page_names_the_installed_version_of_an_agent(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let mut screen = three_machines(cx);
    let account = account.into_iter();
    let account = account.map(|(id, value)| (id, value.unwrap()));
    screen.runtime.settings.extend(account);
    let version = (HarnessId::new("claude"), "2.0.1".to_owned());
    screen.runtime.machines[2].harness_versions = BTreeMap::from([version]);
    screen.read_again(cx);

    screen.click("willow, Worker, Online, No chats", cx);
    assert!(screen.sees("claude 2.0.1, Personal, Signed out", cx));

    screen.runtime.machines[2].harness_versions.clear();
    screen.read_again(cx);
    assert!(screen.sees("claude, Personal, Signed out", cx));
}

#[gpui_kit::test]
fn the_version_of_an_agent_goes_under_its_name_if_there_is_no_room(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let mut screen = three_machines(cx);
    let account = account.into_iter();
    let account = account.map(|(id, value)| (id, value.unwrap()));
    screen.runtime.settings.extend(account);
    screen.runtime.harnesses = vec![HarnessSummary {
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: false,
        name: "Claude Code".to_owned(),
        state: HarnessState::Ready,
        takes_images: true,
        models: Vec::new(),
    }];
    let version = (HarnessId::new("claude"), "2.1.355".to_owned());
    screen.runtime.machines[2].harness_versions = BTreeMap::from([version]);
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());
    screen.click("willow, Worker, Online, No chats", cx);
    cx.update(|cx| {
        ui_appearance::change(cx, |chosen| chosen.text_size = TextSize::ExtraLarge);
    });

    let [wide, narrow] = [px(1600.), px(760.)].map(|width| {
        let window = VisualTestContext::from_window(screen.window, cx);
        window.simulate_resize(size(width, px(480.)));
        screen.act(cx, |window, _| {
            let row = window.find_by_label("Claude Code 2.1.355, Personal, Signed out");
            let id = row.path().last().unwrap().clone();
            let texts = ["agent", "version"];
            let [agent, version] = texts.map(|text| window.within(id.clone()).find(text).bounds());
            assert!(row.bounds().top() <= agent.top(), "{agent:?}");
            assert!(version.bottom() <= row.bounds().bottom(), "{version:?}");
            [agent, version]
        })
    });

    assert_eq!(wide[0].top(), wide[1].top());
    assert!(narrow[0].bottom() <= narrow[1].top(), "{narrow:?}");
    assert!(
        narrow[1].size.width > wide[1].size.width - px(1.),
        "{narrow:?}, {wide:?}"
    );
}

#[gpui_kit::test]
fn an_arbiter_page_shows_its_connections_and_no_chats(cx: &mut TestAppContext) {
    let screen = three_machines(cx);
    screen.click("orion, Arbiter, Online, Votes only", cx);

    assert!(screen.sees("Role: Arbiter", cx));
    assert!(screen.sees("atlas, Direct, 9 ms", cx));
    assert!(!screen.sees("Can change settings", cx));
    assert!(!screen.sees("Running", cx));
}

#[gpui_kit::test]
fn a_node_can_be_kept_from_changing_settings(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    screen.click("Can change settings", cx);

    let changes = screen.saved(cx);
    let willow: Machine = read(&changes, &SettingId::Machine(id("willow")));
    assert!(!willow.can_change_settings);
}

const WILLOW: &str = "willow, Worker, Online, No chats";
const ATLAS: &str = "atlas, Control plane, Online, No chats";
const MAKE_WORKER: &str = "Make it a worker";
const MAKE_CONTROL_PLANE: &str = "Make it a control plane node";

/// What the field for the name of a node holds. `None` if no form is open.
fn name_in_field(screen: &Screen, cx: &mut TestAppContext) -> Option<String> {
    screen.act(cx, |window, cx| {
        if !window.has_active_dialog(cx) {
            return None;
        }

        let fields = window.find_all_by_label("Name");
        fields.first()?.value().map(str::to_owned)
    })
}

/// The only setting that was saved, which is this machine's, and what it was before.
fn saved_machine(screen: &mut Screen, name: &str, cx: &mut TestAppContext) -> (Machine, Machine) {
    let setting = SettingId::Machine(id(name));
    let before = screen.runtime.settings[&setting].read().unwrap();
    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 1);
    (before, read(&changes, &setting))
}

#[gpui_kit::test]
fn a_node_is_renamed_on_its_page(cx: &mut TestAppContext) {
    for save in ["Save", "enter"] {
        let mut screen = three_machines(cx);
        screen.click(WILLOW, cx);
        screen.click("Edit willow", cx);
        assert_eq!(name_in_field(&screen, cx).as_deref(), Some("willow"));
        screen.press("ctrl-a", cx);
        screen.write("willow-agents", cx);
        if save == "enter" {
            screen.press("enter", cx);
        } else {
            screen.click(save, cx);
        }

        assert_eq!(name_in_field(&screen, cx), None);
        assert!(screen.sees("Edit willow-agents", cx));
        let (before, saved) = saved_machine(&mut screen, "willow", cx);
        let name = "willow-agents".to_owned();
        assert_eq!(saved, Machine { name, ..before });
        cx.executor().advance_clock(Duration::from_secs(1));
        screen.click("Back to Network", cx);
        assert!(screen.sees("willow-agents, Worker, Online, No chats", cx));
    }
}

#[gpui_kit::test]
fn a_name_that_is_not_saved_stays_as_it_was(cx: &mut TestAppContext) {
    for cancel in ["Cancel", "escape"] {
        let mut screen = three_machines(cx);
        screen.click(WILLOW, cx);
        screen.click("Edit willow", cx);
        screen.write("other", cx);
        if cancel == "escape" {
            screen.press("escape", cx);
        } else {
            screen.click(cancel, cx);
        }

        assert_eq!(name_in_field(&screen, cx), None);
        assert!(screen.asked(cx).is_empty());
        let has_keyboard = screen.act(cx, |window, _| {
            window.find_by_label("Edit willow").focused()
        });
        assert_eq!(has_keyboard, Some(true));
        cx.executor().advance_clock(Duration::from_secs(1));
        screen.click("Edit willow", cx);
        assert_eq!(name_in_field(&screen, cx).as_deref(), Some("willow"));
    }
}

#[gpui_kit::test]
fn a_node_needs_a_name(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click(WILLOW, cx);
    screen.click("Edit willow", cx);
    screen.press("ctrl-a", cx);
    screen.write(" ", cx);
    screen.click("Save", cx);

    assert!(screen.sees("Enter a name for the machine", cx));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn each_node_is_renamed_from_its_own_name(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click(WILLOW, cx);
    screen.click("Edit willow", cx);
    screen.write("other", cx);
    screen.click("Laptop", cx);
    screen.click("Cancel", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Back to Network", cx);
    screen.click(ATLAS, cx);

    screen.click("Edit atlas", cx);
    assert_eq!(name_in_field(&screen, cx).as_deref(), Some("atlas"));
    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
}

fn look(icon: &str, colour: &str) -> NodeLook {
    NodeLook {
        icon: icon.to_owned(),
        colour: colour.to_owned(),
    }
}

#[gpui_kit::test]
fn a_node_gets_an_icon_and_a_colour(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let known = NodeLooks([(id("orion"), look("shield", "purple"))].into());
    screen.change_elsewhere(NodeLooks::setting_id(), &known);
    screen.read_again(cx);
    screen.click(WILLOW, cx);
    screen.click("Edit willow", cx);
    screen.click("Laptop", cx);
    screen.click("Blue", cx);
    screen.click("Save", cx);

    let changes = screen.saved(cx);
    assert_eq!(
        changes.len(),
        1,
        "the node itself stays as older versions know it"
    );
    let saved: NodeLooks = read(&changes, &NodeLooks::setting_id());
    assert_eq!(saved.0[&id("willow")], look("laptop", "blue"));
    assert_eq!(saved.0[&id("orion")], look("shield", "purple"));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Edit willow", cx);
    screen.click("Green", cx);
    screen.click("Save", cx);
    let saved: NodeLooks = read(&screen.saved(cx), &NodeLooks::setting_id());
    assert_eq!(saved.0[&id("willow")], look("laptop", "green"));
}

#[gpui_kit::test]
fn a_name_and_a_look_are_saved_together(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click(WILLOW, cx);
    screen.click("Edit willow", cx);
    screen.press("ctrl-a", cx);
    screen.write("elm", cx);
    screen.click("Box", cx);
    screen.click("Save", cx);

    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 2);
    let node: Machine = read(&changes, &SettingId::Machine(id("willow")));
    assert_eq!(node.name, "elm");
    let looks: NodeLooks = read(&changes, &NodeLooks::setting_id());
    assert_eq!(looks.0[&id("willow")], look("box", "grey"));
}

#[gpui_kit::test]
fn a_removed_node_leaves_no_look(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let known = [("orion", "shield"), ("willow", "box")];
    let known = known.map(|(name, icon)| (id(name), look(icon, "teal")));
    screen.change_elsewhere(NodeLooks::setting_id(), &NodeLooks(known.into()));
    screen.read_again(cx);

    screen.click(WILLOW, cx);
    screen.click("Remove node", cx);
    screen.click("Remove willow", cx);
    let saved: NodeLooks = read(&screen.saved(cx), &NodeLooks::setting_id());
    assert_eq!(
        saved,
        NodeLooks([(id("orion"), look("shield", "teal"))].into())
    );
}

#[gpui_kit::test]
fn a_refused_name_or_role_goes_back_and_says_why(cx: &mut TestAppContext) {
    let reason = "A node cannot change this yet";
    let mut screen = three_machines(cx);
    screen.click(WILLOW, cx);
    screen.click("Edit willow", cx);
    screen.press("ctrl-a", cx);
    screen.write("elm", cx);
    screen.press("enter", cx);
    let (_, answer) = screen.asked_one(cx);
    assert!(screen.sees("Edit elm", cx));
    answer.send(refused(reason)).unwrap();
    assert!(screen.sees("Edit willow", cx));
    assert!(screen.is_described(reason, cx));

    let mut screen = three_machines(cx);
    screen.click(WILLOW, cx);
    screen.choose("Role: Worker", "Control plane", cx);
    screen.click(MAKE_CONTROL_PLANE, cx);
    let (_, answer) = screen.asked_one(cx);
    assert!(screen.sees("Role: Control plane", cx));
    answer.send(refused(reason)).unwrap();
    assert!(screen.sees("Role: Worker", cx));
    assert!(screen.is_described(reason, cx));
}

/// A network with cedar as its second control plane node.
fn two_control_planes(cx: &mut TestAppContext) -> Screen {
    let mut screen = three_machines(cx);
    let cedar = joined("cedar", Role::ControlPlane).into_iter();
    let cedar = cedar.map(|(id, value)| (id, value.unwrap()));
    screen.runtime.settings.extend(cedar);
    screen.runtime.machines.push(summary("cedar"));
    screen.read_again(cx);
    screen
}

#[gpui_kit::test]
fn a_node_changes_its_role_once_the_person_agrees(cx: &mut TestAppContext) {
    for (name, node, from, to, question, action, role) in [
        (
            "cedar",
            "cedar, Control plane, Online, No chats",
            "Role: Control plane",
            "Worker",
            "Make cedar a worker?",
            MAKE_WORKER,
            Role::Worker,
        ),
        (
            "willow",
            WILLOW,
            "Role: Worker",
            "Control plane",
            "Make willow a control plane node?",
            MAKE_CONTROL_PLANE,
            Role::ControlPlane,
        ),
    ] {
        let mut screen = two_control_planes(cx);
        screen.click(node, cx);
        screen.choose(from, to, cx);
        assert!(screen.sees(question, cx));
        screen.click("Cancel", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        assert!(screen.asked(cx).is_empty());
        assert!(screen.sees(from, cx));

        screen.choose(from, to, cx);
        screen.click(action, cx);
        assert!(screen.sees(&format!("Role: {to}"), cx));
        let (before, saved) = saved_machine(&mut screen, name, cx);
        assert_eq!(saved, Machine { role, ..before });
    }
}

#[gpui_kit::test]
fn the_only_control_plane_node_stays_one(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click(ATLAS, cx);
    screen.choose("Role: Control plane", "Worker", cx);

    assert!(screen.sees("atlas is the only control plane node", cx));
    assert!(screen.is_described("Add another control plane node first", cx));
    assert!(!screen.sees(MAKE_WORKER, cx));
    assert!(screen.asked(cx).is_empty());
}

/// Whether the role on the page is a control.
fn has_role_menu(screen: &Screen, label: &str, cx: &mut TestAppContext) -> bool {
    screen.act(cx, |window, _| {
        window.find_by_label(label).role() == Some(ElementRole::Button)
    })
}

#[gpui_kit::test]
fn the_role_is_text_where_it_cannot_change(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let phone = joined("phone", Role::Viewer).into_iter();
    let phone = phone.map(|(id, value)| (id, value.unwrap()));
    screen.runtime.settings.extend(phone);
    screen.runtime.machines.push(MachineSummary {
        chats: None,
        ..summary("phone")
    });
    screen.read_again(cx);
    for (node, name, role) in [
        (
            "orion, Arbiter, Online, Votes only",
            "orion",
            "Role: Arbiter",
        ),
        ("phone, Viewer, Online", "phone", "Role: Viewer"),
    ] {
        screen.click(node, cx);
        assert!(!has_role_menu(&screen, role, cx), "{role}");
        assert!(screen.sees(&format!("Edit {name}"), cx));
        screen.click("Back to Network", cx);
    }

    screen.click(WILLOW, cx);
    assert!(has_role_menu(&screen, "Role: Worker", cx));
    let own = SettingId::Machine(atlas());
    let mut atlas: Machine = screen.runtime.settings[&own].read().unwrap();
    atlas.can_change_settings = false;
    screen.change_elsewhere(own, &atlas);
    screen.read_again(cx);
    assert!(!has_role_menu(&screen, "Role: Worker", cx));
    assert!(!screen.sees("Edit willow", cx));
}

#[gpui_kit::test]
fn the_role_menu_stands_on_one_line_with_what_is_beside_it(cx: &mut TestAppContext) {
    let screen = three_machines(cx);
    screen.click(WILLOW, cx);
    let [role, version] = screen.act(cx, |window, _| {
        ["Role: Worker", "Version: 0.1.4"].map(|label| window.find_by_label(label).bounds())
    });
    assert_eq!(role.bottom(), version.bottom());
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_nothing_of_a_name_or_a_role(cx: &mut TestAppContext) {
    for width in [360., 1280.] {
        let screen = three_machines(cx);
        screen.click(WILLOW, cx);
        cx.simulate_window_resize(screen.window, size(px(width), px(900.)));
        let fit = |labels: &[&str], cx: &mut TestAppContext| {
            screen.act(cx, |window, _| {
                for label in labels.iter().copied() {
                    let bounds = window.find_by_label(label).bounds();
                    let fits = bounds.left() >= px(0.) && bounds.right() <= px(width);
                    assert!(fits, "{width}, {label}: {bounds:?}");
                }
            });
        };
        fit(&["Edit willow", "Role: Worker", "Remove node"], cx);
        screen.click("Edit willow", cx);
        let form = ["Name", "Laptop", "Shield", "Pink", "Grey", "Save", "Cancel"];
        fit(&form, cx);
        screen.click("Cancel", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        screen.click("Role: Worker", cx);
        fit(&["Control plane", "Worker"], cx);
        screen.click("Control plane", cx);
        fit(&["Cancel", MAKE_CONTROL_PLANE], cx);
    }
}

#[gpui_kit::test]
fn a_switch_does_not_undo_what_the_window_has_not_heard_of(cx: &mut TestAppContext) {
    let setting = SettingId::Machine(id("willow"));
    let mut screen = three_machines(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    let known = screen.runtime.settings[&setting].clone();
    let mut willow: Machine = read(&vec![(setting.clone(), Some(known))], &setting);
    willow.vnc = !willow.vnc;
    screen.change_elsewhere(setting.clone(), &willow);
    screen.click("Can change settings", cx);
    screen.refuse_changed(cx);

    screen.click("Try again", cx);
    let saved: Machine = read(&screen.saved(cx), &setting);
    let expected = Machine {
        can_change_settings: false,
        ..willow
    };
    assert_eq!(saved, expected);
}

#[gpui_kit::test]
fn trying_again_after_a_lost_connection_does_not_undo_what_changed_since(cx: &mut TestAppContext) {
    let setting = SettingId::Machine(id("willow"));
    let mut screen = three_machines(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    let known = screen.runtime.settings[&setting].clone();
    let mut willow: Machine = read(&vec![(setting.clone(), Some(known))], &setting);
    screen.click("Can change settings", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(Err(RequestError::Disconnected)).unwrap();
    assert!(screen.asked(cx).is_empty());

    willow.name = "elm".to_owned();
    screen.change_elsewhere(setting.clone(), &willow);
    screen.read_again(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    screen.refuse_changed(cx);

    screen.click("Try again", cx);
    let saved: Machine = read(&screen.saved(cx), &setting);
    let expected = Machine {
        can_change_settings: false,
        ..willow
    };
    assert_eq!(saved, expected);
}

#[gpui_kit::test]
fn a_node_updates_as_soon_as_the_button_is_clicked(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), UpdateState::Idle), cx);
    screen.click("Update to 0.9.0", cx);
    assert!(screen.sees("Updating to 0.9.0", cx));
    assert!(!screen.sees("Update to 0.9.0", cx));

    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, update_willow());
    screen.read_again(cx);
    assert!(screen.sees("Updating to 0.9.0", cx));

    screen.runtime.machines[2].updates = Some(downloaded(Some("0.9.0"), updating()));
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Updating to 0.9.0", cx));
    screen.click("Back to Network", cx);
    assert!(screen.sees("willow, Worker, Updating to 0.9.0, No chats", cx));

    screen.runtime.machines[2].version = Some("0.9.0".to_owned());
    screen.runtime.machines[2].updates = Some(downloaded(None, UpdateState::Idle));
    screen.read_again(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    assert!(screen.sees("Version: 0.9.0", cx));
    assert!(!screen.sees("Update to 0.9.0", cx));
}

#[gpui_kit::test]
fn a_node_whose_turn_has_not_come_says_that_it_waits(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), UpdateState::Idle), cx);
    screen.click("Update to 0.9.0", cx);
    let (_, answer) = screen.asked_one(cx);
    screen.runtime.machines[2].updates = Some(downloaded(Some("0.9.0"), waiting()));
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees("Waiting to update to 0.9.0", cx));
    assert!(!screen.sees("Update to 0.9.0", cx));
    screen.click("Back to Network", cx);
    let label = "willow, Worker, Waiting to update to 0.9.0, No chats";
    assert!(screen.sees(label, cx));
}

#[gpui_kit::test]
fn a_refused_update_brings_the_button_back_and_says_why(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), UpdateState::Idle), cx);
    screen.click("Update to 0.9.0", cx);
    let (_, answer) = screen.asked_one(cx);
    let reason = "The network could not vote while willow restarts";
    answer.send(refused(reason)).unwrap();
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees("Online", cx));
    assert!(screen.sees("Update to 0.9.0", cx));
    assert!(screen.is_described(reason, cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    assert_eq!(screen.asked_one(cx).0, update_willow());
}

#[gpui_kit::test]
fn a_failed_update_says_what_runs_now_and_can_be_tried_again(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), did_not_start()), cx);
    let failed = "0.9.0 did not start, so willow stays on 0.8.1.";
    assert!(screen.sees(failed, cx));
    assert!(screen.sees("Online", cx));
    assert!(!screen.sees("Update to 0.9.0", cx));

    screen.click("Try again", cx);
    assert!(!screen.sees(failed, cx));
    assert!(screen.sees("Updating to 0.9.0", cx));
    assert_eq!(screen.asked_one(cx).0, update_willow());
}

#[gpui_kit::test]
fn a_download_that_could_not_be_fetched_says_when_it_is_tried_again(cx: &mut TestAppContext) {
    let willow_could_not = |again_at| downloaded(Some("0.9.0"), not_downloaded(again_at));
    let year_2100 = Timestamp(4_102_496_400_000);
    let mut screen = willow_says(willow_could_not(year_2100), cx);
    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.times = Times::Absolute));
    let text = "0.9.0 could not be downloaded. willow tries again at Fri 1 Jan 14:20 UTC.";
    assert!(screen.sees(text, cx));
    assert!(screen.sees("Online", cx));
    assert!(!screen.sees("Update to 0.9.0", cx));

    screen.runtime.machines[2].updates = Some(willow_could_not(Timestamp(0)));
    screen.read_again(cx);
    let text = "0.9.0 could not be downloaded. willow tries again soon.";
    assert!(screen.sees(text, cx));

    screen.click("Try again", cx);
    assert!(screen.sees("Updating to 0.9.0", cx));
    assert_eq!(screen.asked_one(cx).0, update_willow());
}

#[gpui_kit::test]
fn a_version_after_the_failed_one_is_offered_by_its_number(cx: &mut TestAppContext) {
    let screen = willow_says(downloaded(Some("0.9.1"), did_not_start()), cx);
    assert!(screen.sees("Update to 0.9.1", cx));
    assert!(!screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn a_node_that_nix_installed_is_updated_there(cx: &mut TestAppContext) {
    let nix = |newer: Option<&str>| UpdateStatus {
        installed: Installed::Nix,
        ..downloaded(newer, UpdateState::Idle)
    };
    let mut screen = willow_says(nix(Some("0.9.0")), cx);
    let text = "0.9.0 is out. Update it in the Nix configuration of this machine.";
    assert!(screen.sees(text, cx));
    assert!(!screen.sees("Update to 0.9.0", cx));
    assert!(!screen.sees("Update automatically", cx));

    screen.runtime.machines[2].updates = Some(nix(None));
    screen.read_again(cx);
    assert!(!screen.sees("Updates", cx));
}

#[gpui_kit::test]
fn a_node_that_says_nothing_about_updates_has_no_part_for_them(cx: &mut TestAppContext) {
    let screen = three_machines(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    assert!(screen.sees("Permissions", cx));
    assert!(!screen.sees("Updates", cx));
}

#[gpui_kit::test]
fn an_offline_node_is_not_offered_an_update(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), UpdateState::Idle), cx);
    screen.runtime.machines[2].is_online = false;
    screen.read_again(cx);
    assert!(!screen.sees("Update to 0.9.0", cx));
    assert!(screen.sees("Update automatically", cx));
}

#[gpui_kit::test]
fn a_node_can_be_kept_from_updating_by_itself(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(None, UpdateState::Idle), cx);
    let others = Updates {
        by_hand: BTreeSet::from([id("orion")]),
    };
    screen.change_elsewhere(Updates::setting_id(), &others);
    screen.read_again(cx);

    screen.click("Update automatically", cx);
    let saved: Updates = read(&screen.saved(cx), &Updates::setting_id());
    assert_eq!(saved.by_hand, BTreeSet::from([id("orion"), id("willow")]));

    screen.click("Update automatically", cx);
    let saved: Updates = read(&screen.saved(cx), &Updates::setting_id());
    assert_eq!(saved, others);
}

#[gpui_kit::test]
fn a_machine_that_may_not_change_settings_cannot_update_others(cx: &mut TestAppContext) {
    let mut screen = willow_says(downloaded(Some("0.9.0"), did_not_start()), cx);
    let own = SettingId::Machine(atlas());
    let mut atlas: Machine = screen.runtime.settings[&own].read().unwrap();
    atlas.can_change_settings = false;
    screen.change_elsewhere(own, &atlas);
    screen.read_again(cx);

    assert!(screen.sees("0.9.0 did not start, so willow stays on 0.8.1.", cx));
    assert!(!screen.sees("Try again", cx));
    screen.click("Update automatically", cx);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_nothing_about_an_update(cx: &mut TestAppContext) {
    for width in [360., 1280.] {
        for (state, labels) in [
            (
                UpdateState::Idle,
                ["Online", "Update to 0.9.0", "Remove node"],
            ),
            (
                updating(),
                ["Back to Network", "Updating to 0.9.0", "Remove node"],
            ),
            (
                waiting(),
                [
                    "Back to Network",
                    "Waiting to update to 0.9.0",
                    "Remove node",
                ],
            ),
            (did_not_start(), ["Online", "Try again", "Remove node"]),
            (
                not_downloaded(Timestamp(0)),
                ["Online", "Try again", "Remove node"],
            ),
        ] {
            let screen = willow_says(downloaded(Some("0.9.0"), state), cx);
            cx.simulate_window_resize(screen.window, size(px(width), px(900.)));
            screen.act(cx, |window, _| {
                for label in labels.into_iter().chain(["Update automatically"]) {
                    let bounds = window.find_by_label(label).bounds();
                    let fits = bounds.left() >= px(0.) && bounds.right() <= px(width);
                    assert!(fits, "{width}, {label}: {bounds:?}");
                }
            });
        }
    }
}

#[gpui_kit::test]
fn a_removed_node_leaves_the_list_of_those_updated_by_hand(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let by_hand = BTreeSet::from([id("orion"), id("willow")]);
    screen.change_elsewhere(Updates::setting_id(), &Updates { by_hand });
    screen.read_again(cx);

    screen.click("willow, Worker, Online, No chats", cx);
    screen.click("Remove node", cx);
    screen.click("Remove willow", cx);
    let saved: Updates = read(&screen.saved(cx), &Updates::setting_id());
    assert_eq!(saved.by_hand, BTreeSet::from([id("orion")]));
}

#[gpui_kit::test]
fn a_removed_node_leaves_its_groups_too(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let mut group = no_group();
    group.machines.insert(id("willow"));
    let (setting, value) = set(SettingId::Group(None), &group);
    screen.runtime.settings.insert(setting, value.unwrap());
    screen.read_again(cx);

    screen.click("willow, Worker, Online, No chats", cx);
    screen.click("Remove node", cx);
    screen.click("Remove willow", cx);
    let changes = screen.saved(cx);
    assert!(changes.contains(&(SettingId::Machine(id("willow")), None)));
    let group: Group = read(&changes, &SettingId::Group(None));
    assert!(!group.machines.contains(&id("willow")));
    assert!(screen.sees("Add node", cx));
    assert!(!screen.sees("willow, Worker, Online, No chats", cx));
}

#[gpui_kit::test]
fn this_machine_cannot_remove_itself(cx: &mut TestAppContext) {
    let screen = three_machines(cx);
    screen.click("atlas, Control plane, Online, No chats", cx);

    assert!(screen.sees("Connected to: orion, willow", cx));
    assert!(!screen.sees("Remove node", cx));
}

#[gpui_kit::test]
fn a_refused_removal_brings_the_node_back(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("willow, Worker, Online, No chats", cx);
    screen.click("Remove node", cx);
    screen.click("Remove willow", cx);
    let (_, answer) = screen.asked_one(cx);
    assert!(!screen.sees("willow, Worker, Online, No chats", cx));

    answer.send(refused("Another change came first")).unwrap();
    assert!(screen.sees("willow, Worker, Online, No chats", cx));
    assert!(screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn every_page_says_when_voting_has_stopped(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let banner = "Chats are paused and changes can't be saved. Bring orion back online.";
    assert!(!screen.sees(banner, cx));

    screen.runtime.machines[1].is_online = false;
    screen.runtime.machines[1].offline_since = Some(Timestamp(0));
    screen.read_again(cx);
    assert!(screen.sees(banner, cx));
    assert!(screen.sees("willow, Worker, Waiting for votes, No chats", cx));

    screen.click("Accounts", cx);
    assert!(screen.sees(banner, cx));
}

#[gpui_kit::test]
fn a_machine_is_let_in_once_its_pictures_match(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    assert!(screen.sees("runtime_server join", cx));
    assert!(screen.sees("7F3K-Q9TD", cx));

    screen.click("Control plane", cx);
    machine_joins(&screen, Some("cedar"));
    assert!(screen.sees("Dog", cx));
    screen.click("They match", cx);
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(
        command,
        Command::ConfirmMachine {
            machine: id("cedar"),
            name: "cedar".to_owned(),
            role: Role::ControlPlane,
        }
    );
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Dog", cx));
}

#[gpui_kit::test]
fn each_role_has_its_commands_and_a_relay_has_none(cx: &mut TestAppContext) {
    const INSTALL: &str = "curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh -s --";
    let arbiter = "runtime_arbiter --folder arbiter join && runtime_arbiter --folder arbiter run";
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    for (role, install, join) in [
        ("Worker", "join", "runtime_server join"),
        ("Control plane", "join", "runtime_server join"),
        ("Arbiter", "arbiter join", arbiter),
    ] {
        screen.click(role, cx);
        assert!(screen.sees(&format!("{INSTALL} {install}"), cx), "{role}");
        assert!(screen.sees(join, cx), "{role}");
        assert!(screen.sees("7F3K-Q9TD", cx), "{role}");
    }

    screen.click("Relay", cx);
    assert!(screen.sees("Address your nodes will use", cx));
    assert!(!screen.sees("Copy command to install", cx));
    assert!(!screen.sees("Copy command", cx));
}

#[gpui_kit::test]
fn a_phone_scans_the_code_or_gets_it_pasted(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    screen.click("Viewer", cx);
    assert!(screen.sees("QR code", cx));
    assert!(!screen.sees("Copy command", cx));

    screen.click("Copy the code instead", cx);
    let copied = cx.read_from_clipboard().and_then(|copied| copied.text());
    assert_eq!(copied.as_deref(), Some("7F3K-Q9TD"));

    machine_joins(&screen, Some("cedar"));
    screen.click("They match", cx);
    let (command, _) = screen.asked_one(cx);
    assert!(matches!(
        command,
        Command::ConfirmMachine {
            role: Role::Viewer,
            ..
        }
    ));
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_no_command_for_a_new_machine(cx: &mut TestAppContext) {
    for width in [360., 1280.] {
        let mut screen = three_machines(cx);
        screen.click("Add node", cx);
        invite(&mut screen, "7F3K-Q9TD", cx);
        screen.click("Arbiter", cx);
        cx.simulate_window_resize(screen.window, size(px(width), px(900.)));
        screen.act(cx, |window, _| {
            for label in [
                "Viewer",
                "Copy command to install",
                "Copy command",
                "Copy code",
                "Cancel",
            ] {
                let bounds = window.find_by_label(label).bounds();
                let fits = bounds.left() >= px(0.) && bounds.right() <= px(width);
                assert!(fits, "{width}, {label}: {bounds:?}");
            }
        });
    }
}

#[gpui_kit::test]
fn a_machine_without_a_name_is_given_one(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    machine_joins(&screen, None);

    screen.click("They match", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Enter a name for the machine", cx));
    screen.click("Name of the machine", cx);
    screen.write("cedar", cx);
    screen.click("They match", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::ConfirmMachine { name, .. } if name == "cedar"));

    answer.send(refused("cedar did not confirm")).unwrap();
    assert!(screen.sees("cedar did not confirm", cx));
}

#[gpui_kit::test]
fn a_machine_whose_pictures_differ_is_kept_out(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    machine_joins(&screen, Some("cedar"));

    screen.click("They don't match", cx);
    invite(&mut screen, "2MXP-44RA", cx);
    assert!(!screen.sees("Dog", cx));
    assert!(screen.sees("Someone may be in between. Try again with the new code", cx));
}

#[gpui_kit::test]
fn a_code_that_could_not_be_made_can_be_asked_for_again(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(refused("Voting has stopped")).unwrap();
    assert!(screen.sees("Voting has stopped", cx));

    screen.click("Get a new code", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    assert!(screen.sees("Copy command", cx));
}

#[gpui_kit::test]
fn a_relay_is_added_by_its_address(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("Add node", cx);
    invite(&mut screen, "7F3K-Q9TD", cx);
    screen.click("Relay", cx);
    screen.click("Add relay", cx);
    assert!(screen.sees(
        "Enter the address of the relay, such as relay.example.com",
        cx
    ));

    screen.click("Address your nodes will use", cx);
    screen.write("relay.example.com", cx);
    screen.press("enter", cx);
    assert!(screen.sees("This relay is already in the network", cx));

    screen.press("ctrl-a", cx);
    screen.write("second.example.com", cx);
    screen.press("enter", cx);
    let changes = screen.saved(cx);
    let saved: Relays = read(&changes, &relays_id());
    assert_eq!(saved, relays(&[RELAY, OTHER_RELAY]));
    assert!(screen.sees("second.example.com, Relay", cx));
}

#[gpui_kit::test]
fn relays_that_only_a_newer_version_can_read_are_not_replaced(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let newer = format!(r#"{{"addresses":["{RELAY}"],"use_public":true,"added_later":1}}"#);
    let newer = RawJson::parse(newer).unwrap();
    screen.runtime.settings.insert(relays_id(), newer);
    screen.read_again(cx);
    screen.click("Connection order", cx);
    screen.click("Use public relays", cx);
    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_relay_page_tells_its_place_and_removes_it(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    screen.click("relay.example.com, Relay, Online", cx);
    assert!(screen.sees("Position: 2, after direct", cx));

    screen.click("Remove relay", cx);
    screen.click("Remove relay.example.com", cx);
    let changes = screen.saved(cx);
    let saved: Relays = read(&changes, &relays_id());
    assert_eq!(saved, relays(&[]));
    assert!(screen.sees("Add node", cx));
}

#[gpui_kit::test]
fn the_connection_order_is_changed_and_saved_as_a_whole(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let (setting, value) = set(relays_id(), &relays(&[RELAY, OTHER_RELAY]));
    screen.runtime.settings.insert(setting, value.unwrap());
    screen.read_again(cx);

    screen.click("Connection order", cx);
    assert!(screen.sees("1, Direct", cx));
    screen.choose("More for second.example.com", "Move up", cx);
    assert!(screen.sees("2, second.example.com", cx));
    screen.click("Use public relays", cx);
    assert!(screen.asked(cx).is_empty());

    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let saved: Relays = read(&changes, &relays_id());
    let expected = Relays {
        use_public: false,
        ..relays(&[OTHER_RELAY, RELAY])
    };
    assert_eq!(saved, expected);
}

#[gpui_kit::test]
fn a_new_connection_order_does_not_undo_what_somebody_else_changed(cx: &mut TestAppContext) {
    const THIRD_RELAY: &str = "https://third.example.com";
    let mut screen = three_machines(cx);
    screen.change_elsewhere(relays_id(), &relays(&[RELAY, OTHER_RELAY]));
    screen.read_again(cx);
    screen.click("Connection order", cx);
    screen.click("Use public relays", cx);
    screen.change_elsewhere(relays_id(), &relays(&[OTHER_RELAY, THIRD_RELAY]));
    screen.read_again(cx);
    screen.click("Save", cx);
    screen.refuse_changed(cx);
    assert!(screen.sees(CHANGED_ELSEWHERE, cx));

    screen.click("Load the new values", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Use public relays", cx);
    screen.click("Save", cx);
    let saved: Relays = read(&screen.saved(cx), &relays_id());
    let expected = Relays {
        use_public: false,
        ..relays(&[OTHER_RELAY, THIRD_RELAY])
    };
    assert_eq!(saved, expected);
}

#[gpui_kit::test]
fn a_node_offline_for_a_day_says_so(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let now = std::time::SystemTime::now();
    let now = now.duration_since(std::time::UNIX_EPOCH).unwrap();
    let since = u64::try_from(now.as_millis()).unwrap() - DAY - DAY / 4;
    screen.runtime.machines[2].is_online = false;
    screen.runtime.machines[2].offline_since = Some(Timestamp(since));
    screen.read_again(cx);

    assert!(screen.sees("willow, Worker, Offline for 1 day, No chats", cx));
}

#[gpui_kit::test]
fn a_phone_whose_app_is_closed_is_in_the_background(cx: &mut TestAppContext) {
    let mut screen = three_machines(cx);
    let (_, phone) = joined("willow", Role::Viewer).remove(0);
    let willow = SettingId::Machine(id("willow"));
    screen.runtime.settings.insert(willow, phone.unwrap());
    screen.runtime.machines[2].is_online = false;
    screen.runtime.machines[2].is_resting = true;
    screen.runtime.machines[2].offline_since = Some(Timestamp(0));
    screen.read_again(cx);
    assert!(screen.sees("willow, Viewer, In the background", cx));

    screen.runtime.machines[2].is_resting = false;
    screen.runtime.machines[2].offline_since = None;
    screen.read_again(cx);
    assert!(screen.sees("willow, Viewer, Offline", cx));

    screen.runtime.machines[2].is_online = true;
    screen.read_again(cx);
    assert!(screen.sees("willow, Viewer, Online", cx));
}

#[test]
fn of_what_both_ends_tell_the_better_connection_counts() {
    let mut one = atlas_summary();
    let mut other = summary("willow");
    one.links = vec![
        link("willow", Some(RELAY), Some(5)),
        link("gone", None, None),
    ];
    other.links = vec![link("atlas", None, Some(20))];
    let found = connections(&[one.clone(), other.clone()]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].ends, [atlas(), id("willow")]);
    assert_eq!(
        (found[0].relay.as_deref(), found[0].took_ms),
        (None, Some(20))
    );

    other.is_online = false;
    assert!(connections(&[one, other]).is_empty());
}

#[test]
fn a_relay_is_dropped_in_the_place_of_another() {
    let mut order = vec!["a", "b", "c"];
    reorder(&mut order, 0, 2);
    assert_eq!(order, ["b", "c", "a"]);
    reorder(&mut order, 2, 0);
    assert_eq!(order, ["a", "b", "c"]);
    reorder(&mut order, 5, 0);
    assert_eq!(order, ["a", "b", "c"]);
}
