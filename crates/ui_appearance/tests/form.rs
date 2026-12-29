#![allow(clippy::unwrap_used)]

use std::{collections::BTreeMap, fs, path::Path};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, IntoElement, ParentElement, Pixels, Render, Role,
    Styled, TestAppContext, VisualTestContext, Window,
    base::Root,
    div, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use serde_json::{Map, Value};
use ui_appearance::{
    Accent, Appearance, AppearanceForm, ChatWidth, CodeSize, Density, ReduceMotion, Sizes,
    TextSize, Theme, Times, appearance, palette,
};

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p_4().child(AppearanceForm::on_page())
    }
}

fn open(file: &Path, width: Pixels, cx: &mut TestAppContext) -> AnyWindowHandle {
    let sizes = Sizes {
        text: px(14.),
        code: px(12.5),
    };
    cx.update(gpui_kit::init);
    cx.update(|cx| ui_appearance::init(file.to_owned(), sizes, cx));
    let window = cx.open_window(size(width, px(900.)), |window, cx| {
        let page = cx.new(|_| Page);
        Root::new(page, window, cx)
    });
    window.into()
}

fn act<R>(
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
    act: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.run_until_parked();
    let result = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx)
    });
    cx.run_until_parked();
    result.unwrap()
}

/// What the window tells a screen reader.
fn heard(window: AnyWindowHandle, cx: &mut TestAppContext) -> Map<String, Value> {
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    let tree = act(window, cx, |window, _| window.debug_a11y_tree_json());
    let mut tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let nodes = tree["nodes"].as_object_mut().unwrap();
    nodes
        .iter_mut()
        .map(|(id, node)| {
            let mut told = node["aria"].take();
            told["children"] = node["children"].take();
            (id.clone(), told)
        })
        .collect()
}

fn names<T: Copy>(all: &[T], label: fn(T) -> &'static str) -> Vec<&'static str> {
    all.iter().map(|&choice| label(choice)).collect()
}

#[gpui_kit::test]
fn a_click_chooses_each_option(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let window = open(&folder.path().join("appearance.json"), px(860.), cx);

    for choice in [
        "Theme: Dark",
        "Accent: Violet",
        "Text size: Large",
        "Density: Compact",
        "Chat width: Wide",
        "Code size: Smaller",
        "Reduce motion: On",
        "Times: Absolute",
    ] {
        act(window, cx, |window, cx| window.click(choice, cx));
    }

    let expected = Appearance {
        theme: Theme::Dark,
        accent: Accent::Violet,
        text_size: TextSize::Large,
        density: Density::Compact,
        chat_width: ChatWidth::Wide,
        code_size: CodeSize::Smaller,
        reduce_motion: ReduceMotion::On,
        times: Times::Absolute,
    };
    assert_eq!(cx.update(|cx| appearance(cx)), expected);
}

#[gpui_kit::test]
fn the_keyboard_reaches_and_changes_every_option(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let window = open(&folder.path().join("appearance.json"), px(860.), cx);

    for _ in 0..8 {
        act(window, cx, |window, cx| window.press("tab", cx));
        act(window, cx, |window, cx| window.press("right", cx));
    }

    let expected = Appearance {
        theme: Theme::Light,
        accent: Accent::Violet,
        text_size: TextSize::Large,
        density: Density::Compact,
        chat_width: ChatWidth::Wide,
        code_size: CodeSize::Bigger,
        reduce_motion: ReduceMotion::On,
        times: Times::Absolute,
    };
    assert_eq!(cx.update(|cx| appearance(cx)), expected);
}

#[gpui_kit::test]
fn a_screen_reader_hears_the_name_of_every_group_and_choice(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let window = open(&folder.path().join("appearance.json"), px(860.), cx);

    let nodes = heard(window, cx);
    let groups: BTreeMap<_, _> = nodes
        .values()
        .filter(|node| node["role"] == "RadioGroup")
        .map(|group| {
            let choices = group["children"].as_array().unwrap().iter();
            let choices = choices.map(|id| {
                let choice = &nodes[id.as_str().unwrap()];
                assert_eq!(choice["role"], "RadioButton");
                choice["label"].as_str().unwrap()
            });
            (group["label"].as_str().unwrap(), choices.collect())
        })
        .collect();
    let expected = BTreeMap::from([
        ("Theme", names(Theme::ALL, Theme::label)),
        ("Accent", names(Accent::ALL, Accent::label)),
        ("Text size", names(TextSize::ALL, TextSize::label)),
        ("Density", names(Density::ALL, Density::label)),
        ("Chat width", names(ChatWidth::ALL, ChatWidth::label)),
        ("Code size", names(CodeSize::ALL, CodeSize::label)),
        (
            "Reduce motion",
            names(ReduceMotion::ALL, ReduceMotion::label),
        ),
        ("Times", names(Times::ALL, Times::label)),
    ]);
    assert_eq!(groups, expected);
}

#[gpui_kit::test]
fn no_choice_leaves_a_narrow_window_with_the_largest_text(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    fs::write(&file, r#"{"text_size":"extra_large"}"#).unwrap();
    let window = open(&file, px(360.), cx);

    let choices = act(window, cx, |window, _| {
        window.find_all_by_role(Role::RadioButton)
    });
    let outside = choices
        .iter()
        .filter(|choice| choice.bounds().left() < px(0.) || choice.bounds().right() > px(360.));
    assert_eq!((choices.len(), outside.count()), (27, 0));
}

#[gpui_kit::test]
fn a_choice_that_cannot_be_saved_shows_and_a_screen_reader_says_so(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("taken"), "").unwrap();
    let window = open(&folder.path().join("taken/appearance.json"), px(860.), cx);
    act(window, cx, |window, cx| window.click("Theme: Dark", cx));

    assert!(cx.update(|cx| palette(cx).dark));
    let nodes = heard(window, cx);
    let alerts: Vec<_> = nodes
        .values()
        .filter(|node| node["role"] == "Alert")
        .map(|alert| alert["label"].as_str().unwrap())
        .collect();
    let [told] = alerts[..] else {
        panic!("{alerts:?}");
    };
    assert!(told.contains("could not be saved"), "{told}");
}
