//! What the app asks of Android, through `System.kt`.

use std::{
    os::fd::{IntoRawFd, OwnedFd},
    sync::{Mutex, MutexGuard, PoisonError},
};

use gpui_kit::{Bounds, Hsla, Rgba, ScaledPixels};
use jni::{
    Env, JavaVM,
    errors::Error,
    jni_sig, jni_str,
    objects::{Global, JByteArray, JObject, JString, JValue},
    strings::JNIStr,
};
use runtime_protocol::{id::ChatId, notifications::Show};

use crate::buttons::answerable;

pub struct System {
    system: Global<JObject<'static>>,
    camera: Mutex<Option<Frame>>,
}

/// Where the picture of the camera goes, in pixels of the screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    /// Of the line in it, as Android writes a colour.
    colour: i32,
}

impl Frame {
    pub fn new(bounds: Bounds<ScaledPixels>, colour: Hsla) -> Self {
        let rounded = |length: ScaledPixels| length.as_f32().round() as i32;
        let rgba = u32::from(Rgba::from(colour));

        Self {
            left: rounded(bounds.origin.x),
            top: rounded(bounds.origin.y),
            width: rounded(bounds.size.width),
            height: rounded(bounds.size.height),
            colour: rgba.rotate_right(8).cast_signed(),
        }
    }
}

/// What Android knows of the other of the two apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Not installed, disabled, or a foreign app with its name.
    Gone,
    /// From before the apps shared a login.
    Old,
    There,
}

impl System {
    pub fn other(&self) -> Presence {
        let presence = self.ask("looking for the other app", |env, system| {
            env.call_method(system, jni_str!("other"), jni_sig!(() -> jint), &[])?
                .i()
        });

        match presence {
            Some(0) => Presence::Gone,
            Some(1) => Presence::Old,
            _ => Presence::There,
        }
    }

    /// Waits for the answer. `None` if the other app cannot be reached.
    pub fn ask_other(&self, question: &[u8], stream: Option<OwnedFd>) -> Option<Vec<u8>> {
        let answer = self.ask("asking the other app", |env, system| {
            let question = env.byte_array_from_slice(question)?;
            let stream = stream.map_or(-1, IntoRawFd::into_raw_fd);
            let answer = env
                .call_method(
                    system,
                    jni_str!("askOther"),
                    jni_sig!((question: [jbyte], stream: jint) -> [jbyte]),
                    &[JValue::Object(&question), JValue::Int(stream)],
                )?
                .l()?;
            if answer.is_null() {
                return Ok(None);
            }

            let answer = env.cast_local::<JByteArray>(answer)?;
            env.convert_byte_array(&answer).map(Some)
        });

        answer.flatten()
    }

    pub fn new(system: Global<JObject<'static>>) -> Self {
        Self {
            system,
            camera: Mutex::new(None),
        }
    }

    /// Returns whether a person can see it.
    pub fn show(&self, show: &Show) -> bool {
        let question = answerable(show);
        let question = question.and_then(|question| serde_json::to_string(question).ok());

        let shown = self.ask("showing a notification", |env, system| {
            let chat = env.new_string(show.chat.to_string())?;
            let title = env.new_string(&show.title)?;
            let text = env.new_string(&show.text)?;
            let question = match question {
                Some(question) => JObject::from(env.new_string(question)?),
                None => JObject::null(),
            };

            env.call_method(
                system,
                jni_str!("show"),
                jni_sig!((
                    chat: "java.lang.String", title: "java.lang.String", text: "java.lang.String",
                    question: "java.lang.String", needs_person: jboolean, sound: jboolean
                ) -> jboolean),
                &[
                    JValue::Object(&chat),
                    JValue::Object(&title),
                    JValue::Object(&text),
                    JValue::Object(&question),
                    JValue::Bool(show.needs_person),
                    JValue::Bool(show.sound),
                ],
            )?
            .z()
        });

        shown.unwrap_or(false)
    }

    /// Shows it unless something newer is shown for the chat.
    pub fn show_not_answered(&self, chat: ChatId, title: &str, text: &str) {
        self.ask("showing that an answer failed", |env, system| {
            let chat = env.new_string(chat.to_string())?;
            let title = env.new_string(title)?;
            let text = env.new_string(text)?;
            env.call_method(
                system,
                jni_str!("showNotAnswered"),
                jni_sig!((
                    chat: "java.lang.String", title: "java.lang.String", text: "java.lang.String"
                ) -> void),
                &[
                    JValue::Object(&chat),
                    JValue::Object(&title),
                    JValue::Object(&text),
                ],
            )?;
            Ok(())
        });
    }

    pub fn withdraw(&self, chat: ChatId) {
        self.ask("taking a notification off", |env, system| {
            let chat = env.new_string(chat.to_string())?;
            env.call_method(
                system,
                jni_str!("withdraw"),
                jni_sig!((chat: "java.lang.String") -> void),
                &[JValue::Object(&chat)],
            )?;
            Ok(())
        });
    }

    /// Takes off the notifications of all other chats that needed the person.
    pub fn withdraw_others(&self, waiting: &[ChatId]) {
        let waiting: Vec<_> = waiting.iter().map(ChatId::to_string).collect();
        self.ask("taking old notifications off", |env, system| {
            let waiting = env.new_string(waiting.join("\n"))?;
            env.call_method(
                system,
                jni_str!("withdrawOthers"),
                jni_sig!((waiting: "java.lang.String") -> void),
                &[JValue::Object(&waiting)],
            )?;
            Ok(())
        });
    }

    pub fn stay_awake(&self, is_needed: bool) {
        self.ask("keeping the phone awake", |env, system| {
            env.call_method(
                system,
                jni_str!("stayAwake"),
                jni_sig!((is_needed: jboolean) -> void),
                &[JValue::Bool(is_needed)],
            )?;
            Ok(())
        });
    }

    /// What the person calls this phone.
    pub fn name_of_phone(&self) -> String {
        let name = self.ask("reading the name of the phone", |env, system| {
            let name = env
                .call_method(
                    system,
                    jni_str!("nameOfPhone"),
                    jni_sig!(() -> "java.lang.String"),
                    &[],
                )?
                .l()?;
            env.cast_local::<JString>(name)?.try_to_string(env)
        });

        name.unwrap_or_else(|| "Android".to_owned())
    }

    /// Shows the camera there, and reads codes with it, once it is allowed.
    pub fn show_camera(&self, frame: Frame) {
        let last = self.camera().replace(frame);
        if last == Some(frame) {
            return;
        }

        self.ask("showing the camera", |env, system| {
            env.call_method(
                system,
                jni_str!("showCamera"),
                jni_sig!((left: jint, top: jint, width: jint, height: jint, colour: jint) -> void),
                &[
                    JValue::Int(frame.left),
                    JValue::Int(frame.top),
                    JValue::Int(frame.width),
                    JValue::Int(frame.height),
                    JValue::Int(frame.colour),
                ],
            )?;
            Ok(())
        });
    }

    pub fn hide_camera(&self) {
        let last = self.camera().take();
        if last.is_some() {
            self.tell("hideCamera", jni_str!("hideCamera"));
        }
    }

    pub fn ask_for_camera(&self) {
        self.tell("askForCamera", jni_str!("askForCamera"));
    }

    pub fn ask_for_notifications(&self) {
        self.tell("askForNotifications", jni_str!("askForNotifications"));
    }

    pub fn ask_for_background(&self) {
        self.tell("askForBackground", jni_str!("askForBackground"));
    }

    /// Starts or stops the service, as the person allows it.
    pub fn follow_connection(&self) {
        self.tell("followConnection", jni_str!("followConnection"));
    }

    fn camera(&self) -> MutexGuard<'_, Option<Frame>> {
        self.camera.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, what: &str, method: &JNIStr) {
        self.ask(what, |env, system| {
            env.call_method(system, method, jni_sig!(() -> void), &[])?;
            Ok(())
        });
    }

    fn ask<T>(
        &self,
        what: &str,
        body: impl FnOnce(&mut Env<'_>, &JObject<'static>) -> Result<T, Error>,
    ) -> Option<T> {
        let asked = JavaVM::singleton()
            .and_then(|vm| vm.attach_current_thread(|env| body(env, self.system.as_ref())));

        match asked {
            Ok(answer) => Some(answer),
            Err(error) => {
                log::warn!("{what} failed: {error}");
                None
            }
        }
    }
}
