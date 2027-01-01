//! Finds a branch to switch to, or makes a new one.

use gpui_kit::{
    component::{
        Icon, Sizable, StyledExt,
        input::{Input, InputEvent, InputState},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{palette, typing_edge};
use ui_chat::touch;
use workspaces_protocol::git::{Branch, Request};

use crate::{
    controls::{list_entry, row, text},
    git::Git,
    icons::{self, icon},
    reach::Reach,
    widgets::one_line,
};

pub struct BranchMenu {
    git: WeakEntity<Git>,
    reach: Reach,
    search: Entity<InputState>,
    pub(crate) is_open: bool,
}

enum Choice {
    Switch(Branch),
    Create(String),
}

impl BranchMenu {
    pub fn new(
        git: WeakEntity<Git>,
        reach: Reach,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Switch, or type a new name"));
        cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    if let Some(choice) = this.choices(cx).into_iter().next() {
                        this.choose(&choice, window, cx);
                    }
                }
                _ => {}
            },
        )
        .detach();
        Self {
            git,
            reach,
            search,
            is_open: false,
        }
    }

    pub fn show(&mut self, is_open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_open = is_open;
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            if is_open && !touch::is_on(cx) {
                search.focus(window, cx);
            }
        });
        if is_open {
            let _ = self.git.update(cx, Git::read_branches);
        }

        cx.notify();
    }

    pub fn focus(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }

    /// The branches with the typed words in their name, and then the new one.
    fn choices(&self, cx: &App) -> Vec<Choice> {
        let typed = self.search.read(cx).value().trim().to_owned();
        let wanted = typed.to_lowercase();
        let git = self.git.upgrade();
        let known = git.and_then(|git| git.read(cx).branches.clone());
        let known = known.unwrap_or_default();
        let is_new = !typed.is_empty() && known.iter().all(|branch| branch.name != typed);
        let found = known
            .into_iter()
            .filter(|branch| branch.name.to_lowercase().contains(&wanted));
        let (there, here): (Vec<_>, Vec<_>) = found.partition(|branch| branch.is_remote);
        let found = here.into_iter().chain(there).map(Choice::Switch);
        found
            .chain(is_new.then_some(Choice::Create(typed)))
            .collect()
    }

    fn choose(&mut self, choice: &Choice, window: &mut Window, cx: &mut Context<Self>) {
        let request = match choice {
            Choice::Switch(branch) if branch.is_current => None,
            Choice::Switch(branch) => Some(Request::Switch {
                branch: branch.name.clone(),
            }),
            Choice::Create(name) => Some(Request::CreateBranch { name: name.clone() }),
        };
        self.show(false, window, cx);
        if let Some(request) = request {
            let _ = self
                .git
                .update(cx, |git, cx| git.change(request, window, cx));
        }
    }

    fn choice(&self, choice: Choice, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let (name, detail, picture) = match &choice {
            Choice::Switch(branch) => {
                let at = self.reach.moment(branch.at, cx);
                let detail = format!("{at}, {}", branch.title);
                let picture = branch.is_current.then(|| icon(icons::CHECK));
                (branch.name.clone(), Some(detail), picture)
            }
            Choice::Create(name) => (format!("Create {name}"), None, Some(icon(icons::ADD))),
        };
        let id = ElementId::Name(format!("branch-{name}").into());
        list_entry(id, name.clone(), false, cx)
            .min_h(row(px(44.), cx))
            .gap(px(9.))
            .child(
                div()
                    .w(px(16.))
                    .flex_none()
                    .children(picture.map(|picture: Icon| picture.size_4())),
            )
            .child(
                div()
                    .v_flex()
                    .min_w_0()
                    .flex_1()
                    .line_height(relative(1.3))
                    .child(one_line(name).text_color(colours.text))
                    .children(detail.map(|detail| {
                        one_line(detail)
                            .text_size(text(px(12.), cx))
                            .text_color(colours.muted)
                    })),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.choose(&choice, window, cx)))
            .into_any_element()
    }
}

impl Render for BranchMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let is_touch = touch::is_on(cx);
        let is_read = self
            .git
            .upgrade()
            .is_some_and(|git| git.read(cx).branches.is_some());
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last = None;
        for choice in self.choices(cx) {
            let heading = match &choice {
                Choice::Switch(branch) if branch.is_remote => "On the server",
                Choice::Switch(_) => "On this machine",
                Choice::Create(_) => "New",
            };
            if last != Some(heading) {
                last = Some(heading);
                let heading = crate::widgets::heading(heading, cx);
                rows.push(heading.px(px(9.)).pt(px(8.)).pb(px(3.)).into_any_element());
            }

            rows.push(self.choice(choice, cx));
        }

        let is_typing = self.search.focus_handle(cx).is_focused(window);
        let search = div()
            .h_flex()
            .min_h(row(px(36.), cx))
            .pl(px(10.))
            .rounded(px(8.))
            .bg(colours.raised)
            .child(
                icon(icons::SEARCH)
                    .size(px(15.))
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(
                Input::new(&self.search)
                    .appearance(false)
                    .aria_label("Switch, or type a new name"),
            );
        div()
            .v_flex()
            .map(|this| {
                if is_touch {
                    this.w_full().px(px(16.))
                } else {
                    this.w(px(318.))
                }
            })
            .text_size(text(px(14.), cx))
            .child(if is_touch {
                search.rounded(px(24.)).bg(colours.background)
            } else {
                typing_edge(search, is_typing, false, cx)
            })
            .child(
                div()
                    .id("branches")
                    .v_flex()
                    .max_h((window.viewport_size().height * 0.5).min(px(420.)))
                    .overflow_y_scroll()
                    .when(!is_read, |this| {
                        this.child(div().p(px(12.)).child(Spinner::new().small()))
                    })
                    .children(rows),
            )
    }
}
