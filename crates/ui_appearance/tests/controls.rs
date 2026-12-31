#![allow(clippy::unwrap_used)]

mod support;

use std::{cell::RefCell, fs, rc::Rc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, ClickEvent, Context, Entity, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Point, Render, Role,
    StatefulInteractiveElement, Style, Styled, TestAppContext, VisualTestContext, Window,
    component::{
        StyledExt, WindowExt,
        input::{InputState, TextareaState},
    },
    div, point, px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};
use support::{act, heard};
use ui_appearance::{
    FormDialog, TextBox, busy, confirm_or, delete_button, dialog_footer, failure_notice,
    focus_line, icon_button, link, list_entry, main_button, palette, quiet_button, select,
    small_icon_button, text_field, unavailable,
};

const PICTURE: &[u8] = include_bytes!("../icons/down.svg");

type Told = Rc<RefCell<Vec<String>>>;

struct Page {
    told: Told,
    name: Entity<InputState>,
    about: Entity<TextareaState>,
    is_wrong: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let press = |what: &'static str| {
            let told = self.told.clone();
            move |_: &ClickEvent, _: &mut Window, _: &mut App| {
                told.borrow_mut().push(what.to_owned());
            }
        };
        let error = self
            .is_wrong
            .then(|| "Enter a name that nobody else has.".into());
        div()
            .v_flex()
            .size_full()
            .p_4()
            .gap_4()
            .line_height(px(20.))
            .child(text_field("Name", &self.name, error.as_ref(), cx))
            .child(TextBox::of_lines("About", &self.about))
            .child(main_button("save", "Save", cx).on_click(press("save")))
            .child(busy(main_button("busy", "Create", cx), true).on_click(press("busy")))
            .child(unavailable(quiet_button("off", "Check", cx), true).on_click(press("off")))
            .child(icon_button("edit", PICTURE, "Edit", cx).on_click(press("edit")))
            .child(small_icon_button("close", PICTURE, "Close", cx))
            .child(select("kind", "Kind", None, "Willow", cx))
            .child(
                link("open", "Open the chat", cx)
                    .on_click(press("open"))
                    .child("Open the chat"),
            )
            .child(
                list_entry("policies", "Policies", true, cx)
                    .on_click(press("policies"))
                    .child("Policies"),
            )
    }
}

fn open(is_wrong: bool, cx: &mut TestAppContext) -> (AnyWindowHandle, Told, tempfile::TempDir) {
    let folder = tempfile::tempdir().unwrap();
    let told = Told::default();
    let page = {
        let told = told.clone();
        move |window: &mut Window, cx: &mut Context<Page>| Page {
            told,
            name: cx.new(|cx| InputState::new(window, cx)),
            about: cx.new(|cx| TextareaState::new(window, cx)),
            is_wrong,
        }
    };
    let file = folder.path().join("appearance.json");
    fs::write(&file, r#"{"reduce_motion":"on"}"#).unwrap();
    let window = support::open(&file, px(860.), page, cx);
    (window, told, folder)
}

struct Form {
    told: Told,
    name: Entity<InputState>,
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let told = self.told.clone();
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Name", &self.name, None, cx))
            .child(
                list_entry("folder", "Folder willow", false, cx)
                    .on_click(move |_, _, _| told.borrow_mut().push("folder".into())),
            )
            .child(dialog_footer(main_button("create", "Create agent", cx), cx))
    }
}

fn open_form(dialog: FormDialog, window: AnyWindowHandle, told: &Told, cx: &mut TestAppContext) {
    let (submitted, closed, told) = (told.clone(), told.clone(), told.clone());
    act(window, cx, |window, cx| {
        let name = cx.new(|cx| InputState::new(window, cx));
        let form = cx.new(|_| Form { told, name });
        let submit =
            move |_: &mut Window, _: &mut App| submitted.borrow_mut().push("submit".into());
        dialog
            .on_close(move |_| closed.borrow_mut().push("closed".into()))
            .open(form, submit, window, cx);
    });
    act(window, cx, |_, _| ());
}

fn ask(window: AnyWindowHandle, told: &Told, cx: &mut TestAppContext) {
    let told = told.clone();
    act(window, cx, |window, cx| {
        confirm_or(
            "Delete “Release notes”?",
            "Its duty and schedule are deleted. Its chats stay.",
            "Delete",
            window,
            cx,
            move |answer, _, _| told.borrow_mut().push(answer.to_string()),
        );
    });
    act(window, cx, |_, _| ());
}

fn press_at(place: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.pointer_down(place, MouseButton::Left, cx);
    window.pointer_up(place, MouseButton::Left, cx);
}

fn is_open(window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
    act(window, cx, |window, cx| window.has_active_dialog(cx))
}

fn focused(label: &'static str, window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
    act(window, cx, |window, _| {
        window.find_by_label(label).focused() == Some(true)
    })
}

#[gpui_kit::test]
fn a_dialog_has_its_name_also_when_its_title_is_drawn_in_another_way(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    let dialog = FormDialog::new("Codex on atlas").title(|_| div().child("Codex").child("atlas"));
    open_form(dialog, window, &told, cx);

    let nodes = heard(window, cx);
    let names: Vec<_> = nodes
        .values()
        .filter(|node| node["role"] == "Dialog")
        .map(|node| node["label"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(names, ["Codex on atlas"]);
}

#[gpui_kit::test]
fn the_title_of_the_boards_takes_the_place_of_the_one_of_the_kit(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    let long = "A name that is so long that it does not fit in one line of the dialog at all";
    for name in ["New agent", long] {
        open_form(FormDialog::new(name), window, &told, cx);
        let (surface, title, name) = act(window, cx, |window, _| {
            (
                window.find("surface").bounds(),
                window.find("dialog-heading").bounds(),
                window.within("surface").find_by_label("Name").bounds(),
            )
        });

        assert_eq!(surface.size.width, px(480.));
        assert_eq!(title.left() - surface.left(), px(16.));
        assert!((title.top() - surface.top() - px(16.)).abs() < px(1.));
        assert!(name.top() > title.bottom());
        act(window, cx, |window, cx| window.close_dialog(cx));
    }
}

#[gpui_kit::test]
fn a_dialog_starts_in_its_first_field_and_only_escape_leaves_it(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    open_form(FormDialog::new("New agent"), window, &told, cx);

    act(window, cx, |window, cx| window.input("atlas", cx));
    let name = act(window, cx, |window, _| {
        let name = window.within("surface").find_by_label("Name");
        name.value().map(ToOwned::to_owned)
    });
    assert_eq!(name.as_deref(), Some("atlas"));
    act(window, cx, |window, cx| window.press("enter", cx));
    assert_eq!(*told.borrow(), ["submit"]);

    act(window, cx, |window, cx| {
        let outside = point(px(5.), px(450.));
        press_at(outside, window, cx);
    });
    assert!(is_open(window, cx));

    act(window, cx, |window, cx| window.press("escape", cx));
    assert!(!is_open(window, cx));
    assert_eq!(*told.borrow(), ["submit", "closed"]);
}

#[gpui_kit::test]
fn a_dialog_that_closes_easily_has_a_cross_and_closes_by_a_click_outside(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    let outside = point(px(5.), px(450.));
    for with_the_cross in [true, false] {
        let dialog = FormDialog::new("Appearance").that_closes_easily();
        open_form(dialog, window, &told, cx);
        let in_name = act(window, cx, |window, _| {
            let name = window.within("surface").find_by_label("Name");
            name.focused() == Some(true)
        });
        assert!(in_name);

        act(window, cx, |window, cx| {
            if with_the_cross {
                window.within("surface").click("close", cx);
            } else {
                press_at(outside, window, cx);
            }
        });
        assert!(!is_open(window, cx));
    }

    assert_eq!(*told.borrow(), ["closed", "closed"]);
}

#[gpui_kit::test]
fn enter_on_an_entry_opens_it_and_does_not_submit_the_dialog(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    open_form(FormDialog::new("New agent"), window, &told, cx);

    act(window, cx, |window, cx| window.press("tab", cx));
    act(window, cx, |window, cx| window.press("enter", cx));
    assert_eq!(*told.borrow(), ["folder"]);
}

#[gpui_kit::test]
fn a_question_says_what_it_asks_and_starts_on_cancel(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);
    ask(window, &told, cx);

    assert!(focused("Cancel", window, cx));
    let nodes = heard(window, cx);
    let question = nodes.values().find(|node| node["role"] == "AlertDialog");
    let question = question.unwrap();
    assert_eq!(question["label"], "Delete “Release notes”?");
    assert_eq!(
        question["description"],
        "Its duty and schedule are deleted. Its chats stay."
    );
}

#[gpui_kit::test]
fn a_notice_says_what_did_not_work_and_why(cx: &mut TestAppContext) {
    let (window, _told, _folder) = open(false, cx);
    act(window, cx, |window, cx| {
        let notice = failure_notice("The chat was not archived", "The disk is full");
        window.push_notification(notice, cx);
    });

    let nodes = heard(window, cx);
    let named = |node: &&serde_json::Value| node["label"] == "The chat was not archived";
    let notice = nodes.values().find(named).unwrap();
    assert_eq!(notice["role"], "Alert");
    assert_eq!(notice["description"], "The disk is full");
}

#[gpui_kit::test]
fn a_notice_fits_its_window_at_any_width(cx: &mut TestAppContext) {
    let (window, _told, _folder) = open(false, cx);
    act(window, cx, |window, cx| {
        let reason = "atlas is the only control plane node. Give another node that role first.";
        let notice = failure_notice("The role was not changed", reason).autohide(false);
        window.push_notification(notice, cx);
    });

    for (width, left) in [(360., 16.), (1280., 882.)] {
        let view = VisualTestContext::from_window(window, cx);
        view.simulate_resize(size(px(width), px(800.)));
        let alerts = act(window, cx, |window, _| window.find_all_by_role(Role::Alert));
        let edges = |bounds: Bounds<Pixels>| (bounds.left(), bounds.right());
        let notice = edges(alerts[0].bounds());
        assert_eq!(notice, (px(left), px(width - 16.)), "{width}");

        let (start, end) = edges(alerts[1].bounds());
        assert!(
            start > notice.0 && end < notice.1,
            "{width}: {start:?} to {end:?}"
        );
    }
}

#[gpui_kit::test]
fn a_question_hears_one_answer(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);

    for key in ["enter", "escape"] {
        ask(window, &told, cx);
        act(window, cx, |window, cx| window.press(key, cx));
        assert!(!is_open(window, cx), "{key}");
    }

    ask(window, &told, cx);
    act(window, cx, |window, cx| window.click("ok", cx));
    assert!(!is_open(window, cx));
    assert_eq!(*told.borrow(), ["false", "false", "true"]);
}

#[gpui_kit::test]
fn every_control_shows_a_line_while_the_keyboard_is_on_it(cx: &mut TestAppContext) {
    let (window, _, _folder) = open(false, cx);
    act(window, cx, |window, cx| window.press("tab", cx));
    let handle = cx.update(|cx| cx.focus_handle());
    act(window, cx, |window, cx| window.focus(&handle, cx));

    let mut lines = Vec::new();
    let mut edge = None;
    let mut window = VisualTestContext::from_window(window, cx);
    window.draw(Point::default(), size(px(860.), px(900.)), |window, cx| {
        let accent = palette(cx).accent;
        let mut look = |name: &'static str, style: Style| {
            let line = style.box_shadow.iter().find(|line| line.color == accent);
            lines.push((name, line.map(|line| (line.spread_radius, line.inset))));
            style.border_color == Some(accent)
        };
        macro_rules! look_at {
            ($name:literal, $control:expr) => {{
                let mut control = InteractiveElement::track_focus($control, &handle);
                let control = control.interactivity();
                look($name, control.compute_style(None, None, window, cx))
            }};
        }
        look_at!("main", main_button("a", "Save", cx));
        look_at!("quiet", quiet_button("a", "Check", cx));
        look_at!("delete", delete_button("a", "Delete", cx));
        look_at!("icon", icon_button("a", PICTURE, "Edit", cx));
        look_at!("small icon", small_icon_button("a", PICTURE, "Edit", cx));
        look_at!("select", select("a", "Kind", None, "Willow", cx));
        look_at!("other", focus_line(div(), cx));
        look_at!("entry", list_entry("a", "Policies", false, cx));
        edge = Some(look_at!("link", link("a", "Open", cx)));
        div()
    });

    let around = Some((px(4.), false));
    let expected = [
        ("main", around),
        ("quiet", around),
        ("delete", around),
        ("icon", around),
        ("small icon", around),
        ("select", around),
        ("other", around),
        ("entry", Some((px(2.), true))),
        ("link", None),
    ];
    assert_eq!(lines, expected);
    assert_eq!(edge, Some(true));
}

struct List;

impl Render for List {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .v_flex()
            .child(list_entry("shown", "Willow", true, cx))
            .child(list_entry("other", "Orion", false, cx))
    }
}

/// Whether the entry is drawn in the colour of a shown one, and in that of one
/// under the pointer.
fn colours_of(id: &'static str, window: AnyWindowHandle, cx: &mut TestAppContext) -> [bool; 2] {
    act(window, cx, |window, cx| {
        let colours = *palette(cx);
        let top = f32::from(window.find(id).bounds().top());
        let quads = window.painted_quads();
        let scale = window.scale_factor();
        [colours.selected, colours.hover].map(|colour| {
            quads.iter().any(|quad| {
                let is_here = (quad.bounds.origin.y.0 / scale - top).abs() < 1.;
                is_here && quad.background == colour.into()
            })
        })
    })
}

#[gpui_kit::test]
fn the_shown_entry_of_a_list_keeps_its_colour_under_the_pointer(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    let window = support::open(&file, px(860.), |_, _| List, cx);
    assert_eq!(colours_of("shown", window, cx), [true, false]);
    assert_eq!(colours_of("other", window, cx), [false, false]);

    act(window, cx, |window, cx| window.hover("shown", cx));
    assert_eq!(colours_of("shown", window, cx), [true, false]);

    act(window, cx, |window, cx| window.hover("other", cx));
    assert_eq!(colours_of("other", window, cx), [false, true]);
}

fn edges(window: AnyWindowHandle, cx: &mut TestAppContext) -> [bool; 3] {
    act(window, cx, |window, cx| {
        let colours = *palette(cx);
        let bounds = window.find_by_label("Name").bounds();
        let quads = window.painted_quads();
        let scale = window.scale_factor();
        [colours.control, colours.bad, colours.accent].map(|colour| {
            quads.iter().any(|quad| {
                let top = quad.bounds.origin.y.0 / scale;
                quad.border_color == colour && (top - f32::from(bounds.top())).abs() < 10.
            })
        })
    })
}

#[gpui_kit::test]
fn a_text_box_has_an_edge_that_shows_typing_and_a_mistake(cx: &mut TestAppContext) {
    let (window, _, _folder) = open(false, cx);
    assert_eq!(edges(window, cx), [true, false, false]);

    act(window, cx, |window, cx| {
        let name = window.find_by_label("Name").bounds().center();
        press_at(name, window, cx);
    });
    assert_eq!(edges(window, cx), [false, false, true]);
}

#[gpui_kit::test]
fn a_mistake_colours_the_edge_and_is_announced(cx: &mut TestAppContext) {
    let (window, _, _folder) = open(true, cx);

    assert_eq!(edges(window, cx), [false, true, false]);
    let nodes = heard(window, cx);
    let alert = nodes.values().find(|node| node["role"] == "Alert").unwrap();
    assert_eq!(alert["label"], "Enter a name that nobody else has.");
}

#[gpui_kit::test]
fn a_busy_or_unavailable_button_keeps_its_name_and_cannot_be_pressed(cx: &mut TestAppContext) {
    let (window, told, _folder) = open(false, cx);

    for label in [
        "Create",
        "Check",
        "Save",
        "Edit",
        "Open the chat",
        "Policies",
    ] {
        act(window, cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            press_at(place, window, cx);
        });
    }

    assert_eq!(*told.borrow(), ["save", "edit", "open", "policies"]);
}

#[gpui_kit::test]
fn controls_have_the_heights_of_the_boards(cx: &mut TestAppContext) {
    let (window, _, _folder) = open(false, cx);

    let heights = act(window, cx, |window, _| {
        ["save", "edit", "close", "kind", "open", "policies"]
            .map(|id| f32::from(window.find(id).bounds().size.height))
    });
    assert_eq!(heights, [32., 32., 24., 34., 32., 32.]);
    let links = act(window, cx, |window, _| window.find_all_by_role(Role::Link));
    assert_eq!(links.len(), 2);
}
