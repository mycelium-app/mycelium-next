//! The policies: what the chats that use one may do.

use std::{collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariant},
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};
use runtime_protocol::{
    id::PolicyId,
    settings::{
        Environment, Files, FolderUse, GroupPolicy, Internet, Limit, Limits, OtherSites, Policy,
        SettingId, SiteRule,
    },
};

use ui_appearance::{filled_button, icon_button, list_entry, palette, pick, select};

use crate::{
    accounts::{NameForm, Renamed},
    add_rules::AddRules,
    command_form::CommandForm,
    command_rules::{Shape, command_rules},
    entries_form::{Edits, EntriesForm, Keep, Rest, Words},
    icons::{self, icon},
    network::{Network, changing, set, without_policy},
    origin::Origin,
    theme,
    widgets::{
        after_menu, all_of, banner, caution, confirm_delete, header, list_of, list_width, more,
        row, section_title, whole,
    },
    window::side_width,
};

const SITES: Words<SiteRule> = Words {
    title: "Listed sites",
    entry: "Site",
    add: "Add site",
    missing: "a new site",
    options: &[
        ("Always allow", SiteRule::Allow),
        ("Read only", SiteRule::ReadOnly),
        ("Deny", SiteRule::Deny),
    ],
    check: check_site,
};

const FOLDERS: Words<FolderUse> = Words {
    title: "Extra folders",
    entry: "Folder",
    add: "Add folder",
    missing: "a new folder",
    options: &[("Read", FolderUse::Read), ("Change", FolderUse::Change)],
    check: |folder| (!folder.starts_with('/')).then_some("Enter the full path, starting with /"),
};

/// For a network of one machine, where everybody's home folder is this one's.
const FOLDERS_HERE: Words<FolderUse> = Words {
    check: |folder| {
        let is_whole = folder.starts_with('/') || folder.starts_with("~/");
        (!is_whole).then_some("Enter the full path, starting with / or ~/")
    },
    ..FOLDERS
};

const GIGABYTE: u64 = 1024;
const MEMORY: [u64; 7] = [1, 2, 4, 8, 16, 32, 64];
const PROCESSES: [u32; 5] = [100, 200, 500, 1000, 2000];

pub fn check_site(site: &str) -> Option<&'static str> {
    let name = site.strip_prefix("*.").unwrap_or(site);
    let may_hold = |letter: char| {
        letter.is_ascii_lowercase() || letter.is_ascii_digit() || matches!(letter, '-' | '.' | '_')
    };
    let is_site = !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.chars().all(may_hold);
    (!is_site).then_some("Enter a site like example.com or *.example.com")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// The one that comes with Runtime.
    Isolated,
    Own(PolicyId),
}

pub struct PoliciesPage {
    network: Entity<Network>,
    shown: Shown,
    /// Shown as soon as it is known, unless something else is chosen first.
    wanted: Option<PolicyId>,
}

/// A limit and the policy it belongs to. `None` if it cannot be changed.
type Editable = Option<PolicyId>;

impl PoliciesPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            shown: Shown::Isolated,
            wanted: None,
        }
    }

    /// Goes to one policy, or stays at the one that is shown.
    pub fn show(&mut self, policy: Option<PolicyId>, cx: &mut Context<Self>) {
        self.wanted = policy;
        if policy.is_some() {
            self.shown = Shown::Isolated;
        }

        cx.notify();
    }

    fn add_policy(&self, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity();
        let done = move |name: String, _: &mut Window, cx: &mut App| {
            page.update(cx, |page, cx| {
                let id = PolicyId::generate();
                let policy = Policy {
                    name,
                    ..Policy::isolated()
                };
                page.shown = Shown::Own(id);
                page.wanted = None;
                page.network.update(cx, |network, cx| {
                    let added = set(SettingId::Policy(id), &policy);
                    network.save(move |_| Some(vec![added.clone()]), cx);
                });
                cx.notify();
            });
        };
        NameForm::open("New policy", "Create policy", "", window, cx, done);
    }

    fn list(
        &self,
        policies: &[(PolicyId, Policy)],
        shown: Shown,
        can_change: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let isolated = (Shown::Isolated, Policy::isolated().name);
        let own = policies.iter();
        let own = own.map(|(id, policy)| (Shown::Own(*id), policy.name.clone()));
        let entries = [isolated].into_iter().chain(own).map(|(entry, name)| {
            let id = match entry {
                Shown::Isolated => "policy-isolated".to_owned(),
                Shown::Own(id) => format!("policy-{id}"),
            };
            list_entry(id, name.clone(), entry == shown, cx)
                .child(whole("name", name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shown = entry;
                    this.wanted = None;
                    cx.notify();
                }))
        });
        let entries = entries.collect();
        let add = can_change.then(|| {
            icon_button("add", icons::ADD, "New policy", cx)
                .on_click(cx.listener(|this, _, window, cx| this.add_policy(window, cx)))
        });
        list_of("Policies", add, entries, window, cx)
    }

    fn menu(&self, id: PolicyId, policy: &Policy, cx: &App) -> impl IntoElement + use<> {
        let network = self.network.clone();
        let policy = policy.clone();
        more("more-policy", policy.name.clone(), cx).dropdown_menu(move |menu, _, _| {
            let rename = network.clone();
            let delete = (network.clone(), policy.name.clone());
            menu.item(
                PopupMenuItem::new("Rename").on_click(after_menu(move |window, cx| {
                    let renamed = Renamed {
                        id: SettingId::Policy(id),
                        name: |policy: &mut Policy| &mut policy.name,
                    };
                    let network = rename.clone();
                    NameForm::rename("Rename policy", network, renamed, |_| None, window, cx);
                })),
            )
            .item(
                PopupMenuItem::new("Delete")
                    .danger()
                    .on_click(after_menu(move |window, cx| {
                        let (network, name) = delete.clone();
                        delete_policy(network, id, &name, window, cx);
                    })),
            )
        })
    }

    /// One limit: its value, and what a chat may choose instead.
    fn limit<T: Clone + PartialEq + 'static>(
        &self,
        label: &'static str,
        limit: &Limit<T>,
        kind: Kind<T>,
        id: Editable,
        edit: Option<Button>,
        cx: &App,
    ) -> Div {
        let value = (kind.name)(&limit.value);
        let ranges = (kind.ranges)(limit);
        let chosen = ranges.iter().find(|(_, range)| *range == limit.choices);
        let range = chosen.map_or_else(
            || SharedString::from(joined(&kind, limit, &limit.choices)),
            |(name, _)| name.clone(),
        );
        let Some(id) = id else {
            return three(
                row(cx),
                div().child(label),
                div().child(value),
                div().child(range),
            );
        };

        let key = |part: &str| ElementId::Name(format!("{part}-{label}").into());
        let mut options = kind.options.clone();
        if !options.contains(&limit.value) {
            options.push(limit.value.clone());
        }

        let options = options.into_iter();
        let options: Vec<_> = options
            .map(|option| {
                let name = SharedString::from((kind.name)(&option));
                let is_chosen = option == limit.value;
                (name, option, is_chosen)
            })
            .collect();
        let value = if options.len() > 1 {
            let network = self.network.clone();
            let current = select(key("value"), label, None, value, cx);
            let choose = move |value: T, _: &mut Window, cx: &mut App| {
                let choose = kind.choose.clone();
                change_limits(&network, id, cx, move |limits| {
                    choose((kind.part)(limits), value.clone());
                });
            };
            pick(current, options, choose).into_any_element()
        } else {
            div().pl(px(10.)).child(value).into_any_element()
        };
        let value = div()
            .h_flex()
            .gap_2()
            .child(div().flex_1().min_w_0().child(value))
            .children(edit);
        let network = self.network.clone();
        let current = select(
            key("range"),
            format!("Chats can choose: {label}"),
            None,
            range,
            cx,
        );
        let choose = move |choices: Vec<T>, _: &mut Window, cx: &mut App| {
            change_limits(&network, id, cx, move |limits| {
                (kind.part)(limits).choices.clone_from(&choices);
            });
        };
        let ranges: Vec<_> = ranges
            .into_iter()
            .map(|(name, choices)| {
                let is_chosen = choices == limit.choices;
                (name, choices, is_chosen)
            })
            .collect();
        let range = pick(current, ranges, choose);
        three(
            row(cx),
            div().child(label),
            div().py(px(5.)).child(value),
            div().py(px(5.)).child(range),
        )
    }

    fn limits(&self, policy: &Policy, id: Editable, cx: &Context<Self>) -> Div {
        let colours = *palette(cx);
        let limits = &policy.limits;
        let sites = &limits.internet;
        let uses_list =
            sites.value == Internet::Listed || sites.choices.contains(&Internet::Listed);
        let edit_sites = uses_list.then(|| {
            icon_button("edit-sites", icons::EDIT, "Edit listed sites", cx)
                .on_click(cx.listener(|this, _, window, cx| this.edit_sites(window, cx)))
        });
        let edit_folders = icon_button("edit-folders", icons::EDIT, "Edit extra folders", cx)
            .on_click(cx.listener(|this, _, window, cx| this.edit_folders(window, cx)));
        let titles = three(
            row(cx)
                .min_h(ui_appearance::row(px(36.), cx))
                .border_t_0()
                .text_size(theme::small_text(cx))
                .text_color(colours.muted),
            section_title("Files", cx),
            div().child("Policy"),
            div().child("Chats can choose"),
        );
        let part = |title: &'static str| {
            div()
                .border_t_1()
                .border_color(colours.line)
                .px(px(20.))
                .pt(px(16.))
                .pb_1()
                .child(section_title(title, cx))
        };
        let on_or_off = |label, limit: &Limit<bool>, part: Part<bool>| {
            let kind = Kind::of(vec![true, false], on_off, part);
            self.limit(label, limit, kind, id, None, cx)
        };
        let folders = Kind {
            options: Vec::new(),
            ..Kind::of(
                vec![limits.extra_folders.value.clone(), BTreeMap::new()],
                folders_name,
                |limits| &mut limits.extra_folders,
            )
        };
        div()
            .child(titles)
            .child(self.limit(
                "Files it can see",
                &limits.files,
                Kind::of(
                    vec![
                        Files::WholeMachine,
                        Files::ReadOnlyOutsideFolder,
                        Files::FolderOnly,
                    ],
                    files_name,
                    |limits| &mut limits.files,
                ),
                id,
                None,
                cx,
            ))
            .child(on_or_off(
                "Changing files",
                &limits.change_files,
                |limits| &mut limits.change_files,
            ))
            .child(self.limit(
                "Extra folders",
                &limits.extra_folders,
                folders,
                id,
                Some(edit_folders),
                cx,
            ))
            .child(part("Internet"))
            .child(on_or_off("Web search", &limits.web_search, |limits| {
                &mut limits.web_search
            }))
            .child(self.limit(
                "Internet",
                &limits.internet,
                Kind::of(
                    vec![Internet::Any, Internet::Listed, Internet::Off],
                    internet_name,
                    |limits| &mut limits.internet,
                ),
                id,
                edit_sites,
                cx,
            ))
            .child(on_or_off(
                "Local network",
                &limits.local_network,
                |limits| &mut limits.local_network,
            ))
            .child(part("This machine"))
            .child(on_or_off("Open ports", &limits.open_ports, |limits| {
                &mut limits.open_ports
            }))
            .child(on_or_off(
                "Docker and Podman",
                &limits.containers,
                |limits| &mut limits.containers,
            ))
            .child(on_or_off(
                "Graphics card",
                &limits.graphics_card,
                |limits| &mut limits.graphics_card,
            ))
            .child(self.limit(
                "Environment variables",
                &limits.environment,
                Kind::of(
                    vec![Environment::Basic, Environment::All],
                    environment_name,
                    |limits| &mut limits.environment,
                ),
                id,
                None,
                cx,
            ))
            .child(self.limit(
                "Memory",
                &limits.memory_megabytes,
                Kind::amount(
                    MEMORY.map(|gigabytes| gigabytes * GIGABYTE).into(),
                    memory_name,
                    |limits| &mut limits.memory_megabytes,
                ),
                id,
                None,
                cx,
            ))
            .child(self.limit(
                "Processes",
                &limits.processes,
                Kind::amount(PROCESSES.into(), processes_name, |limits| {
                    &mut limits.processes
                }),
                id,
                None,
                cx,
            ))
            .child(div().border_b_1().border_color(colours.line))
    }

    fn own_policy(&self, cx: &App) -> Option<(PolicyId, Policy)> {
        let policies = self.network.read(cx).policies();
        let mut policies = policies.into_iter();
        policies.find(|(id, _)| self.shown == Shown::Own(*id))
    }

    fn edit_sites(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, _)) = self.own_policy(cx) {
            edit_sites_of(self.network.clone(), id, window, cx);
        }
    }

    fn edit_folders(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, _)) = self.own_policy(cx) {
            edit_folders_of(self.network.clone(), id, window, cx);
        }
    }

    fn details(
        &self,
        policy: &Policy,
        id: Editable,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let beside = side_width(window) + list_width(window);
        let room = window.viewport_size().width - beside - px(40.);
        let about = match (self.shown, id) {
            (Shown::Isolated, _) => Some(
                div()
                    .text_color(colours.muted)
                    .child("Comes with Runtime")
                    .into_any_element(),
            ),
            (Shown::Own(_), Some(id)) => Some(self.menu(id, policy, cx).into_any_element()),
            (Shown::Own(_), None) => None,
        };
        let network = self.network.read(cx);
        let rules = network.rules_of(policy);
        let internet = policy.limits.internet.value;
        let used = policy.command_sets.clone();
        let sets = network.command_sets();
        let owner = move |command: &str| {
            let mut sets = sets.iter().filter(|(id, _)| used.contains(id));
            let set = sets.find(|(_, set)| set.commands.contains_key(command));
            set.map(|(id, _)| *id)
        };
        let add = id.map(|id| {
            filled_button("add-rules", colours.raised, colours.hover, colours.text, cx)
                .icon(icon(icons::ADD))
                .label("Add rules")
                .on_click(cx.listener(move |this, _, window, cx| {
                    AddRules::open(this.network.clone(), id, window, cx);
                }))
        });
        let page = cx.entity();
        let can_open = |shape: &Shape| match shape {
            Shape::Command(_) | Shape::ReachedBy(_) => id.is_some(),
            Shape::ReachedByOthers => id.is_some() && internet == Internet::Listed,
            Shape::Agent | Shape::Others => false,
        };
        let open = move |shape: &Shape, window: &mut Window, cx: &mut App| match shape {
            Shape::Command(command) | Shape::ReachedBy(command) => {
                if let (Some(id), Some(set)) = (id, owner(command)) {
                    let network = page.read(cx).network.clone();
                    CommandForm::edit(network, id, set, command, window, cx);
                }
            }
            Shape::ReachedByOthers => {
                page.update(cx, |page, cx| page.edit_sites(window, cx));
            }
            Shape::Agent | Shape::Others => {}
        };
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header(policy.name.clone(), cx).children(about))
            .child(
                div()
                    .id("policy")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(20.))
                    .child(div().px(px(20.)).pb(px(14.)).child(caution(
                        "readable-login",
                        "Commands in a chat can read the login of a Claude account.",
                        cx,
                    )))
                    .child(self.limits(policy, id, cx))
                    .child(
                        div()
                            .h_flex()
                            .px(px(20.))
                            .pt(px(18.))
                            .pb_2()
                            .child(section_title("Command rules", cx).flex_1())
                            .children(add),
                    )
                    .child(
                        div()
                            .id("command-rules")
                            .overflow_x_scroll()
                            .px(px(20.))
                            .pt_1()
                            .child(command_rules(&rules, internet, room, can_open, open, cx)),
                    ),
            )
    }
}

impl Render for PoliciesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let is_read = network.is_read();
        let policies = network.policies();
        let known = |wanted: &mut PolicyId| policies.iter().any(|(id, _)| id == wanted);
        if let Some(wanted) = self.wanted.take_if(known) {
            self.shown = Shown::Own(wanted);
        }

        let deleted = self.wanted.filter(|_| is_read);
        let deleted = deleted.map(|_| banner("deleted", "The policy you opened was deleted", cx));
        let own = self.own_policy(cx);
        if own.is_none() {
            self.shown = Shown::Isolated;
        }

        let list = self.list(&policies, self.shown, can_change, window, cx);
        let details = match own {
            Some((id, policy)) => self
                .details(&policy, can_change.then_some(id), window, cx)
                .into_any_element(),
            None => self
                .details(&Policy::isolated(), None, window, cx)
                .into_any_element(),
        };
        div()
            .v_flex()
            .size_full()
            .children(deleted)
            .child(div().flex().flex_1().min_h_0().child(list).child(details))
    }
}

fn edit_sites_of(network: Entity<Network>, id: PolicyId, window: &mut Window, cx: &mut App) {
    let setting = SettingId::Policy(id);
    let Some(policy) = network.read(cx).setting::<Policy>(&setting) else {
        return;
    };

    let rest = Rest {
        label: "Other sites",
        options: &[("Ask", OtherSites::Ask), ("Deny", OtherSites::Deny)],
        chosen: policy.other_sites,
    };
    let again = network.clone();
    let load = move |window: &mut Window, cx: &mut App| {
        edit_sites_of(again.clone(), id, window, cx);
    };
    let origin = Origin::new(&network, load, cx);
    let seen = (policy.sites.clone(), policy.other_sites);
    let edit = move |sites, other: Option<OtherSites>| {
        let edits = Edits::between(&seen.0, &sites);
        let other = other.filter(|other| *other != seen.1);
        changing(setting.clone(), move |policy: &mut Policy| {
            edits.apply(&mut policy.sites);
            policy.other_sites = other.unwrap_or(policy.other_sites);
        })
    };
    let keep = Keep::InSettings(origin, Rc::new(edit));
    EntriesForm::open(&SITES, &policy.sites, Some(rest), window, cx, keep);
}

fn edit_folders_of(network: Entity<Network>, id: PolicyId, window: &mut Window, cx: &mut App) {
    let setting = SettingId::Policy(id);
    let Some(policy) = network.read(cx).setting::<Policy>(&setting) else {
        return;
    };

    let again = network.clone();
    let load = move |window: &mut Window, cx: &mut App| {
        edit_folders_of(again.clone(), id, window, cx);
    };
    let origin = Origin::new(&network, load, cx);
    let folders = policy.limits.extra_folders.value;
    let seen = folders.clone();
    let edit = move |folders, _: Option<()>| {
        let edits = Edits::between(&seen, &whole_paths(folders));
        changing(setting.clone(), move |policy: &mut Policy| {
            let limit = &mut policy.limits.extra_folders;
            edits.apply(&mut limit.value);
            let value = &limit.value;
            limit.choices.retain(|choice| choice != value);
        })
    };
    let keep = Keep::InSettings(origin, Rc::new(edit));
    edit_folders(&network, &folders, window, cx, keep);
}

/// Edits a list of folders beside the chat's own.
pub fn edit_folders(
    network: &Entity<Network>,
    folders: &BTreeMap<String, FolderUse>,
    window: &mut Window,
    cx: &mut App,
    keep: Keep<FolderUse, ()>,
) {
    let machines = network.read(cx).machines();
    let is_alone = machines.is_some_and(|machines| machines.len() == 1);
    let words = if is_alone { &FOLDERS_HERE } else { &FOLDERS };
    EntriesForm::open(words, folders, None, window, cx, keep);
}

pub fn whole_paths(folders: BTreeMap<String, FolderUse>) -> BTreeMap<String, FolderUse> {
    let folders = folders.into_iter();
    let whole = folders.map(|(folder, access)| (from_home(&folder), access));
    whole.collect()
}

fn change_limits(
    network: &Entity<Network>,
    id: PolicyId,
    cx: &mut App,
    change: impl Fn(&mut Limits) + 'static,
) {
    let change = move |policy: &mut Policy| change(&mut policy.limits);
    network.update(cx, |network, cx| {
        network.change(SettingId::Policy(id), change, cx);
    });
}

/// The whole path of a folder that starts with `~/`.
fn from_home(folder: &str) -> String {
    let home = std::env::home_dir();
    let whole = folder.strip_prefix("~/").zip(home);
    let whole = whole.map(|(rest, home)| home.join(rest).to_string_lossy().into_owned());
    whole.unwrap_or_else(|| folder.to_owned())
}

/// Asks before a policy is deleted, or says which groups need another one first,
/// as Runtime keeps a policy that a group uses.
fn delete_policy(
    network: Entity<Network>,
    id: PolicyId,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let groups = network.read(cx).groups().into_iter();
    let users: Vec<String> = groups
        .filter(|(_, group)| {
            let chosen = [group.folder_policy, group.throwaway_policy];
            chosen.contains(&GroupPolicy::Policy(id))
        })
        .map(|(_, group)| group.name)
        .collect();
    if !users.is_empty() {
        let title = format!("{name} can't be deleted yet");
        let text = format!("Choose another policy for {} first.", all_of(&users));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            dialog
                .centered()
                .title(title.clone())
                .description(text.clone())
                .ok_text("Close")
                .ok_variant(ButtonVariant::Secondary)
        });
        return;
    }

    let consequence = "This cannot be undone.".to_owned();
    confirm_delete(name, consequence, window, cx, move |cx| {
        network.update(cx, |network, cx| {
            network.save(move |network| Some(without_policy(network, id)), cx);
        });
    });
}

type Part<T> = fn(&mut Limits) -> &mut Limit<T>;
type Ranges<T> = Vec<(SharedString, Vec<T>)>;
type Choose<T> = dyn Fn(&mut Limit<T>, T);
type RangesOf<T> = dyn Fn(&Limit<T>) -> Ranges<T>;

/// How one kind of limit is shown and changed.
struct Kind<T: 'static> {
    options: Vec<T>,
    name: fn(&T) -> String,
    part: Part<T>,
    choose: Rc<Choose<T>>,
    ranges: Box<RangesOf<T>>,
}

impl<T: Clone + PartialEq + 'static> Kind<T> {
    /// A few values, of which a chat may be given any others.
    fn of(options: Vec<T>, name: fn(&T) -> String, part: Part<T>) -> Self {
        let known = options.clone();
        Self {
            options,
            name,
            part,
            choose: Rc::new(choose),
            ranges: Box::new(move |limit| ranges(&known, name, limit)),
        }
    }
}

impl<N: Copy + PartialOrd + 'static> Kind<Option<N>> {
    /// A maximum, which a chat may be allowed to lower.
    fn amount(amounts: Vec<N>, name: fn(&Option<N>) -> String, part: Part<Option<N>>) -> Self {
        let known = amounts.clone();
        let below = move |most: Option<N>| -> Vec<Option<N>> {
            let known = known.iter().copied();
            let below = known.filter(|amount| most.is_none_or(|most| *amount < most));
            below.map(Some).collect()
        };
        let lower = below.clone();
        let ranges = move |limit: &Limit<Option<N>>| {
            let mut ranges = vec![("Fixed".into(), Vec::new())];
            let below = below(limit.value);
            if !below.is_empty() {
                let up_to = match limit.value {
                    Some(_) => format!("Up to {}", name(&limit.value)),
                    None => "Any maximum".to_owned(),
                };
                ranges.push((up_to.into(), below));
            }

            ranges
        };
        let choose = move |limit: &mut Limit<Option<N>>, value: Option<N>| {
            limit.value = value;
            if !limit.choices.is_empty() {
                limit.choices = lower(value);
            }
        };
        let options = [None].into_iter().chain(amounts.into_iter().map(Some));
        Self {
            options: options.collect(),
            name,
            part,
            choose: Rc::new(choose),
            ranges: Box::new(ranges),
        }
    }
}

/// A chat keeps the same values to choose from, unless the limit is fixed.
fn choose<T: Clone + PartialEq>(limit: &mut Limit<T>, value: T) {
    let old = std::mem::replace(&mut limit.value, value);
    let mut choices = limit.choices.iter_mut();
    if let Some(choice) = choices.find(|choice| **choice == limit.value) {
        *choice = old;
    }
}

/// Every set of the other values, named together with the value.
fn ranges<T: Clone + PartialEq>(
    options: &[T],
    name: fn(&T) -> String,
    limit: &Limit<T>,
) -> Ranges<T> {
    let others = options.iter().filter(|option| **option != limit.value);
    let mut sets: Vec<Vec<T>> = vec![Vec::new()];
    for other in others {
        let with = sets.clone().into_iter().map(|mut set| {
            set.push(other.clone());
            set
        });
        let with: Vec<Vec<T>> = with.collect();
        sets.extend(with);
    }

    let current = sets.iter_mut().find(|set| {
        set.len() == limit.choices.len() && set.iter().all(|it| limit.choices.contains(it))
    });
    if let Some(current) = current {
        current.clone_from(&limit.choices);
    }

    let sets = sets.into_iter();
    sets.map(|set| (names(options, name, &limit.value, &set).into(), set))
        .collect()
}

fn joined<T: Clone + PartialEq>(kind: &Kind<T>, limit: &Limit<T>, choices: &[T]) -> String {
    names(&kind.options, kind.name, &limit.value, choices)
}

/// "Listed sites or off", or "Fixed" if there is nothing to choose.
fn names<T: Clone + PartialEq>(
    options: &[T],
    name: fn(&T) -> String,
    value: &T,
    choices: &[T],
) -> String {
    if choices.is_empty() {
        return "Fixed".to_owned();
    }

    let offered: Vec<&T> = [value].into_iter().chain(choices).collect();
    let known = options.iter().filter(|option| offered.contains(option));
    let unknown = offered.iter().copied().filter(|it| !options.contains(it));
    let mut names: Vec<String> = known.chain(unknown).map(name).collect();
    for later in names.iter_mut().skip(1) {
        let rest = later.split_off(1);
        *later = later.to_lowercase() + &rest;
    }

    let last = names.pop().unwrap_or_default();
    if names.is_empty() {
        return last;
    }

    format!("{} or {last}", names.join(", "))
}

fn on_off(is_on: &bool) -> String {
    if *is_on { "On" } else { "Off" }.to_owned()
}

fn files_name(files: &Files) -> String {
    match files {
        Files::WholeMachine => "Whole machine",
        Files::ReadOnlyOutsideFolder => "Read only outside the chat's folder",
        Files::FolderOnly => "Chat's folder only",
    }
    .to_owned()
}

fn internet_name(internet: &Internet) -> String {
    match internet {
        Internet::Any => "Any site",
        Internet::Listed => "Listed sites",
        Internet::Off => "Off",
    }
    .to_owned()
}

fn environment_name(environment: &Environment) -> String {
    match environment {
        Environment::Basic => "Basic only".to_owned(),
        Environment::Chosen(names) => format!("Basic and {} more", names.len()),
        Environment::All => "All".to_owned(),
    }
}

pub fn folders_name(folders: &BTreeMap<String, FolderUse>) -> String {
    match folders.len() {
        0 => "None".to_owned(),
        1 => "1 folder".to_owned(),
        count => format!("{count} folders"),
    }
}

fn memory_name(megabytes: &Option<u64>) -> String {
    match megabytes {
        None => "No maximum".to_owned(),
        Some(megabytes) if megabytes % GIGABYTE == 0 => format!("{} GB", megabytes / GIGABYTE),
        Some(megabytes) => format!("{megabytes} MB"),
    }
}

fn processes_name(processes: &Option<u32>) -> String {
    processes.map_or("No maximum".to_owned(), |processes| processes.to_string())
}

/// The columns of a limit. The choices get most of the room in a small window.
fn three(
    row: Div,
    label: impl IntoElement,
    value: impl IntoElement,
    range: impl IntoElement,
) -> Div {
    let column = |least: Pixels, share: f32, content: AnyElement| {
        let mut column = div().min_w_0().child(content);
        let style = column.style();
        style.flex_grow = Some(share);
        style.flex_shrink = Some(1.);
        style.flex_basis = Some(least.into());
        column
    };
    row.child(column(px(124.), 2.2, label.into_any_element()))
        .child(column(px(184.), 1., value.into_any_element()))
        .child(column(px(184.), 1., range.into_any_element()))
}
