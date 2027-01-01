#![allow(clippy::unwrap_used)]

use std::{fs, path::Path, rc::Rc, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Axis, BackGesturePhase, Context, Entity, Global,
    InteractiveElement, IntoElement, LongPressEvent, ParentElement, Pixels, PlatformInput, Point,
    Render, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, StatefulInteractiveElement,
    Styled, TestAppContext, TestSupportExt, TouchPhase, Window,
    base::{Root, ScrollableMask},
    component::Icon,
    div, point, px, size,
    test::{TestQueryExt, TestWindowExt},
    white,
};
use runtime_protocol::id::MachineId;
use ui_chat::{
    rows::document,
    swipe::{Pages, Sends, held, pages, set_back_picture, swiped, swiped_row},
    touch,
    view::SIZES,
};

const WIDTH: Pixels = px(360.);
const CODE: &str =
    "```\ncargo test -p ui_chat --test swipe -- something_wide_under_the_finger\n```";

/// Two pages beside each other, with something wide on the second and a row on the first.
struct Phone {
    pages: Pages,
    wide: ScrollHandle,
    sent: usize,
    is_held: bool,
}

impl Render for Phone {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let sends = Sends {
            name: "Archive".into(),
            icon: Icon::default(),
            act: Rc::new({
                let this = this.clone();
                move |_, cx| this.update(cx, |this, _| this.sent += 1)
            }),
        };
        let row = div().h(px(52.)).child("A row");
        let row = swiped_row("row", row, sends, window, cx);
        let holder = this.clone();
        let list = div()
            .id("list")
            .test_support()
            .aria_label("List")
            .relative()
            .size_full()
            .child(held(move |_, cx| {
                holder.update(cx, |this, _| this.is_held = true);
            }))
            .child(row);
        let wide = div()
            .relative()
            .h(px(100.))
            .child(
                div()
                    .id("wide")
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.wide)
                    .child(div().flex_none().w(px(900.)).h_full()),
            )
            .child(ScrollableMask::new(Axis::Horizontal, &self.wide));
        let chat = div()
            .id("chat")
            .test_support()
            .aria_label("Chat")
            .size_full()
            .child(wide)
            .child(document("code".into(), CODE, cx));

        let shown = self.pages.shown(window, cx);
        let (may, moved) = (this.clone(), this);
        let finger = swiped(
            "pages",
            move |way, cx| may.read(cx).pages.leads(way),
            move |swipe, _, cx| {
                moved.update(cx, |this, cx| {
                    this.pages.swipe(swipe, WIDTH, cx);
                    cx.notify();
                });
            },
            window,
            cx,
        );
        let mut all = [Some(list.into_any_element()), Some(chat.into_any_element())];
        let behind = shown.behind.and_then(|page| all[page].take());
        let front = all[shown.front].take().unwrap();
        div()
            .relative()
            .size_full()
            .child(finger)
            .child(pages(shown, front, behind, white()))
    }
}

struct Screen {
    phone: Entity<Phone>,
    window: AnyWindowHandle,
    _look: tempfile::TempDir,
}

impl Screen {
    fn at(page: usize, cx: &mut TestAppContext) -> Self {
        let look = tempfile::tempdir().unwrap();
        let file = look.path().join("appearance.json");
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            ui_appearance::init(file, SIZES, cx);
            touch::init(MachineId::new("phone-id"), cx);
        });
        let mut phone = None;
        let window = cx.open_window(size(WIDTH, px(720.)), |window, cx| {
            let view = cx.new(|_| Phone {
                pages: Pages::new(page, page),
                wide: ScrollHandle::new(),
                sent: 0,
                is_held: false,
            });
            phone = Some(view.clone());
            Root::new(view, window, cx)
        });
        let screen = Self {
            phone: phone.unwrap(),
            window: window.into(),
            _look: look,
        };
        screen.draw(cx);
        screen
    }

    fn draw(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn scroll(
        &self,
        phase: TouchPhase,
        (at, by): (Point<Pixels>, Point<Pixels>),
        source: ScrollSource,
        cx: &mut TestAppContext,
    ) {
        let event = ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(by),
            touch_phase: phase,
            source,
            ..ScrollEvent::default()
        };
        cx.update_window(self.window, |_, window, cx| {
            window.dispatch_event(PlatformInput::Scroll(event), cx);
        })
        .unwrap();
        self.draw(cx);
    }

    /// A finger that goes in steps of a tenth of a second, and has not let go.
    fn drag(&self, at: Point<Pixels>, steps: &[Point<Pixels>], cx: &mut TestAppContext) {
        for (index, by) in steps.iter().enumerate() {
            let phase = match index {
                0 => TouchPhase::Started,
                _ => TouchPhase::Moved,
            };
            self.scroll(phase, (at, *by), ScrollSource::Touch, cx);
            cx.executor().advance_clock(Duration::from_millis(100));
        }
    }

    fn let_go(&self, at: Point<Pixels>, cx: &mut TestAppContext) {
        let none = Point::default();
        self.scroll(TouchPhase::Ended, (at, none), ScrollSource::Touch, cx);
    }

    fn settle(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(touch::SLIDE);
        self.draw(cx);
        self.draw(cx);
    }

    fn seen(&self, cx: &mut TestAppContext) -> Vec<&'static str> {
        cx.update_window(self.window, |_, window, _| {
            let labels = ["List", "Chat"].into_iter();
            labels
                .filter(|label| !window.find_all_by_label(label).is_empty())
                .collect()
        })
        .unwrap()
    }

    fn back(&self, phase: BackGesturePhase, cx: &mut TestAppContext) {
        self.phone.update(cx, |phone, cx| {
            phone.pages.back(phase, cx);
            cx.notify();
        });
        self.draw(cx);
    }
}

const FREE: Point<Pixels> = point(px(50.), px(400.));
const WIDE: Point<Pixels> = point(px(50.), px(50.));
const IN_CODE: Point<Pixels> = point(px(50.), px(124.));
const ROW: Point<Pixels> = point(px(300.), px(20.));

fn right(by: f32) -> Point<Pixels> {
    point(px(by), px(0.))
}

#[gpui_kit::test]
fn a_page_follows_the_finger_with_the_one_behind_it(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    assert_eq!(screen.seen(cx), ["Chat"]);

    screen.drag(FREE, &[right(10.), right(90.)], cx);
    assert_eq!(screen.seen(cx), ["List", "Chat"]);
    let left = cx
        .update_window(screen.window, |_, window, _| {
            window.find_by_label("Chat").bounds().left()
        })
        .unwrap();
    assert_eq!(left, px(100.));

    screen.drag(FREE, &[], cx);
    screen.scroll(
        TouchPhase::Moved,
        (FREE, right(100.)),
        ScrollSource::Touch,
        cx,
    );
    screen.let_go(FREE, cx);
    screen.settle(cx);
    assert_eq!(screen.seen(cx), ["List"]);
}

#[gpui_kit::test]
fn a_page_stays_if_the_finger_lets_go_early(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.drag(FREE, &[right(10.), right(50.), right(0.), right(0.)], cx);
    screen.let_go(FREE, cx);
    screen.settle(cx);
    assert_eq!(screen.seen(cx), ["Chat"]);
}

#[gpui_kit::test]
fn the_speed_of_the_finger_counts(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.scroll(
        TouchPhase::Started,
        (FREE, right(10.)),
        ScrollSource::Touch,
        cx,
    );
    cx.executor().advance_clock(Duration::from_millis(50));
    screen.scroll(
        TouchPhase::Moved,
        (FREE, right(90.)),
        ScrollSource::Touch,
        cx,
    );
    cx.executor().advance_clock(Duration::from_millis(1));
    screen.let_go(FREE, cx);
    screen.settle(cx);
    assert_eq!(screen.seen(cx), ["List"]);
}

#[gpui_kit::test]
fn what_is_left_of_the_speed_moves_nothing(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.drag(WIDE, &[right(10.), right(200.)], cx);
    screen.let_go(WIDE, cx);
    let wide = screen.phone.read_with(cx, |phone, _| phone.wide.offset());
    screen.scroll(
        TouchPhase::Moved,
        (WIDE, right(-80.)),
        ScrollSource::Touch,
        cx,
    );
    screen.settle(cx);
    assert_eq!(screen.seen(cx), ["List"]);
    let after = screen.phone.read_with(cx, |phone, _| phone.wide.offset());
    assert_eq!(after, wide);
}

#[gpui_kit::test]
fn only_a_finger_that_goes_sideways_moves_a_page(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.drag(FREE, &[point(px(0.), px(20.)), right(200.)], cx);
    assert_eq!(screen.seen(cx), ["Chat"]);
    screen.let_go(FREE, cx);

    screen.drag(FREE, &[right(-10.), right(-200.)], cx);
    assert_eq!(screen.seen(cx), ["Chat"]);
    screen.let_go(FREE, cx);

    screen.scroll(
        TouchPhase::Started,
        (FREE, right(200.)),
        ScrollSource::Pointer,
        cx,
    );
    assert_eq!(screen.seen(cx), ["Chat"]);
}

#[gpui_kit::test]
fn something_wide_under_the_finger_scrolls_first(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    let wide = screen.phone.read_with(cx, |phone, _| phone.wide.clone());
    wide.set_offset(point(px(-100.), px(0.)));
    screen.draw(cx);

    screen.drag(WIDE, &[right(10.), right(200.)], cx);
    assert_eq!(wide.offset().x, px(0.));
    assert_eq!(screen.seen(cx), ["Chat"]);
    screen.let_go(WIDE, cx);

    screen.drag(WIDE, &[right(10.), right(50.)], cx);
    assert_eq!(screen.seen(cx), ["List", "Chat"]);
}

#[gpui_kit::test]
fn a_long_line_of_code_scrolls_under_the_finger(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.drag(IN_CODE, &[right(-10.), right(-60.)], cx);
    screen.let_go(IN_CODE, cx);

    screen.drag(IN_CODE, &[right(10.), right(100.)], cx);
    assert_eq!(screen.seen(cx), ["Chat"]);
    screen.let_go(IN_CODE, cx);

    screen.drag(IN_CODE, &[right(10.), right(50.)], cx);
    assert_eq!(screen.seen(cx), ["List", "Chat"]);
}

#[gpui_kit::test]
fn nothing_slides_with_reduced_motion(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let screen = Screen::at(1, cx);
    screen.phone.update(cx, |phone, cx| phone.pages.show(0, cx));
    screen.phone.update(cx, |_, cx| cx.notify());
    screen.draw(cx);
    assert_eq!(screen.seen(cx), ["List"]);
}

#[gpui_kit::test]
fn back_shows_the_page_behind_only_under_a_picture(cx: &mut TestAppContext) {
    let screen = Screen::at(1, cx);
    screen.back(BackGesturePhase::Started, cx);
    assert_eq!(screen.seen(cx), ["Chat"]);
    screen.back(BackGesturePhase::Cancelled, cx);

    cx.update(|cx| set_back_picture(|| true, cx));
    screen.back(BackGesturePhase::Started, cx);
    assert_eq!(screen.seen(cx), ["List"]);
    screen.back(BackGesturePhase::Cancelled, cx);
    assert_eq!(screen.seen(cx), ["Chat"]);

    screen.back(BackGesturePhase::Started, cx);
    screen.back(BackGesturePhase::Committed, cx);
    assert_eq!(screen.seen(cx), ["List"]);
}

#[gpui_kit::test]
fn a_row_goes_once_it_is_far_enough_to_the_left(cx: &mut TestAppContext) {
    let screen = Screen::at(0, cx);
    let sent = |cx: &mut TestAppContext| screen.phone.read_with(cx, |phone, _| phone.sent);

    screen.drag(ROW, &[right(-10.), right(-40.), right(0.), right(0.)], cx);
    screen.let_go(ROW, cx);
    assert_eq!(sent(cx), 0);

    screen.drag(ROW, &[right(10.), right(200.)], cx);
    screen.let_go(ROW, cx);
    assert_eq!(sent(cx), 0);

    screen.drag(ROW, &[right(-10.), right(-100.), right(0.), right(0.)], cx);
    screen.let_go(ROW, cx);
    assert_eq!(sent(cx), 1);
}

#[gpui_kit::test]
fn a_finger_that_rests_is_heard(cx: &mut TestAppContext) {
    let screen = Screen::at(0, cx);
    let taken = cx
        .update_window(screen.window, |_, window, cx| {
            let held = LongPressEvent {
                phase: TouchPhase::Started,
                start_position: FREE,
                position: FREE,
            };
            let result = window.dispatch_event(PlatformInput::LongPress(held), cx);
            result.default_prevented
        })
        .unwrap();
    assert!(taken);
    assert!(screen.phone.read_with(cx, |phone, _| phone.is_held));
}

#[gpui_kit::test]
fn what_was_done_can_be_undone_for_some_seconds(cx: &mut TestAppContext) {
    struct Bare;

    impl Render for Bare {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().relative().size_full().children(touch::undo(cx))
        }
    }

    struct Undone(usize);

    impl Global for Undone {}

    let look = tempfile::tempdir().unwrap();
    let file = look.path().join("appearance.json");
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        ui_appearance::init(file, SIZES, cx);
        touch::init(MachineId::new("phone-id"), cx);
        cx.set_global(Undone(0));
    });
    let window = cx.open_window(size(WIDTH, px(720.)), |window, cx| {
        let view = cx.new(|_| Bare);
        Root::new(view, window, cx)
    });
    let offer = |cx: &mut TestAppContext| {
        cx.update_window(window.into(), |_, window, cx| {
            let undo = |_: &mut Window, cx: &mut App| cx.global_mut::<Undone>().0 += 1;
            touch::offer_undo("Chat archived", undo, window, cx);
            window.render_frame(cx);
        })
        .unwrap();
    };
    let is_offered = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            !window.find_all_by_label("Undo").is_empty()
        })
        .unwrap()
    };

    offer(cx);
    assert!(is_offered(cx));
    cx.update_window(window.into(), |_, window, cx| {
        let button = window.find_by_label("Undo");
        assert!(button.bounds().size.height >= touch::PRESSED);
        window.click("undo", cx);
    })
    .unwrap();
    assert!(!is_offered(cx));
    assert_eq!(cx.read(|cx| cx.global::<Undone>().0), 1);

    offer(cx);
    cx.executor().advance_clock(Duration::from_secs(9));
    assert!(!is_offered(cx));
    assert_eq!(cx.read(|cx| cx.global::<Undone>().0), 1);
}

#[gpui_kit::test]
async fn a_written_file_reaches_the_document_that_was_chosen(cx: &mut TestAppContext) {
    fn saver(path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|_| "Choose another place".to_owned())
    }

    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("notes.md");
    fs::write(&file, "made up").unwrap();
    let finish = |cx: &mut TestAppContext| cx.update(|cx| touch::finish_saving(file.clone(), cx));

    assert_eq!(finish(cx).await, Ok(()));
    assert!(file.exists(), "a desktop has written the file itself");

    cx.update(|cx| touch::set_saver(saver, cx));
    assert_eq!(finish(cx).await, Ok(()));
    assert!(!file.exists());
    assert_eq!(finish(cx).await, Err("Choose another place".to_owned()));
}
