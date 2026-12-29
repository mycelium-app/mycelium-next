use gpui_kit::{App, Hsla};

/// Calls `changed` with the accent colour of the desktop, now and whenever it
/// changes. A desktop without one never calls it.
#[cfg(target_os = "linux")]
pub(crate) fn follow_accent(cx: &App, changed: impl Fn(Option<Hsla>, &mut App) + 'static) {
    use ashpd::desktop::{Color, settings::Settings};
    use futures_util::StreamExt;
    use gpui_kit::Rgba;

    let colour = |colour: Color| {
        let parts = [colour.red(), colour.green(), colour.blue()];
        let [r, g, b] = parts.map(|part| part as f32);
        let known = parts.iter().all(|part| (0.0..=1.0).contains(part));
        known.then(|| Hsla::from(Rgba { r, g, b, a: 1. }))
    };
    cx.spawn(async move |cx| {
        let settings = Settings::new().await?;
        let mut changes = settings.receive_accent_color_changed().await?;

        if let Ok(now) = settings.accent_color().await {
            cx.update(|cx| changed(colour(now), cx));
        }

        while let Some(new) = changes.next().await {
            cx.update(|cx| changed(colour(new), cx));
        }

        Ok::<_, ashpd::Error>(())
    })
    .detach();
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn follow_accent(_: &App, _: impl Fn(Option<Hsla>, &mut App) + 'static) {}
