#![allow(clippy::unwrap_used)]

mod screen;

use gpui_kit::{Role, TestAppContext, VisualTestContext, px, size, test::TestQueryExt};
use runtime_app::window::{Page, Start};
use screen::{Screen, new_network};
use ui_appearance::{Accent, Theme, appearance, palette};

#[gpui_kit::test]
fn a_choice_changes_the_look_of_the_app_at_once_and_is_kept(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Appearance", cx);
    screen.click("Light", cx);
    assert!(!cx.update(|cx| palette(cx).dark));

    screen.click("Dark", cx);
    screen.click("Rose", cx);
    assert!(cx.update(|cx| palette(cx).dark));

    let kept = std::fs::read_to_string(screen.folder.path().join("appearance.json")).unwrap();
    let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(
        kept,
        serde_json::json!({ "theme": "dark", "accent": "rose" })
    );
    let chosen = cx.update(|cx| appearance(cx));
    assert_eq!((chosen.theme, chosen.accent), (Theme::Dark, Accent::Rose));
}

#[gpui_kit::test]
fn no_choice_leaves_the_window_at_any_width(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Appearance, new_network(), cx);
    for width in [px(360.), px(760.), px(1280.)] {
        let window = VisualTestContext::from_window(screen.window, cx);
        window.simulate_resize(size(width, px(800.)));
        let choices = screen.act(cx, |window, _| window.find_all_by_role(Role::RadioButton));
        let outside = choices
            .iter()
            .filter(|choice| choice.bounds().left() < px(0.) || choice.bounds().right() > width);
        assert_eq!((choices.len(), outside.count()), (27, 0), "{width}");
    }
}

#[test]
fn the_page_can_be_opened_by_its_name() {
    let start = Start::from_arguments(&["appearance".to_owned()]).unwrap();
    assert_eq!(start, Start::Page(Page::Appearance));
}
