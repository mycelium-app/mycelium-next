use std::{
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    App, Global, Hsla, Pixels, Rgba, SharedString, Window, WindowAppearance,
    base::{self, ReduceMotionPreference},
    component::{self, ThemeConfig, ThemeMode},
    px,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::{
    choice::{Accent, Appearance, ReduceMotion, Theme},
    file, fonts,
    palette::Palette,
    system,
};

/// The sizes an app's boards are drawn at, before the person's choice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub text: Pixels,
    pub code: Pixels,
}

struct Look {
    file: PathBuf,
    sizes: Sizes,
    chosen: Appearance,
    /// The choices that are not in the file, and why.
    unsaved: Option<(Map<String, Value>, io::Error)>,
    text_scale: f32,
    system_dark: bool,
    system_accent: Option<Hsla>,
    palette: Palette,
    _watcher: Option<RecommendedWatcher>,
}

impl Global for Look {}

const LOWEST_ROW: Pixels = px(24.);
const MINUTE: Duration = Duration::from_secs(60);

/// Shows the app as the person chose in `file`, now and whenever any app
/// changes it, and draws it again every minute, so that relative times stay
/// right. Call it once, after `gpui_kit::init` and before the first window.
///
/// In a test context it reads and saves the file, but follows neither the file
/// nor the desktop: gpui stops a test that another thread wakes.
pub fn init(file: PathBuf, sizes: Sizes, cx: &mut App) {
    fonts::add(cx);
    let file = fs::canonicalize(&file).unwrap_or(file);
    let scheduler = cx.background_executor().scheduler_executor();
    let follows = scheduler.scheduler().as_test().is_none();
    let watcher = follows.then(|| follow_file(&file, cx));
    let watcher = watcher.transpose().unwrap_or_else(|error| {
        log::warn!("Changes to {} are not followed: {error}", file.display());
        None
    });
    let chosen = file::read(&file).unwrap_or_else(|error| {
        log::warn!("{} cannot be read: {error}", file.display());
        Map::new()
    });
    cx.set_global(Look {
        file,
        sizes,
        chosen: Appearance::of(chosen),
        unsaved: None,
        text_scale: 1.,
        system_dark: is_dark(cx.window_appearance()),
        system_accent: None,
        palette: Palette::new(true, Accent::default(), None),
        _watcher: watcher,
    });
    show(cx);
    cx.observe_new::<base::Root>(|_, window, cx| {
        let Some(window) = window else {
            return;
        };

        let follow = |window: &mut Window, cx: &mut App| {
            cx.global_mut::<Look>().system_dark = is_dark(window.appearance());
            show(cx);
        };
        window.observe_window_appearance(follow).detach();
        window.defer(cx, follow);
    })
    .detach();

    if follows {
        system::follow_accent(cx, |accent, cx| {
            cx.global_mut::<Look>().system_accent = accent;
            show(cx);
        });
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(MINUTE).await;
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }
}

/// What the person chose.
pub fn appearance(cx: &App) -> Appearance {
    cx.global::<Look>().chosen
}

/// Changes the choice in every open app. If it cannot be saved, this app shows
/// it all the same, and the form says why.
pub fn change(cx: &mut App, edit: impl FnOnce(&mut Appearance)) {
    let look = cx.global_mut::<Look>();
    let before = look.chosen;
    edit(&mut look.chosen);
    let mut changes = look.chosen.changes_since(before);

    if changes.is_empty() {
        return;
    }

    if let Some((mut unsaved, _)) = look.unsaved.take() {
        unsaved.append(&mut changes);
        changes = unsaved;
    }

    match file::save(&look.file, &changes) {
        Ok(stored) => look.chosen = Appearance::of(stored),
        Err(error) => look.unsaved = Some((changes, error)),
    }

    show(cx);
}

pub(crate) fn unsaved(cx: &App) -> Option<&io::Error> {
    let unsaved = cx.global::<Look>().unsaved.as_ref();
    unsaved.map(|(_, reason)| reason)
}

pub(crate) fn desktop_accent(cx: &App) -> Option<Hsla> {
    cx.global::<Look>().system_accent
}

/// Makes all text larger or smaller than the person chose here, as a phone does for every
/// app. It is 1 until this is called.
pub fn scale_text(scale: f32, cx: &mut App) {
    cx.global_mut::<Look>().text_scale = scale;
    show(cx);
}

/// The colours to draw with now.
pub fn palette(cx: &App) -> &Palette {
    &cx.global::<Look>().palette
}

/// A text size of the boards, at the size the person chose.
pub fn text(size: Pixels, cx: &App) -> Pixels {
    size * scale_of_text(cx)
}

fn scale_of_text(cx: &App) -> f32 {
    let look = cx.global::<Look>();
    look.chosen.text_size.scale() * look.text_scale
}

/// The size of code, at the sizes the person chose.
pub fn code_size(cx: &App) -> Pixels {
    let look = cx.global::<Look>();
    text(look.sizes.code, cx) * look.chosen.code_size.scale()
}

/// The height of a row of the boards, at the density the person chose. Large
/// text makes it taller, and it is never too low to click.
pub fn row(height: Pixels, cx: &App) -> Pixels {
    let height = height * appearance(cx).density.scale() * scale_of_text(cx).max(1.);
    height.max(LOWEST_ROW)
}

fn follow_file(file: &Path, cx: &App) -> notify::Result<RecommendedWatcher> {
    let folder = file.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(folder)?;
    let name = file.file_name().map(ToOwned::to_owned);
    let (changed, mut changes) = mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let concerns_file = event.map_or(true, |event| {
            let named = event
                .paths
                .iter()
                .any(|path| path.file_name() == name.as_deref());
            event.need_rescan() || (named && !matches!(event.kind, EventKind::Access(_)))
        });

        if concerns_file {
            changed.send(()).ok();
        }
    })?;
    watcher.watch(folder, RecursiveMode::NonRecursive)?;
    cx.spawn(async move |cx| {
        while changes.recv().await.is_some() {
            cx.update(|cx| {
                let look = cx.global_mut::<Look>();
                let Ok(mut stored) = file::read(&look.file) else {
                    return;
                };

                if let Some((unsaved, _)) = &look.unsaved {
                    stored.extend(unsaved.clone());
                }

                let chosen = Appearance::of(stored);

                if chosen != look.chosen {
                    look.chosen = chosen;
                    show(cx);
                }
            });
        }
    })
    .detach();
    Ok(watcher)
}

fn is_dark(appearance: WindowAppearance) -> bool {
    ThemeMode::from(appearance).is_dark()
}

fn show(cx: &mut App) {
    let look = cx.global_mut::<Look>();
    let dark = match look.chosen.theme {
        Theme::System => look.system_dark,
        Theme::Light => false,
        Theme::Dark => true,
    };
    look.palette = Palette::new(dark, look.chosen.accent, look.system_accent);
    let palette = look.palette;
    let motion = match look.chosen.reduce_motion {
        ReduceMotion::System => ReduceMotionPreference::System,
        ReduceMotion::On => ReduceMotionPreference::Reduce,
        ReduceMotion::Off => ReduceMotionPreference::Allow,
    };
    let text_size = text(look.sizes.text, cx);
    let code_size = code_size(cx);
    base::set_reduce_motion_preference(motion, cx);
    let theme = component::Theme::global_mut(cx);
    theme.focus_ring = false;
    let (mode, config) = if dark {
        (ThemeMode::Dark, &mut theme.dark_theme)
    } else {
        (ThemeMode::Light, &mut theme.light_theme)
    };
    let mut new = config.as_ref().clone();
    new.font_family = Some(fonts::TEXT.into());
    new.font_size = Some(text_size.into());
    new.mono_font_family = Some(fonts::CODE.into());
    new.mono_font_size = Some(code_size.into());
    colour(&mut new, &palette);
    *config = Rc::new(new);
    component::Theme::change(mode, None, cx);
}

fn colour(config: &mut ThemeConfig, palette: &Palette) {
    let colours = &mut config.colors;
    colours.background = hex(palette.background);
    colours.foreground = hex(palette.text);
    colours.muted = hex(palette.raised);
    colours.muted_foreground = hex(palette.muted);
    colours.border = hex(palette.line);
    colours.ring = hex(palette.accent);
    colours.caret = hex(palette.text);
    colours.selection = hex(palette.selected);
    colours.primary = hex(palette.accent);
    colours.primary_hover = hex(palette.accent_hover);
    colours.primary_active = hex(palette.accent_hover);
    colours.primary_foreground = hex(palette.on_accent);
    colours.secondary = hex(palette.raised);
    colours.secondary_hover = hex(palette.hover);
    colours.secondary_active = hex(palette.hover);
    colours.secondary_foreground = hex(palette.text);
    colours.danger = hex(palette.bad);
    colours.danger_hover = hex(palette.bad);
    colours.danger_active = hex(palette.bad);
    colours.danger_foreground = hex(palette.background);
    colours.button_danger = hex(palette.danger);
    colours.button_danger_hover = hex(palette.danger_hover);
    colours.button_danger_active = hex(palette.danger_hover);
    colours.button_danger_foreground = hex(palette.on_danger);
    colours.warning = hex(palette.warning);
    colours.warning_foreground = hex(palette.background);
    colours.success = hex(palette.good);
    colours.success_foreground = hex(palette.background);
    colours.accent = hex(palette.hover);
    colours.accent_foreground = hex(palette.text);
    colours.popover = hex(palette.dialog);
    colours.popover_foreground = hex(palette.text);
    colours.input = hex(palette.control);
    colours.table_head = hex(palette.raised);
    colours.table_head_foreground = hex(palette.muted);
    colours.sidebar = hex(palette.side);
    colours.sidebar_foreground = hex(palette.soft);
    colours.sidebar_border = hex(palette.side);
    colours.sidebar_accent = hex(palette.selected);
    colours.sidebar_accent_foreground = hex(palette.text);
    colours.title_bar = hex(palette.side);
    colours.title_bar_border = hex(palette.side);
    colours.switch = hex(palette.switch_off);
    colours.scrollbar_thumb = hex(palette.scrollbar);
    colours.link = hex(palette.accent);
    colours.link_hover = hex(palette.accent_hover);
    colours.link_active = hex(palette.accent_hover);
    config.highlight = highlight(palette);
}

fn highlight(palette: &Palette) -> Option<component::highlighter::HighlightThemeStyle> {
    let syntax = &palette.syntax;
    let kinds: [(Hsla, &[&str]); 7] = [
        (syntax.keyword, &["keyword", "preproc", "tag"]),
        (syntax.kind, &["type", "enum", "constructor", "variant"]),
        (syntax.function, &["function", "attribute", "title"]),
        (
            syntax.number,
            &["number", "boolean", "constant", "string.escape"],
        ),
        (
            palette.good,
            &["string", "text.literal", "string.regex", "string.special"],
        ),
        (palette.muted, &["comment", "comment_doc"]),
        (palette.accent, &["link_uri", "link_text"]),
    ];
    let colours: serde_json::Map<_, _> = kinds
        .into_iter()
        .flat_map(|(colour, names)| {
            names
                .iter()
                .map(move |name| ((*name).to_owned(), json!({ "color": hex(colour) })))
        })
        .collect();
    let style = json!({
        "editor.background": hex(palette.code),
        "editor.foreground": hex(palette.text),
        "syntax": colours,
    });
    serde_json::from_value(style)
        .inspect_err(|error| log::error!("Code is shown without colours: {error}"))
        .ok()
}

fn hex(colour: Hsla) -> Option<SharedString> {
    let Rgba { r, g, b, .. } = colour.into();
    let [r, g, b] = [r, g, b].map(|part| (part * 255.).round() as u8);
    Some(format!("#{r:02x}{g:02x}{b:02x}").into())
}
