//! Which agents may read and add which memories.

use gpui_kit::{component::StyledExt, *};
use memory_protocol::{access::Level, memory::Place, message::Request};
use runtime_protocol::id::GroupId;
use ui_appearance::{no_group_tile, palette, pick, quiet_button, select, text};

use crate::{
    widgets::{list_heading, small, tile},
    window::{Layout, MemoriesWindow},
    words::{self, Names},
};

const LEVELS: [(&str, Level); 4] = [
    ("No access", Level::NoAccess),
    ("Ask first", Level::AskFirst),
    ("Read", Level::Read),
    ("Read and add", Level::ReadAndAdd),
];
const CHOICE: Pixels = px(144.);
const NAME: Pixels = px(130.);
const GAP: Pixels = px(12.);
const SIDE: Pixels = px(24.);

impl MemoriesWindow {
    pub(crate) fn access(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let places = self.places(cx);
        let groups = places.iter().filter_map(|place| match place {
            Place::Group(group) => Some(Some(*group)),
            Place::EveryGroup => None,
        });
        let groups: Vec<Option<GroupId>> = groups.chain([None]).collect();
        let count = places.len() as f32;
        let needed = SIDE * 2. + text(NAME, cx) + (text(CHOICE, cx) + GAP) * count;
        let content = if needed <= layout.width {
            self.access_table(&groups, &places, cx)
        } else {
            self.access_lists(&groups, &places, cx)
        };
        div()
            .v_flex()
            .size_full()
            .child(self.page_bar("Access", None, None, layout, cx))
            .child(
                div()
                    .id("access")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(SIDE)
                    .child(content)
                    .children(self.connected_apps(cx)),
            )
            .into_any_element()
    }

    fn access_table(
        &self,
        groups: &[Option<GroupId>],
        places: &[Place],
        cx: &Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let line = || {
            div()
                .h_flex()
                .gap(GAP)
                .py_2()
                .border_b_1()
                .border_color(colours.line)
        };
        let name = || div().w(text(NAME, cx)).flex_none();
        let choice = || div().w(text(CHOICE, cx)).flex_none();
        let columns = places
            .iter()
            .map(|place| choice().child(small(self.memories_of(*place, cx), cx)));
        let head = line()
            .items_end()
            .child(name().child(small("Agents in", cx)))
            .children(columns);
        let rows = groups.iter().map(|group| {
            let choices = places
                .iter()
                .map(|place| choice().child(self.level(*group, *place, cx)));
            line()
                .child(name().child(self.group_name(*group, cx)))
                .children(choices)
        });
        div()
            .v_flex()
            .px(SIDE)
            .child(head)
            .children(rows)
            .into_any_element()
    }

    /// One group under the other, for a page that is not wide enough.
    fn access_lists(
        &self,
        groups: &[Option<GroupId>],
        places: &[Place],
        cx: &Context<Self>,
    ) -> AnyElement {
        let lists = groups.iter().map(|group| {
            let name = self.agents_of(*group, cx);
            let choices = places.iter().map(|place| {
                div()
                    .h_flex()
                    .gap(GAP)
                    .py_1()
                    .child(div().flex_1().min_w_0().child(self.memories_of(*place, cx)))
                    .child(
                        div()
                            .w(text(CHOICE, cx))
                            .flex_none()
                            .child(self.level(*group, *place, cx)),
                    )
            });
            div()
                .v_flex()
                .pb_4()
                .child(list_heading(format!("Agents in {name}"), cx).pb_1())
                .children(choices)
        });
        div().v_flex().px(SIDE).children(lists).into_any_element()
    }

    /// Those that a person allowed, if there are any.
    fn connected_apps(&self, cx: &Context<Self>) -> Option<Div> {
        let apps = self.memories.read(cx).allowed_apps();
        if apps.is_empty() {
            return None;
        }

        let now = self.now();
        let rows = apps.into_iter().filter_map(|(key, app)| {
            let since = words::since(app.allowed?, &now);
            let line = format!("{}, {since}", app.address);
            let about = div()
                .id(ElementId::Name(format!("connected-{key}").into()))
                .test_support()
                .role(Role::ListItem)
                .aria_label(format!("{}, {line}", app.name))
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(app.name.clone())
                .child(small(line, cx));
            let id = ElementId::Name(format!("disconnect-{key}").into());
            let app_key = key.clone();
            let disconnect = quiet_button(id, "Disconnect", cx)
                .flex_none()
                .accessibility_label(format!("Disconnect {}", app.name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let app = app_key.clone();
                    this.ask(Request::DisconnectApp { app }, cx);
                }));
            Some(
                div()
                    .h_flex()
                    .gap(px(16.))
                    .px(SIDE)
                    .py_2()
                    .child(about)
                    .child(disconnect),
            )
        });
        let heading = list_heading("Connected apps", cx)
            .px(SIDE)
            .pt_3()
            .pb(px(6.));
        Some(div().v_flex().child(heading).children(rows))
    }

    fn memories_of(&self, place: Place, cx: &App) -> String {
        match place {
            Place::EveryGroup => "Memories for every group".to_owned(),
            Place::Group(_) => format!("{} memories", self.memories.read(cx).place(place)),
        }
    }

    fn agents_of<'a>(&self, group: Option<GroupId>, cx: &'a App) -> &'a str {
        match group {
            Some(group) => self.memories.read(cx).place(Place::Group(group)),
            None => "No Group",
        }
    }

    fn group_name(&self, group: Option<GroupId>, cx: &App) -> Div {
        let picture = match group {
            Some(group) => tile(Place::Group(group), self.memories.read(cx), cx),
            None => no_group_tile(px(22.), cx).into_any_element(),
        };
        let name = self.agents_of(group, cx).to_owned();
        div()
            .h_flex()
            .gap(px(10.))
            .child(picture)
            .child(div().flex_1().min_w_0().truncate().child(name))
    }

    fn level(&self, group: Option<GroupId>, place: Place, cx: &Context<Self>) -> AnyElement {
        let memories = self.memories.read(cx);
        let level = memories.everything().access.level(group, place);
        let whose = self.agents_of(group, cx);
        let label = format!("{whose}, {}", memories.place(place));
        let shown = LEVELS.iter().find(|(_, each)| *each == level);
        let shown = shown.map(|(name, _)| *name).unwrap_or_default();
        let options = LEVELS.map(|(name, each)| (name.into(), each, each == level));
        let view = cx.entity();
        let button = select(
            ElementId::Name(format!("access-{group:?}-{place:?}").into()),
            label,
            None,
            shown,
            cx,
        );
        pick(button, options.to_vec(), move |level, _, cx| {
            let request = Request::SetAccess {
                group,
                place,
                level,
            };
            view.update(cx, |this, cx| this.ask(request, cx));
        })
        .into_any_element()
    }
}
