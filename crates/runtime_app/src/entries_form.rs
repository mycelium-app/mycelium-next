//! Edits a list of names, each with a choice beside it.

use std::{collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use ui_appearance::{
    TextBox, dialog_footer, icon_button, main_button, pick, problem, quiet_button, select,
};

use crate::{
    icons::{self, icon},
    network::Edit,
    origin::Origin,
    widgets::{DialogTitle, is_closing, numbered},
};

/// How a list speaks about its entries.
pub struct Words<T: 'static> {
    pub title: &'static str,
    /// What an entry is called.
    pub entry: &'static str,
    pub add: &'static str,
    pub missing: &'static str,
    /// Not shown if there is nothing to choose between.
    pub options: &'static [(&'static str, T)],
    /// What is wrong with a name.
    pub check: fn(&str) -> Option<&'static str>,
}

/// The choice for everything that is not in the list.
pub struct Rest<R: 'static> {
    pub label: &'static str,
    pub options: &'static [(&'static str, R)],
    pub chosen: R,
}

struct Entry<T> {
    number: usize,
    name: Entity<InputState>,
    choice: T,
    error: Option<SharedString>,
}

type ToForm<T, R> = dyn Fn(BTreeMap<String, T>, Option<R>, &mut App);
type ToEdit<T, R> = dyn Fn(BTreeMap<String, T>, Option<R>) -> Edit;

/// Where the list goes.
pub enum Keep<T, R> {
    /// To the form below this one.
    InForm(Rc<ToForm<T, R>>),
    InSettings(Entity<Origin>, Rc<ToEdit<T, R>>),
}

pub struct EntriesForm<T: 'static, R: 'static> {
    words: &'static Words<T>,
    entries: Vec<Entry<T>>,
    rest: Option<Rest<R>>,
    numbers: usize,
    /// Answered, so that a second answer does not go to a dialog below this one.
    is_over: bool,
    keep: Keep<T, R>,
}

impl<T: Copy + PartialEq + 'static, R: Copy + PartialEq + 'static> EntriesForm<T, R> {
    pub fn open(
        words: &'static Words<T>,
        entries: &BTreeMap<String, T>,
        rest: Option<Rest<R>>,
        window: &mut Window,
        cx: &mut App,
        keep: Keep<T, R>,
    ) {
        let view = cx.new(|cx| {
            let mut form = Self {
                words,
                entries: Vec::new(),
                rest,
                numbers: 0,
                is_over: false,
                keep,
            };
            for (name, choice) in entries {
                form.add(name.clone(), *choice, window, cx);
            }

            if entries.is_empty() {
                form.add_empty(window, cx);
            }

            form
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        view.update(cx, |this, _| this.is_over = false);
        let title = view.read(cx).words.title;
        let submit = view.clone();
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn add(&mut self, name: String, choice: T, window: &mut Window, cx: &mut Context<Self>) {
        self.numbers += 1;
        self.entries.push(Entry {
            number: self.numbers,
            name: cx.new(|cx| InputState::new(window, cx).default_value(name)),
            choice,
            error: None,
        });
        cx.notify();
    }

    fn add_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add(String::new(), self.words.options[0].1, window, cx);
        if let Some(entry) = self.entries.last() {
            entry.name.update(cx, |name, cx| name.focus(window, cx));
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_over {
            self.is_over = true;
            window.close_dialog(cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_over || is_closing(window, cx) {
            return;
        }

        let mut listed = BTreeMap::new();
        let mut is_wrong = false;
        for entry in &mut self.entries {
            let name = entry.name.read(cx).value().trim().to_owned();
            entry.error = None;
            if name.is_empty() {
                continue;
            }

            entry.error = (self.words.check)(&name).map(SharedString::from);
            if listed.insert(name.clone(), entry.choice).is_some() {
                entry.error = Some(format!("{name} is in the list twice. Remove one").into());
            }

            is_wrong |= entry.error.is_some();
        }

        if is_wrong {
            cx.notify();
            return;
        }

        let rest = self.rest.as_ref().map(|rest| rest.chosen);
        match &self.keep {
            Keep::InForm(keep) => {
                let keep = keep.clone();
                self.close(window, cx);
                cx.defer(move |cx| keep(listed, rest, cx));
            }
            Keep::InSettings(origin, edit) => {
                let view = cx.entity();
                let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
                Origin::save(origin, edit(listed, rest), show, window, cx);
            }
        }
    }
}

impl<T: Copy + PartialEq + 'static, R: Copy + PartialEq + 'static> Render for EntriesForm<T, R> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let words = self.words;
        let line = || div().h_flex().gap_2();
        let choices = |select: AnyElement| {
            div()
                .w(ui_appearance::text(px(150.), cx))
                .flex_none()
                .child(select)
        };
        let end = || div().w(px(30.)).flex_none();
        let rows: Vec<Div> = self
            .entries
            .iter()
            .enumerate()
            .map(|(at, entry)| {
                let number = entry.number;
                let name = entry.name.read(cx).value();
                let name = if name.is_empty() {
                    SharedString::from(words.missing)
                } else {
                    name
                };
                let form = cx.entity();
                let has_choice = words.options.len() > 1;
                let access = select(
                    ("access", number),
                    format!("Access to {name}"),
                    None,
                    named(words.options, &entry.choice),
                    cx,
                );
                let access = pick(
                    access,
                    options_of(words.options, entry.choice),
                    move |choice, _, cx| {
                        form.update(cx, |form, cx| {
                            let mut entries = form.entries.iter_mut();
                            if let Some(entry) = entries.find(|entry| entry.number == number) {
                                entry.choice = choice;
                                cx.notify();
                            }
                        });
                    },
                );
                let remove = icon_button(
                    ("remove", number),
                    icons::CLOSE,
                    format!("Remove {name}"),
                    cx,
                )
                .on_click(cx.listener(move |form, _, _, cx| {
                    form.entries.retain(|entry| entry.number != number);
                    cx.notify();
                }));
                let label = numbered(words.entry, at, self.entries.len());
                let is_wrong = entry.error.is_some();
                let error = entry.error.clone();
                let typed = div()
                    .flex_1()
                    .min_w_0()
                    .child(TextBox::new(label, &entry.name).wrong(is_wrong));
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        line()
                            .child(typed)
                            .children(has_choice.then(|| choices(access.into_any_element())))
                            .child(end().child(remove)),
                    )
                    .children(error.map(|error| problem("entry", error, cx)))
            })
            .collect();
        let rest = self.rest.as_ref().map(|rest| {
            let form = cx.entity();
            let access = select(
                "rest",
                format!("Access to {}", rest.label.to_lowercase()),
                None,
                named(rest.options, &rest.chosen),
                cx,
            );
            let access = pick(
                access,
                options_of(rest.options, rest.chosen),
                move |choice, _, cx| {
                    form.update(cx, |form, cx| {
                        if let Some(rest) = &mut form.rest {
                            rest.chosen = choice;
                            cx.notify();
                        }
                    });
                },
            );
            line()
                .child(div().flex_1().pl(px(10.)).child(rest.label))
                .child(choices(access.into_any_element()))
                .child(end())
        });
        let mut save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let mut changed = None;
        if let Keep::InSettings(origin, _) = &self.keep {
            let origin = origin.read(cx);
            changed = origin.problem(cx);
            save = origin.button(save, cx);
        }

        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .id("entries")
                    .v_flex()
                    .gap_2()
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .children(rows)
                    .children(rest),
            )
            .child(
                div().h_flex().child(
                    quiet_button("add-entry", words.add, cx)
                        .icon(icon(icons::ADD))
                        .on_click(cx.listener(|this, _, window, cx| this.add_empty(window, cx))),
                ),
            )
            .children(changed)
            .child(dialog_footer(save, cx))
    }
}

/// What a person changed in a list, apart from what others changed meanwhile.
pub struct Edits<T> {
    removed: Vec<String>,
    written: BTreeMap<String, T>,
}

impl<T: Copy + PartialEq> Edits<T> {
    pub fn between(before: &BTreeMap<String, T>, after: &BTreeMap<String, T>) -> Self {
        let removed = before.keys().filter(|name| !after.contains_key(*name));
        let removed = removed.cloned().collect();
        let mut written = after.clone();
        written.retain(|name, choice| before.get(name) != Some(choice));
        Self { removed, written }
    }

    pub fn apply(&self, list: &mut BTreeMap<String, T>) {
        list.retain(|name, _| !self.removed.contains(name));
        list.extend(
            self.written
                .iter()
                .map(|(name, choice)| (name.clone(), *choice)),
        );
    }
}

fn options_of<T: Copy + PartialEq>(
    options: &[(&'static str, T)],
    chosen: T,
) -> Vec<(SharedString, T, bool)> {
    let options = options.iter();
    options
        .map(|(name, value)| ((*name).into(), *value, *value == chosen))
        .collect()
}

fn named<T: PartialEq>(options: &[(&'static str, T)], value: &T) -> &'static str {
    let mut options = options.iter();
    let option = options.find(|(_, option)| option == value);
    option.map_or("Unknown", |(name, _)| name)
}
