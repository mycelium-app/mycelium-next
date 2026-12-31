#![allow(clippy::unwrap_used)]

mod screen;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    Bounds, Pixels, TestAppContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Changes, set},
    window::{Page, Start},
};
use runtime_client::Update;
use runtime_protocol::{
    command::{Command, ErrorReason, FromServer, MachineSummary, Reply},
    id::{CommandSetId, GroupId, MachineId, PolicyId},
    settings::{
        CommandRule, CommandSet, Files, FolderUse, Group, GroupPolicy, Internet, Limit, Login,
        LoginSource, Machine, OtherSites, Policy, RequestRule, Role, Rule, Runner, SettingId,
        SiteRule, TokenLogin,
    },
};
use screen::{
    CHANGED_ELSEWHERE, Screen, atlas, atlas_summary, new_network, no_group, own_machine, read,
    refused, refused_for,
};

fn policy(name: &str) -> (PolicyId, Policy) {
    let policy = Policy {
        name: name.to_owned(),
        ..Policy::isolated()
    };
    (PolicyId::generate(), policy)
}

fn saved(id: PolicyId, policy: &Policy) -> Changes {
    vec![set(SettingId::Policy(id), policy)]
}

fn rule(runner: Runner, login: Option<Login>) -> CommandRule {
    CommandRule {
        program: None,
        run_by: BTreeSet::from([runner]),
        chat_folder: Some(FolderUse::Change),
        folders: BTreeMap::new(),
        sites: BTreeSet::new(),
        environment: BTreeSet::new(),
        login,
    }
}

/// `git`, which the agent runs, and `ssh`, which only `git` runs.
fn git_over_ssh() -> CommandSet {
    let mut ssh = rule(Runner::Command("git".to_owned()), Some(Login::KeyAgent));
    ssh.sites = BTreeSet::from(["git.example.com".to_owned()]);
    CommandSet {
        name: "Git over SSH".to_owned(),
        commands: BTreeMap::from([
            ("git".to_owned(), rule(Runner::Agent, None)),
            ("ssh".to_owned(), ssh),
        ]),
    }
}

/// The page of one policy.
fn open(id: PolicyId, policy: &Policy, more: Changes, cx: &mut TestAppContext) -> Screen {
    let settings = [new_network(), saved(id, policy), more].concat();
    let mut screen = Screen::open(Page::Policies, settings, cx);
    assert!(screen.asked(cx).is_empty());
    screen.click_link(&policy.name, cx);
    screen
}

/// Does what `runtime_app policies <PolicyId>` asks for.
fn start_at(id: PolicyId, screen: &Screen, cx: &mut TestAppContext) {
    let start = Start::from_arguments(&["policies".to_owned(), id.to_string()]).unwrap();
    let view = screen.view.clone();
    screen.act(cx, |window, cx| {
        view.update(cx, |view, cx| view.show(start, window, cx));
    });
}

/// The page of a policy called Standard that has these rules for commands.
fn with_rules(set_of: CommandSet, cx: &mut TestAppContext) -> (Screen, PolicyId, CommandSetId) {
    let (id, mut standard) = policy("Standard");
    let rules = CommandSetId::generate();
    standard.command_sets.insert(rules);
    let more = vec![set(SettingId::CommandSet(rules), &set_of)];
    let screen = open(id, &standard, more, cx);
    to_rules(&screen, cx);
    (screen, id, rules)
}

/// Scrolls to the command rules, at the end of the page.
fn to_rules(screen: &Screen, cx: &mut TestAppContext) {
    screen.scroll("policy", -2000., cx);
}

/// Moves with the keyboard to what has this label.
fn tab_to(screen: &Screen, label: &str, cx: &mut TestAppContext) {
    let is_there = |cx: &mut TestAppContext| {
        let focused = |window: &mut gpui_kit::Window, _: &mut gpui_kit::App| {
            window.find_by_label(label).focused()
        };
        screen.act(cx, focused) == Some(true)
    };
    for _ in 0..80 {
        if is_there(cx) {
            return;
        }

        screen.press("tab", cx);
    }

    panic!("the keyboard does not reach {label}");
}

fn place(screen: &Screen, label: &str, cx: &mut TestAppContext) -> Bounds<Pixels> {
    screen.act(cx, |window, _| window.find_by_label(label).bounds())
}

/// The button in the dialog of a command, and not the one on the page below.
fn click_in_command(screen: &Screen, label: &str, cx: &mut TestAppContext) {
    screen.act(cx, |window, cx| {
        let named = window.find_all_by_label(label).into_iter();
        let mut in_dialog = named.filter(|it| it.path().contains(&"command".into()));
        let place = in_dialog.next().unwrap().bounds().center();
        window.drag(place, place, cx);
    });
}

fn answer_login_check(screen: &mut Screen, found: bool, cx: &mut TestAppContext) -> Login {
    let (command, answer) = screen.asked_one(cx);
    let Command::CheckCommandLogin { machine, login } = command else {
        panic!("not about a login: {command:?}");
    };
    assert_eq!(machine, atlas());
    let reply = if found {
        Ok(Reply::Done)
    } else {
        refused_for(ErrorReason::Unavailable, "Sign in with the command first")
    };
    answer.send(reply).unwrap();
    cx.run_until_parked();
    login
}

#[gpui_kit::test]
fn the_policy_that_comes_with_runtime_is_shown_and_cannot_be_changed(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Policies, new_network(), cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Isolated", cx));
    assert!(screen.sees("Other commands reach: No sites", cx));
    assert!(!screen.sees("Internet: Off", cx));
    assert!(!screen.sees("Add rules", cx));
    assert!(!screen.sees("More for Isolated", cx));
}

#[gpui_kit::test]
fn every_policy_warns_that_a_claude_login_can_be_read(cx: &mut TestAppContext) {
    let warning = "Commands in a chat can read the login of a Claude account.";
    let (id, standard) = policy("Standard");
    let screen = open(id, &standard, Vec::new(), cx);
    assert!(screen.sees(warning, cx));
    screen.click_link("Isolated", cx);
    assert!(screen.sees(warning, cx));
}

#[gpui_kit::test]
fn a_new_policy_starts_as_the_one_that_comes_with_runtime(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Policies, new_network(), cx);
    screen.asked(cx);
    screen.click("New policy", cx);
    screen.write("Work", cx);
    screen.press("enter", cx);
    assert!(screen.sees("More for Work", cx));

    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &changes[0].0);
    let expected = Policy {
        name: "Work".to_owned(),
        ..Policy::isolated()
    };
    assert_eq!(policy, expected);
}

#[gpui_kit::test]
fn a_limit_shows_its_new_value_until_runtime_refuses_it(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Files it can see: Chat's folder only", cx);
    screen.click("Whole machine", cx);
    assert!(screen.sees("Files it can see: Whole machine", cx));

    let (command, answer) = screen.asked_one(cx);
    let Command::ChangeSettings { changes, .. } = command else {
        panic!("not a change: {command:?}");
    };
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    assert_eq!(policy.limits.files.value, Files::WholeMachine);
    answer.send(refused("Another machine changed it")).unwrap();
    cx.run_until_parked();
    assert!(screen.sees("Files it can see: Chat's folder only", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    assert_eq!(policy.limits.files.value, Files::WholeMachine);
}

#[gpui_kit::test]
fn a_chat_may_be_given_other_values_to_choose_from(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Chats can choose: Internet: Fixed", cx);
    screen.click("Listed sites or off", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    assert_eq!(policy.limits.internet.choices, [Internet::Listed]);

    screen.click("Internet: Off", cx);
    screen.click("Listed sites", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let expected = Limit {
        value: Internet::Listed,
        choices: vec![Internet::Off],
    };
    assert_eq!(policy.limits.internet, expected);
    assert!(screen.sees("Chats can choose: Internet: Listed sites or off", cx));
}

#[gpui_kit::test]
fn a_chat_may_only_lower_a_maximum(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.scroll("policy", -100., cx);
    screen.click("Memory: 8 GB", cx);
    screen.click("4 GB", cx);
    screen.saved(cx);
    screen.click("Chats can choose: Memory: Fixed", cx);
    screen.click("Up to 4 GB", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let memory = policy.limits.memory_megabytes;
    assert_eq!(memory.value, Some(4096));
    assert_eq!(memory.choices, [Some(1024), Some(2048)]);

    screen.click("Memory: 4 GB", cx);
    screen.click("2 GB", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    assert_eq!(policy.limits.memory_megabytes.choices, [Some(1024)]);
}

#[gpui_kit::test]
fn listed_sites_are_edited_together_with_the_rule_for_other_sites(cx: &mut TestAppContext) {
    let (id, mut standard) = policy("Standard");
    standard.limits.internet.value = Internet::Listed;
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Edit listed sites", cx);
    screen.click("Site", cx);
    screen.write("https://example.com/", cx);
    screen.click("Save", cx);
    assert!(screen.sees("Enter a site like example.com or *.example.com", cx));

    screen.press("ctrl-a", cx);
    screen.write("*.example.com", cx);
    screen.click("Access to *.example.com: Always allow", cx);
    screen.click("Read only", cx);
    screen.click("Access to other sites: Deny", cx);
    screen.click("Ask", cx);
    screen.click("Save", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let sites = BTreeMap::from([("*.example.com".to_owned(), SiteRule::ReadOnly)]);
    assert_eq!(policy.sites, sites);
    assert_eq!(policy.other_sites, OtherSites::Ask);
}

#[gpui_kit::test]
fn an_extra_folder_needs_its_full_path(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.write("notes", cx);
    screen.click("Save", cx);
    assert!(screen.sees("Enter the full path, starting with / or ~/", cx));

    screen.press("ctrl-a", cx);
    screen.write("/srv/notes", cx);
    screen.click("Save", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let folders = BTreeMap::from([("/srv/notes".to_owned(), FolderUse::Read)]);
    assert_eq!(policy.limits.extra_folders.value, folders);
}

#[gpui_kit::test]
fn a_form_that_is_saved_twice_in_a_row_changes_one_thing(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.write("/srv/notes", cx);
    screen.act(cx, |window, cx| {
        let save = window.find_by_label("Save").bounds().center();
        window.drag(save, save, cx);
        window.drag(save, save, cx);
    });
    screen.saved(cx);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn the_home_folder_is_known_while_there_is_one_machine(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.write("~/notes", cx);
    screen.click("Save", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let home = std::env::home_dir().unwrap();
    let notes = home.join("notes").to_str().unwrap().to_owned();
    let folders = BTreeMap::from([(notes, FolderUse::Read)]);
    assert_eq!(policy.limits.extra_folders.value, folders);

    let mut orion = atlas_summary();
    orion.machine = MachineId::new("orion-id");
    orion.is_this_machine = false;
    screen.runtime.machines.push(orion);
    screen.tell(Update::Message(FromServer::NetworkChanged));
    screen.asked(cx);
    screen.click("Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.press("ctrl-a", cx);
    screen.write("~/notes", cx);
    screen.click("Save", cx);
    assert!(screen.sees("Enter the full path, starting with /", cx));
}

#[gpui_kit::test]
fn the_folders_of_another_policy_are_its_own(cx: &mut TestAppContext) {
    let (first, mut work) = policy("Work");
    let folders = BTreeMap::from([("/srv/work".to_owned(), FolderUse::Read)]);
    work.limits.extra_folders.value = folders;
    let (second, mut home) = policy("Home");
    let folders = BTreeMap::from([("/srv/home".to_owned(), FolderUse::Change)]);
    home.limits.extra_folders.value = folders;
    let screen = open(first, &work, saved(second, &home), cx);
    screen.click("Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.write("/srv/other", cx);
    screen.click("Cancel", cx);

    screen.click_link("Home", cx);
    screen.click("Edit extra folders", cx);
    assert!(screen.sees("Access to /srv/home: Change", cx));
    assert!(!screen.sees("Access to /srv/work: Read", cx));
}

#[gpui_kit::test]
fn a_command_that_only_another_one_runs_is_drawn_after_it(cx: &mut TestAppContext) {
    let (screen, _, _) = with_rules(git_over_ssh(), cx);
    let agent = place(&screen, "The agent", cx);
    let git = place(&screen, "git, No login, run by the agent", cx);
    let ssh = place(&screen, "ssh, Its own key, run by git", cx);
    let site = place(&screen, "ssh reaches git.example.com, Connect", cx);
    assert!(agent.right() < git.left());
    assert!(git.right() < ssh.left());
    assert!(ssh.right() < site.left());
    assert_eq!(git.top(), ssh.top());
    assert_eq!(ssh.top(), site.top());
}

#[gpui_kit::test]
fn a_policy_fits_the_smallest_window(cx: &mut TestAppContext) {
    let (id, mut standard) = policy("Standard");
    standard.limits.files.value = Files::ReadOnlyOutsideFolder;
    let rules = CommandSetId::generate();
    standard.command_sets.insert(rules);
    let more = vec![set(SettingId::CommandSet(rules), &git_over_ssh())];
    let screen = open(id, &standard, more, cx);
    let files = "Files it can see: Read only outside the chat's folder";
    let one_line = place(&screen, "Changing files: On", cx).size.height;

    cx.simulate_window_resize(screen.window, size(px(760.), px(1090.)));
    let right = px(760. - 20.);
    let files = place(&screen, files, cx);
    assert!(files.right() < right, "{files:?}");
    assert!(
        files.size.height > one_line,
        "the choice goes on in a second line"
    );
    let choices = place(&screen, "Chats can choose: Processes: Fixed", cx);
    assert!(choices.right() <= right, "{choices:?}");
    let site = place(&screen, "ssh reaches git.example.com, Connect", cx);
    assert!(site.right() <= right, "{site:?}");
    assert!(place(&screen, "Accounts", cx).size.width <= px(48.));

    screen.click("Accounts", cx);
    assert!(screen.sees("Add account", cx));
}

#[gpui_kit::test]
fn a_command_box_opens_from_the_keyboard(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_rules(git_over_ssh(), cx);
    screen.click("ssh, Its own key, run by git", cx);
    answer_login_check(&mut screen, true, cx);
    screen.click("Cancel", cx);
    tab_to(&screen, "Add rules", cx);
    screen.press("tab", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Login: No login", cx));
}

#[gpui_kit::test]
fn rules_for_a_tool_are_added_once_they_were_looked_at(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("GitHub", cx);
    let login = answer_login_check(&mut screen, false, cx);
    let Login::Token(login) = login else {
        panic!("not a token");
    };
    let source = ["gh", "auth", "token"].map(str::to_owned);
    assert_eq!(login.source, LoginSource::Command(source.into()));
    assert!(screen.sees("atlas: not signed in", cx));

    screen.click("Everything else: Deny", cx);
    screen.click("Ask", cx);
    screen.click("Save", cx);
    let label = "gh reaches api.github.com, Read, ask before anything else";
    assert!(screen.sees(label, cx));

    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    let added = *policy.command_sets.first().unwrap();
    let added: CommandSet = read(&changes, &SettingId::CommandSet(added));
    assert_eq!(added.name, "GitHub");
    let Some(Login::Token(login)) = &added.commands["gh"].login else {
        panic!("no token");
    };
    assert_eq!(login.other_requests, Rule::Ask);
    assert_eq!(login.address, "https://api.github.com");
}

#[gpui_kit::test]
fn rules_of_another_policy_are_used_as_they_are(cx: &mut TestAppContext) {
    let rules = CommandSetId::generate();
    let (other, mut work) = policy("Work");
    work.command_sets.insert(rules);
    let shared = vec![set(SettingId::CommandSet(rules), &git_over_ssh())];
    let more = [saved(other, &work), shared].concat();
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, more, cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("Git over SSH", cx);
    assert!(screen.sees("ssh, Its own key, run by git", cx));
    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 1);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    assert_eq!(policy.command_sets, BTreeSet::from([rules]));
}

#[gpui_kit::test]
fn two_sets_for_one_command_are_explained(cx: &mut TestAppContext) {
    let (first, second) = (CommandSetId::generate(), CommandSetId::generate());
    let containers = CommandSet {
        name: "Containers".to_owned(),
        commands: BTreeMap::from([
            ("podman".to_owned(), rule(Runner::Agent, None)),
            ("ssh".to_owned(), rule(Runner::Agent, None)),
        ]),
    };
    let (other, mut work) = policy("Work");
    work.command_sets.insert(second);
    let (id, mut standard) = policy("Standard");
    standard.command_sets.insert(first);
    let sets = vec![
        set(SettingId::CommandSet(first), &git_over_ssh()),
        set(SettingId::CommandSet(second), &containers),
    ];
    let more = [saved(other, &work), sets].concat();
    let mut screen = open(id, &standard, more, cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("Containers", cx);
    let text = "It has rules for ssh, and so does Git over SSH in this policy. Remove ssh from one of them.";
    assert!(screen.sees(text, cx));
    assert!(screen.asked(cx).is_empty());

    screen.click("Edit Containers", cx);
    screen.click("Delete the rules for ssh", cx);
    screen.click("Delete", cx);
    let changes = screen.saved(cx);
    let left: CommandSet = read(&changes, &SettingId::CommandSet(second));
    assert_eq!(left.commands.keys().collect::<Vec<_>>(), ["podman"]);

    screen.click("Add rules", cx);
    screen.click("Containers", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    assert_eq!(policy.command_sets, BTreeSet::from([first, second]));
}

#[gpui_kit::test]
fn no_command_is_left_running_one_that_was_deleted(cx: &mut TestAppContext) {
    let (mut screen, _, rules) = with_rules(git_over_ssh(), cx);
    screen.click("git, No login, run by the agent", cx);
    screen.click("Delete the rules for git", cx);
    screen.click("Delete", cx);
    assert!(screen.sees("ssh, Nobody can run it", cx));
    let left: CommandSet = read(&screen.saved(cx), &SettingId::CommandSet(rules));
    assert!(left.commands["ssh"].run_by.is_empty());
}

#[gpui_kit::test]
fn a_command_of_ones_own_is_named_and_then_edited(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("Your own command", cx);
    screen.write("/usr/bin/rsync", cx);
    screen.press("enter", cx);
    let error = "Enter the name of one program, without its folder or options";
    assert!(screen.sees(error, cx));

    screen.press("ctrl-a", cx);
    screen.write("rsync", cx);
    screen.press("enter", cx);
    screen.click("Sites it can reach", cx);
    screen.write("example.com, backup.example.com", cx);
    click_in_command(&screen, "Files it can see: Chat's folder only", cx);
    screen.click("Chat's folder, read only", cx);
    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    let added = *policy.command_sets.first().unwrap();
    let added: CommandSet = read(&changes, &SettingId::CommandSet(added));
    let rsync = &added.commands["rsync"];
    let sites = ["example.com", "backup.example.com"].map(str::to_owned);
    assert_eq!(rsync.sites, BTreeSet::from(sites));
    assert_eq!(rsync.chat_folder, Some(FolderUse::Read));
    assert_eq!(rsync.run_by, BTreeSet::from([Runner::Agent]));
}

#[gpui_kit::test]
fn what_a_login_is_used_for_is_changed(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("Terraform", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::CheckCommandLogin { .. }));
    let refused = refused_for(ErrorReason::Internal, "The login could not be checked");
    answer.send(refused).unwrap();
    cx.run_until_parked();
    assert!(screen.sees("atlas: not checked", cx));

    screen.click("Sent only to", cx);
    screen.press("ctrl-a", cx);
    screen.write("*.example.com", cx);
    screen.click("Add", cx);
    screen.click("Save", cx);
    let error = "Enter the name of one site, like api.example.com";
    assert!(screen.sees(error, cx));
    assert!(screen.sees("Enter an address like example/site, or Everything", cx));
    assert!(screen.sees("Address 1", cx));
    assert!(screen.sees("Address 2", cx));

    screen.click("Sent only to", cx);
    screen.press("ctrl-a", cx);
    screen.write("terraform.example.com", cx);
    screen.click("Remove Read Everything", cx);
    screen.click("Address", cx);
    screen.write("api/runs", cx);
    screen.click("Action on api/runs: Read", cx);
    screen.click("Post", cx);
    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    let added = *policy.command_sets.first().unwrap();
    let added: CommandSet = read(&changes, &SettingId::CommandSet(added));
    let Some(Login::Token(login)) = &added.commands["terraform"].login else {
        panic!("no token");
    };
    let request = RequestRule {
        method: "POST".to_owned(),
        path: "/api/runs".to_owned(),
        rule: Rule::Ask,
    };
    assert_eq!(login.address, "https://terraform.example.com");
    assert_eq!(login.requests, [request]);
}

#[gpui_kit::test]
fn every_field_of_a_shared_command_is_changed(cx: &mut TestAppContext) {
    let (id, mut standard) = policy("Standard");
    let (other, mut careful) = policy("Careful");
    let rules = CommandSetId::generate();
    standard.command_sets.insert(rules);
    careful.command_sets.insert(rules);
    let more = [
        vec![set(SettingId::CommandSet(rules), &git_over_ssh())],
        saved(other, &careful),
    ];
    let mut screen = open(id, &standard, more.concat(), cx);
    to_rules(&screen, cx);
    screen.click("git, No login, run by the agent", cx);
    let shared = "These rules are shared. Saving also changes the policy Careful.";
    assert!(screen.sees(shared, cx));

    screen.click("Program", cx);
    screen.write("git", cx);
    screen.click("Save", cx);
    let error = "Enter the full path of the program, like /usr/bin/git";
    assert!(screen.sees(error, cx));
    screen.click("Program", cx);
    screen.press("ctrl-a", cx);
    screen.write("/opt/example/git", cx);

    screen.scroll("command", -2000., cx);
    click_in_command(&screen, "Edit extra folders", cx);
    screen.click("Folder", cx);
    screen.write("/srv/shared", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Extra folders: 1 folder", cx));

    click_in_command(&screen, "Edit environment variables", cx);
    screen.click("Variable", cx);
    screen.write("EXAMPLE REGION", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Enter only the name, like EXAMPLE_REGION", cx));
    screen.press("ctrl-a", cx);
    screen.write("EXAMPLE_REGION", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Environment variables: 1 variable", cx));
    assert!(screen.asked(cx).is_empty(), "nothing is saved before Save");

    screen.click("Save", cx);
    let changed: CommandSet = read(&screen.saved(cx), &SettingId::CommandSet(rules));
    let git = &changed.commands["git"];
    assert_eq!(git.program.as_deref(), Some("/opt/example/git"));
    let folders = BTreeMap::from([("/srv/shared".to_owned(), FolderUse::Read)]);
    assert_eq!(git.folders, folders);
    let variables = BTreeSet::from(["EXAMPLE_REGION".to_owned()]);
    assert_eq!(git.environment, variables);
}

#[gpui_kit::test]
fn a_machine_without_the_login_shows_how_to_sign_in(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("GitHub", cx);
    answer_login_check(&mut screen, false, cx);
    assert!(screen.sees("atlas: not signed in", cx));
    assert!(screen.sees("gh auth login", cx));
    assert!(screen.sees("Copy the command to run on atlas", cx));

    screen.click("Sent only to", cx);
    screen.press("ctrl-a", cx);
    screen.write("github.example.com", cx);
    assert!(screen.sees("gh auth login --hostname github.example.com", cx));
    screen.click("Cancel", cx);

    screen.click("Add rules", cx);
    screen.click("Terraform", cx);
    answer_login_check(&mut screen, false, cx);
    assert!(screen.sees("Sign in with the command first", cx));
}

#[gpui_kit::test]
fn every_machine_that_is_online_is_asked_for_the_login(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    let machine = |name: &str, is_online: bool| MachineSummary {
        machine: MachineId::new(format!("{name}-id")),
        name: name.to_owned(),
        is_this_machine: false,
        is_online,
        ..atlas_summary()
    };
    let others = [
        machine("orion", true),
        machine("birch", true),
        machine("willow", false),
    ];
    screen.runtime.machines.extend(others);
    screen.read_again(cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("GitHub", cx);

    let asked = screen.asked(cx);
    assert_eq!(asked.len(), 3, "{asked:?}");
    for (command, answer) in asked {
        let Command::CheckCommandLogin { machine, .. } = command else {
            panic!("not about a login: {command:?}");
        };
        let reply = if machine == atlas() {
            Ok(Reply::Done)
        } else if machine == MachineId::new("orion-id") {
            refused_for(ErrorReason::Unavailable, "Sign in with the command first")
        } else {
            refused_for(ErrorReason::Internal, "birch did not answer")
        };
        answer.send(reply).unwrap();
    }

    assert!(screen.sees("atlas: signed in", cx));
    assert!(screen.sees("orion: not signed in", cx));
    assert!(screen.sees("birch: not checked", cx));
    assert!(screen.sees("willow: not checked", cx));
    assert!(screen.sees("Copy the command to run on orion", cx));
}

#[gpui_kit::test]
fn typed_sites_stay_in_sight_when_the_login_changes(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let mut screen = open(id, &standard, Vec::new(), cx);
    to_rules(&screen, cx);
    screen.click("Add rules", cx);
    screen.click("GitHub", cx);
    screen.asked(cx);
    assert!(!screen.sees("Sites it can reach", cx));

    screen.choose("Login: gh's own login", "SSH keys", cx);
    screen.click("Sites it can reach", cx);
    screen.write("not a site/", cx);
    screen.choose("Login: SSH keys", "gh's own login", cx);
    screen.asked(cx);
    screen.click("Sites it can reach", cx);
    screen.press("ctrl-a", cx);
    screen.write("example.com", cx);
    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let policy: Policy = read(&changes, &SettingId::Policy(id));
    let added = *policy.command_sets.first().unwrap();
    let added: CommandSet = read(&changes, &SettingId::CommandSet(added));
    let sites = BTreeSet::from(["example.com".to_owned()]);
    assert_eq!(added.commands["gh"].sites, sites);
}

#[gpui_kit::test]
fn a_rule_for_some_addresses_is_not_shown_as_one_for_all(cx: &mut TestAppContext) {
    let request = |method: &str, path: &str, rule: Rule| RequestRule {
        method: method.to_owned(),
        path: path.to_owned(),
        rule,
    };
    let login = TokenLogin {
        source: LoginSource::Variable("TOKEN".to_owned()),
        variable: "TOKEN".to_owned(),
        address: "https://api.example.com".to_owned(),
        header: "Authorization".to_owned(),
        format: "Bearer {}".to_owned(),
        requests: vec![
            request("DELETE", "/logs", Rule::Deny),
            request("POST", "/runs", Rule::Ask),
        ],
        other_requests: Rule::Allow,
    };
    let tool = rule(Runner::Agent, Some(Login::Token(login)));
    let set_of = CommandSet {
        name: "Tool".to_owned(),
        commands: BTreeMap::from([("tool".to_owned(), tool)]),
    };
    let (screen, _, _) = with_rules(set_of, cx);
    let label = "tool reaches api.example.com, Refuse some deleting, ask before some posting, everything else";
    assert!(screen.sees(label, cx));
}

#[gpui_kit::test]
fn a_policy_is_deleted_only_when_no_group_uses_it(cx: &mut TestAppContext) {
    let (id, mut standard) = policy("Standard");
    let rules = CommandSetId::generate();
    standard.command_sets.insert(rules);
    let mut personal = Group {
        name: "Personal".to_owned(),
        folder_policy: GroupPolicy::Policy(id),
        ..no_group()
    };
    let group = SettingId::Group(Some(GroupId::generate()));
    let more = vec![
        set(SettingId::CommandSet(rules), &git_over_ssh()),
        set(group.clone(), &personal),
    ];
    let mut screen = open(id, &standard, more, cx);
    screen.click("More for Standard", cx);
    screen.click("Delete", cx);
    assert!(screen.sees("Standard can't be deleted yet", cx));
    assert!(screen.is_described("Choose another policy for Personal first.", cx));
    assert!(!screen.sees("Delete", cx));
    screen.click("Close", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("More for Standard", cx));

    personal.folder_policy = GroupPolicy::None;
    personal.throwaway_policy = GroupPolicy::Policy(id);
    let (used, value) = set(group.clone(), &personal);
    screen.runtime.settings.insert(used, value.unwrap());
    screen.read_again(cx);
    screen.click("More for Standard", cx);
    screen.click("Delete", cx);
    assert!(screen.is_described("Choose another policy for Personal first.", cx));
    screen.click("Close", cx);

    personal.throwaway_policy = GroupPolicy::Isolated;
    let (group, value) = set(group, &personal);
    screen.runtime.settings.insert(group, value.unwrap());
    screen.read_again(cx);
    screen.click("More for Standard", cx);
    screen.click("Delete", cx);
    assert!(screen.is_described("This cannot be undone.", cx));
    screen.click("Delete", cx);
    let changes = screen.saved(cx);
    let deleted = vec![
        (SettingId::Policy(id), None),
        (SettingId::CommandSet(rules), None),
    ];
    assert_eq!(changes, deleted);
    assert!(!screen.sees("More for Standard", cx));
}

#[gpui_kit::test]
fn a_dialog_from_a_menu_gives_the_keyboard_back_to_what_opened_the_menu(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let screen = open(id, &standard, Vec::new(), cx);
    let is_back = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            window.find_by_label("More for Standard").focused()
        })
    };

    tab_to(&screen, "More for Standard", cx);
    screen.press("enter", cx);
    screen.click("Delete", cx);
    assert!(screen.is_described("This cannot be undone.", cx));
    screen.press("escape", cx);
    assert_eq!(is_back(&screen, cx), Some(true));

    screen.press("enter", cx);
    screen.click("Rename", cx);
    assert!(screen.act(cx, |window, cx| window.has_active_dialog(cx)));
    screen.click("Cancel", cx);
    assert_eq!(is_back(&screen, cx), Some(true));
}

#[gpui_kit::test]
fn chats_with_and_without_a_folder_are_offered_the_same_policies(cx: &mut TestAppContext) {
    let (id, standard) = policy("Standard");
    let settings = [new_network(), saved(id, &standard)].concat();
    let screen = Screen::open(Page::Groups, settings, cx);
    for list in [
        "Chats with a folder: None",
        "Chats without a folder: Isolated",
    ] {
        screen.click(list, cx);
        let offered = ["Isolated", "None", "Standard"].map(|name| place(&screen, name, cx).top());
        assert!(offered.is_sorted(), "{list}: {offered:?}");
        screen.press("escape", cx);
        assert!(!screen.sees("Standard", cx));
    }
}

#[gpui_kit::test]
fn chats_with_a_folder_are_isolated_from_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Groups, new_network(), cx);
    tab_to(&screen, "Chats with a folder: None", cx);
    for key in ["enter", "down", "enter"] {
        screen.press(key, cx);
    }

    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(None));
    assert_eq!(group.folder_policy, GroupPolicy::Isolated);
    assert_eq!(group.throwaway_policy, GroupPolicy::Isolated);
    assert!(screen.sees("Chats with a folder: Isolated", cx));

    screen.choose("Chats with a folder: Isolated", "None", cx);
    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(None));
    assert_eq!(group.folder_policy, GroupPolicy::None);
}

#[gpui_kit::test]
fn a_machine_that_cannot_change_settings_only_shows_them(cx: &mut TestAppContext) {
    let machine = Machine {
        name: "atlas".to_owned(),
        role: Role::Worker,
        can_change_settings: false,
        vnc: false,
    };
    let (own, _) = own_machine();
    let (id, standard) = policy("Standard");
    let more = vec![set(own, &machine)];
    assert_eq!(more[0].0, SettingId::Machine(atlas()));
    let screen = open(id, &standard, more, cx);
    assert!(!screen.sees("New policy", cx));
    assert!(!screen.sees("Add rules", cx));
    assert!(!screen.sees("Internet: Off", cx));
    assert!(!screen.sees("More for Standard", cx));
}

#[gpui_kit::test]
fn an_edited_list_does_not_undo_what_somebody_else_changed(cx: &mut TestAppContext) {
    let (id, mut standard) = policy("Standard");
    standard.limits.internet.value = Internet::Listed;
    let site = |name: &str| (name.to_owned(), SiteRule::ReadOnly);
    standard.sites = BTreeMap::from([site("old.example.com"), site("kept.example.com")]);
    let mut screen = open(id, &standard, Vec::new(), cx);
    screen.click("Edit listed sites", cx);
    screen.click("Remove old.example.com", cx);

    let mut changed = standard.clone();
    changed.sites.extend([site("new.example.com")]);
    changed.other_sites = OtherSites::Ask;
    screen.change_elsewhere(SettingId::Policy(id), &changed);
    screen.read_again(cx);
    screen.click("Save", cx);
    screen.refuse_changed(cx);
    assert!(screen.sees(CHANGED_ELSEWHERE, cx));
    assert!(!screen.sees("Remove old.example.com", cx));

    screen.click("Load the new values", cx);
    screen.click("Remove old.example.com", cx);
    screen.click("Save", cx);
    let policy: Policy = read(&screen.saved(cx), &SettingId::Policy(id));
    let sites = BTreeMap::from([site("kept.example.com"), site("new.example.com")]);
    assert_eq!(policy.sites, sites);
    assert_eq!(policy.other_sites, OtherSites::Ask);
}

#[gpui_kit::test]
fn a_command_that_somebody_else_changed_is_shown_again_before_it_is_saved(cx: &mut TestAppContext) {
    let (mut screen, _, rules) = with_rules(git_over_ssh(), cx);
    screen.scroll("policy", 2000., cx);
    screen.scroll("policy", -100., cx);
    screen.click("Memory: 8 GB", cx);
    screen.click("4 GB", cx);
    let _waiting = screen.asked_one(cx);
    to_rules(&screen, cx);
    screen.click("git, No login, run by the agent", cx);

    let mut changed = git_over_ssh();
    let git = changed.commands.get_mut("git").unwrap();
    git.chat_folder = Some(FolderUse::Read);
    let (setting, value) = set(SettingId::CommandSet(rules), &changed);
    screen.runtime.settings.insert(setting, value.unwrap());
    screen.read_again(cx);
    screen.click("Save", cx);

    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Load the new values", cx));
}

#[gpui_kit::test]
fn a_policy_that_another_app_asks_for_opens_in_the_open_window(cx: &mut TestAppContext) {
    let (standard, of_standard) = policy("Standard");
    let (strict, of_strict) = policy("Strict");
    let policies = [saved(standard, &of_standard), saved(strict, &of_strict)].concat();
    let settings = [new_network(), policies].concat();
    let screen = Screen::open(Page::Accounts, settings, cx);

    start_at(strict, &screen, cx);
    assert!(screen.sees("More for Strict", cx));
    start_at(standard, &screen, cx);
    assert!(screen.sees("More for Standard", cx));
    assert!(!screen.sees("More for Strict", cx));
}

#[gpui_kit::test]
fn a_policy_that_another_app_asks_for_replaces_an_open_dialog(cx: &mut TestAppContext) {
    let (strict, of_strict) = policy("Strict");
    let settings = [new_network(), saved(strict, &of_strict)].concat();
    let screen = Screen::open(Page::Policies, settings, cx);
    screen.click("New policy", cx);
    assert!(screen.act(cx, |window, cx| window.has_active_dialog(cx)));

    start_at(strict, &screen, cx);
    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
    assert!(screen.sees("More for Strict", cx));
}

#[gpui_kit::test]
fn a_policy_that_another_app_asks_for_opens_once_it_is_known(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Network, Vec::new(), cx);
    let (strict, of_strict) = policy("Strict");
    start_at(strict, &screen, cx);

    let settings = [new_network(), saved(strict, &of_strict)].concat();
    let settings = settings.into_iter();
    screen.runtime.settings = settings.filter_map(|(id, it)| Some((id, it?))).collect();
    screen.runtime.machines = vec![atlas_summary()];
    screen.read_again(cx);
    assert!(screen.sees("More for Strict", cx));
    assert!(!screen.sees("The policy you opened was deleted", cx));
}

#[gpui_kit::test]
fn a_deleted_policy_that_another_app_asks_for_is_said_to_be_deleted(cx: &mut TestAppContext) {
    let (standard, of_standard) = policy("Standard");
    let settings = [new_network(), saved(standard, &of_standard)].concat();
    let screen = Screen::open(Page::Accounts, settings, cx);

    start_at(PolicyId::generate(), &screen, cx);
    assert!(screen.sees("The policy you opened was deleted", cx));
    screen.click_link("Standard", cx);
    assert!(screen.sees("More for Standard", cx));
    assert!(!screen.sees("The policy you opened was deleted", cx));
}

#[test]
fn something_else_than_the_id_of_a_policy_is_refused() {
    let arguments = ["policies".to_owned(), "Strict".to_owned()];
    let error = Start::from_arguments(&arguments).unwrap_err();
    assert!(error.to_string().contains("Give an ID after policies"));
}

#[test]
fn all_policies_open_without_an_id() {
    let start = Start::from_arguments(&["policies".to_owned()]).unwrap();
    assert_eq!(start, Start::Page(Page::Policies));
}
