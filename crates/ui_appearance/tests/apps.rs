#![allow(clippy::unwrap_used)]

use std::{
    cell::Cell,
    fs,
    path::Path,
    sync::{Barrier, mpsc},
    thread,
    time::Duration,
};

use gpui_kit::{App, Hsla, Rgba, TestAppContext, component::ActiveTheme, px};
use ui_appearance::{
    Accent, Appearance, ChatWidth, CodeSize, Density, ReduceMotion, Sizes, TextSize, Theme, Times,
    appearance, change, code_size, palette, row, scale_text, text,
};

const SIZES: Sizes = Sizes {
    text: px(14.),
    code: px(12.5),
};

fn start(file: &Path, cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| ui_appearance::init(file.to_owned(), SIZES, cx));
}

fn choose(cx: &mut TestAppContext, edit: impl FnOnce(&mut Appearance)) {
    cx.update(|cx| change(cx, edit));
}

fn hex(colour: Hsla) -> [u32; 3] {
    let Rgba { r, g, b, .. } = colour.into();
    [r, g, b].map(|part| (part * 255.).round() as u32)
}

/// An app without a window, that ends when it calls `quit`.
fn open_app(file: &Path, act: impl FnOnce(&mut App) + Send + 'static) {
    let file = file.to_owned();
    thread::spawn(move || {
        gpui_kit::platform::headless().run(move |cx| {
            gpui_kit::init(cx);
            ui_appearance::init(file, SIZES, cx);
            cx.spawn(async move |cx| cx.update(act)).detach();
        });
    });
}

fn when(
    cx: &mut App,
    shows: impl Fn(&App) -> bool + 'static,
    act: impl FnOnce(&mut App) + 'static,
) {
    let act = Cell::new(Some(act));
    cx.observe_global::<gpui_kit::component::Theme>(move |cx| {
        if shows(cx)
            && let Some(act) = act.take()
        {
            act(cx);
        }
    })
    .detach();
}

#[test]
fn a_choice_shows_in_another_open_app() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("settings/appearance.json");
    let (opened, is_open) = mpsc::channel();
    let (shown, is_shown) = mpsc::channel();
    let limit = Duration::from_secs(30);

    open_app(&file, move |cx| {
        let answer = |cx: &mut App| {
            change(cx, |chosen| chosen.theme = Theme::Dark);
            cx.quit();
        };
        when(cx, |cx| appearance(cx).accent == Accent::Rose, answer);
        opened.send(()).unwrap();
    });
    is_open.recv_timeout(limit).unwrap();
    open_app(&file, move |cx| {
        let report = move |cx: &mut App| {
            let same = hex(cx.theme().primary) == hex(palette(cx).accent);
            shown.send((appearance(cx).accent, same)).unwrap();
            cx.quit();
        };
        when(cx, |cx| cx.theme().is_dark(), report);
        change(cx, |chosen| {
            chosen.theme = Theme::Light;
            chosen.accent = Accent::Rose;
        });
    });

    let shown = is_shown.recv_timeout(limit).unwrap();
    assert_eq!(shown, (Accent::Rose, true));
}

#[gpui_kit::test]
fn every_choice_is_kept_after_a_restart(before: &mut TestAppContext, after: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    let chosen = Appearance {
        theme: Theme::Light,
        accent: Accent::System,
        text_size: TextSize::ExtraLarge,
        density: Density::Compact,
        chat_width: ChatWidth::Full,
        code_size: CodeSize::Bigger,
        reduce_motion: ReduceMotion::On,
        times: Times::Absolute,
    };
    start(&file, before);
    choose(before, |all| *all = chosen);
    start(&file, after);

    assert_eq!(after.update(|cx| appearance(cx)), chosen);
}

#[gpui_kit::test]
fn a_damaged_file_gives_the_defaults_and_waits_for_a_change(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    let damaged = b"{\"accent\": \"ro\xff";
    fs::write(&file, damaged).unwrap();
    start(&file, cx);
    choose(cx, |_| ());

    assert_eq!(cx.update(|cx| appearance(cx)), Appearance::default());
    assert_eq!(fs::read(&file).unwrap(), damaged);

    choose(cx, |chosen| chosen.accent = Accent::Amber);
    let kept: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(kept, serde_json::json!({ "accent": "amber" }));
}

#[gpui_kit::test]
fn what_a_newer_version_wrote_is_kept(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    fs::write(
        &file,
        r#"{"accent":"teal","times":7,"density":"compact","glow":["a"]}"#,
    )
    .unwrap();
    start(&file, cx);
    let read = cx.update(|cx| appearance(cx));
    let expected = Appearance {
        density: Density::Compact,
        ..Appearance::default()
    };
    assert_eq!(read, expected);

    choose(cx, |chosen| chosen.theme = Theme::Dark);
    let kept: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let expected = serde_json::json!({
        "accent": "teal", "times": 7, "density": "compact", "glow": ["a"], "theme": "dark"
    });
    assert_eq!(kept, expected);
}

#[gpui_kit::test]
fn a_choice_does_not_undo_one_the_app_has_not_seen(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    start(&file, cx);
    fs::write(&file, r#"{"theme":"dark"}"#).unwrap();
    choose(cx, |chosen| chosen.accent = Accent::Green);

    let chosen = cx.update(|cx| appearance(cx));
    assert_eq!((chosen.theme, chosen.accent), (Theme::Dark, Accent::Green));
}

#[test]
fn choices_made_at_the_same_moment_are_all_kept() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    let together = Barrier::new(2);

    for round in 0..20 {
        let theme = [Theme::Dark, Theme::Light][round % 2];
        let times = [Times::Absolute, Times::Relative][round % 2];
        thread::scope(|scope| {
            let choose_in_an_app = |edit: fn(&mut Appearance, Theme, Times)| {
                let mut cx = TestAppContext::single();
                start(&file, &mut cx);
                together.wait();
                choose(&mut cx, |chosen| edit(chosen, theme, times));
                cx.quit();
            };
            scope.spawn(move || choose_in_an_app(|chosen, theme, _| chosen.theme = theme));
            scope.spawn(move || choose_in_an_app(|chosen, _, times| chosen.times = times));
        });
        let kept: Appearance = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!((kept.theme, kept.times), (theme, times), "round {round}");
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_file_that_is_a_link_stays_one(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let kept = folder.path().join("kept.json");
    let link = folder.path().join("appearance.json");
    fs::write(&kept, "{}").unwrap();
    std::os::unix::fs::symlink(&kept, &link).unwrap();
    start(&link, cx);
    choose(cx, |chosen| chosen.accent = Accent::Rose);

    assert!(link.is_symlink());
    assert!(fs::read_to_string(&kept).unwrap().contains("rose"));
}

#[gpui_kit::test]
fn choices_that_cannot_be_saved_last_until_they_can(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("appearance.json");
    fs::create_dir(&file).unwrap();
    start(&file, cx);
    choose(cx, |chosen| chosen.theme = Theme::Dark);
    choose(cx, |chosen| chosen.accent = Accent::Rose);
    let chosen = cx.update(|cx| appearance(cx));
    assert_eq!((chosen.theme, chosen.accent), (Theme::Dark, Accent::Rose));

    fs::remove_dir(&file).unwrap();
    choose(cx, |chosen| chosen.times = Times::Absolute);
    let kept: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let expected = serde_json::json!({ "theme": "dark", "accent": "rose", "times": "absolute" });
    assert_eq!(kept, expected);
}

#[gpui_kit::test]
fn the_controls_of_gpui_component_can_be_read(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    start(&folder.path().join("appearance.json"), cx);

    for theme in [Theme::Light, Theme::Dark] {
        choose(cx, |chosen| chosen.theme = theme);
        cx.update(|cx| {
            let (theme, colours) = (cx.theme(), palette(cx));
            assert_eq!(hex(theme.danger), hex(colours.bad));
            assert_eq!(hex(theme.button_danger), hex(colours.danger));
            assert_eq!(hex(theme.button_danger_foreground), hex(colours.on_danger));
        });
    }
}

#[gpui_kit::test]
fn sizes_follow_the_choice(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    start(&folder.path().join("appearance.json"), cx);
    let sizes = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let theme = [cx.theme().font_size, cx.theme().mono_font_size];
            assert_eq!(theme, [text(px(14.), cx), code_size(cx)]);
            [theme[0], theme[1], row(px(40.), cx), row(px(26.), cx)].map(f32::from)
        })
    };
    let close = |found: [f32; 4], expected: [f32; 4]| {
        let near = found
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.01);
        assert!(near, "{found:?}, not {expected:?}");
    };
    close(sizes(cx), [14., 12.5, 40., 26.]);

    choose(cx, |chosen| {
        chosen.density = Density::Compact;
        chosen.text_size = TextSize::Small;
        chosen.code_size = CodeSize::Bigger;
    });
    close(sizes(cx), [12.6, 13.5, 32., 24.]);

    choose(cx, |chosen| {
        chosen.density = Density::Comfortable;
        chosen.text_size = TextSize::Large;
    });
    close(sizes(cx), [16.1, 17.25, 46., 29.9]);
}

#[gpui_kit::test]
fn a_phone_scales_text_on_top_of_the_choice(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    start(&folder.path().join("appearance.json"), cx);
    let sizes = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let theme = [cx.theme().font_size, cx.theme().mono_font_size];
            [theme[0], theme[1], row(px(40.), cx)].map(f32::from)
        })
    };

    cx.update(|cx| scale_text(2., cx));
    assert_eq!(sizes(cx), [28., 25., 80.]);
    choose(cx, |chosen| chosen.density = Density::Compact);
    assert_eq!(sizes(cx), [28., 25., 64.]);

    cx.update(|cx| scale_text(0.5, cx));
    assert_eq!(sizes(cx), [7., 6.25, 32.]);
}

#[gpui_kit::test]
fn motion_is_reduced_as_chosen(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    start(&folder.path().join("appearance.json"), cx);
    choose(cx, |chosen| chosen.reduce_motion = ReduceMotion::On);
    assert!(cx.update(|cx| cx.reduce_motion()));
    choose(cx, |chosen| chosen.reduce_motion = ReduceMotion::Off);
    assert!(!cx.update(|cx| cx.reduce_motion()));
}

#[gpui_kit::test]
fn the_system_theme_is_that_of_the_desktop_until_another_is_chosen(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    start(&folder.path().join("appearance.json"), cx);
    let dark = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            assert_eq!(palette(cx).dark, cx.theme().is_dark());
            palette(cx).dark
        })
    };
    assert!(!dark(cx));

    choose(cx, |chosen| chosen.theme = Theme::Dark);
    assert!(dark(cx));
    choose(cx, |chosen| chosen.theme = Theme::System);
    assert!(!dark(cx));
}
