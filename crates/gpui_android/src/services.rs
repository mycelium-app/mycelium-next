//! What the app asks of the system: to open an address, to let the person pick images, and how
//! they want text and motion.

use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

use android_activity::AndroidApp;
use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use jni::{
    EnvUnowned, Outcome, jni_sig, jni_str,
    objects::{JObject, JObjectArray, JString, JValue},
};

use crate::java::with_activity;

type Picked = Result<Option<Vec<PathBuf>>>;

static PICKING: Mutex<Option<oneshot::Sender<Picked>>> = Mutex::new(None);

pub(crate) fn open_url(app: &AndroidApp, url: &str) {
    with_activity(app, "opening an address", |env, activity| {
        let url = env.new_string(url)?;
        let uri = env
            .call_static_method(
                jni_str!("android/net/Uri"),
                jni_str!("parse"),
                jni_sig!((url: "java.lang.String") -> "android.net.Uri"),
                &[JValue::Object(&url)],
            )?
            .l()?;
        let action = env.new_string("android.intent.action.VIEW")?;
        let intent = env.new_object(
            jni_str!("android/content/Intent"),
            jni_sig!((action: "java.lang.String", uri: "android.net.Uri") -> void),
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;
        env.call_method(
            activity,
            jni_str!("startActivity"),
            jni_sig!((intent: "android.content.Intent") -> void),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    });
}

/// Leaves the app as Android's back does: it stays open behind the screen before it.
pub(crate) fn leave(app: &AndroidApp) {
    with_activity(app, "leaving the app", |env, activity| {
        env.call_method(
            activity,
            jni_str!("moveTaskToBack"),
            jni_sig!((non_root: jboolean) -> jboolean),
            &[JValue::Bool(true)],
        )?;
        Ok(())
    });
}

/// Shows Android's own picker for images. `None` arrives when the person chose nothing.
pub(crate) fn pick_images(app: &AndroidApp) -> oneshot::Receiver<Picked> {
    let (sender, receiver) = oneshot::channel();
    *picking() = Some(sender);
    let shown = with_activity(app, "showing the picker for images", |env, activity| {
        env.call_method(activity, jni_str!("pickImages"), jni_sig!(() -> void), &[])?;
        Ok(())
    });
    if shown.is_none() {
        tell_picked(Err(anyhow!("Android could not show its images")));
    }

    receiver
}

/// The system's text size, where 1 is the usual one.
pub(crate) fn text_scale(app: &AndroidApp) -> Option<f32> {
    with_activity(app, "reading the text size", |env, activity| {
        let resources = env
            .call_method(
                activity,
                jni_str!("getResources"),
                jni_sig!(() -> "android.content.res.Resources"),
                &[],
            )?
            .l()?;
        let configuration = env
            .call_method(
                &resources,
                jni_str!("getConfiguration"),
                jni_sig!(() -> "android.content.res.Configuration"),
                &[],
            )?
            .l()?;
        env.get_field(&configuration, jni_str!("fontScale"), jni_sig!(jfloat))?
            .f()
    })
}

/// Whether the person turned animations off in the system's settings.
pub(crate) fn reduces_motion(app: &AndroidApp) -> bool {
    let animates = with_activity(app, "reading whether to animate", |env, _| {
        env.call_static_method(
            jni_str!("android/animation/ValueAnimator"),
            jni_str!("areAnimatorsEnabled"),
            jni_sig!(() -> jboolean),
            &[],
        )?
        .z()
    });
    animates == Some(false)
}

/// `GpuiActivity` calls it with the copies of the images, or null if one could not be read.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_hdvt_gpui_GpuiActivity_picked<'local>(
    mut env: EnvUnowned<'local>,
    _: JObject<'local>,
    paths: JObjectArray<'local, JString<'local>>,
) {
    let read = env.with_env(|env| -> Result<_, jni::errors::Error> {
        let mut read = Vec::new();
        for index in 0..paths.len(env)? {
            let path = paths.get_element(env, index)?;
            read.push(PathBuf::from(path.try_to_string(env)?));
        }

        Ok(read)
    });
    let picked = match read.into_outcome() {
        Outcome::Ok(paths) if paths.is_empty() => Ok(None),
        Outcome::Ok(paths) => Ok(Some(paths)),
        _ => Err(anyhow!(
            "Android could not read the image. Choose it again, or choose another one"
        )),
    };
    tell_picked(picked);
}

fn tell_picked(picked: Picked) {
    if let Some(sender) = picking().take() {
        sender.send(picked).ok();
    }
}

fn picking() -> MutexGuard<'static, Option<oneshot::Sender<Picked>>> {
    PICKING.lock().unwrap_or_else(PoisonError::into_inner)
}
