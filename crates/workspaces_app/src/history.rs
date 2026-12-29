//! Every workspace, also those that are archived, by when it was last active.

use gpui_kit::{
    component::{StyledExt, input::Input},
    prelude::FluentBuilder,
    *,
};
use jiff::Timestamp;
use ui_appearance::{palette, row, text, times::age};

use crate::{
    icons::{self, icon},
    listing::Entry,
    widgets::{PAGE_WIDTH, link, one_line, page, sign, symbol, title},
    window::WorkspacesWindow,
};

/// The page is wide enough for a row to have columns.
const FITS_COLUMNS: Pixels = px(760.);

impl WorkspacesWindow {
    pub(crate) fn history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let now = (self.now)();
        let has_columns = window.viewport_size().width >= FITS_COLUMNS;
        let mut heading: Option<String> = None;
        let mut rows: Vec<AnyElement> = Vec::new();
        for entry in self.entries(cx) {
            if !self.matches(&entry, &wanted, cx) {
                continue;
            }

            let of = age(entry.at.0, &now);
            if heading.as_ref() != Some(&of) {
                rows.push(
                    div()
                        .id(ElementId::Name(format!("age-{of}").into()))
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(SharedString::from(of.clone()))
                        .px_3()
                        .pt(px(20.))
                        .pb(px(6.))
                        .text_size(text(px(12.), cx))
                        .font_semibold()
                        .text_color(colours.muted)
                        .child(of.clone())
                        .into_any_element(),
                );
                heading = Some(of);
            }

            rows.push(self.history_row(&entry, has_columns, cx));
        }

        let is_loaded = self.chats.read(cx).list().is_some();
        let nothing = (rows.is_empty() && is_loaded).then(|| {
            let text = if wanted.is_empty() {
                "No workspaces yet"
            } else {
                "No workspace has this in its title, folder or branch"
            };
            div().px_3().pt_4().text_color(colours.muted).child(text)
        });
        div()
            .v_flex()
            .size_full()
            .child(Self::title_bar(
                div()
                    .w_full()
                    .max_w(PAGE_WIDTH)
                    .mx_auto()
                    .child(title("History", px(20.), cx)),
                cx,
            ))
            .child(
                page("history-page").py(px(10.)).child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(PAGE_WIDTH)
                        .mx_auto()
                        .child(
                            div()
                                .h_flex()
                                .min_h(row(px(38.), cx))
                                .pl_3()
                                .rounded(px(9.))
                                .bg(colours.raised)
                                .child(
                                    icon(icons::SEARCH)
                                        .size_4()
                                        .flex_none()
                                        .text_color(colours.muted),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.search)
                                            .appearance(false)
                                            .aria_label("Search titles, folders and branches"),
                                    ),
                                ),
                        )
                        .children(rows)
                        .children(nothing),
                ),
            )
            .into_any_element()
    }

    fn matches(&self, entry: &Entry, wanted: &str, cx: &App) -> bool {
        let branch = self.branches.read(cx).of(entry.chat);
        let texts = [Some(entry.name.as_str()), entry.folder.as_deref(), branch];
        let mut texts = texts.into_iter().flatten();
        wanted.is_empty() || texts.any(|text| text.to_lowercase().contains(wanted))
    }

    fn history_row(&self, entry: &Entry, has_columns: bool, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let chat = entry.chat;
        let zone = (self.now)().time_zone().clone();
        let at = i64::try_from(entry.at.0).unwrap_or(i64::MAX);
        let day = Timestamp::from_millisecond(at).map(|at| {
            let at = at.to_zoned_datetime(zone);
            at.strftime("%-d %b").to_string()
        });
        let day = day.unwrap_or_default();
        let branch = self.branches.read(cx).of(chat).map(str::to_owned);
        let machine = self.machine(entry, cx).map(|(_, name)| name);
        let is_archived = entry.archived == Some(true);
        let label = [
            Some(entry.name.clone()),
            is_archived.then(|| "archived".to_owned()),
            entry.folder.clone(),
            branch.clone(),
            machine.clone(),
            Some(day.clone()),
        ];
        let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let column = |width: Pixels| {
            div()
                .h_flex()
                .flex_none()
                .w(width)
                .gap(px(9.))
                .text_size(text(px(13.), cx))
                .text_color(colours.muted)
        };
        link(
            ElementId::Name(format!("history-{chat}").into()),
            label,
            false,
            cx,
        )
        .gap_3()
        .min_h(row(px(40.), cx))
        .px(px(10.))
        .child(symbol(self.group(entry.group, cx), px(17.), cx))
        .child(
            div()
                .h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(9.))
                .child(one_line(entry.name.clone()))
                .when(is_archived, |this| {
                    this.child(sign(
                        "archived",
                        icons::ARCHIVE,
                        px(14.),
                        colours.muted,
                        "Archived",
                    ))
                }),
        )
        .when(has_columns, |this| {
            this.child(
                column(px(210.))
                    .children(
                        entry
                            .folder
                            .clone()
                            .map(|folder| one_line(folder).text_color(colours.soft)),
                    )
                    .children(branch.map(one_line)),
            )
            .child(column(px(60.)).children(machine.map(one_line)))
        })
        .child(column(px(56.)).justify_end().child(day))
        .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)))
        .into_any_element()
    }
}
