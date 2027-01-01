//! Android's back gesture, which `BackPreview` tells in its own thread.

use std::{
    cell::Cell,
    mem,
    sync::{Mutex, PoisonError},
};

use jni::{EnvUnowned, objects::JObject};

use crate::platform;

#[derive(Clone, Copy)]
pub(crate) enum Back {
    /// A picture of the window lies over it.
    Started {
        is_from_left: bool,
    },
    Ended {
        is_committed: bool,
    },
}

static HEARD: Mutex<Vec<Back>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, Default, PartialEq)]
enum Picture {
    #[default]
    None,
    Offered,
    Used,
}

thread_local! {
    static PICTURE: Cell<Picture> = const { Cell::new(Picture::None) };
}

/// Whether Android shows a picture of the window while the back gesture that starts now goes on.
/// Ask it only to draw what is behind the page that leaves.
pub fn shows_back_picture() -> bool {
    PICTURE.with(|picture| {
        let is_offered = picture.get() != Picture::None;
        if is_offered {
            picture.set(Picture::Used);
        }

        is_offered
    })
}

/// Returns what `starts` does, and whether it used the picture.
pub(crate) fn with_picture<T>(starts: impl FnOnce() -> T) -> (T, bool) {
    PICTURE.set(Picture::Offered);
    let result = starts();

    (result, PICTURE.take() == Picture::Used)
}

/// What the person did since the last call, in order.
pub(crate) fn heard() -> Vec<Back> {
    mem::take(&mut *HEARD.lock().unwrap_or_else(PoisonError::into_inner))
}

fn tell(back: Back) {
    HEARD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(back);
    platform::wake();
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_hdvt_gpui_GpuiActivity_backStarted(
    _: EnvUnowned<'_>,
    _: JObject<'_>,
    is_from_left: bool,
) {
    tell(Back::Started { is_from_left });
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_hdvt_gpui_GpuiActivity_backEnded(
    _: EnvUnowned<'_>,
    _: JObject<'_>,
    is_committed: bool,
) {
    tell(Back::Ended { is_committed });
}
