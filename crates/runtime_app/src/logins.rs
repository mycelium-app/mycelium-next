//! The logins that an account can have on one machine: one for chats in a sandbox
//! and one for the others. Each is signed in to on its own, and one is enough.

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
    },
    *,
};
use runtime_protocol::{
    account::{Login, LoginState, SignInEvent},
    command::MachineSummary,
    id::{AccountId, HarnessId},
};
use ui_appearance::{footer, main_button, palette, quiet_button, spoken};

use crate::{
    accounts::logins_on,
    icons,
    network::Network,
    sign_in::SignIn,
    widgets::{DialogTitle, state},
};

pub struct Logins {
    network: Entity<Network>,
    account: AccountId,
    harness: HarnessId,
    machine: MachineSummary,
    /// The one whose sign-in was opened last.
    opened: Option<Login>,
    /// Runtime takes a moment to report these.
    finished: Vec<Login>,
}

impl Logins {
    pub fn open(
        network: Entity<Network>,
        account: AccountId,
        harness: HarnessId,
        machine: MachineSummary,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = DialogTitle::HarnessOn {
            name: network.read(cx).harness_name(&harness).into(),
            harness: harness.clone(),
            machine: machine.name.clone().into(),
            look: network.read(cx).node_look(&machine.machine),
        };
        let view = cx.new(|cx: &mut Context<Self>| {
            cx.observe(&network, |_, _, cx| cx.notify()).detach();
            cx.subscribe(&network, |this, _, event: &SignInEvent, cx| {
                if *event == SignInEvent::Finished {
                    this.finished.extend(this.opened.take());
                    cx.notify();
                }
            })
            .detach();
            Self {
                network,
                account,
                harness,
                machine,
                opened: None,
                finished: Vec::new(),
            }
        });
        title.form().open(view, |_, _| {}, window, cx);
    }

    fn row(&self, login: Login, known: LoginState, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let (part, chats) = match login.sandboxed {
            true => ("sandbox", "Chats in a sandbox"),
            false => ("no-sandbox", "Chats without a sandbox"),
        };
        let known = match self.finished.contains(&login) {
            true => LoginState::SignedIn,
            false => known,
        };
        let text = match known {
            LoginState::SignedIn => "Signed in".to_owned(),
            LoginState::HarnessLogin => {
                let harness = self.network.read(cx).harness_name(&self.harness);
                format!("Uses {}'s {harness} login", self.machine.name)
            }
            LoginState::Expired => "Expired".to_owned(),
            LoginState::SignedOut | LoginState::Unknown => "Not signed in".to_owned(),
            LoginState::NotInstalled => "Not installed".to_owned(),
        };
        let told = format!("{chats}: {text}");
        let shown = match known {
            LoginState::SignedIn => state(icons::CHECK, colours.good, text),
            LoginState::Expired => state(icons::WARNING, colours.bad, text),
            _ => div().text_color(colours.muted).child(text),
        };
        let id = |what: &str| ElementId::Name(format!("{what}-{part}").into());
        let action = match known {
            LoginState::SignedIn | LoginState::Expired => "Sign in again",
            _ => "Sign in",
        };
        let sign_out = (known == LoginState::Expired).then(|| {
            let login = login.clone();
            Button::new(id("sign-out"))
                .ghost()
                .label("Sign out")
                .accessibility_label(format!("Sign out: {chats}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.network
                        .update(cx, |network, cx| network.sign_out(login.clone(), cx));
                }))
        });
        let button = match known {
            LoginState::SignedIn => Some(quiet_button(id("sign-in"), action, cx)),
            LoginState::NotInstalled => None,
            _ => Some(main_button(id("sign-in"), action, cx)),
        };
        let button = button.map(|button| {
            button
                .accessibility_label(format!("{action}: {chats}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.opened = Some(login.clone());
                    SignIn::open(this.network.clone(), login.clone(), window, cx);
                }))
        });
        div()
            .h_flex()
            .gap_4()
            .min_h(ui_appearance::row(px(52.), cx))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(chats))
                    .child(spoken(shown, id("state"), Role::Status, told)),
            )
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap_2()
                    .children(sign_out)
                    .children(button),
            )
    }
}

impl Render for Logins {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.read(cx);
        let logins = logins_on(network, self.account, &self.harness, &self.machine);
        let rows: Vec<Div> = logins
            .into_iter()
            .map(|(login, known)| self.row(login, known, cx))
            .collect();
        div()
            .v_flex()
            .gap(px(14.))
            .child(div().v_flex().gap_2().children(rows))
            .child(footer().mt(px(2.)).child(
                quiet_button("done", "Done", cx).on_click(|_, window, cx| window.close_dialog(cx)),
            ))
    }
}
