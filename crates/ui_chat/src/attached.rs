//! The images above the text in the message box.

use gpui_kit::{
    component::{
        Icon, IconName, Sizable, StyledExt,
        button::{Button, ButtonVariants},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use ui_appearance::palette;

use crate::images::{LARGEST_MESSAGE_BYTES, Picture};

/// Agents refuse a message with more.
pub const MOST_IMAGES: usize = 8;

enum State {
    Preparing,
    /// As it will be sent.
    Ready(Picture),
    /// The text completes "Image 2 …".
    Unusable(String),
}

struct Attachment {
    number: u64,
    pasted: Picture,
    state: State,
}

/// What a person pasted and has not sent.
#[derive(Default)]
pub struct Attached {
    images: Vec<Attachment>,
    /// How many there ever were, to tell them apart.
    count: u64,
}

impl Attached {
    /// Those of a message that is written again.
    pub fn of(pictures: Vec<Picture>, cx: &mut Context<Self>) -> Self {
        let mut attached = Self::default();
        attached.add(pictures, cx);
        attached
    }

    /// Shows them at once, and gets them ready to send.
    pub fn add(&mut self, pictures: Vec<Picture>, cx: &mut Context<Self>) {
        for pasted in pictures {
            self.count += 1;
            let number = self.count;
            let renderer = cx.svg_renderer();
            let picture = pasted.clone();
            let ready = cx.background_spawn(async move { picture.to_send(renderer) });
            cx.spawn(async move |this, cx| {
                let state = match ready.await {
                    Ok(picture) => State::Ready(picture),
                    Err(problem) => State::Unusable(problem),
                };
                let _ = this.update(cx, |this, cx| {
                    let mut images = this.images.iter_mut();
                    if let Some(image) = images.find(|image| image.number == number) {
                        image.state = state;
                        cx.notify();
                    }
                });
            })
            .detach();
            self.images.push(Attachment {
                number,
                pasted,
                state: State::Preparing,
            });
        }

        cx.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    pub fn is_preparing(&self) -> bool {
        let mut images = self.images.iter();
        images.any(|image| matches!(image.state, State::Preparing))
    }

    /// Those that are ready, in the order they were pasted.
    pub fn ready(&self) -> Vec<Picture> {
        let images = self.images.iter();
        let ready = images.filter_map(|image| match &image.state {
            State::Ready(picture) => Some(picture.clone()),
            State::Preparing | State::Unusable(_) => None,
        });
        ready.collect()
    }

    /// Why the message cannot be sent with these images. `refused_by` is the
    /// chosen agent, if it takes none.
    pub fn problem(&self, text: &str, refused_by: Option<&str>) -> Option<String> {
        if self.images.is_empty() {
            return None;
        }

        if let Some(agent) = refused_by {
            return Some(format!(
                "{agent} doesn't take images. Remove them to send the message"
            ));
        }

        let count = self.images.len();
        for (place, image) in self.images.iter().enumerate() {
            if let State::Unusable(problem) = &image.state {
                return Some(match count {
                    1 => format!("The image {problem}"),
                    _ => format!("Image {} {problem}", place + 1),
                });
            }
        }

        if count > MOST_IMAGES {
            return Some(format!(
                "A message can hold {MOST_IMAGES} images. Remove {} to send it",
                count - MOST_IMAGES
            ));
        }

        let images: usize = self.ready().iter().map(Picture::sent_bytes).sum();
        (images + text.len() * 2 > LARGEST_MESSAGE_BYTES).then(|| {
            "The images are larger than 12 MB together, which is too much for one message. Remove one, and send it in the next message"
                .to_owned()
        })
    }

    fn remove(&mut self, number: u64, cx: &mut Context<Self>) {
        self.images.retain(|image| image.number != number);
        cx.notify();
    }
}

impl Render for Attached {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let images = self.images.iter().enumerate().map(|(place, image)| {
            let number = image.number;
            let label = format!("Remove image {}", place + 1);
            let is_preparing = matches!(image.state, State::Preparing);
            let is_unusable = matches!(image.state, State::Unusable(_));
            div()
                .relative()
                .flex_none()
                .w(px(104.))
                .h(px(78.))
                .rounded(px(9.))
                .overflow_hidden()
                .bg(colours.selected)
                .child(
                    img(image.pasted.image())
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .when(is_unusable, |this| this.opacity(0.4)),
                )
                .when(is_preparing, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left(px(4.))
                            .top(px(4.))
                            .child(Spinner::new().small()),
                    )
                })
                .child(
                    div().absolute().right(px(4.)).top(px(4.)).child(
                        Button::new(("remove-image", number))
                            .ghost()
                            .size(px(24.))
                            .rounded(px(7.))
                            .bg(colours.side.opacity(0.85))
                            .text_color(colours.text)
                            .icon(Icon::new(IconName::Close).small())
                            .accessibility_label(label)
                            .tooltip("Remove image")
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(number, cx))),
                    ),
                )
        });
        let images: Vec<_> = images.collect();
        div()
            .h_flex()
            .flex_wrap()
            .gap(px(10.))
            .pt_1()
            .pb(px(10.))
            .children(images)
    }
}
