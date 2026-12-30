//! What the agents used today, and how much they may use.

use gpui_kit::{
    component::{StyledExt, WindowExt, button::Button, input::InputState},
    prelude::FluentBuilder,
    *,
};
use swarm_protocol::{action::Action, settings::Limits};
use ui_appearance::{palette, row, text};

use crate::{
    parts::{
        agent_picture, bar, dialog_buttons, field, open_dialog, problem, quiet_button, text_box,
    },
    shown::Shown,
    swarm::Swarm,
    words,
};

const LIMIT_WIDTH: Pixels = px(360.);
const MILLION: u64 = 1_000_000;

/// `is_narrow` leaves out the bars of the agents.
pub fn usage(
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    is_narrow: bool,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = swarm.read(cx);
    let now = state.now();
    let used = state.book().used_on(now);
    let limit = state.book().limits().tokens_a_day;
    let total = format!(
        "Today: {} tokens. Starts again at 00:00 UTC.",
        words::tokens_of(used, limit)
    );
    let (changer, pauser) = (swarm.clone(), swarm.clone());
    let unknown = state.book().agents.keys();
    let unknown = unknown.filter(|agent| !state.book().reports_tokens(**agent));
    let unknown = words::unknown_tokens(unknown.count());
    let can_pause = state.book().agents.values().any(|kept| !kept.value.paused);
    let summary =
        div()
            .v_flex()
            .gap(px(9.))
            .max_w(px(640.))
            .px_6()
            .pt_1()
            .pb(px(14.))
            .child(total.clone())
            .child(bar(total, words::share(used, limit), px(6.), cx))
            .children(unknown.map(|unknown| {
                div()
                    .id("unknown-tokens")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(unknown.clone())
                    .child(unknown)
            }))
            .child(
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(quiet_button("change-limit", "Change limit", cx).on_click(
                        move |_, window, cx| LimitForm::open(changer.clone(), window, cx),
                    ))
                    .when(can_pause, |this| {
                        this.child(quiet_button("pause-all", "Pause every agent", cx).on_click(
                            move |_, _, cx| {
                                pauser.update(cx, |swarm, cx| {
                                    swarm.act(Action::PauseEveryAgent, cx);
                                });
                            },
                        ))
                    }),
            );
    let mut agents = state.agents(shown.read(cx).filter, cx);
    agents.sort_by_key(|(_, kept, _)| std::cmp::Reverse(kept.value.used_on(now)));
    let rows: Vec<_> = agents
        .into_iter()
        .map(|(id, kept, _)| {
            let used = kept.value.used_on(now);
            let limit = kept.value.duty.tokens_a_day;
            let is_known = state.book().reports_tokens(id);
            let share = words::share(used, limit);
            let of_limit = format!("{:.0}% of its limit", share * 100.);
            let name = kept.value.name.clone();
            let used = if is_known {
                words::tokens(used)
            } else {
                "Unknown".to_owned()
            };
            let label = if is_known {
                format!("{name}: {used} tokens today, {of_limit}")
            } else {
                format!("{name}: does not report its tokens")
            };
            table_row(cx)
                .id(ElementId::Name(format!("used-{id}").into()))
                .test_support()
                .role(Role::Row)
                .aria_label(label)
                .child(
                    cell(2.)
                        .h_flex()
                        .gap(px(10.))
                        .child(agent_picture(id, state.colour(kept.group(), cx), px(24.)))
                        .child(div().min_w_0().truncate().child(name)),
                )
                .child(cell(1.).whitespace_nowrap().child(used))
                .child(cell(1.).whitespace_nowrap().child(words::tokens(limit)))
                .when(!is_narrow, |this| {
                    let bar = is_known.then(|| bar(of_limit, share, px(6.), cx));
                    this.child(cell(2.).children(bar))
                })
        })
        .collect();
    let has_agents = !rows.is_empty();
    let names = ["Agent", "Tokens today", "Its limit"];
    let head = table_row(cx)
        .h(row(px(36.), cx))
        .text_size(text(px(12.5), cx))
        .text_color(palette(cx).muted)
        .children(names.iter().enumerate().map(|(index, name)| {
            let share = if index == 0 { 2. } else { 1. };
            cell(share).whitespace_nowrap().child(*name)
        }))
        .when(!is_narrow, |this| this.child(cell(2.)));
    div()
        .id("usage-page")
        .size_full()
        .overflow_y_scroll()
        .pb_4()
        .child(summary)
        .when(has_agents, |this| {
            this.child(
                div()
                    .id("usage-table")
                    .test_support()
                    .role(Role::Table)
                    .aria_label("Usage of each agent")
                    .child(head)
                    .children(rows),
            )
        })
}

fn table_row(cx: &App) -> Div {
    div()
        .h_flex()
        .w_full()
        .min_h(row(px(46.), cx))
        .gap_6()
        .px_6()
}

/// A cell that takes its share of the width.
fn cell(share: f32) -> Div {
    div().flex_basis(px(0.)).flex_grow(share).min_w_0()
}

/// Changes what all agents may use together.
struct LimitForm {
    swarm: Entity<Swarm>,
    millions: Entity<InputState>,
    problem: Option<String>,
}

impl LimitForm {
    fn open(swarm: Entity<Swarm>, window: &mut Window, cx: &mut App) {
        let limit = swarm.read(cx).book().limits().tokens_a_day;
        let millions = limit as f64 / MILLION as f64;
        let form = cx.new(|cx| Self {
            swarm,
            millions: cx.new(|cx| InputState::new(window, cx).default_value(millions.to_string())),
            problem: None,
        });
        let (submit, input) = (form.clone(), form.read(cx).millions.clone());
        open_dialog(
            "Change limit",
            LIMIT_WIDTH,
            form,
            move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
            window,
            cx,
        );
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let entered = self.millions.read(cx).value();
        let millions = entered.trim().parse::<f64>().ok();
        let valid = millions.filter(|millions| (0.000_001..=1_000_000.).contains(millions));
        let Some(millions) = valid else {
            let problem = "Enter a number of millions, such as 100 or 2.5.";
            self.problem = Some(problem.to_owned());
            cx.notify();
            return;
        };

        let tokens_a_day = (millions * MILLION as f64).round() as u64;
        let action = Action::ChangeLimits(Limits { tokens_a_day });
        self.swarm.update(cx, |swarm, cx| swarm.act(action, cx));
        window.close_dialog(cx);
    }
}

impl Render for LimitForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = "Tokens a day for all agents, in millions";
        let main = Button::new("submit")
            .label("Save")
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(field(label, text_box(label, &self.millions, cx), cx))
            .children(self.problem.clone().map(|text| problem(text, cx)))
            .child(dialog_buttons(main, cx))
    }
}
