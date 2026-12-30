//! What a person is told about their chats, and how.

use std::rc::Rc;

use gpui_kit::{
    component::{Disableable, StyledExt},
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::Command,
    id::GroupId,
    notifications::{Level, Notifications, Request},
};
use ui_appearance::{busy, palette, quiet_button, row as row_height};

use crate::{
    groups::picture,
    icons::{self, icon},
    network::{Again, Network, Refused, set},
    theme,
    widgets::{header, is_narrow, row, segments, switch},
};

const LEVELS: [(&str, Level); 3] = [
    ("Everything", Level::Everything),
    ("Only when it needs me", Level::OnlyWhenNeeded),
    ("Nothing", Level::Nothing),
];

pub struct NotificationsPage {
    network: Entity<Network>,
    /// Whether a test notification is on its way.
    testing: bool,
}

impl NotificationsPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            testing: false,
        }
    }

    fn level(&mut self, id: Option<GroupId>, level: Level, cx: &mut Context<Self>) {
        self.change(
            move |value| match id {
                Some(id) => drop(value.groups.insert(id, level)),
                None => value.no_group = level,
            },
            cx,
        );
    }

    fn sound(&mut self, is_on: bool, cx: &mut Context<Self>) {
        self.change(move |value| value.sound = is_on, cx);
    }

    /// Saves the setting as it is shown, with `edit` made, and without the
    /// groups that are gone.
    fn change(&mut self, edit: impl Fn(&mut Notifications) + 'static, cx: &mut Context<Self>) {
        self.network.update(cx, |network, cx| {
            network.save(
                move |network| {
                    let id = Notifications::setting_id();
                    let mut value: Notifications = network.setting(&id).unwrap_or_default();
                    edit(&mut value);
                    let groups = network.groups();
                    let is_there = |id: &GroupId| groups.iter().any(|(it, _)| *it == Some(*id));
                    value.groups.retain(|id, _| is_there(id));

                    Some(vec![set(id, &value)])
                },
                cx,
            );
        });
    }

    fn send_test(&mut self, cx: &mut Context<Self>) {
        self.testing = true;
        let command = Command::Notifications(Request::SendTest);
        let answer = self.network.read(cx).request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.testing = false;
                if let Err(error) = answer {
                    let page = cx.weak_entity();
                    let again = Again::Ask(Rc::new(move |cx: &mut App| {
                        let _ = page.update(cx, |page, cx| page.send_test(cx));
                    }));
                    this.network.update(cx, |_, cx| {
                        cx.emit(Refused {
                            title: "The test was not shown".to_owned(),
                            message: error.to_string(),
                            again: Some(again),
                        });
                    });
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for NotificationsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let (can_change, setting, groups) = {
            let network = self.network.read(cx);
            let setting = network
                .setting::<Notifications>(&Notifications::setting_id())
                .unwrap_or_default();
            (network.use_instead().is_none(), setting, network.groups())
        };
        let narrow = is_narrow(window);
        let width = (!narrow).then(|| theme::choice_width(cx));
        let rows = groups.into_iter().map(|(id, group)| {
            let name = group.name.clone();
            let page = cx.entity();
            let choose = move |level: Level, _: &mut Window, cx: &mut App| {
                page.update(cx, |page, cx| page.level(id, level, cx));
            };
            let choices = segments(
                name.clone(),
                &LEVELS,
                setting.level(id),
                width,
                can_change,
                choose,
                cx,
            );
            row(cx)
                .min_h(row_height(px(52.), cx))
                .justify_between()
                .gap_2()
                .when(narrow, |this| {
                    this.flex_col().items_start().justify_start().py_2()
                })
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap(px(10.))
                        .min_w_0()
                        .child(picture(id, &group, px(20.), cx))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name),
                        ),
                )
                .child(choices)
        });
        let sound = {
            let page = cx.entity();
            switch("notification-sound", "Play a sound", setting.sound)
                .disabled(!can_change)
                .on_change(move |is_on, _, cx| {
                    let is_on = *is_on;
                    page.update(cx, |page, cx| page.sound(is_on, cx));
                })
        };
        let send = quiet_button("send-test", "Send a test", cx)
            .on_click(cx.listener(|this, _, _, cx| this.send_test(cx)));
        let send = busy(send, self.testing);

        div()
            .v_flex()
            .size_full()
            .child(header("Notifications", cx).child(send))
            .child(
                div()
                    .id("notifications")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .child(div().h(px(20.)))
                    .child(
                        row(cx)
                            .min_h(row_height(px(48.), cx))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(colours.muted)
                                    .child(icon(icons::SOUND).size_4()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Play a sound"),
                            )
                            .child(sound),
                    ),
            )
    }
}
