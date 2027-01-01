//! The Git part of the side panel.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{
        Sizable, StyledExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::Textarea,
        popover::Popover,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{palette, problem, typing_edge, unavailable};
use ui_chat::touch;
use workspaces_protocol::git::{
    ChangedFile, CommitSummary, FileChange, HistoryOf, OutOfReach, PullRequest, PullRequestState,
    Repository, Request, Side, StackBranch, State,
};

use crate::{
    code::counts,
    controls::{icon_button, list_entry, main_button, quiet_button, row, split_button, text},
    git::{Blocked, Git, Look, Open, files},
    icons::{self, icon},
    lanes,
    menu::{Choice, Menu},
    widgets::{entry, heading, one_line, segments},
};

const LOOKS: [(&str, Look); 4] = [
    ("Changes", Look::Changes),
    ("History", Look::History),
    ("Graph", Look::Graph),
    ("Stack", Look::Stack),
];
const FIRST_LANE: Pixels = px(12.);
const LANE: Pixels = px(14.);
/// The lanes further right are drawn on top of each other.
const MOST_LANES: usize = 7;

type Act = Rc<dyn Fn(&mut Window, &mut App)>;

impl Render for Git {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let again = |cx: &mut Context<Self>| {
            quiet_button("read-again", "Try again", cx).on_click(cx.listener(|this, _, _, cx| {
                this.problem = None;
                this.read(cx);
                cx.notify();
            }))
        };
        let whole = div().v_flex().size_full().min_h_0();
        let failed = self.problem.clone().map(|message| {
            div()
                .v_flex()
                .items_start()
                .gap(px(10.))
                .px(px(14.))
                .pb(px(12.))
                .child(problem("git", message, cx))
                .child(again(cx))
        });
        let repository = match &self.state {
            Some(State::Repository(repository)) => repository.clone(),
            Some(State::NoRepository) => {
                return whole
                    .children(failed)
                    .child(empty("This folder is not in a Git repository", cx));
            }
            None => {
                let is_reading = failed.is_none();
                return whole
                    .children(failed)
                    .when(is_reading, |this| this.child(waiting()));
            }
        };

        let git = cx.entity();
        let look = segments(
            "Git view",
            &LOOKS,
            self.look,
            move |look, _, cx| git.update(cx, |git, cx| git.look_at(look, cx)),
            cx,
        );
        let body = match self.look {
            Look::Changes => self.changes(&repository, window, cx),
            Look::History => self.history(HistoryOf::CurrentBranch, cx),
            Look::Graph => self.history(HistoryOf::AllBranches, cx),
            Look::Stack => self.stack(cx),
        };
        whole
            .child(self.bar(&repository, cx))
            .children(failed)
            .children(self.blocked.clone().map(|blocked| self.block(&blocked, cx)))
            .child(div().flex_none().mx(px(12.)).mb(px(10.)).child(look))
            .child(body)
    }
}

impl Git {
    /// The branch, and what goes between it and the server.
    fn bar(&self, repository: &Repository, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let menu = self.branch_menu.clone();
        let (is_open, focus) = (menu.read(cx).is_open, menu.read(cx).focus(cx));
        let (shown, pressed) = (menu.clone(), menu.clone());
        let is_touch = touch::is_on(cx);
        let branch = repository.branch.clone();
        let name = branch.unwrap_or_else(|| "No branch".to_owned());
        let trigger = Button::new("branch-menu")
            .ghost()
            .h(row(px(30.), cx))
            .px(px(if is_touch { 6. } else { 8. }))
            .when(!is_touch, |this| this.max_w(px(190.)))
            .when(is_touch, |this| this.min_w_0().flex_shrink(1.))
            .accessibility_label(format!("Switch branch, now on {name}"))
            .child(
                div()
                    .h_flex()
                    .min_w_0()
                    .gap(px(7.))
                    .child(icon(icons::BRANCH).size(px(15.)).flex_none())
                    .child(one_line(name).map(|name| {
                        if is_touch {
                            name.font_semibold()
                        } else {
                            name.font_medium()
                        }
                    }))
                    .child(icon(icons::DOWN).size(px(13.)).flex_none()),
            );
        let branches = if is_touch {
            let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                pressed.update(cx, |menu, cx| menu.show(true, window, cx));
            };
            trigger.on_click(open).into_any_element()
        } else {
            Popover::new("branches")
                .anchor(Anchor::TopLeft)
                .open(is_open)
                .track_focus(&focus)
                .on_open_change(move |is_open, window, cx| {
                    menu.update(cx, |menu, cx| menu.show(*is_open, window, cx));
                })
                .trigger(trigger)
                .content(move |_, _, _| shown.clone())
                .into_any_element()
        };

        let distance = distance(repository);
        let state = match self.doing {
            Some(doing) => Some(
                div()
                    .id("git-doing")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(doing)
                    .h_flex()
                    .gap(px(6.))
                    .child(Spinner::new().small())
                    .child(doing)
                    .into_any_element(),
            ),
            None => distance
                .filter(|_| !is_touch)
                .map(|distance| one_line(distance).into_any_element()),
        };
        let request = |request: Request, cx: &mut Context<Self>| {
            let git = cx.entity();
            move |window: &mut Window, cx: &mut App| {
                git.update(cx, |git, cx| git.change(request.clone(), window, cx));
            }
        };
        let push = request(Request::Push { force: false }, cx);
        let others: Vec<(&str, &[u8], Act)> = vec![
            ("Fetch", icons::SYNC, Rc::new(request(Request::Fetch, cx))),
            (
                "Pull",
                icons::DOWNLOAD,
                Rc::new(request(Request::Pull { rebase: false }, cx)),
            ),
            (
                "Pull with rebase",
                icons::DOWNLOAD,
                Rc::new(request(Request::Pull { rebase: true }, cx)),
            ),
        ];
        let pushes = push.clone();
        let force = request(Request::Push { force: true }, cx);
        let more = move |menu: Menu, _: &App| {
            let menu =
                others
                    .iter()
                    .fold(menu.least_width(px(210.)), |menu, (name, picture, act)| {
                        let act = act.clone();
                        menu.choice(entry(*name, picture, move |window, cx| act(window, cx)))
                    });
            menu.separator()
                .choice(entry("Push", icons::PUSH, pushes.clone()))
                .choice(entry("Force push", icons::PUSH, force.clone()).danger())
        };
        let button = quiet_button("push", "Push", cx)
            .icon(icon(icons::PUSH))
            .on_click(move |_, window, cx| push(window, cx));
        div()
            .h_flex()
            .flex_none()
            .gap(px(8.))
            .pl(px(6.))
            .pr(px(10.))
            .pb(px(8.))
            .text_size(text(px(13.), cx))
            .justify_between()
            .child(branches)
            .children((!is_touch).then(|| div().flex_1()))
            .children(state.map(|state| div().min_w_0().text_color(colours.muted).child(state)))
            .child(split_button(
                button,
                [
                    colours.dialog_button,
                    colours.dialog_button_hover,
                    colours.text,
                ],
                ("more-remote", "More remote actions"),
                more,
                cx,
            ))
    }

    /// Why a server was not reached, and the way to its policy.
    fn block(&self, blocked: &Blocked, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let server = &blocked.server;
        let message = match blocked.why {
            OutOfReach::Refused => format!("This chat cannot reach {server}"),
            OutOfReach::NoLogin => format!("This chat has no Git login for {server}"),
        };
        let (view, chat) = (self.reach.view.clone(), self.chat);
        div()
            .v_flex()
            .flex_none()
            .items_start()
            .gap(px(10.))
            .mx(px(12.))
            .mb(px(10.))
            .p(px(12.))
            .rounded(px(9.))
            .bg(palette(cx).raised)
            .child(
                div()
                    .h_flex()
                    .items_start()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(problem("server", message, cx)),
                    )
                    .child(
                        icon_button("dismiss-block", icons::CLOSE, "Close this message", cx)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.blocked = None;
                                cx.notify();
                            })),
                    ),
            )
            .children((!touch::is_on(cx)).then(|| {
                quiet_button("open-policy", "Open its policy", cx).on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| view.open_policy(chat, window, cx));
                })
            }))
    }

    fn changes(&self, repository: &Repository, window: &Window, cx: &mut Context<Self>) -> Div {
        let whole = div().v_flex().flex_1().min_h_0();
        let is_touch = touch::is_on(cx);
        let is_clean = repository.staged.is_empty() && repository.unstaged.is_empty();
        let body = if is_clean {
            whole.child(empty("No changes since the last commit", cx))
        } else {
            whole
                .child(
                    div()
                        .id("changed-files")
                        .v_flex()
                        .map(|list| {
                            if is_touch {
                                list.flex_1().min_h_0()
                            } else {
                                list.flex_none().max_h(relative(0.5))
                            }
                        })
                        .overflow_y_scroll()
                        .children(self.file_list(repository, cx)),
                )
                .children((!is_touch).then(|| self.preview(cx)))
        };
        body.child(self.commit_box(repository, window, cx))
    }

    /// The changed files under their headings.
    pub(crate) fn file_list(
        &self,
        repository: &Repository,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let is_touch = touch::is_on(cx);
        let mut rows = Vec::new();
        for side in [Side::Staged, Side::Unstaged] {
            let files = files(repository, side);
            if files.is_empty() {
                continue;
            }

            let (name, button) = match side {
                Side::Staged => ("Staged", None),
                Side::Unstaged => (
                    "Not staged",
                    (!is_touch).then(|| {
                        Button::new("stage-all")
                            .ghost()
                            .h(row(px(22.), cx))
                            .px(px(6.))
                            .text_size(text(px(12.), cx))
                            .label("Stage all")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.change(Request::StageAll, window, cx);
                            }))
                    }),
                ),
            };
            let head = div()
                .h_flex()
                .flex_none()
                .justify_between()
                .pl(px(14.))
                .pr(px(8.))
                .pt(px(8.))
                .pb(px(3.))
                .child(heading(name, cx))
                .children(button);
            rows.push(head.into_any_element());
            for file in files {
                rows.push(self.file(file, side, cx).into_any_element());
            }
        }

        rows
    }

    fn file(&self, file: &ChangedFile, side: Side, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let is_touch = touch::is_on(cx);
        let shown = self.shown.as_ref().filter(|_| !is_touch);
        let is_shown = shown.is_some_and(|shown| shown.path == file.path && shown.side == side);
        let is_staged = side == Side::Staged;
        let key = |part: &str| {
            let side = if is_staged { "staged" } else { "unstaged" };
            ElementId::Name(format!("{part}-{side}-{}", file.path).into())
        };
        let mut label = file.path.clone();
        if let (Some(added), Some(removed)) = (file.added, file.removed) {
            label.push_str(&format!(", {added} added, {removed} removed"));
        }

        let paths = vec![file.path.clone()];
        let stage = cx.listener(move |this, is_staged: &bool, window: &mut Window, cx| {
            let paths = paths.clone();
            let request = if *is_staged {
                Request::Stage { paths }
            } else {
                Request::Unstage { paths }
            };
            this.change(request, window, cx);
        });
        let path = file.path.clone();
        div()
            .h_flex()
            .flex_none()
            .min_h(row(px(31.), cx))
            .mx(px(if is_touch { 4. } else { 6. }))
            .pl(px(if is_touch { 0. } else { 10. }))
            .gap(px(if is_touch { 0. } else { 4. }))
            .rounded(px(7.))
            .when(is_shown, |this| this.bg(colours.raised))
            .child(if is_touch {
                touched_checkbox(
                    key("stage"),
                    format!("Stage {}", file.path),
                    is_staged,
                    stage,
                    cx,
                )
                .into_any_element()
            } else {
                Checkbox::new(key("stage"))
                    .accessibility_label(format!("Stage {}", file.path))
                    .checked(is_staged)
                    .on_change(stage)
                    .into_any_element()
            })
            .child(
                list_entry(key("file"), label, is_shown, cx)
                    .flex_1()
                    .gap(px(9.))
                    .text_size(text(px(13.), cx))
                    .when(is_touch, |this| this.pl(px(4.)).text_color(colours.text))
                    .child(one_line(file.path.clone()).flex_1())
                    .when(file.change == FileChange::Conflicted, |this| {
                        this.child(div().text_color(colours.warning).child("Conflict"))
                    })
                    .children(counts(file.added, file.removed, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show(path.clone(), side, cx);
                        if touch::is_on(cx) {
                            cx.emit(Open::File);
                        }
                    })),
            )
    }

    fn preview(&self, cx: &mut Context<Self>) -> Div {
        let whole = div().v_flex().flex_1().min_h_0().mt(px(8.));
        let Some(shown) = &self.shown else {
            return whole;
        };

        whole
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .min_h(px(38.))
                    .gap(px(9.))
                    .px(px(14.))
                    .text_size(text(px(13.), cx))
                    .child(one_line(shown.path.clone()).flex_1())
                    .child(
                        quiet_button("view-diff", "View diff", cx)
                            .icon(icon(icons::DIFF))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Open::Changes))),
                    ),
            )
            .child(self.code(|_, _| None, cx))
    }

    /// The diff of the shown file.
    pub(crate) fn code(
        &self,
        button: impl Fn(&crate::code::Place, &App) -> Option<Button> + 'static,
        cx: &App,
    ) -> Div {
        let whole = div().flex_1().min_h_0();
        let Some(shown) = &self.shown else {
            return whole;
        };

        match (&shown.problem, &shown.diff) {
            (Some(message), _) => {
                whole.child(div().p(px(14.)).child(problem("diff", message.clone(), cx)))
            }
            (None, Some((_, code))) => whole.child(code.show(button, cx)),
            (None, None) => whole.child(waiting()),
        }
    }

    fn commit_box(&self, repository: &Repository, window: &Window, cx: &mut Context<Self>) -> Div {
        let is_typing = self.message.focus_handle(cx).is_focused(window);
        let is_touch = touch::is_on(cx);
        let can_undo = repository.can_undo;
        let colours = *palette(cx);
        let last = repository.last_commit.as_ref().map(|title| {
            one_line(format!("Last: {title}"))
                .flex_shrink_1()
                .text_color(colours.muted)
        });
        let undo = repository.can_undo.then(|| {
            quiet_button("undo-commit", "Undo", cx)
                .accessibility_label("Undo the last commit")
                .on_click(cx.listener(|this, _, window, cx| this.undo_commit(window, cx)))
        });
        let git = cx.entity();
        let (signs_off, skips_hooks) = (self.signs_off, self.skips_hooks);
        let options = move |menu: Menu, _: &App| {
            let commit = |amend: bool, push: bool| {
                let git = git.clone();
                move |window: &mut Window, cx: &mut App| {
                    git.update(cx, |git, cx| git.commit(amend, push, window, cx));
                }
            };
            let toggle = |name: &'static str, is_on: bool, change: fn(&mut Self)| {
                let git = git.clone();
                Choice::new(name, move |_, cx| {
                    git.update(cx, |git, cx| {
                        change(git);
                        cx.notify();
                    });
                })
                .switch(is_on)
            };
            let (staging, undoing) = (git.clone(), git.clone());
            let stage = entry("Stage all", icons::ADD, move |window, cx| {
                staging.update(cx, |git, cx| git.change(Request::StageAll, window, cx));
            });
            let undo = entry("Undo the last commit", icons::RESTART, move |window, cx| {
                undoing.update(cx, |git, cx| git.undo_commit(window, cx));
            });
            menu.least_width(px(250.))
                .choices(is_touch.then_some(stage))
                .choice(entry("Commit and push", icons::PUSH, commit(false, true)))
                .choice(entry(
                    "Amend the last commit",
                    icons::EDIT,
                    commit(true, false),
                ))
                .choices((is_touch && can_undo).then_some(undo))
                .separator()
                .choice(toggle("Add a sign-off", signs_off, |git| {
                    git.signs_off = !git.signs_off;
                }))
                .choice(toggle("Skip hooks", skips_hooks, |git| {
                    git.skips_hooks = !git.skips_hooks;
                }))
        };
        let commit = main_button("commit", "Commit", cx)
            .on_click(cx.listener(|this, _, window, cx| this.commit(false, false, window, cx)));
        div()
            .v_flex()
            .flex_none()
            .gap(px(10.))
            .px(px(12.))
            .pt(px(10.))
            .pb(px(12.))
            .text_size(text(px(13.), cx))
            .child({
                let message = div().bg(colours.raised).child(
                    Textarea::new(&self.message)
                        .appearance(false)
                        .accessibility_id("commit-message")
                        .aria_label("Commit message"),
                );
                if is_touch {
                    message
                        .rounded(px(14.))
                        .min_h(touch::PRESSED)
                        .px_1()
                        .py(px(5.))
                } else {
                    typing_edge(message.rounded(px(9.)), is_typing, false, cx)
                }
            })
            .children(
                self.message_problem
                    .map(|message| problem("commit", message, cx)),
            )
            .child({
                let commit = if is_touch { commit.flex_1() } else { commit };
                let commit = split_button(
                    commit,
                    [colours.accent, colours.accent_hover, colours.on_accent],
                    ("commit-options", "Commit options"),
                    options,
                    cx,
                );
                if is_touch {
                    commit.w_full()
                } else {
                    div()
                        .h_flex()
                        .gap(px(10.))
                        .children(last)
                        .children(undo)
                        .child(div().flex_1())
                        .child(commit)
                }
            })
    }

    fn history(&self, of: HistoryOf, cx: &mut Context<Self>) -> Div {
        let whole = div().v_flex().flex_1().min_h_0();
        let Some(commits) = self.commits.as_ref().filter(|commits| commits.of == of) else {
            return whole.when(self.problem.is_none(), |this| this.child(waiting()));
        };
        if commits.list.is_empty() {
            return whole.child(empty("No commits yet", cx));
        }

        let lanes = match of {
            HistoryOf::AllBranches => lanes::rows(&commits.list),
            HistoryOf::CurrentBranch => Vec::new(),
        };
        let widest = lanes.iter().flat_map(|row| {
            let all = row.from.iter().chain(&row.to).chain(&row.passing);
            all.copied().chain([row.lane])
        });
        let widest = widest.max().unwrap_or_default().clamp(1, MOST_LANES - 1);
        let width = lane_place(widest) + px(20.);
        let mut lanes = lanes.into_iter();
        let rows = commits.list.iter().map(|commit| {
            let picture = lanes.next().map(|row| drawing(row, width, cx));
            self.commit_row(commit, picture, cx)
        });
        let rows: Vec<_> = rows.collect();
        let more = commits.has_more.then(|| {
            div().p(px(12.)).child(
                quiet_button("more-commits", "Show more", cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.read_commits(of, true, cx))),
            )
        });
        whole.child(
            div()
                .id("commits")
                .v_flex()
                .size_full()
                .overflow_y_scroll()
                .children(rows)
                .children(more),
        )
    }

    fn commit_row(
        &self,
        commit: &CommitSummary,
        picture: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> ObservedElement<Stateful<Div>> {
        let colours = *palette(cx);
        let author = if commit.is_own {
            "You"
        } else {
            commit.author.as_str()
        };
        let by = format!("{author}, {}", self.reach.moment(commit.at, cx));
        let tags = commit.refs.iter().map(|name| {
            div()
                .flex_none()
                .max_w(px(140.))
                .truncate()
                .px(px(6.))
                .rounded(px(5.))
                .bg(colours.accent.opacity(0.16))
                .text_size(text(px(11.5), cx))
                .text_color(colours.accent)
                .child(name.clone())
        });
        let has_picture = picture.is_some();
        let opened = commit.clone();
        let id = ElementId::Name(format!("commit-{}", commit.id).into());
        list_entry(id, format!("{}, {by}", commit.title), false, cx)
            .min_h(commit_row(cx))
            .mx(px(4.))
            .pl(if has_picture { px(8.) } else { px(12.) })
            .pr(px(12.))
            .text_size(text(px(13.), cx))
            .children(picture)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.35))
                    .child(
                        div().h_flex().min_w_0().gap(px(6.)).children(tags).child(
                            one_line(commit.title.clone())
                                .font_medium()
                                .text_color(colours.text),
                        ),
                    )
                    .child(
                        one_line(by)
                            .text_size(text(px(12.), cx))
                            .text_color(colours.muted),
                    ),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Open::Commit(opened.clone()))))
    }

    fn stack(&self, cx: &mut Context<Self>) -> Div {
        let whole = div().v_flex().flex_1().min_h_0();
        let Some(stack) = &self.stack else {
            return whole.when(self.problem.is_none(), |this| this.child(waiting()));
        };

        let can_sync = stack.iter().any(|branch| !branch.is_main);
        let rows: Vec<_> = stack
            .iter()
            .map(|branch| self.stack_row(branch, cx))
            .collect();
        let sync = unavailable(
            quiet_button("sync-stack", "Sync stack", cx).icon(icon(icons::SYNC)),
            self.doing.is_some(),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.change(Request::SyncStack, window, cx);
        }));
        whole.child(
            div()
                .id("stack")
                .v_flex()
                .size_full()
                .overflow_y_scroll()
                .children(rows)
                .when(can_sync, |this| {
                    this.child(div().flex().px(px(14.)).py(px(12.)).child(sync))
                })
                .children(self.pull_problem.clone().map(|message| {
                    div()
                        .id("pull-problem")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .px(px(14.))
                        .pb(px(12.))
                        .text_size(text(px(13.), cx))
                        .text_color(palette(cx).muted)
                        .child(message)
                })),
        )
    }

    fn stack_row(&self, branch: &StackBranch, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let pull_requests = self.pull_requests.as_ref();
        let pull_request = pull_requests.and_then(|known| {
            let mut known = known.iter();
            known.find(|known| known.branch == branch.name)
        });
        let is_proposing = self.proposing.as_ref() == Some(&branch.name);
        let state = stack_state(branch, pull_request, is_proposing);
        let name = branch.name.clone();
        let can_propose = pull_requests.is_some()
            && !branch.is_main
            && !is_proposing
            && pull_request.is_none_or(|known| known.state == PullRequestState::Closed);
        let propose = can_propose.then(|| {
            let id = ElementId::Name(format!("propose-{name}").into());
            let branch = name.clone();
            unavailable(
                quiet_button(id, "Propose", cx)
                    .accessibility_label(format!("Open a pull request for {name}")),
                self.proposing.is_some(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                let branch = branch.clone();
                this.change(Request::Propose { branch }, window, cx);
            }))
        });
        let label = [name.as_str(), state.as_str()];
        let label = label.map(str::to_owned).into_iter();
        let label: Vec<_> = label.filter(|part| !part.is_empty()).collect();
        let switch = (!branch.is_current).then(|| {
            let id = ElementId::Name(format!("switch-{name}").into());
            let branch = name.clone();
            quiet_button(id, "Switch", cx)
                .accessibility_label(format!("Switch to {name}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let branch = branch.clone();
                    this.change(Request::Switch { branch }, window, cx);
                }))
        });
        div()
            .id(ElementId::Name(format!("stack-{name}").into()))
            .test_support()
            .role(Role::ListItem)
            .aria_label(label.join(", "))
            .h_flex()
            .flex_none()
            .min_h(row(px(54.), cx))
            .gap(px(12.))
            .mx(px(4.))
            .px(px(12.))
            .rounded(px(7.))
            .text_size(text(px(13.), cx))
            .when(branch.is_current, |this| this.bg(colours.raised))
            .child(
                icon(icons::BRANCH)
                    .size_4()
                    .flex_none()
                    .text_color(if branch.is_current {
                        colours.accent
                    } else {
                        colours.muted
                    }),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(one_line(name).font_medium())
                    .when(!state.is_empty(), |this| {
                        this.child(
                            one_line(state)
                                .text_size(text(px(12.), cx))
                                .text_color(colours.muted),
                        )
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .children(propose)
                    .children(switch),
            )
            .into_any_element()
    }
}

/// What the second line of a branch says.
fn stack_state(
    branch: &StackBranch,
    pull_request: Option<&PullRequest>,
    is_proposing: bool,
) -> String {
    if is_proposing {
        return "Opening a pull request".to_owned();
    }

    let number = pull_request.map(|known| format!("Pull request {}", known.number));
    let settled = pull_request.and_then(|known| match known.state {
        PullRequestState::Merged => Some("merged"),
        PullRequestState::Closed => Some("closed"),
        PullRequestState::Draft => Some("draft"),
        PullRequestState::Open => None,
    });
    let is_unpushed = !branch.is_main && !branch.is_pushed;
    let mut words: Vec<&str> = settled.into_iter().collect();
    words.extend(is_unpushed.then_some("not pushed"));
    words.extend(branch.needs_sync.then_some("needs sync"));
    if number.is_some() && words.is_empty() {
        words.push("open");
    }

    let words = number
        .into_iter()
        .chain(words.into_iter().map(str::to_owned));
    let state = words.collect::<Vec<_>>().join(", ");
    let mut letters = state.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

fn distance(repository: &Repository) -> Option<String> {
    let counts = [(repository.ahead, "ahead"), (repository.behind, "behind")];
    let words: Vec<_> = counts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect();
    (!words.is_empty()).then(|| words.join(", "))
}

fn lane_place(lane: usize) -> Pixels {
    let lane = u8::try_from(lane.min(MOST_LANES - 1)).unwrap_or_default();
    FIRST_LANE + LANE * f32::from(lane)
}

/// The lines and the dot of one commit.
fn drawing(row: lanes::Row, width: Pixels, cx: &App) -> AnyElement {
    let colours = *palette(cx);
    let of_lane = [
        colours.accent,
        colours.good,
        colours.warning,
        colours.syntax.keyword,
        colours.syntax.kind,
        colours.syntax.number,
        colours.bad,
    ];
    let height = commit_row(cx);
    let draw = move |bounds: Bounds<Pixels>, (): (), window: &mut Window, _: &mut App| {
        let at = |lane: usize, y: Pixels| bounds.origin + point(lane_place(lane), y);
        let middle = height * 0.5;
        let below = row.to.iter().map(|to| ((row.lane, middle), (*to, height)));
        let above = row
            .from
            .iter()
            .map(|from| ((*from, px(0.)), (row.lane, middle)));
        let passing = row.passing.iter();
        let passing = passing.map(|lane| ((*lane, px(0.)), (*lane, height)));
        for (from, to) in below.chain(above).chain(passing) {
            let mut path = PathBuilder::stroke(px(2.));
            let half = (from.1 + to.1) * 0.5;
            path.move_to(at(from.0, from.1));
            path.cubic_bezier_to(at(to.0, to.1), at(from.0, half), at(to.0, half));
            let colour = of_lane[from.0.max(to.0) % of_lane.len()];
            if let Ok(path) = path.build() {
                window.paint_path(path, colour);
            }
        }

        let radius = px(4.5);
        let corner = at(row.lane, middle) - point(radius, radius);
        let dot = Bounds::new(corner, size(radius * 2., radius * 2.));
        let colour = of_lane[row.lane % of_lane.len()];
        window.paint_quad(fill(dot, colour).corner_radii(radius));
    };
    canvas(|_, _, _| (), draw)
        .w(width)
        .h(height)
        .flex_none()
        .into_any_element()
}

/// A checkbox that a finger hits.
fn touched_checkbox(
    id: ElementId,
    label: String,
    is_checked: bool,
    change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let square = div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(6.))
        .bg(if is_checked {
            colours.accent
        } else {
            colours.empty_checkbox
        })
        .when(is_checked, |this| {
            let check = icon(icons::CHECK).size(px(16.));
            this.child(check.text_color(colours.on_accent))
        });
    div()
        .id(id)
        .test_support()
        .role(Role::CheckBox)
        .aria_label(label)
        .aria_toggled(if is_checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(touch::PRESSED)
        .child(square)
        .on_click(move |_, window, cx| change(&!is_checked, window, cx))
}

/// What a part of the panel says when there is nothing in it.
pub fn empty(message: &'static str, cx: &App) -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .p(px(20.))
        .text_size(text(px(13.), cx))
        .text_color(palette(cx).muted)
        .child(message)
}

pub fn waiting() -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .p(px(20.))
        .child(Spinner::new().small())
}

fn commit_row(cx: &App) -> Pixels {
    if touch::is_on(cx) {
        touch::ROW
    } else {
        px(46.)
    }
}
