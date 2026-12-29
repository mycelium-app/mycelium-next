//! The dialog that takes the name and the value of a secret.

use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use runtime_protocol::id::GroupId;
use workspaces_protocol::{
    message::{SecretValue, What},
    record::{AssistantId, secret_name_problem},
};

use crate::{
    servers::Servers,
    widgets::{DIALOG_WIDTH, cancel, dialog_footer, main_button, open_dialog, text_field},
};

struct SecretForm {
    servers: Entity<Servers>,
    group: Option<GroupId>,
    assistant: AssistantId,
    /// The secret that gets a new value.
    known: Option<String>,
    name: Entity<InputState>,
    value: Entity<InputState>,
    name_problem: Option<SharedString>,
    value_problem: Option<SharedString>,
}

/// Asks for a new secret, or for a new value of the one with this name.
pub fn open_secret(
    servers: Entity<Servers>,
    group: Option<GroupId>,
    assistant: AssistantId,
    known: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match &known {
        Some(name) => format!("Replace {name}"),
        None => "New secret".to_owned(),
    };
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("SITE_TOKEN"));
    let value = cx.new(|cx| InputState::new(window, cx).masked(true));
    let first = if known.is_some() { &value } else { &name };
    first.update(cx, |input, cx| input.focus(window, cx));
    let view = cx.new(|_| SecretForm {
        servers,
        group,
        assistant,
        known,
        name,
        value,
        name_problem: None,
        value_problem: None,
    });
    let submit = view.clone();
    open_dialog(
        title,
        DIALOG_WIDTH,
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

impl SecretForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let typed = self.name.read(cx).value().trim().to_owned();
        let name = self.known.clone().unwrap_or(typed);
        let value = self.value.read(cx).value().trim().to_owned();
        self.name_problem = secret_name_problem(&name).map(SharedString::from);
        self.value_problem = value.is_empty().then(|| "Enter the value".into());
        cx.notify();
        if self.name_problem.is_some() {
            return self.name.update(cx, |input, cx| input.focus(window, cx));
        }

        if self.value_problem.is_some() {
            return self.value.update(cx, |input, cx| input.focus(window, cx));
        }

        let what = What::SaveSecret {
            assistant: self.assistant,
            name,
            value: SecretValue(value),
        };
        let group = self.group;
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
        window.close_dialog(cx);
    }
}

impl Render for SecretForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.known.is_none();
        let name = is_new.then(|| text_field("Name", &self.name, self.name_problem.as_ref(), cx));
        let value = text_field("Value", &self.value, self.value_problem.as_ref(), cx);
        div().v_flex().gap_4().children(name).child(value).child(
            dialog_footer().child(cancel(cx)).child(
                main_button("save-secret", "Save")
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            ),
        )
    }
}
