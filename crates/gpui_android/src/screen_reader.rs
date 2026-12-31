//! TalkBack and the other accessibility services, through AccessKit. The adapter puts itself on
//! the activity's `SurfaceView`; it brings the one Java class it needs along.

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_android::{
    InjectingAdapter,
    jni::{JavaVM, errors::Result, objects::JObject},
};
use android_activity::AndroidApp;
use gpui::A11yCallbacks;

/// `GameActivity` keeps its view in a protected field, which JNI can read.
const VIEW: &str = "mSurfaceView";
const VIEW_CLASS: &str = "Lcom/google/androidgamesdk/GameActivity$InputEnabledSurfaceView;";

pub(crate) struct ScreenReader(InjectingAdapter);

struct Activated(Box<dyn Fn() -> Option<TreeUpdate> + Send>);

impl ActivationHandler for Activated {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        (self.0)()
    }
}

struct Asked(Box<dyn Fn(ActionRequest) + Send>);

impl ActionHandler for Asked {
    fn do_action(&mut self, request: ActionRequest) {
        (self.0)(request);
    }
}

impl ScreenReader {
    /// `None` when the view cannot be reached. The app then works without a screen reader.
    pub(crate) fn new(app: &AndroidApp, callbacks: A11yCallbacks) -> Option<Self> {
        let adapter = Self::inject(app, callbacks);
        if let Err(error) = &adapter {
            log::warn!("screen readers cannot read the app: {error}");
        }

        adapter.ok().map(Self)
    }

    fn inject(app: &AndroidApp, callbacks: A11yCallbacks) -> Result<InjectingAdapter> {
        // Safety: both pointers belong to `android-activity` and live as long as `app`. A
        // `JObject` does not delete its reference when it is dropped.
        let (vm, activity) = unsafe {
            (
                JavaVM::from_raw(app.vm_as_ptr().cast())?,
                JObject::from_raw(app.activity_as_ptr().cast()),
            )
        };
        let mut env = vm.attach_current_thread()?;
        let view = env.get_field(&activity, VIEW, VIEW_CLASS)?.l()?;
        let activated = Activated(callbacks.activation);
        let asked = Asked(callbacks.action);
        Ok(InjectingAdapter::new(&mut env, &view, activated, asked))
    }

    pub(crate) fn update(&mut self, update: TreeUpdate) {
        self.0.update_if_active(|| update);
    }
}
