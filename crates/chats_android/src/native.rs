//! What Android tells the app, through `Native.kt`.

#![allow(unsafe_code)]

use std::{path::PathBuf, slice, sync::Once};

use jni::{
    EnvUnowned,
    errors::{Error, LogErrorAndDefault},
    objects::{JByteBuffer, JClass, JObject, JString},
};
use runtime_protocol::notifications::Answerable;
use runtime_viewer::scan;

use crate::{
    place::{self, Allowed, place},
    system::System,
};

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_start<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    application: JObject<'local>,
    system: JObject<'local>,
    folder: JString<'local>,
) {
    let started = env.with_env(|env| -> Result<(), Error> {
        gpui_android::init_log();
        let vm = env.get_java_vm()?;
        let application = env.new_global_ref(application)?.into_raw();
        // Safety: the reference is never deleted, and Android starts an app once.
        unsafe {
            ndk_context::initialize_android_context(vm.get_raw().cast(), application.cast());
        }
        let system = System::new(env.new_global_ref(system)?);
        let folder = PathBuf::from(folder.try_to_string(env)?);

        if let Err(error) = place::start(system, folder) {
            log::error!("the place in the network cannot be used: {error}");
        }

        Ok(())
    });
    started.resolve::<LogErrorAndDefault>();
}

/// `android-activity` sets the context itself when the first window opens, and
/// panics if there is one.
#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_leaveContextToWindow(
    _: EnvUnowned<'_>,
    _: JClass<'_>,
) {
    static LEFT: Once = Once::new();
    // Safety: `start` has set the context, and the window sets it again at once.
    LEFT.call_once(|| unsafe { ndk_context::release_android_context() });
}

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_hasJoined(_: EnvUnowned<'_>, _: JClass<'_>) -> bool {
    place().is_some_and(|place| place.machine().is_some())
}

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_setInFront(
    _: EnvUnowned<'_>,
    _: JClass<'_>,
    is_in_front: bool,
) {
    if let Some(place) = place() {
        place.set_in_front(is_in_front);
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_networkChanged(_: EnvUnowned<'_>, _: JClass<'_>) {
    if let Some(place) = place() {
        place.network_changed();
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_open<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    chat: JString<'local>,
) {
    let opened = env.with_env(|env| -> Result<(), Error> {
        let chat = chat.try_to_string(env)?.parse();
        if let (Some(place), Ok(chat)) = (place(), chat) {
            place.open_chat(chat);
        }

        Ok(())
    });
    opened.resolve::<LogErrorAndDefault>();
}

/// `question` is what `System::show` was given.
#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_answer<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    chat: JString<'local>,
    title: JString<'local>,
    question: JString<'local>,
    allows: bool,
) {
    let answered = env.with_env(|env| -> Result<(), Error> {
        let chat = chat.try_to_string(env)?.parse();
        let title = title.try_to_string(env)?;
        let question: Result<Answerable, _> = serde_json::from_str(&question.try_to_string(env)?);
        if let (Some(place), Ok(chat), Ok(question)) = (place(), chat, question) {
            place.answer(chat, title, question, allows);
        }

        Ok(())
    });
    answered.resolve::<LogErrorAndDefault>();
}

#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_setAllowed(
    _: EnvUnowned<'_>,
    _: JClass<'_>,
    is_camera_refused: bool,
    notifications: bool,
    background: bool,
) {
    if let Some(place) = place() {
        place.set_allowed(Allowed {
            is_camera_refused,
            notifications,
            background,
        });
    }
}

/// `picture` is a direct buffer with the brightness of each dot. Android does
/// not change it before this returns.
#[unsafe(no_mangle)]
extern "system" fn Java_mycelium_chats_Native_look<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    picture: JByteBuffer<'local>,
    width: i32,
    height: i32,
    stride: i32,
) {
    let looked = env.with_env(|env| -> Result<(), Error> {
        let start = env.get_direct_buffer_address(&picture)?;
        let length = env.get_direct_buffer_capacity(&picture)?;
        // Safety: the buffer is alive for this call, and has this length.
        let picture = unsafe { slice::from_raw_parts(start, length) };
        let [width, height, stride] = [width, height, stride].map(|side| side.max(0) as usize);

        if let (Some(place), Some(scanned)) = (place(), scan(picture, width, height, stride)) {
            place.set_scanned(scanned);
        }

        Ok(())
    });
    looked.resolve::<LogErrorAndDefault>();
}
