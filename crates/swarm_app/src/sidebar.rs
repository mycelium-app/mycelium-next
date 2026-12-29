//! The list of agents and talks at the side of the window.

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt, TitleBar,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};
use swarm_protocol::{id::TalkId, talk::Talk};
use ui_appearance::{palette, row, text};

use crate::{
    duty_form::DutyForm,
    icons::{self, icon},
    moment::shows,
    parts::{HEADER, agent_entry, entry, heading, icon_button, pick, picture_of, two_lines},
    shown::{Page, Shown},
    swarm::Swarm,
    words::ago,
};

pub const WIDTH: Pixels = px(300.);
/// The rest is behind "All talks".
const MOST_TALKS: usize = 5;

/// `alone` is set while the list takes the whole window.
pub fn sidebar(
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    alone: bool,
    cx: &App,
) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let (form, list) = (swarm.clone(), shown.clone());
    let brand = TitleBar::new()
        .window_controls(alone)
        .h(HEADER)
        .pl(px(16.))
        .pr_2()
        .border_b_0()
        .bg(colours.side)
        .child(
            div()
                .h_flex()
                .w_full()
                .gap(px(9.))
                .child(icon(icons::SWARM).size(px(22.)).text_color(colours.accent))
                .child(
                    div()
                        .flex_1()
                        .text_size(text(px(15.), cx))
                        .font_semibold()
                        .child("Swarm"),
                )
                .child(icon_button("new-agent", icons::ADD, "New agent").on_click(
                    move |_, window, cx| DutyForm::open_new(form.clone(), list.clone(), window, cx),
                )),
        );
    let read = shown.read(cx);
    let page = read.page;
    let filter = read.filter;
    let state = swarm.read(cx);
    let agents = state.agents(filter, cx);
    let agents = agents.iter().map(|(id, kept, how)| {
        let (id, shown) = (*id, shown.clone());
        let is_open = page == Page::Agent(id);
        agent_entry("agent", id, kept, how, is_open, state, cx).on_click(move |_, _, cx| {
            shown.update(cx, |shown, cx| shown.go(Page::Agent(id), cx));
        })
    });
    let has_agents = !state.book().agents.is_empty();
    let talks = talks(state, shown, cx);
    let has_talks = !talks.is_empty();
    let recent = talks.into_iter().take(MOST_TALKS);
    let recent = recent.map(|(id, talk)| talk_entry(id, talk, page, shown, state, cx));

    let list = div()
        .id("list")
        .v_flex()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_2()
        .pb_2()
        .children(group_filter(swarm, shown, cx))
        .child(link("map", icons::SWARM, "Map", Page::Map, shown, cx))
        .child(link(
            "history",
            icons::HISTORY,
            "History",
            Page::History,
            shown,
            cx,
        ))
        .when(has_agents, |this| {
            this.child(heading("Agents", cx).px_2().pt_3().pb_1())
        })
        .children(agents)
        .when(has_talks, |this| {
            this.child(heading("Talks", cx).px_2().pt_3().pb_1())
                .children(recent)
                .child(
                    to(
                        entry("all-talks", "All talks", page == Page::Talks, cx),
                        Page::Talks,
                        shown,
                    )
                    .h(row(px(32.), cx))
                    .text_color(colours.muted)
                    .child("All talks"),
                )
        });
    div()
        .id("sidebar")
        .test_support()
        .role(Role::Navigation)
        .aria_label("Swarm")
        .v_flex()
        .h_full()
        .bg(colours.side)
        .map(|this| {
            if alone {
                this.w_full()
            } else {
                this.w(WIDTH).flex_none()
            }
        })
        .child(brand)
        .child(list)
        .child(
            div()
                .v_flex()
                .px_2()
                .py_2()
                .child(link(
                    "usage",
                    icons::USAGE,
                    "Usage and limits",
                    Page::Usage,
                    shown,
                    cx,
                ))
                .child(link(
                    "groups",
                    icons::GROUPS,
                    "Groups",
                    Page::Groups,
                    shown,
                    cx,
                )),
        )
}

fn to(
    entry: ObservedElement<Stateful<Div>>,
    page: Page,
    shown: &Entity<Shown>,
) -> ObservedElement<Stateful<Div>> {
    let shown = shown.clone();
    entry.on_click(move |_, _, cx| shown.update(cx, |shown, cx| shown.go(page, cx)))
}

fn link(
    id: &'static str,
    picture: &[u8],
    name: &'static str,
    page: Page,
    shown: &Entity<Shown>,
    cx: &App,
) -> impl IntoElement + use<> {
    let is_open = shown.read(cx).page == page;
    to(entry(id, name, is_open, cx), page, shown)
        .h(row(px(32.), cx))
        .gap(px(9.))
        .child(
            div()
                .flex()
                .flex_none()
                .w(px(22.))
                .justify_center()
                .child(icon(picture).size(px(17.))),
        )
        .child(div().min_w_0().truncate().child(name))
}

fn group_filter(
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    cx: &App,
) -> Option<impl IntoElement + use<>> {
    let groups = swarm.read(cx).groups(cx);
    let filter = shown.read(cx).filter;
    let name = match filter {
        None => "All groups".to_owned(),
        Some(group) => swarm.read(cx).group_name(group, cx),
    };
    let mut options = vec![("All groups".into(), None, filter.is_none())];
    for (id, group) in &groups {
        options.push((group.name.clone().into(), Some(*id), filter == Some(*id)));
    }

    let shown = shown.clone();
    let colours = *palette(cx);
    let button = Button::new("group-filter")
        .ghost()
        .w_full()
        .h(row(px(36.), cx))
        .px_2()
        .rounded(px(7.))
        .accessibility_label(format!("Show: {name}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .gap(px(10.))
                .text_color(colours.soft)
                .child(icon(icons::ALL_GROUPS).size(px(17.)))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(icon(icons::DOWN).size(px(16.))),
        );
    let choice = pick(button, options, move |filter, _, cx| {
        shown.update(cx, |shown, cx| {
            shown.filter = filter;
            cx.notify();
        });
    });
    (groups.len() > 1).then_some(choice)
}

/// The talks to list, with the latest first.
pub fn talks<'a>(swarm: &'a Swarm, shown: &Entity<Shown>, cx: &App) -> Vec<(TalkId, &'a Talk)> {
    let filter = shown.read(cx).filter;
    let talks = swarm.book().talks.iter();
    let mut talks: Vec<_> = talks
        .filter(|(_, kept)| shows(filter, kept.scope))
        .map(|(id, kept)| (*id, &kept.value))
        .collect();
    talks.sort_by_key(|(id, talk)| std::cmp::Reverse((talk.last_at, *id)));
    talks
}

pub fn talk_entry(
    id: TalkId,
    talk: &Talk,
    page: Page,
    shown: &Entity<Shown>,
    swarm: &Swarm,
    cx: &App,
) -> impl IntoElement + use<> {
    const MOST_PICTURES: usize = 4;
    let now = swarm.now();
    let detail = match &talk.ended {
        Some(ended) if ended.agreement.is_some() => format!("Agreed {}", ago(ended.at, now)),
        Some(ended) => format!("Ended {}", ago(ended.at, now)),
        None if talk.messages == 1 => format!("1 message, {}", ago(talk.last_at, now)),
        None => format!("{} messages, {}", talk.messages, ago(talk.last_at, now)),
    };
    let pictures = talk.members.iter().take(MOST_PICTURES).enumerate();
    let pictures = pictures.map(|(at, member)| {
        picture_of(*member, px(20.), swarm, cx).when(at > 0, |this| this.ml(px(-5.)))
    });
    let label = format!("{}, {detail}", talk.title);
    let entry = entry(format!("talk-{id}"), label, page == Page::Talk(id), cx);
    to(entry, Page::Talk(id), shown)
        .py(px(6.))
        .child(two_lines(talk.title.clone(), detail, cx))
        .child(div().flex().flex_none().children(pictures))
}

/// Every talk, on a page of its own.
pub fn all_talks(
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = swarm.read(cx);
    let talks = talks(state, shown, cx);
    let is_empty = talks.is_empty();
    let entries = talks
        .into_iter()
        .map(|(id, talk)| talk_entry(id, talk, Page::Talks, shown, state, cx));
    div()
        .id("all-talks-page")
        .size_full()
        .overflow_y_scroll()
        .px_4()
        .when(is_empty, |this| {
            this.child(
                div()
                    .px_2()
                    .text_color(palette(cx).muted)
                    .child("No talks yet"),
            )
        })
        .children(entries)
}
