//! What people set for the harnesses: the settings they share, every setting of
//! each, and when a chat is handed over.

use std::{collections::BTreeSet, rc::Rc};

use gpui_kit::{
    component::{
        Disableable, StyledExt,
        button::{Button, ButtonVariants},
        input::{Input, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    agents,
    harness::{HarnessSettingList, HarnessSettings, MainSettings, OwnSetting, SettingKind},
    id::HarnessId,
    raw::RawJson,
    settings::{Handover, Percent, SettingId},
};
use serde_json::{Map, Value};

use ui_appearance::{agent_icon, palette, spoken};

use crate::{
    icons::{self, icon},
    main_settings::{Choice, Control, MainSetting, SECTIONS, percent},
    network::{Edit, Network, Offered, handover_id, set},
    origin::Origin,
    theme,
    widgets::{
        DIALOG_WIDTH, cancel, cell, dialog_footer, header, is_closing, list_entry, list_of, listed,
        open_dialog, problem, row, section, segments, select, switch, text_field,
    },
};

const HANDOVER_AT: [u32; 7] = [80, 85, 90, 95, 98, 99, 100];
const NOT_SET: &str = "Its own setting";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Shown {
    #[default]
    All,
    One(HarnessId),
    Handover,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Main,
    Every,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Changed,
}

pub struct HarnessesPage {
    network: Entity<Network>,
    shown: Shown,
    part: Part,
    filter: Filter,
    search: Entity<InputState>,
}

type SetValue = dyn Fn(&mut HarnessSettings, Option<&Value>);

/// How a control changes one setting of a harness, or of all of them.
#[derive(Clone)]
struct Change {
    network: Entity<Network>,
    harness: Option<HarnessId>,
    /// Without a value, the setting is no longer set.
    set: Rc<SetValue>,
}

impl Change {
    fn to(&self, value: Option<Value>) -> Edit {
        let (harness, change) = (self.harness.clone(), self.set.clone());
        Rc::new(move |network| {
            let mut settings = network.harness_settings(harness.as_ref());
            change(&mut settings, value.as_ref());
            Some(vec![set(SettingId::Harness(harness.clone()), &settings)])
        })
    }

    fn save(&self, value: Option<Value>, cx: &mut App) {
        let edit = self.to(value);
        self.network.update(cx, |network, cx| {
            network.save(move |network| edit(network), cx);
        });
    }
}

/// Changes a setting that means the same in every harness.
fn set_main(settings: &mut HarnessSettings, name: &str, value: Option<&Value>) {
    let mut main = fields(&settings.main);
    match value.cloned() {
        Some(value) => drop(main.insert(name.to_owned(), value)),
        None => drop(main.remove(name)),
    }

    if let Ok(main) = serde_json::from_value(Value::Object(main)) {
        settings.main = main;
    }
}

impl HarnessesPage {
    pub fn new(network: Entity<Network>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            shown: Shown::All,
            part: Part::Main,
            filter: Filter::All,
            search: Self::empty_search(window, cx),
        }
    }

    fn empty_search(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        search
    }

    fn show(&mut self, shown: Shown, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.filter = Filter::All;
            self.search = Self::empty_search(window, cx);
            cx.notify();
        }
    }

    /// Asks for what the harnesses on this page offer, once.
    fn load(&self, cx: &mut Context<Self>) {
        let network = self.network.read(cx);
        let wanted: Vec<HarnessId> = match &self.shown {
            Shown::All => network.harnesses().into_iter().map(|(id, _)| id).collect(),
            Shown::One(harness) => vec![harness.clone()],
            Shown::Handover => Vec::new(),
        };
        let unread = |harness: &HarnessId| network.offered_settings(harness).is_none();
        let unread: Vec<_> = wanted.into_iter().filter(unread).collect();
        if !unread.is_empty() {
            self.read_again(unread, cx);
        }
    }

    fn read_again(&self, harnesses: Vec<HarnessId>, cx: &mut Context<Self>) {
        let network = self.network.downgrade();
        cx.defer(move |cx| {
            let _ = network.update(cx, |network, cx| {
                for harness in harnesses {
                    network.load_offered_settings(harness, cx);
                }
            });
        });
    }

    fn list(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let harnesses = self.network.read(cx).harnesses();
        let all = (
            Shown::All,
            "All harnesses".to_owned(),
            icon(icons::HARNESSES),
        );
        let handover = (Shown::Handover, "Handover".to_owned(), icon(icons::ROUTES));
        let harnesses = harnesses.into_iter().map(|(id, name)| {
            let picture = agent_icon(id.as_str(), cx);
            (Shown::One(id), name, picture)
        });
        let entries = [all].into_iter().chain(harnesses).chain([handover]);
        let entries = entries.map(|(shown, name, picture)| {
            let is_shown = self.shown == shown;
            let picture = picture.size_4().flex_none();
            let id = format!("harness-{name}");
            list_entry(id, name, Some(picture.into_any_element()), is_shown, cx).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.show(shown.clone(), window, cx);
                }),
            )
        });
        let entries: Vec<_> = entries.collect();
        list_of("Harnesses", None, entries, window, cx)
    }

    fn shared(&self, can_change: bool, cx: &mut Context<Self>) -> AnyElement {
        let network = self.network.read(cx);
        let offered = network.harnesses().into_iter();
        let offered: Vec<_> = offered
            .map(|(id, _)| (id.clone(), network.offered_settings(&id).cloned()))
            .collect();
        let read = |offered: &(HarnessId, Option<Offered>)| match &offered.1 {
            Some(Offered::Read(list)) => Some((**list).clone()),
            _ => None,
        };
        let lists: Vec<HarnessSettingList> = offered.iter().filter_map(read).collect();
        let is_reading = offered
            .iter()
            .any(|(_, offered)| matches!(offered, None | Some(Offered::Reading)));
        if is_reading || offered.is_empty() {
            return reading(cx);
        }

        if lists.is_empty() {
            let reasons = offered.iter().filter_map(|(_, offered)| match offered {
                Some(Offered::Failed(reason)) => Some(reason.clone()),
                _ => None,
            });
            let reason = reasons.collect::<BTreeSet<_>>();
            let reason = reason.into_iter().collect::<Vec<_>>().join(". ");
            let harnesses = offered.into_iter().map(|(id, _)| id).collect();
            return self.failed(reason, harnesses, cx);
        }

        let mut known = BTreeSet::new();
        let mut defaults = Map::new();
        for list in &lists {
            known.extend(list.main.iter().cloned());
            for (name, value) in fields(&list.defaults) {
                defaults.entry(name).or_insert(value);
            }
        }

        let own = fields(&network.harness_settings(None).main);
        self.main_rows(None, &known, &own, &defaults, can_change, cx)
    }

    fn one(
        &self,
        harness: &HarnessId,
        list: &HarnessSettingList,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let network = self.network.read(cx);
        let settings = network.harness_settings(Some(harness));
        if self.part == Part::Every {
            return self.every(harness, list, &settings, can_change, cx);
        }

        let mut inherited = fields(&list.defaults);
        inherited.extend(fields(&network.harness_settings(None).main));
        let own = fields(&settings.main);
        self.main_rows(Some(harness), &list.main, &own, &inherited, can_change, cx)
    }

    /// The settings that mean the same in every harness. `known` are those that do
    /// something here, and `inherited` holds for the ones that are not set.
    fn main_rows(
        &self,
        harness: Option<&HarnessId>,
        known: &BTreeSet<String>,
        own: &Map<String, Value>,
        inherited: &Map<String, Value>,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let network = &self.network;
        let parts = SECTIONS.iter().map(|(title, settings)| {
            let settings: Vec<_> = settings
                .iter()
                .filter(|setting| known.contains(setting.name))
                .collect();
            let count = settings.len();
            let rows = settings.into_iter().enumerate();
            let rows: Vec<_> = rows
                .map(|(place, setting)| {
                    let name = setting.name;
                    let is_own = own.contains_key(name);
                    let value = own.get(name).or(inherited.get(name));
                    let agent = harness.and_then(agents::with_id);
                    let is_off = value == Some(&Value::Bool(false));
                    let lost = agent
                        .and_then(|agent| agent.lost_without_usage_data)
                        .filter(|_| name == "send_usage_data" && is_off);
                    let harness = harness.cloned();
                    let is_shared = harness.is_none();
                    let change = Change {
                        network: network.clone(),
                        harness,
                        set: Rc::new(move |settings, value| set_main(settings, name, value)),
                    };
                    let back = change.clone();
                    let follows = (!is_shared).then(|| {
                        if is_own && can_change {
                            Button::new(ElementId::Name(format!("shared-{name}").into()))
                                .link()
                                .px_0()
                                .max_w_full()
                                .accessibility_label(format!(
                                    "Use shared setting: {}",
                                    setting.label
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .child("Use shared setting"),
                                )
                                .on_click(move |_, _, cx| back.save(None, cx))
                                .into_any_element()
                        } else {
                            let text = if is_own { "Set here" } else { "Shared" };
                            div()
                                .text_color(colours.muted)
                                .child(text)
                                .into_any_element()
                        }
                    });
                    let control = main_control(setting, value, change, can_change, is_shared, cx);
                    let row = row(cx)
                        .py(px(5.))
                        .when(place + 1 == count, |row| row.border_b_1())
                        .child(cell(1.2).child(div().min_w_0().child(setting.label)))
                        .child(cell(1.3).child(control))
                        .children(follows.map(|follows| cell(1.).child(follows)));
                    div().child(row).children(lost.map(|lost| {
                        let line = div()
                            .px(px(20.))
                            .pb_3()
                            .text_color(colours.muted)
                            .child(lost);
                        spoken(line, "lost", Role::Note, lost)
                    }))
                })
                .collect();
            (count > 0).then(|| div().child(section(*title, cx)).children(rows))
        });
        let parts: Vec<_> = parts.flatten().collect();
        scrolled("main-settings").children(parts).into_any_element()
    }

    fn every(
        &self,
        harness: &HarnessId,
        list: &HarnessSettingList,
        settings: &HarnessSettings,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let search = self.search.read(cx).value().trim().to_lowercase();
        let is_found = |setting: &&OwnSetting| {
            let is_changed = settings.own.contains_key(&setting.name);
            let has = |text: &str| text.to_lowercase().contains(&search);
            (self.filter == Filter::All || is_changed)
                && (has(&setting.name) || has(&setting.description) || has(&setting.section))
        };
        let found: Vec<&OwnSetting> = list.own.iter().filter(is_found).collect();
        let is_empty = found.is_empty();
        let rows = found.iter().enumerate().map(|(place, setting)| {
            let is_first = place == 0 || found[place - 1].section != setting.section;
            let next = found.get(place + 1);
            let is_last = next.is_none_or(|next| next.section != setting.section);
            let title = (is_first && !setting.section.is_empty())
                .then(|| section(setting.section.clone(), cx));
            let value = settings.own.get(&setting.name);
            div().children(title).child(
                row(cx)
                    .py_2()
                    .when(is_last, |row| row.border_b_1())
                    .child(cell(1.55).child(div().min_w_0().child(setting.description.clone())))
                    .child(
                        cell(1.15).child(
                            div()
                                .min_w_0()
                                .font_family(theme::code_font(cx))
                                .text_size(theme::small_text(cx))
                                .text_color(colours.muted)
                                .child(setting.name.clone()),
                        ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(ui_appearance::text(px(130.), cx))
                            .child(self.own_value(harness, setting, value, can_change, cx)),
                    ),
            )
        });
        let rows: Vec<_> = rows.collect();
        let made_for = list.version.as_ref();
        let warning = made_for
            .filter(|_| !settings.own.is_empty())
            .and_then(|made_for| {
                let network = self.network.read(cx);
                let machines = network.machines().unwrap_or_default().iter();
                let others: Vec<_> = machines
                    .filter_map(|machine| {
                        let installed = machine.harness_versions.get(harness)?;
                        (installed != made_for).then_some((machine.name.as_str(), installed))
                    })
                    .collect();
                let name = network.harness_name(harness);
                let has = match others.as_slice() {
                    [] => return None,
                    [(machine, installed)] => format!("{machine} has {name} {installed}"),
                    several => {
                        let machines: Vec<_> =
                            several.iter().map(|(machine, _)| *machine).collect();
                        format!("{} have other versions of {name}", listed(&machines))
                    }
                };
                Some(format!(
                    "{has}. This list was made for {made_for}, so a setting you chose may not \
                     work there."
                ))
            });
        let page = cx.entity();
        let filters = [("All", Filter::All), ("Changed", Filter::Changed)];
        let filter = segments(
            "Show",
            &filters,
            self.filter,
            move |filter, _, cx| {
                page.update(cx, |page, cx| {
                    page.filter = filter;
                    cx.notify();
                });
            },
            cx,
        );
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap(px(10.))
                    .px(px(20.))
                    .pb(px(10.))
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .h(ui_appearance::row(px(32.), cx))
                            .pl(px(10.))
                            .bg(colours.raised)
                            .border_b_1()
                            .border_color(colours.control)
                            .child(icon(icons::SEARCH).size_4().text_color(colours.muted))
                            .child(
                                Input::new(&self.search)
                                    .appearance(false)
                                    .aria_label("Search settings"),
                            ),
                    )
                    .child(filter),
            )
            .children(warning.map(|text| {
                let line = div()
                    .flex_none()
                    .px(px(20.))
                    .pb(px(10.))
                    .text_color(colours.muted)
                    .child(text.clone());
                spoken(line, "other-versions", Role::Note, text)
            }))
            .child(
                scrolled("every-setting")
                    .when(is_empty, |this| {
                        let text = match self.filter {
                            Filter::Changed if search.is_empty() => "No setting has been changed",
                            _ => "No setting matches",
                        };
                        this.child(div().px(px(20.)).text_color(colours.muted).child(text))
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    /// What one of the harness's own settings is set to, and the menu to change it.
    fn own_value(
        &self,
        harness: &HarnessId,
        setting: &OwnSetting,
        value: Option<&RawJson>,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let muted = |text: String| {
            div()
                .text_color(colours.muted)
                .child(text)
                .into_any_element()
        };
        if setting.set_by_runtime {
            return muted("Set by Runtime".to_owned());
        }

        let value: Option<Value> = value.and_then(|value| value.read().ok());
        let shown = value.as_ref().map_or("Default".to_owned(), own_text);
        if !can_change {
            return muted(shown);
        }

        let name = setting.name.clone();
        let change = Change {
            network: self.network.clone(),
            harness: Some(harness.clone()),
            set: Rc::new(move |settings, value| match value {
                Some(value) => {
                    let value = RawJson::of(value).expect("a JSON value is valid JSON");
                    settings.own.insert(name.clone(), value);
                }
                None => drop(settings.own.remove(&name)),
            }),
        };
        let colour = if value.is_some() {
            colours.text
        } else {
            colours.muted
        };
        let label = format!("{}: {shown}", setting.name);
        let setting = setting.clone();
        Button::new(ElementId::Name(format!("own-{}", setting.name).into()))
            .ghost()
            .px_0()
            .max_w_full()
            .accessibility_label(label)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .text_color(colour)
                    .child(div().min_w_0().truncate().child(shown))
                    .child(icon(icons::DOWN).size_4().flex_none()),
            )
            .dropdown_menu(move |menu, _, _| {
                let choices: Vec<(String, Value)> = match &setting.kind {
                    SettingKind::Switch => [true, false]
                        .map(|on| (own_text(&on.into()), on.into()))
                        .to_vec(),
                    SettingKind::Choice(choices) => choices
                        .iter()
                        .map(|choice| (choice.clone(), choice.clone().into()))
                        .collect(),
                    SettingKind::Number | SettingKind::Text | SettingKind::Json => Vec::new(),
                };
                let is_typed = choices.is_empty();
                let default = change.clone();
                let menu = menu.scrollable(true).item(
                    PopupMenuItem::new("Default")
                        .checked(value.is_none())
                        .on_click(move |_, _, cx| default.save(None, cx)),
                );
                let menu = choices.into_iter().fold(menu, |menu, (text, choice)| {
                    let change = change.clone();
                    menu.item(
                        PopupMenuItem::new(text)
                            .checked(value.as_ref() == Some(&choice))
                            .on_click(move |_, _, cx| {
                                change.save(Some(choice.clone()), cx);
                            }),
                    )
                });
                menu.when(is_typed, |menu| {
                    let setting = setting.clone();
                    let change = change.clone();
                    menu.item(
                        PopupMenuItem::new("Enter a value").on_click(move |_, window, cx| {
                            let change = change.clone();
                            ValueForm::open(setting.clone(), change, window, cx);
                        }),
                    )
                })
            })
            .into_any_element()
    }

    fn handover(&self, can_change: bool, cx: &mut Context<Self>) -> AnyElement {
        let handover = self.network.read(cx).handover();
        let network = self.network.clone();
        let save = move |change: fn(&mut Handover, u32), value: u32, cx: &mut App| {
            let edit = move |network: &Network| {
                let mut handover = network.handover();
                change(&mut handover, value);
                Some(vec![set(handover_id(), &handover)])
            };
            network.update(cx, |network, cx| network.save(edit, cx));
        };
        let at = |label: &'static str, chosen: Percent, change: fn(&mut Handover, u32)| {
            let save = save.clone();
            let menu = select(label, label, percent(chosen.0), cx)
                .disabled(!can_change)
                .dropdown_menu(move |menu, _, _| {
                    HANDOVER_AT.into_iter().fold(menu, |menu, value| {
                        let value = Percent::whole(value).0;
                        let save = save.clone();
                        menu.item(
                            PopupMenuItem::new(percent(value))
                                .checked(value == chosen.0)
                                .on_click(move |_, _, cx| save(change, value, cx)),
                        )
                    })
                });
            fills_cell(menu)
        };
        let five_hours = "Hand over when 5-hour usage reaches";
        let week = "Hand over when weekly usage reaches";
        let early = "Hand over earlier if the next step may not fit";
        let early_save = save.clone();
        let rows = [
            (
                five_hours,
                at(five_hours, handover.five_hours, |handover, value| {
                    handover.five_hours = Percent(value);
                }),
            ),
            (
                week,
                at(week, handover.week, |handover, value| {
                    handover.week = Percent(value);
                }),
            ),
            (
                early,
                switch("early", early, handover.if_next_step_may_not_fit)
                    .disabled(!can_change)
                    .on_change(move |is_on, _, cx| {
                        early_save(
                            |handover, value| handover.if_next_step_may_not_fit = value == 1,
                            u32::from(*is_on),
                            cx,
                        );
                    })
                    .into_any_element(),
            ),
        ];
        let last = rows.len() - 1;
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(place, (label, control))| {
                row(cx)
                    .py(px(6.))
                    .when(place == last, |row| row.border_b_1())
                    .child(cell(1.3).child(div().min_w_0().child(label)))
                    .child(cell(1.).child(control))
            });
        scrolled("handover").children(rows).into_any_element()
    }

    fn failed(
        &self,
        reason: String,
        harnesses: Vec<HarnessId>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .v_flex()
            .items_start()
            .gap_4()
            .px(px(20.))
            .child(problem("harness", reason, cx))
            .child(
                Button::new("read-again")
                    .label("Try again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.read_again(harnesses.clone(), cx);
                    })),
            )
            .into_any_element()
    }
}

impl Render for HarnessesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.load(cx);
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let (title, content) = match self.shown.clone() {
            Shown::All => (header("All harnesses", cx), self.shared(can_change, cx)),
            Shown::Handover => (header("Handover", cx), self.handover(can_change, cx)),
            Shown::One(harness) => {
                let name = network.harness_name(&harness);
                let offered = network.offered_settings(&harness).cloned();
                let is_read = matches!(offered, Some(Offered::Read(_)));
                let content = match offered {
                    None | Some(Offered::Reading) => reading(cx),
                    Some(Offered::Failed(reason)) => self.failed(reason, vec![harness], cx),
                    Some(Offered::Read(list)) => self.one(&harness, &list, can_change, cx),
                };
                let page = cx.entity();
                let parts = [
                    ("Main settings", Part::Main),
                    ("Every setting", Part::Every),
                ];
                let part = segments(
                    "Settings",
                    &parts,
                    self.part,
                    move |part, _, cx| {
                        page.update(cx, |page, cx| {
                            page.part = part;
                            cx.notify();
                        });
                    },
                    cx,
                );
                (
                    header(name, cx).when(is_read, |this| this.child(part)),
                    content,
                )
            }
        };
        div().flex().size_full().child(self.list(window, cx)).child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(title)
                .child(content),
        )
    }
}

fn scrolled(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px(20.))
}

fn reading(cx: &App) -> AnyElement {
    let colours = *palette(cx);
    div()
        .id("reading")
        .role(Role::Status)
        .aria_label("Reading the settings")
        .h_flex()
        .gap_2()
        .px(px(20.))
        .text_color(colours.muted)
        .child(Spinner::new())
        .child("Reading the settings")
        .into_any_element()
}

/// Those that are set, by the name they are saved under.
fn fields(settings: &MainSettings) -> Map<String, Value> {
    match serde_json::to_value(settings) {
        Ok(Value::Object(fields)) => fields,
        _ => Map::new(),
    }
}

fn own_text(value: &Value) -> String {
    match value {
        Value::Bool(true) => "On".to_owned(),
        Value::Bool(false) => "Off".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn fills_cell(menu: impl IntoElement) -> AnyElement {
    div().flex_1().min_w_0().child(menu).into_any_element()
}

/// `value` is the one that counts.
fn main_control(
    setting: &'static MainSetting,
    value: Option<&Value>,
    change: Change,
    can_change: bool,
    is_shared: bool,
    cx: &App,
) -> AnyElement {
    let label = setting.label;
    match &setting.control {
        Control::Switch => switch(label, label, value == Some(&Value::Bool(true)))
            .disabled(!can_change)
            .on_change(move |is_on, _, cx| change.save(Some((*is_on).into()), cx))
            .into_any_element(),
        Control::Instructions => {
            let name = setting.name;
            Button::new(label)
                .min_w(ui_appearance::text(px(78.), cx))
                .label("Edit")
                .accessibility_label(format!("Edit: {label}"))
                .disabled(!can_change)
                .on_click(move |_, window, cx| {
                    InstructionsForm::open(label, name, change.clone(), window, cx);
                })
                .into_any_element()
        }
        Control::Choice(Choice { values, text }) => {
            let mut values = values();
            let can_be_unset = values.contains(&Value::Null);
            let shown = match value {
                Some(value) => text(value),
                None if can_be_unset => text(&Value::Null),
                None => NOT_SET.to_owned(),
            };
            if !is_shared {
                values.retain(|value| !value.is_null());
            }

            let value = value.cloned().unwrap_or_default();
            let menu = select(label, label, shown, cx)
                .disabled(!can_change)
                .dropdown_menu(move |menu, _, _| {
                    let menu = menu.scrollable(true);
                    values.iter().cloned().fold(menu, |menu, choice| {
                        let change = change.clone();
                        menu.item(
                            PopupMenuItem::new(text(&choice))
                                .checked(value == choice)
                                .on_click(move |_, _, cx| {
                                    change.save(Some(choice.clone()), cx);
                                }),
                        )
                    })
                });
            fills_cell(menu)
        }
    }
}

struct InstructionsForm {
    label: &'static str,
    text: Entity<TextareaState>,
    change: Change,
    origin: Entity<Origin>,
}

impl InstructionsForm {
    fn open(
        label: &'static str,
        name: &'static str,
        change: Change,
        window: &mut Window,
        cx: &mut App,
    ) {
        let network = change.network.read(cx);
        let main = |harness| fields(&network.harness_settings(harness).main).remove(name);
        let text = main(change.harness.as_ref()).or_else(|| main(None));
        let text = text.as_ref().and_then(Value::as_str);
        let text = text.unwrap_or_default().to_owned();
        let again = change.clone();
        let load = move |window: &mut Window, cx: &mut App| {
            Self::open(label, name, again.clone(), window, cx);
        };
        let origin = Origin::new(&change.network, load, cx);
        let view = cx.new(|cx| Self {
            label,
            text: cx.new(|cx| TextareaState::new(window, cx).default_value(text)),
            change,
            origin,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let label = view.read(cx).label;
        let text = view.read(cx).text.clone();
        open_dialog(label, DIALOG_WIDTH, view, |_, _| {}, |_| {}, window, cx);
        text.update(cx, |text, cx| text.focus(window, cx));
    }

    fn submit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let text = self.text.read(cx).value().trim().to_owned();
        let value = (!text.is_empty()).then(|| text.into());
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, self.change.to(value), show, window, cx);
    }
}

impl Render for InstructionsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let save = Button::new("save")
            .primary()
            .label("Save")
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .bg(colours.raised)
                    .border_b_1()
                    .border_color(colours.control)
                    .child(
                        Textarea::new(&self.text)
                            .appearance(false)
                            .h(px(200.))
                            .aria_label(self.label),
                    ),
            )
            .children(self.origin.read(cx).problem(cx))
            .child(
                dialog_footer()
                    .child(cancel(cx))
                    .child(self.origin.read(cx).button(save)),
            )
    }
}

/// Reads what a person typed as the value of a setting of this kind.
pub fn typed_value(kind: &SettingKind, text: &str) -> Result<Value, &'static str> {
    let text = text.trim();
    match kind {
        SettingKind::Number => {
            let number = serde_json::from_str(text).ok();
            number
                .filter(Value::is_number)
                .ok_or("Enter a number, such as 10")
        }
        SettingKind::Json => {
            let value = serde_json::from_str(text).ok();
            value
                .filter(|value: &Value| !value.is_null())
                .ok_or("Enter valid JSON, such as {\"name\": true} or [\"one\", \"two\"]")
        }
        SettingKind::Text | SettingKind::Switch | SettingKind::Choice(_) if text.is_empty() => {
            Err("Enter a value")
        }
        SettingKind::Text | SettingKind::Switch | SettingKind::Choice(_) => Ok(text.into()),
    }
}

struct ValueForm {
    setting: OwnSetting,
    value: Entity<InputState>,
    error: Option<SharedString>,
    change: Change,
    origin: Entity<Origin>,
}

impl ValueForm {
    fn open(setting: OwnSetting, change: Change, window: &mut Window, cx: &mut App) {
        let network = change.network.read(cx);
        let settings = network.harness_settings(change.harness.as_ref());
        let value = settings.own.get(&setting.name);
        let value: Option<Value> = value.and_then(|value| value.read().ok());
        let text = value.as_ref().map(own_text).unwrap_or_default();
        let again = (setting.clone(), change.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (setting, change) = again.clone();
            Self::open(setting, change, window, cx);
        };
        let origin = Origin::new(&change.network, load, cx);
        let view = cx.new(|cx| Self {
            setting,
            value: cx.new(|cx| InputState::new(window, cx).default_value(text)),
            error: None,
            change,
            origin,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let name = view.read(cx).setting.name.clone();
        let submit = view.clone();
        let value = view.read(cx).value.clone();
        open_dialog(
            name,
            DIALOG_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            |_| {},
            window,
            cx,
        );
        value.update(cx, |value, cx| value.focus(window, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        match typed_value(&self.setting.kind, &self.value.read(cx).value()) {
            Ok(value) => {
                let edit = self.change.to(Some(value));
                let view = cx.entity();
                let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
                Origin::save(&self.origin, edit, show, window, cx);
            }
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }
}

impl Render for ValueForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.setting.kind == SettingKind::Json {
            "Value, as JSON"
        } else {
            "Value"
        };
        let save = Button::new("save")
            .primary()
            .label("Save")
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap_4()
            .child(self.setting.description.clone())
            .child(text_field(label, &self.value, self.error.as_ref(), cx))
            .children(self.origin.read(cx).problem(cx))
            .child(
                dialog_footer()
                    .child(cancel(cx))
                    .child(self.origin.read(cx).button(save)),
            )
    }
}
