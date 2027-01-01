//! What shows until this phone is in a network, and the two requests after it.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{Icon, StyledExt, button::Button, spinner::Spinner},
    prelude::*,
    *,
};
use runtime_viewer::{Found, JoinFailed, Pictures, Scanned};
use ui_appearance::{busy, main_button, palette, problem, quiet_button, text};

use crate::{
    place::{Allowed, NotJoined, Place},
    share::SignedIn,
    system::Frame,
};

const PASTE: &[u8] = include_bytes!("../icons/paste.svg");
const NOTIFICATIONS: &[u8] = include_bytes!("../icons/notifications.svg");
const BATTERY: &[u8] = include_bytes!("../icons/battery.svg");
const CHECK: &[u8] = include_bytes!("../icons/check.svg");
const NEWEST_CHATS: &str =
    "https://github.com/mycelium-app/mycelium-next/releases/latest/download/mycelium-chats.apk";
const VIEWFINDER: Pixels = px(280.);

#[allow(clippy::large_enum_variant, reason = "a window has only one of them")]
enum Step {
    /// The other app may have a login.
    Asking,
    /// The other app may have a login, and does not answer.
    NoAnswer,
    /// The other app is too old to share its login.
    Update,
    Code,
    Compare {
        /// Taken when the person says that the pictures match.
        found: Option<Found>,
        pictures: Pictures,
        computer: Option<String>,
    },
    Notifications,
}

/// The phone is in its network, and nothing is left to ask.
pub struct Joined;

pub struct Join {
    place: &'static Place,
    app: &'static str,
    step: Step,
    /// The code of the camera or the clipboard that was tried last.
    tried: Option<Scanned>,
    error: Option<SharedString>,
    asking: Option<Task<()>>,
}

impl EventEmitter<Joined> for Join {}

impl Join {
    pub fn new(place: &'static Place, app: &'static str, cx: &mut Context<Self>) -> Self {
        let mut scanned = place.scanned();
        cx.spawn(async move |this, cx| {
            while scanned.changed().await.is_ok() {
                let Some(code) = scanned.borrow_and_update().clone() else {
                    continue;
                };
                let taken = this.update(cx, |this, cx| {
                    if this.tried.as_ref() != Some(&code) {
                        this.try_code(code, cx);
                    }
                });
                if taken.is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut allowed = place.allowed();
        cx.spawn(async move |this, cx| {
            while allowed.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut signed_in = place.signed_in();
        cx.spawn(async move |this, cx| {
            loop {
                let now = signed_in.borrow_and_update().clone();
                if this.update(cx, |this, cx| this.follow(&now, cx)).is_err() {
                    return;
                }
                if signed_in.changed().await.is_err() {
                    return;
                }
            }
        })
        .detach();

        Self {
            place,
            app,
            step: Step::Asking,
            tried: None,
            error: None,
            asking: None,
        }
    }

    fn follow(&mut self, signed_in: &SignedIn, cx: &mut Context<Self>) {
        match signed_in {
            SignedIn::Asking => self.step = Step::Asking,
            SignedIn::NoAnswer if matches!(self.step, Step::Asking) => self.step = Step::NoAnswer,
            SignedIn::NoAnswer => {}
            SignedIn::NeedsUpdate => self.step = Step::Update,
            SignedIn::No if !matches!(self.step, Step::Code | Step::Compare { .. }) => {
                self.step = Step::Code;
                self.place.system().ask_for_camera();
            }
            SignedIn::No => {}
            SignedIn::Yes { .. } => {
                self.give_up();
                self.asking = None;
                if self.place.may_all() {
                    cx.emit(Joined);
                } else {
                    self.step = Step::Notifications;
                }
            }
        }

        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        match copied.filter(|copied| !copied.trim().is_empty()) {
            Some(copied) => self.try_code(Scanned::from_text(&copied), cx),
            None => {
                self.error = Some("Copy the code to this phone first".into());
                cx.notify();
            }
        }
    }

    fn try_code(&mut self, scanned: Scanned, cx: &mut Context<Self>) {
        if self.asking.is_some() || !matches!(self.step, Step::Code) {
            return;
        }

        let finding = self.place.find(scanned.code.clone());
        let computer = scanned.computer.clone();
        self.tried = Some(scanned);
        self.error = None;
        self.asking = Some(cx.spawn(async move |this, cx| {
            let found = finding.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = None;
                match found {
                    Ok(Ok(found)) => {
                        this.step = Step::Compare {
                            pictures: *found.pictures(),
                            found: Some(found),
                            computer,
                        };
                    }
                    Ok(Err(error)) => this.fail(&error),
                    Err(error) => log::error!("joining stopped: {error}"),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Step::Compare { found, .. } = &mut self.step else {
            return;
        };
        let Some(found) = found.take() else {
            return;
        };

        self.error = None;
        let joining = self.place.join(found);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let joined = joining.await;
            let _ = this.update(cx, |this, cx| {
                match joined {
                    Ok(Ok(())) => return,
                    Ok(Err(NotJoined::NoAnswer(found))) => this.keep(*found),
                    Ok(Err(NotJoined::Failed(error))) => {
                        this.step = Step::Code;
                        this.fail(&error);
                    }
                    Err(error) => log::error!("joining stopped: {error}"),
                }

                this.asking = None;

                cx.notify();
            });
        }));
        cx.notify();
    }

    /// So that the person can try again with the same code.
    fn keep(&mut self, joining: Found) {
        if let Step::Compare { found, .. } = &mut self.step {
            *found = Some(joining);
            self.error = Some(self.no_answer());
        }
    }

    fn no_answer(&self) -> SharedString {
        let other = self.other();
        format!("{other} does not answer. Open {other} once, then try again").into()
    }

    fn other(&self) -> &'static str {
        match self.app {
            "Chats" => "Workspaces",
            _ => "Chats",
        }
    }

    fn refuse(&mut self, cx: &mut Context<Self>) {
        self.give_up();
        self.step = Step::Code;
        self.error = Some("Someone may be in between. Get a new code and try again".into());
        cx.notify();
    }

    fn give_up(&mut self) {
        if let Step::Compare { found, .. } = &mut self.step
            && let Some(found) = found.take()
        {
            self.place.refuse(found);
        }
    }

    fn fail(&mut self, error: &JoinFailed) {
        let error = error.to_string();
        let mut rest = error.chars();
        let first = rest.next().into_iter().flat_map(char::to_uppercase);
        self.error = Some(first.chain(rest).collect::<String>().into());
    }

    fn code(&self, cx: &mut Context<Self>) -> Div {
        let how = "On a computer in the network, open Runtime settings, then Network and Add node, and choose Viewer.";
        let refused = self.place.allowed().borrow().is_camera_refused;
        let paste = quiet_button("paste", "Paste the code instead", cx)
            .icon(Icon::default().data(PASTE))
            .on_click(cx.listener(|this, _, _, cx| this.paste(cx)));

        page(px(32.), px(20.))
            .child(heading("Join your network", cx))
            .child(how)
            .when(!refused, |page| page.child(self.viewfinder(cx)))
            .children(self.problem(cx))
            .child(wide(busy(paste, self.asking.is_some()), cx))
    }

    /// Android draws the picture of the camera over this place.
    fn viewfinder(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let place = self.place;
        let accent = palette(cx).accent;
        let show = move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
            let frame = Frame::new(bounds.scale(window.scale_factor()), accent);
            place.system().show_camera(frame);
        };

        div()
            .id("camera")
            .role(Role::Image)
            .aria_label("Camera")
            .w_full()
            .h(VIEWFINDER)
            .rounded(px(28.))
            .bg(rgb(0x000b_0c0e))
            .child(canvas(show, |_, (), _, _| {}).size_full())
    }

    fn compare(
        &self,
        pictures: Pictures,
        computer: Option<&String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let question = match computer {
            Some(computer) => format!("Do these match the ones on {computer}?"),
            None => "Do these match the ones on your other computer?".to_owned(),
        };

        let pictures = pictures.into_iter().enumerate().map(|(place, picture)| {
            div()
                .id(("picture", place))
                .role(Role::ListItem)
                .aria_label(picture.name)
                .v_flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(40.))
                        .line_height(px(44.))
                        .font_family("Noto Color Emoji")
                        .child(picture.emoji),
                )
                .child(div().text_size(text(px(14.), cx)).child(picture.name))
        });
        let pictures = div()
            .id("pictures")
            .role(Role::List)
            .aria_label("Pictures to compare")
            .grid()
            .grid_cols(4)
            .gap_x_1()
            .gap_y_5()
            .children(pictures);
        let is_waiting = self.asking.is_some();
        let match_label = match &self.error {
            Some(_) => "Try again",
            None => "They match",
        };
        let matches = main_button("match", match_label, cx)
            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx)));
        let differs = quiet_button("no-match", "They don't match", cx)
            .on_click(cx.listener(|this, _, _, cx| this.refuse(cx)));

        page(px(48.), px(32.))
            .child(heading(question, cx))
            .child(pictures)
            .children(self.problem(cx))
            .child(div().flex_1())
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .pb_5()
                    .child(wide(busy(matches, is_waiting), cx))
                    .when(!is_waiting, |buttons| buttons.child(wide(differs, cx))),
            )
    }

    /// Nothing is said at first, because the other app answers at once as a rule.
    fn asking() -> Div {
        page(px(48.), px(20.)).child(
            div()
                .id("asking")
                .role(Role::Status)
                .aria_label("Signing in")
                .child(Spinner::new()),
        )
    }

    fn without_answer(&self, cx: &mut Context<Self>) -> Div {
        let again =
            main_button("again", "Try again", cx).on_click(cx.listener(|this, _, _, cx| {
                this.step = Step::Asking;
                this.place.ask_again();
                cx.notify();
            }));
        page(px(48.), px(20.))
            .child(heading(format!("{} does not answer", self.other()), cx))
            .child(format!("Open {} once, then try again.", self.other()))
            .child(div().flex_1())
            .child(div().pb_5().child(wide(again, cx)))
    }

    fn update(cx: &App) -> Div {
        let download = main_button("download", "Download the update", cx)
            .on_click(|_, _, cx| cx.open_url(NEWEST_CHATS));
        page(px(48.), px(20.))
            .child(heading("Update Chats to sign in", cx))
            .child("Workspaces signs in through Chats, which needs Chats 0.14.0 or later.")
            .child(div().flex_1())
            .child(div().pb_5().child(wide(download, cx)))
    }

    fn notifications(&self, cx: &mut Context<Self>) -> Div {
        let place = self.place;
        let allowed: Allowed = *place.allowed().borrow();
        let show = request(
            "Show notifications",
            NOTIFICATIONS,
            allowed.notifications,
            Rc::new(move || place.system().ask_for_notifications()),
            cx,
        );
        let stay = request(
            "Stay connected in the background",
            BATTERY,
            allowed.background,
            Rc::new(move || place.system().ask_for_background()),
            cx,
        );
        let connects = place.holds_login();
        let label = match place.may_all() {
            true => "Done",
            false => "Not now",
        };
        let done =
            quiet_button("done", label, cx).on_click(cx.listener(|_, _, _, cx| cx.emit(Joined)));

        page(px(48.), px(20.))
            .child(heading(
                format!("Get notifications while {} is closed", self.app),
                cx,
            ))
            .child(
                div()
                    .v_flex()
                    .child(show)
                    .when(connects, |it| it.child(stay)),
            )
            .when(connects, |this| {
                this.child(
                    div()
                        .text_color(palette(cx).muted)
                        .child("Staying connected uses some battery."),
                )
            })
            .child(div().flex_1())
            .child(div().pb_5().child(wide(done, cx)))
    }

    fn problem(&self, cx: &App) -> Option<ObservedElement<Stateful<Div>>> {
        let error = self.error.clone()?;
        Some(problem("join", error, cx))
    }
}

impl Drop for Join {
    fn drop(&mut self) {
        self.give_up();
        self.place.system().hide_camera();
    }
}

impl Render for Join {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shows_camera =
            matches!(self.step, Step::Code) && !self.place.allowed().borrow().is_camera_refused;
        if !shows_camera {
            self.place.system().hide_camera();
        }

        let page = match &self.step {
            Step::Asking => Self::asking(),
            Step::NoAnswer => self.without_answer(cx),
            Step::Update => Self::update(cx),
            Step::Code => self.code(cx),
            Step::Compare {
                pictures, computer, ..
            } => self.compare(*pictures, computer.as_ref(), cx),
            Step::Notifications => self.notifications(cx),
        };
        let colours = palette(cx);
        div()
            .id("join")
            .role(Role::Main)
            .size_full()
            .overflow_y_scroll()
            .bg(colours.background)
            .text_color(colours.text)
            .text_size(text(px(16.), cx))
            .line_height(text(px(24.), cx))
            .child(page)
    }
}

fn page(top: Pixels, gap: Pixels) -> Div {
    div().v_flex().min_h_full().px_5().pt(top).gap(gap)
}

fn heading(words: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let words = words.into();
    div()
        .id("heading")
        .role(Role::Heading)
        .aria_label(words.clone())
        .text_size(text(px(28.), cx))
        .line_height(text(px(36.), cx))
        .font_weight(FontWeight::SEMIBOLD)
        .child(words)
}

/// A button as wide as the page.
fn wide(button: Button, cx: &App) -> Button {
    button
        .w_full()
        .h(text(px(56.), cx).max(px(56.)))
        .rounded(px(16.))
}

fn request(
    words: &'static str,
    icon: &[u8],
    is_allowed: bool,
    ask: Rc<dyn Fn()>,
    cx: &App,
) -> impl IntoElement + use<> {
    let good = palette(cx).good;
    let state = if is_allowed {
        div()
            .h_flex()
            .gap(px(6.))
            .text_color(good)
            .text_size(text(px(15.), cx))
            .font_weight(FontWeight::SEMIBOLD)
            .child(Icon::default().data(CHECK).size_5())
            .child("Allowed")
            .into_any_element()
    } else {
        main_button(words, "Allow", cx)
            .h(px(48.))
            .px_5()
            .rounded(px(12.))
            .accessibility_label(format!("Allow: {words}"))
            .on_click(move |_, _, _| ask())
            .into_any_element()
    };

    div()
        .h_flex()
        .min_h(px(64.))
        .gap(px(14.))
        .child(Icon::default().data(icon).size_6().flex_none())
        .child(div().flex_1().min_w_0().child(words))
        .child(state)
}
