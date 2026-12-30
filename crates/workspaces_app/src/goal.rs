//! What stands above the message box: the goal of a chat, and its to-do list.

use gpui_kit::{
    component::{
        Sizable, StyledExt, WindowExt, input::InputState, menu::DropdownMenu, spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{ChatId, GroupId};
use ui_appearance::{palette, row, text};
use workspaces_protocol::{
    message::What,
    record::{Goal, GoalLimits, GoalState, Todo, TodoState},
};

use crate::{
    icons::{self, icon},
    limits::{read_percent, read_time, read_tokens, shown_time, typed_time, typed_tokens},
    servers::{Servers, now},
    widgets::{
        DIALOG_WIDTH, cancel, dialog_footer, entry, link, main_button, one_line, open_dialog,
        picture_button, quiet, sign, text_field,
    },
};

/// The time that a goal used fits beside its text.
const FITS_NOTE: Pixels = px(560.);

fn card(cx: &App) -> Div {
    div()
        .v_flex()
        .w_full()
        .mb_2()
        .px(px(6.))
        .py(px(4.))
        .rounded(px(12.))
        .bg(palette(cx).raised)
        .text_size(text(px(13.5), cx))
}

fn line(cx: &App) -> Div {
    div()
        .h_flex()
        .min_w_0()
        .gap(px(10.))
        .min_h(row(px(34.), cx))
        .px(px(9.))
}

fn below(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .pl(px(35.))
        .pr(px(9.))
        .pb(px(7.))
        .text_color(palette(cx).muted)
        .child(text.into())
}

/// The goal of a chat, with what can be done about it.
pub fn goal_card(
    group: Option<GroupId>,
    chat: ChatId,
    goal: &Goal,
    servers: &Entity<Servers>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let (note, act) = match &goal.state {
        GoalState::Active => (time_used(goal), Some(("Pause", What::PauseGoal { chat }))),
        GoalState::Paused => (
            "Paused".to_owned(),
            Some(("Resume", What::ResumeGoal { chat })),
        ),
        GoalState::LimitReached(limit) => {
            (limit.clone(), Some(("Resume", What::ResumeGoal { chat })))
        }
        GoalState::Done(how) => (format!("Done. {how}"), None),
        GoalState::Blocked(why) => (
            format!("Blocked. {why}"),
            Some(("Resume", What::ResumeGoal { chat })),
        ),
    };
    let picture = match goal.state {
        GoalState::Done(_) => sign("goal-done", icons::CHECK, px(16.), colours.good, "Goal met"),
        GoalState::Blocked(_) | GoalState::LimitReached(_) => sign(
            "goal-stopped",
            icons::GOAL,
            px(16.),
            colours.warning,
            "Goal stopped",
        ),
        GoalState::Active | GoalState::Paused => {
            sign("goal", icons::GOAL, px(16.), colours.text, "Goal")
        }
    };
    let limits = &goal.limits;
    let unchecked = [
        (
            "goal-tokens",
            limits.tokens.is_some() && goal.has_unknown_tokens,
            "This agent does not report all of its tokens, so the token limit cannot be checked",
        ),
        (
            "goal-short-window",
            limits.short_window.is_some() && goal.has_unknown_short_window,
            "This account does not report its 5-hour usage, so that limit cannot be checked",
        ),
        (
            "goal-weekly-window",
            limits.weekly_window.is_some() && goal.has_unknown_weekly_window,
            "This account does not report its weekly usage, so that limit cannot be checked",
        ),
    ];
    let is_done = matches!(goal.state, GoalState::Done(_));
    let unchecked = unchecked
        .into_iter()
        .filter(|(_, is_unchecked, _)| *is_unchecked && !is_done)
        .map(|(id, _, why)| {
            below(why, cx)
                .id(id)
                .test_support()
                .role(Role::Note)
                .aria_label(why)
        });
    let is_note_long = !matches!(goal.state, GoalState::Active | GoalState::Paused);
    let is_note_below = is_note_long || window.viewport_size().width < FITS_NOTE;
    let button = act.map(|(name, what)| {
        let servers = servers.clone();
        quiet("goal-state", name, cx).on_click(move |_, _, cx| {
            let what = what.clone();
            servers.update(cx, |servers, cx| servers.change(group, what, cx));
        })
    });
    let (known, more) = (goal.clone(), servers.clone());
    let menu = picture_button("goal-menu", icons::MORE, "More for this goal")
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
            let (servers, goal) = (more.clone(), known.clone());
            let edit = entry("Edit goal", icons::EDIT, move |window, cx| {
                open_goal(group, chat, Some(&goal), &servers, window, cx);
            });
            let servers = more.clone();
            let remove = entry("Remove goal", icons::DELETE, move |_, cx| {
                servers.update(cx, |servers, cx| {
                    servers.change(group, What::RemoveGoal { chat }, cx);
                });
            });
            menu.item(edit).item(remove.danger())
        });
    card(cx)
        .child(
            line(cx)
                .pr(px(2.))
                .child(picture)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .line_clamp(2)
                        .font_medium()
                        .child(goal.text.clone()),
                )
                .when(!is_note_below, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_color(colours.muted)
                            .child(note.clone()),
                    )
                })
                .children(button)
                .child(menu),
        )
        .when(is_note_below, |this| this.child(below(note, cx)))
        .children(unchecked)
        .into_any_element()
}

fn time_used(goal: &Goal) -> String {
    let since = goal.working_since;
    let running = since.map_or(0, |since| now().0.saturating_sub(since.0));
    let used = shown_time(goal.worked_ms + running);
    match goal.limits.time_ms {
        Some(limit) => format!("{used} of {}", shown_time(limit)),
        None => used,
    }
}

/// The to-do list of a chat. Folded, it shows what the agent does now.
pub fn todo_card(
    todos: &[Todo],
    is_open: bool,
    toggle: impl Fn(&mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let done = todos.iter().filter(|todo| todo.state == TodoState::Done);
    let count = format!("{} of {}", done.count(), todos.len());
    let mut unfinished = todos.iter().filter(|todo| todo.state != TodoState::Done);
    let now = todos
        .iter()
        .find(|todo| todo.state == TodoState::Current)
        .or_else(|| unfinished.next());
    let title = match now {
        Some(now) if !is_open => now.text.clone(),
        _ => "To do".to_owned(),
    };
    let label = format!("To do, {count}");
    let head = link("todo", label, false, cx)
        .role(Role::Button)
        .aria_expanded(is_open)
        .gap(px(10.))
        .min_h(row(px(34.), cx))
        .px(px(9.))
        .text_color(colours.text)
        .child(icon(icons::TODO).size_4().flex_none())
        .child(one_line(title).flex_1().font_medium())
        .child(div().flex_none().text_color(colours.muted).child(count))
        .child(
            icon(if is_open { icons::DOWN } else { icons::UP })
                .size(px(14.))
                .flex_none(),
        )
        .on_click(move |_, _, cx| toggle(cx));
    let items = todos.iter().enumerate().map(|(index, todo)| {
        let (picture, state, colour) = match todo.state {
            TodoState::Done => (
                icon(icons::CHECK).size(px(15.)).into_any_element(),
                "done",
                colours.muted,
            ),
            TodoState::Current => (
                Spinner::new().small().into_any_element(),
                "now",
                colours.text,
            ),
            TodoState::Open => (
                icon(icons::OPEN_STEP).size(px(15.)).into_any_element(),
                "to do",
                colours.soft,
            ),
        };
        line(cx)
            .id(index)
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!("{}, {state}", todo.text)))
            .items_start()
            .py(px(6.))
            .text_color(colour)
            .when(todo.state == TodoState::Current, |this| this.font_medium())
            .child(div().flex_none().mt(px(3.)).child(picture))
            .child(div().min_w_0().child(todo.text.clone()))
    });
    card(cx)
        .child(head)
        .when(is_open, |this| {
            this.child(
                div()
                    .id("todo-items")
                    .role(Role::List)
                    .aria_label("To do")
                    .v_flex()
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .children(items),
            )
        })
        .into_any_element()
}

/// Asks what the goal of a chat is, or changes the one it has.
pub fn open_goal(
    group: Option<GroupId>,
    chat: ChatId,
    goal: Option<&Goal>,
    servers: &Entity<Servers>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = if goal.is_some() {
        "Edit goal"
    } else {
        "Set a goal"
    };
    let limits = goal.map(|goal| goal.limits.clone()).unwrap_or_default();
    let percent = |limit: Option<u8>| limit.map(|limit| format!("{limit}%"));
    let values = [
        goal.map(|goal| goal.text.clone()),
        limits.time_ms.map(typed_time),
        limits.tokens.map(typed_tokens),
        percent(limits.short_window),
        percent(limits.weekly_window),
    ];
    let hints = ["", "2h", "5M", "80%", "50%"];
    let mut place = 0;
    let fields = values.map(|value| {
        let hint = hints[place];
        place += 1;
        cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .default_value(value.unwrap_or_default())
        })
    });
    fields[0].update(cx, |input, cx| input.focus(window, cx));
    let servers = servers.clone();
    let is_new = goal.is_none();
    let view = cx.new(|_| GoalForm {
        group,
        chat,
        servers,
        is_new,
        fields,
        problems: [const { None }; 5],
    });
    let submit = view.clone();
    open_dialog(
        title,
        DIALOG_WIDTH,
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

struct GoalForm {
    group: Option<GroupId>,
    chat: ChatId,
    servers: Entity<Servers>,
    is_new: bool,
    /// The goal, the time, the tokens, and the two windows.
    fields: [Entity<InputState>; 5],
    problems: [Option<SharedString>; 5],
}

impl GoalForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let typed = |field: usize| self.fields[field].read(cx).value().trim().to_owned();
        let text = typed(0);
        let time = read_time(&typed(1));
        let tokens = read_tokens(&typed(2));
        let short = read_percent(&typed(3));
        let weekly = read_percent(&typed(4));
        self.problems = [
            text.is_empty().then_some("Enter a goal"),
            time.err(),
            tokens.err(),
            short.err(),
            weekly.err(),
        ]
        .map(|problem| problem.map(SharedString::from));
        cx.notify();
        if let Some(wrong) = self.problems.iter().position(Option::is_some) {
            self.fields[wrong].update(cx, |input, cx| input.focus(window, cx));
            return;
        }

        let limits = GoalLimits {
            time_ms: time.unwrap_or_default(),
            tokens: tokens.unwrap_or_default(),
            short_window: short.unwrap_or_default(),
            weekly_window: weekly.unwrap_or_default(),
        };
        let chat = self.chat;
        let what = What::SetGoal { chat, text, limits };
        let group = self.group;
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
        window.close_dialog(cx);
    }
}

impl Render for GoalForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label, place: usize| {
            let problem = self.problems[place].as_ref();
            text_field(label, &self.fields[place], problem, cx).flex_1()
        };
        let pair = |first, second| div().flex().gap_3().child(first).child(second);
        let action = if self.is_new { "Set goal" } else { "Save" };
        div()
            .v_flex()
            .gap_4()
            .child(field("Goal", 0))
            .child(pair(
                field("Stop after (time)", 1),
                field("Stop after (tokens)", 2),
            ))
            .child(pair(
                field("Stop at 5-hour limit", 3),
                field("Stop at weekly limit", 4),
            ))
            .child(
                dialog_footer().child(cancel(cx)).child(
                    main_button("set-goal", action)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}
