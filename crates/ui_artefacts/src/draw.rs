//! How an artefact, a page and its comments look.

use std::sync::Arc;

use artefacts_client::{Comment, Kind};
use gpui_kit::{
    component::{ActiveTheme, Icon, StyledExt},
    prelude::FluentBuilder,
    *,
};
use jiff::Timestamp;
use ui_appearance::{palette, text};
use ui_chat::rows::document;

/// What is shown of an artefact or a page.
#[derive(Clone)]
pub enum Shown {
    Markdown { text: SharedString, is_cut: bool },
    Text { text: SharedString, is_cut: bool },
    Picture(Arc<Image>),
}

pub fn kind_icon(kind: Kind) -> Icon {
    let picture: &[u8] = match kind {
        Kind::Design | Kind::DesignSystem | Kind::Drawing | Kind::Motion => {
            include_bytes!("../icons/design.svg")
        }
        Kind::Page | Kind::Markdown | Kind::Typst | Kind::Doc => {
            include_bytes!("../icons/page.svg")
        }
        Kind::Slides => include_bytes!("../icons/slides.svg"),
        Kind::Dashboard => include_bytes!("../icons/dashboard.svg"),
        Kind::File => include_bytes!("../icons/file.svg"),
    };
    Icon::default().data(picture)
}

pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Design => "Design",
        Kind::Page => "Page",
        Kind::Markdown => "Markdown",
        Kind::Drawing => "Drawing",
        Kind::Typst => "Typst",
        Kind::Doc => "Document",
        Kind::Slides => "Slides",
        Kind::Dashboard => "Dashboard",
        Kind::Motion => "Motion",
        Kind::DesignSystem => "Design system",
        Kind::File => "File",
    }
}

/// `title` names a picture for a person who does not see it.
pub fn content(shown: &Shown, title: &SharedString, cx: &App) -> AnyElement {
    let cut = |is_cut: bool| {
        is_cut.then(|| {
            div()
                .pt_4()
                .text_size(text(px(13.), cx))
                .text_color(palette(cx).muted)
                .child("Only the start is shown here. Open it in Artefacts for the rest.")
        })
    };
    match shown {
        Shown::Markdown { text, is_cut } => div()
            .child(document("artefact-text".into(), text, cx))
            .children(cut(*is_cut))
            .into_any_element(),
        Shown::Text {
            text: shown,
            is_cut,
        } => div()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(text(px(13.), cx))
            .child(shown.clone())
            .children(cut(*is_cut))
            .into_any_element(),
        Shown::Picture(picture) => div()
            .id("artefact-picture")
            .test_support()
            .role(Role::Image)
            .aria_label(title.clone())
            .w_full()
            .child(img(picture.clone()).w_full().object_fit(ObjectFit::Contain))
            .into_any_element(),
    }
}

/// The comments that are not resolved, each with the answers to it. `when` says how
/// long ago something was.
pub fn comments(comments: &[Comment], when: impl Fn(Timestamp) -> String, cx: &App) -> Div {
    let open = comments
        .iter()
        .filter(|comment| comment.parent_id.is_none() && !comment.resolved);
    let threads = open.flat_map(|first| {
        let answers = comments
            .iter()
            .filter(|comment| comment.parent_id == Some(first.id));
        std::iter::once(first).chain(answers)
    });
    let rows = threads.map(|comment| {
        let when = when(comment.created_at);
        let label = format!("{}, {when}: {}", comment.author_name, comment.body);
        div()
            .id(ElementId::Name(format!("comment-{}", comment.id).into()))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(label))
            .v_flex()
            .gap(px(2.))
            .when(comment.parent_id.is_some(), |this| this.pl(px(18.)))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .text_size(text(px(12.5), cx))
                    .text_color(palette(cx).muted)
                    .child(
                        div()
                            .font_medium()
                            .text_color(palette(cx).text)
                            .child(comment.author_name.clone()),
                    )
                    .child(when),
            )
            .child(div().min_w_0().child(comment.body.clone()))
    });
    div()
        .v_flex()
        .gap(px(12.))
        .text_size(text(px(13.5), cx))
        .children(rows)
}
