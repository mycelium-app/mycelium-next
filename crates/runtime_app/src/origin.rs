//! Where the values in a form came from. A form comes back as the person left it if
//! somebody else changed those settings before it was saved.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{
        WindowExt,
        button::{Button, ButtonVariants},
    },
    *,
};

use crate::{
    network::{Edit, Known, Network, Refused},
    widgets::{is_closing, problem},
};

type Load = dyn Fn(&mut Window, &mut App);

pub struct Origin {
    network: Entity<Network>,
    /// The settings as they were when the form was opened.
    shown: Known,
    load: Rc<Load>,
    /// Why nothing was saved. Only loading the new values helps then.
    changed: Option<SharedString>,
}

impl Origin {
    /// For a form that is opened now. `load` opens it with what the settings are then, or
    /// opens nothing if what the form changes was deleted.
    pub fn new(
        network: &Entity<Network>,
        load: impl Fn(&mut Window, &mut App) + 'static,
        cx: &mut App,
    ) -> Entity<Self> {
        let shown = network.read(cx).shown_settings();
        let network = network.clone();
        cx.new(|_| Self {
            network,
            shown,
            load: Rc::new(load),
            changed: None,
        })
    }

    /// Closes the dialog and saves. `show` opens the dialog of the same form again if
    /// somebody else changed the settings.
    pub fn save(
        origin: &Entity<Self>,
        edit: Edit,
        show: impl FnOnce(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let known = origin.read(cx);
        if known.changed.is_some() {
            return;
        }

        let (network, shown) = (known.network.clone(), known.shown.clone());
        window.close_dialog(cx);
        let changed = network.update(cx, |network, cx| network.save_form(edit, shown, cx));
        let origin = origin.clone();
        window
            .spawn(cx, async move |cx| {
                let Ok(why) = changed.await else {
                    return;
                };
                let _ = cx.update(|window, cx| {
                    origin.update(cx, |origin, _| origin.changed = Some(why.into()));
                    show(window, cx);
                });
            })
            .detach();
    }

    pub fn problem(&self, cx: &App) -> Option<ObservedElement<Stateful<Div>>> {
        let why = self.changed.clone()?;
        Some(problem("changed", why, cx))
    }

    /// The button that saves the form, or the one that loads the new values.
    pub fn button(&self, save: Button) -> Button {
        if self.changed.is_none() {
            return save;
        }

        let (network, load) = (self.network.clone(), self.load.clone());
        Button::new("load")
            .primary()
            .label("Load the new values")
            .on_click(move |_, window, cx| {
                if is_closing(window, cx) {
                    return;
                }

                window.close_dialog(cx);
                let (network, load) = (network.clone(), load.clone());
                window.defer(cx, move |window, cx| {
                    load(window, cx);
                    if is_closing(window, cx) {
                        network.update(cx, |_, cx| {
                            cx.emit(Refused {
                                title: "The change was not saved".to_owned(),
                                message: "Somebody else deleted it".to_owned(),
                                again: None,
                            });
                        });
                    }
                });
            })
    }
}
