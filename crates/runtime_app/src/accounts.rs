//! The accounts of the network, their usage, and where each is signed in.

use std::{collections::BTreeSet, rc::Rc};

use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, StyledExt, WindowExt,
        button::Button,
        input::InputState,
        menu::{DropdownMenu, PopupMenuItem},
        progress::Progress,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    account::{Login, LoginState, MonthSpending, Spending},
    agents,
    client::RequestError,
    command::{Command, ErrorReason, MachineSummary, SecretChange},
    id::{AccountId, HarnessId, Timestamp},
    mcp::Secret,
    providers,
    settings::{Account, AccountKind, ApiFormat, SettingId},
    usage::UsageWindow,
};
use serde::{Serialize, de::DeserializeOwned};
use ui_appearance::{
    agent_icon, appearance, busy, dialog_footer, field, filled_button, footer, main_button,
    palette, problem, provider_icon, quiet_button, spoken, text_field,
    times::{absolute, has_passed, moment},
    unavailable,
};

use crate::{
    icons::{self, icon},
    logins::Logins,
    looks::symbol_of,
    network::{
        Edit, Network, changing, is_free, load_missing_models, set, subscription, without_account,
    },
    origin::Origin,
    spending_limit::SpendingLimitForm,
    theme,
    usage_words::limit_name,
    widgets::{self, DialogTitle, after_menu, choice, dollars, header, is_closing, more, state},
    window::side_width,
};

/// From here on, an account is shown as nearly used up.
const NEARLY_USED_UP: u32 = 90;

/// The narrowest page that shows two cards beside each other.
const TWO_CARDS: Pixels = px(772.);

/// How an account is signed in on one machine. Chats with a policy and those
/// without have a login each, except where Runtime cannot enforce policies.
pub enum Signed {
    /// With all that there can be.
    In(Vec<Login>),
    /// With one of the two, which is enough for the chats that use it.
    Only(Login),
    /// At least one login has expired.
    Expired,
    /// Some chats use the login that the harness itself has.
    HarnessLogin,
    Out,
    /// Its sign-in is open.
    SigningIn,
    NotInstalled,
}

/// Which chats the only login of a machine is for.
pub fn only(login: &Login) -> &'static str {
    match login.sandboxed {
        true => "sandbox only",
        false => "no sandbox",
    }
}

pub fn signed(
    network: &Network,
    account: AccountId,
    harness: &HarnessId,
    machine: &MachineSummary,
) -> Signed {
    if network.is_signing_in(account, machine) {
        return Signed::SigningIn;
    }

    let logins = logins_on(network, account, harness, machine);
    let count = logins.len();
    let has = |state| logins.iter().any(|(_, known)| *known == state);
    if has(LoginState::NotInstalled) {
        return Signed::NotInstalled;
    }

    if has(LoginState::Expired) {
        return Signed::Expired;
    }

    if has(LoginState::HarnessLogin) {
        return Signed::HarnessLogin;
    }

    let signed_in = logins.into_iter();
    let signed_in = signed_in.filter(|(_, known)| *known == LoginState::SignedIn);
    let signed_in: Vec<Login> = signed_in.map(|(login, _)| login).collect();
    match signed_in.as_slice() {
        [] => Signed::Out,
        [login] if count > 1 => Signed::Only(login.clone()),
        _ => Signed::In(signed_in),
    }
}

/// The logins that an account can have on a machine, the one of chats in a sandbox
/// first. Both, until the machine has reported.
pub fn logins_on(
    network: &Network,
    account: AccountId,
    harness: &HarnessId,
    machine: &MachineSummary,
) -> Vec<(Login, LoginState)> {
    let status = network.account_status(account);
    let known = status.into_iter().flat_map(|status| &status.logins);
    let known: Vec<_> = known
        .filter(|login| login.machine == machine.machine)
        .collect();
    let state_of = |sandboxed: bool| {
        if known.is_empty() {
            return Some(LoginState::Unknown);
        }

        let mut known = known.iter();
        let login = known.find(|login| login.sandboxed == sandboxed)?;
        Some(login.state)
    };
    let logins = [true, false].into_iter().filter_map(|sandboxed| {
        let login = Login {
            machine: (!machine.is_this_machine).then(|| machine.machine.clone()),
            harness: harness.clone(),
            account: Some(account),
            sandboxed,
        };
        Some((login, state_of(sandboxed)?))
    });
    logins.collect()
}

pub struct AccountsPage {
    network: Entity<Network>,
}

impl AccountsPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |this, _, cx| {
            this.load_models(cx);
            cx.notify();
        })
        .detach();
        Self { network }
    }

    /// The limits that count one model are shown with its name.
    fn load_models(&self, cx: &mut Context<Self>) {
        let network = self.network.read(cx);
        let ids = network.accounts().into_iter().map(|(id, _)| id);
        let accounts = ids.filter(|id| {
            let usage = network.account_status(*id).map(|status| &status.usage);
            usage.is_some_and(|usage| usage.iter().any(|window| window.model.is_some()))
        });
        let accounts = accounts.collect();
        load_missing_models(&self.network, accounts, cx);
    }

    fn card(
        &self,
        id: AccountId,
        account: &Account,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let status = network.account_status(id).cloned();
        let machines = network.machines().unwrap_or_default().to_vec();
        let (picture, kind) = match &account.kind {
            AccountKind::Subscription { harness } | AccountKind::Free { harness } => (
                agent_icon(harness.as_str(), cx),
                network.harness_name(harness),
            ),
            AccountKind::ApiKey { address, .. } => {
                (icons::of_address(address, cx), address.clone())
            }
        };
        let name = format!("{}, {kind}", account.name);
        let usage = status.iter().flat_map(|status| &status.usage);
        let usage: Vec<AnyElement> = usage
            .enumerate()
            .map(|(place, window)| {
                let model = window.model.as_ref().zip(subscription(account));
                let model = model
                    .and_then(|(model, harness)| network.name_of_limited_model(id, harness, model));
                let name = limit_name(window, model.as_deref());
                usage_bar(id, place, name, window, cx)
            })
            .collect();
        let spending = status.as_ref().and_then(|status| status.spending.as_ref());
        let of_key = spending.and_then(|spending| of_key(id, spending, cx));
        let month = status
            .as_ref()
            .and_then(|status| status.through_runtime.as_ref());
        let limit = account.monthly_limit;
        let month_shown = month
            .filter(|_| limit.is_some() || of_key.is_none())
            .map(|month| through_runtime(id, month, limit, cx));
        let is_at_limit = month
            .zip(limit)
            .is_some_and(|(month, limit)| month.used >= limit);
        let credits = status.as_ref().and_then(|status| status.credits_left);
        let credits = credits.map(|left| {
            let id = format!("credits-{id}");
            amount(id, "Credits left".to_owned(), left, cx)
        });
        let key_works = status.as_ref().and_then(|status| status.key_works);
        let key_works = key_works.filter(|works| !(*works && is_at_limit));
        let logins = subscription(account).cloned().map(|harness| {
            let machines = machines.iter();
            let logins = machines.map(|machine| self.machine_chip(id, &harness, machine, cx));
            div().h_flex().flex_wrap().gap(px(6.)).children(logins)
        });
        let menu = can_change.then(|| self.menu(id, account, &name, month.is_some(), cx));
        div()
            .id(ElementId::Name(format!("account-{id}").into()))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(name))
            .v_flex()
            .gap_3()
            .min_w_0()
            .px_4()
            .py(px(14.))
            .rounded(px(10.))
            .bg(colours.raised)
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(picture.size(px(26.)).flex_none())
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ui_appearance::text(px(14.), cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(account.name.clone()),
                            )
                            .child(div().truncate().text_color(colours.muted).child(kind)),
                    )
                    .children(menu),
            )
            .children(usage)
            .children(credits)
            .children(of_key)
            .children(month_shown)
            .children(logins)
            .children(key_works.map(|works| key_state(id, works, cx)))
            .children(is_at_limit.then(|| at_limit(id, cx)))
    }

    /// Where the account is signed in on one machine, for both kinds of chats.
    fn machine_chip(
        &self,
        account: AccountId,
        harness: &HarnessId,
        machine: &MachineSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let id = ElementId::Name(format!("login-{account}-{}", machine.machine).into());
        let name = &machine.name;
        let named = |text: String| {
            div()
                .h_flex()
                .gap(px(6.))
                .child(symbol_of(self.network.read(cx), &machine.machine, cx))
                .child(text)
        };
        let chip = |picture: &[u8], colour: Hsla, text: String, label: String| {
            filled_button(id.clone(), colours.chip, colours.hover, colours.text, cx)
                .icon(icon(picture).text_color(colour))
                .child(named(text))
                .accessibility_label(label)
        };
        let still = |text: String| {
            div()
                .id(id.clone())
                .test_support()
                .role(Role::Status)
                .aria_label(SharedString::from(text.clone()))
                .h_flex()
                .h(ui_appearance::row(px(28.), cx))
                .px(px(10.))
                .rounded_md()
                .bg(colours.chip)
                .text_color(colours.muted)
                .child(named(text))
                .into_any_element()
        };
        let network = self.network.read(cx);
        let open = {
            let (network, harness) = (self.network.clone(), harness.clone());
            let machine = machine.clone();
            move |window: &mut Window, cx: &mut App| {
                let (harness, machine) = (harness.clone(), machine.clone());
                Logins::open(network.clone(), account, harness, machine, window, cx);
            }
        };
        let signed_in = |text: String, label: String, action: &'static str, logins: Vec<Login>| {
            let network = self.network.clone();
            let open = open.clone();
            chip(icons::CHECK, colours.good, text, label)
                .dropdown_menu(move |menu, _, _| {
                    let open = open.clone();
                    let (network, logins) = (network.clone(), logins.clone());
                    menu.item(
                        PopupMenuItem::new(action)
                            .on_click(after_menu(move |window, cx| open(window, cx))),
                    )
                    .item(
                        PopupMenuItem::new("Sign out")
                            .danger()
                            .on_click(move |_, _, cx| {
                                network.update(cx, |network, cx| {
                                    for login in &logins {
                                        network.sign_out(login.clone(), cx);
                                    }
                                });
                            }),
                    )
                })
                .into_any_element()
        };
        let (text, label) = match signed(network, account, harness, machine) {
            Signed::In(logins) => {
                let label = format!("{name}, signed in");
                return signed_in(name.clone(), label, "Sign in again", logins);
            }
            Signed::Only(login) => {
                let text = format!("{name}: {}", only(&login));
                let chats = match login.sandboxed {
                    true => "in a sandbox",
                    false => "without a sandbox",
                };
                let label = format!("{name}, signed in for chats {chats} only");
                return signed_in(text, label, "Sign in", vec![login]);
            }
            Signed::Expired => {
                let text = format!("{name}: sign in again");
                return chip(icons::WARNING, colours.bad, text.clone(), text)
                    .on_click(move |_, window, cx| open(window, cx))
                    .into_any_element();
            }
            Signed::NotInstalled => return still(format!("{name}: not installed")),
            Signed::SigningIn => return still(format!("{name}: signing in")),
            Signed::HarnessLogin => {
                let harness = network.harness_name(harness);
                let text = format!("Uses {name}'s {harness} login");
                let label = format!("{text}, sign in");
                (text, label)
            }
            Signed::Out => (name.clone(), format!("Sign in on {name}")),
        };
        chip(icons::ADD, colours.muted, text, label)
            .text_color(colours.muted)
            .on_click(move |_, window, cx| open(window, cx))
            .into_any_element()
    }

    fn menu(
        &self,
        id: AccountId,
        account: &Account,
        name: &str,
        has_prices: bool,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let network = self.network.clone();
        let account = account.clone();
        let id_of = |part: &str| ElementId::Name(format!("{part}-{id}").into());
        more(id_of("more"), name, cx).dropdown_menu(move |menu, _, _| {
            let has_key = subscription(&account).is_none();
            let can_limit = has_key && (has_prices || account.monthly_limit.is_some());
            let item = |label: &'static str, open: fn(Target, &mut Window, &mut App)| {
                let target = Target {
                    network: network.clone(),
                    id,
                    account: account.clone(),
                };
                PopupMenuItem::new(label).on_click(after_menu(move |window, cx| {
                    open(target.clone(), window, cx)
                }))
            };
            menu.item(item("Rename", rename))
                .when(has_key, |menu| menu.item(item("Replace key", replace_key)))
                .when(can_limit, |menu| {
                    menu.item(item("Set a spending limit", limit_spending))
                })
                .item(item("Delete", confirm_delete).danger())
        })
    }
}

impl Render for AccountsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let mut accounts = network.accounts();
        accounts.retain(|(_, account)| !is_free(account));
        let is_empty = accounts.is_empty() && network.is_read();
        let cards: Vec<AnyElement> = accounts
            .iter()
            .map(|(id, account)| self.card(*id, account, can_change, cx).into_any_element())
            .collect();
        let space = window.viewport_size().width - side_width(window);
        let fits_two = space >= ui_appearance::text(TWO_CARDS, cx);
        let columns = if fits_two { 2 } else { 1 };
        let open = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            AccountForm::open(this.network.clone(), window, cx);
        };
        div()
            .v_flex()
            .size_full()
            .child(
                header("Accounts", cx)
                    .h_auto()
                    .min_h(px(56.))
                    .flex_wrap()
                    .py_2()
                    .when(can_change, |this| {
                        this.child(
                            main_button("add-account", "Add account", cx)
                                .icon(icon(icons::ADD))
                                .on_click(
                                    cx.listener(move |this, _, window, cx| open(this, window, cx)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("accounts")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(20.))
                    .pb(px(20.))
                    .when(is_empty, |this| {
                        this.child(
                            div()
                                .text_color(colours.muted)
                                .child("There are no accounts yet"),
                        )
                    })
                    .child(div().grid().grid_cols(columns).gap_3().children(cards)),
            )
    }
}

fn usage_bar(
    account: AccountId,
    place: usize,
    name: String,
    window: &UsageWindow,
    cx: &App,
) -> AnyElement {
    let percent = window.used.0 / 100;
    let label = resets(name, window.resets_at, cx);
    let shown = format!("{percent}%");
    bar(
        format!("usage-{account}-{place}"),
        label,
        percent,
        shown,
        cx,
    )
}

/// What the provider says about the key, if that has a limit there.
fn of_key(account: AccountId, spending: &Spending, cx: &App) -> Option<AnyElement> {
    let Spending::OfLimit {
        used,
        limit,
        resets_at,
    } = spending
    else {
        return None;
    };

    let label = resets("Used of the key's limit".to_owned(), *resets_at, cx);
    let id = format!("spent-{account}");
    Some(of_limit(id, label, *used, *limit, cx))
}

/// What this month cost so far, and the person's limit for it.
fn through_runtime(
    account: AccountId,
    month: &MonthSpending,
    limit: Option<u64>,
    cx: &App,
) -> AnyElement {
    let id = format!("month-{account}");
    let Some(limit) = limit else {
        let since = absolute(month.since.0, &widgets::now());
        let label = format!("Spent through Runtime since {since}");
        return amount(id, label, month.used, cx);
    };

    let label = format!(
        "Spent through Runtime, limit {}",
        reset_time(month.resets_at, cx)
    );
    of_limit(id, label, month.used, limit, cx)
}

fn of_limit(id: String, label: String, used: u64, limit: u64, cx: &App) -> AnyElement {
    let percent = used.saturating_mul(100) / limit.max(1);
    let percent = u32::try_from(percent.min(100)).unwrap_or(100);
    let shown = format!("{} of {}", dollars(used), dollars(limit));
    bar(id, label, percent, shown, cx)
}

fn amount(id: String, label: String, amount: u64, cx: &App) -> AnyElement {
    let shown = dollars(amount);
    let told = format!("{label}: {shown}");
    let content = div()
        .v_flex()
        .gap(px(6.))
        .child(quiet(label, cx))
        .child(shown);
    spoken(content, ElementId::Name(id.into()), Role::Label, told).into_any_element()
}

fn resets(label: String, at: Option<Timestamp>, cx: &App) -> String {
    let Some(at) = at else {
        return label;
    };

    format!("{label}, {}", reset_time(at, cx))
}

fn reset_time(at: Timestamp, cx: &App) -> String {
    let now = widgets::now();
    let verb = if has_passed(at.0, &now) {
        "reset"
    } else {
        "resets"
    };
    let when = moment(at.0, &now, appearance(cx).times);
    format!("{verb} {when}")
}

fn quiet(text: String, cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .text_size(theme::small_text(cx))
        .text_color(colours.muted)
        .child(text)
}

fn bar(id: String, label: String, percent: u32, shown: String, cx: &App) -> AnyElement {
    let colours = *palette(cx);
    let colour = if percent >= NEARLY_USED_UP {
        colours.warning
    } else {
        colours.accent
    };
    div()
        .v_flex()
        .gap(px(6.))
        .child(quiet(label.clone(), cx))
        .child(
            div()
                .h_flex()
                .flex_wrap()
                .gap_x(px(10.))
                .child(
                    div().flex_1().min_w(px(60.)).child(
                        Progress::new(ElementId::Name(id.into()))
                            .value(percent as f32)
                            .h(px(6.))
                            .color(colour)
                            .accessibility_label(format!("{label}: {shown}")),
                    ),
                )
                .child(
                    div()
                        .min_w(ui_appearance::text(px(32.), cx))
                        .text_right()
                        .child(shown),
                ),
        )
        .into_any_element()
}

fn key_state(account: AccountId, works: bool, cx: &App) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let (picture, colour, text) = match works {
        true => (icons::CHECK, colours.good, "Key works"),
        false => (icons::WARNING, colours.bad, "Key rejected"),
    };
    let id = ElementId::Name(format!("key-{account}").into());
    spoken(state(picture, colour, text), id, Role::Label, text)
}

fn at_limit(account: AccountId, cx: &App) -> ObservedElement<Stateful<Div>> {
    let text = "Limit reached, not used until it resets";
    let id = ElementId::Name(format!("at-limit-{account}").into());
    let shown = state(icons::WARNING, palette(cx).warning, text);
    spoken(shown, id, Role::Label, text)
}

#[derive(Clone)]
struct Target {
    network: Entity<Network>,
    id: AccountId,
    account: Account,
}

fn rename(target: Target, window: &mut Window, cx: &mut App) {
    let Target { network, id, .. } = target;
    let renamed = Renamed {
        id: SettingId::Account(id),
        name: |account: &mut Account| &mut account.name,
    };
    NameForm::rename("Rename account", network, renamed, |_| None, window, cx);
}

fn confirm_delete(target: Target, window: &mut Window, cx: &mut App) {
    let Target {
        network,
        id,
        account,
    } = target;
    let routes = network.read(cx).routes().into_iter();
    let routes: Vec<String> = routes
        .filter(|(_, route)| {
            let mut choices = route.steps.iter().flat_map(|step| &step.choices);
            choices.any(|choice| choice.account == id)
        })
        .map(|(_, route)| route.name)
        .collect();
    let consequence = if routes.is_empty() {
        "This cannot be undone.".to_owned()
    } else {
        format!(
            "It is removed from these routes: {}. This cannot be undone.",
            routes.join(", ")
        )
    };
    widgets::confirm_delete(&account.name, consequence, window, cx, move |cx| {
        network.update(cx, |network, cx| {
            network.save(move |network| Some(without_account(network, id)), cx);
        });
    });
}

fn replace_key(target: Target, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| KeyForm {
        key: cx.new(|cx| InputState::new(window, cx).masked(true)),
        error: None,
        target,
    });
    let submit = view.clone();
    DialogTitle::from("Replace key").form().open(
        view,
        move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
        window,
        cx,
    );
}

fn limit_spending(target: Target, window: &mut Window, cx: &mut App) {
    SpendingLimitForm::open(target.network, target.id, window, cx);
}

struct KeyForm {
    target: Target,
    key: Entity<InputState>,
    error: Option<SharedString>,
}

impl KeyForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key.read(cx).value().trim().to_owned();
        if key.is_empty() {
            self.error = Some("Enter the key".into());
            cx.notify();
            return;
        }

        let id = self.target.id;
        self.target.network.update(cx, |network, cx| {
            network.replace_key(id, Secret::new(key), cx);
        });
        window.close_dialog(cx);
    }
}

impl Render for KeyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Key", &self.key, self.error.as_ref(), cx))
            .child(dialog_footer(save, cx))
    }
}

type NameHandler = Box<dyn FnOnce(String, &mut Window, &mut App)>;
pub type NameCheck = Rc<dyn Fn(&str) -> Option<SharedString>>;

/// A setting that has a name.
pub struct Renamed<T> {
    pub id: SettingId,
    pub name: fn(&mut T) -> &mut String,
}

impl<T> Clone for Renamed<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            name: self.name,
        }
    }
}

/// `None` if what has the name was deleted.
pub type CurrentName = Rc<dyn Fn(&Network) -> Option<String>>;

/// The change that gives a name.
pub type Naming = Rc<dyn Fn(String) -> Edit>;

/// A name that can be changed.
#[derive(Clone)]
pub struct Named {
    pub read: CurrentName,
    pub edit: Naming,
}

/// Says that one of the others has this name already.
pub fn check_taken<'a>(
    name: &str,
    what: &str,
    mut others: impl Iterator<Item = &'a String>,
) -> Option<SharedString> {
    let name = name.to_lowercase();
    let taken = others.find(|other| other.to_lowercase() == name)?;
    Some(format!("There is already a {what} called {taken}. Enter another name").into())
}

/// What a name is for.
enum NameFor {
    /// `None` once it was given.
    New(Option<NameHandler>),
    Setting(Entity<Origin>, Naming),
}

/// Asks for one name.
pub struct NameForm {
    title: &'static str,
    name: Entity<InputState>,
    action: &'static str,
    check: NameCheck,
    error: Option<SharedString>,
    given: NameFor,
}

impl NameForm {
    pub fn open(
        title: &'static str,
        action: &'static str,
        name: &str,
        window: &mut Window,
        cx: &mut App,
        done: impl FnOnce(String, &mut Window, &mut App) + 'static,
    ) {
        Self::open_checked(title, action, name, |_| None, window, cx, done);
    }

    /// As [`Self::open`], where `check` says what is wrong with a name.
    pub fn open_checked(
        title: &'static str,
        action: &'static str,
        name: &str,
        check: impl Fn(&str) -> Option<SharedString> + 'static,
        window: &mut Window,
        cx: &mut App,
        done: impl FnOnce(String, &mut Window, &mut App) + 'static,
    ) {
        let name = name.to_owned();
        let view = cx.new(|cx| Self {
            title,
            name: cx.new(|cx| InputState::new(window, cx).default_value(name)),
            action,
            check: Rc::new(check),
            error: None,
            given: NameFor::New(Some(Box::new(done))),
        });
        Self::show(view, window, cx);
    }

    /// Changes the name of a setting.
    pub fn rename<T: Serialize + DeserializeOwned + 'static>(
        title: &'static str,
        network: Entity<Network>,
        renamed: Renamed<T>,
        check: impl Fn(&str) -> Option<SharedString> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let read = renamed.clone();
        let named = Named {
            read: Rc::new(move |network| {
                let mut value = network.setting::<T>(&read.id)?;
                Some((read.name)(&mut value).clone())
            }),
            edit: Rc::new(move |name| {
                let part = renamed.name;
                changing(renamed.id.clone(), move |value: &mut T| {
                    part(value).clone_from(&name);
                })
            }),
        };
        Self::rename_named(title, network, named, Rc::new(check), window, cx);
    }

    /// As [`Self::rename`], for a name that is kept anywhere.
    pub fn rename_named(
        title: &'static str,
        network: Entity<Network>,
        named: Named,
        check: NameCheck,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(name) = (named.read)(network.read(cx)) else {
            return;
        };

        let again = (network.clone(), named.clone(), check.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (network, named, check) = again.clone();
            Self::rename_named(title, network, named, check, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let view = cx.new(|cx| Self {
            title,
            name: cx.new(|cx| InputState::new(window, cx).default_value(name)),
            action: "Save",
            check,
            error: None,
            given: NameFor::Setting(origin, named.edit),
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = view.clone();
        let title = view.read(cx).title;
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name".into());
            cx.notify();
            return;
        }

        if let Some(error) = (self.check)(&name) {
            self.error = Some(error);
            cx.notify();
            return;
        }

        match &mut self.given {
            NameFor::New(done) => {
                let Some(done) = done.take() else {
                    return;
                };

                window.close_dialog(cx);
                window.defer(cx, move |window, cx| done(name, window, cx));
            }
            NameFor::Setting(origin, edit) => {
                if is_closing(window, cx) {
                    return;
                }

                let view = cx.entity();
                let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
                Origin::save(origin, edit(name), show, window, cx);
            }
        }
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut save = main_button("save", self.action, cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let mut changed = None;
        if let NameFor::Setting(origin, _) = &self.given {
            let origin = origin.read(cx);
            changed = origin.problem(cx);
            save = origin.button(save, cx);
        }

        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Name", &self.name, self.error.as_ref(), cx))
            .children(changed)
            .child(dialog_footer(save, cx))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Offered(&'static str, &'static providers::Offered),
    OpenaiCompatible,
    AnthropicCompatible,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Offered(_, offered) => offered.name,
            Self::OpenaiCompatible => "OpenAI-compatible",
            Self::AnthropicCompatible => "Anthropic-compatible",
        }
    }

    fn picture(self, cx: &App) -> Icon {
        let id = match self {
            Self::Offered(id, _) => Some(id),
            Self::OpenaiCompatible | Self::AnthropicCompatible => None,
        };
        provider_icon(id, cx)
    }

    fn address(self) -> Option<&'static str> {
        match self {
            Self::Offered(_, offered) => Some(offered.address),
            Self::OpenaiCompatible | Self::AnthropicCompatible => None,
        }
    }

    fn formats(self) -> BTreeSet<ApiFormat> {
        let formats: &[ApiFormat] = match self {
            Self::Offered(_, offered) => offered.formats,
            Self::OpenaiCompatible => {
                &[ApiFormat::OpenaiChatCompletions, ApiFormat::OpenaiResponses]
            }
            Self::AnthropicCompatible => &[ApiFormat::AnthropicMessages],
        };
        formats.iter().copied().collect()
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Chosen {
    Subscription(HarnessId, &'static str),
    Key(Provider),
}

/// Adds an account: first its kind, then its details.
struct AccountForm {
    id: AccountId,
    network: Entity<Network>,
    chosen: Option<Chosen>,
    name: Entity<InputState>,
    address: Entity<InputState>,
    key: Entity<InputState>,
    name_error: Option<SharedString>,
    address_error: Option<SharedString>,
    key_error: Option<SharedString>,
    /// Why Runtime did not take it.
    failure: Option<SharedString>,
    /// The key could not be checked, and the person may add it as it is.
    may_skip_check: bool,
    is_saving: bool,
    check: Option<Task<()>>,
}

impl AccountForm {
    fn open(network: Entity<Network>, window: &mut Window, cx: &mut App) {
        let view = cx.new(|cx| Self {
            id: AccountId::generate(),
            network,
            chosen: None,
            name: cx.new(|cx| InputState::new(window, cx)),
            address: cx.new(|cx| InputState::new(window, cx)),
            key: cx.new(|cx| InputState::new(window, cx).masked(true)),
            name_error: None,
            address_error: None,
            key_error: None,
            failure: None,
            may_skip_check: false,
            is_saving: false,
            check: None,
        });
        let submit = view.clone();
        let closed = view.clone();
        DialogTitle::from("Add an account")
            .form()
            .on_close(move |cx| closed.update(cx, |this, _| this.check = None))
            .open(
                view,
                move |window, cx| submit.update(cx, |this, cx| this.submit(false, window, cx)),
                window,
                cx,
            );
    }

    fn choose(&mut self, chosen: Chosen, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &chosen {
            Chosen::Subscription(_, name) => name,
            Chosen::Key(provider) if provider.address().is_some() => provider.name(),
            Chosen::Key(_) => "",
        };
        self.name.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        for field in [&self.address, &self.key] {
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }

        self.name_error = None;
        self.address_error = None;
        self.key_error = None;
        self.failure = None;
        self.may_skip_check = false;
        self.chosen = Some(chosen);
        cx.notify();
    }

    fn submit(&mut self, skip_check: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = self.chosen.clone().filter(|_| !self.is_saving) else {
            return;
        };

        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let name = value(&self.name);
        let key = value(&self.key);
        let address = value(&self.address);
        self.failure = None;
        self.name_error = name.is_empty().then(|| "Enter a name".into());
        self.address_error = None;
        self.key_error = None;
        let kind = match &chosen {
            Chosen::Subscription(harness, _) => AccountKind::Subscription {
                harness: harness.clone(),
            },
            Chosen::Key(provider) => {
                let address = provider.address().map_or(address, ToOwned::to_owned);
                if !["https://", "http://"]
                    .iter()
                    .any(|scheme| address.starts_with(scheme))
                {
                    self.address_error =
                        Some("Enter an address that starts with https:// or http://".into());
                }

                if key.is_empty() {
                    self.key_error = Some("Enter the key".into());
                }

                AccountKind::ApiKey {
                    address,
                    formats: provider.formats(),
                }
            }
        };
        let errors = [&self.name_error, &self.address_error, &self.key_error];
        if errors.into_iter().any(Option::is_some) {
            cx.notify();
            return;
        }

        self.is_saving = true;
        self.may_skip_check = false;
        cx.notify();
        let key = matches!(chosen, Chosen::Key(_)).then(|| Secret::new(key));
        let account = Account {
            name,
            kind,
            monthly_limit: None,
        };
        let Some(checked) = key.clone().filter(|_| !skip_check) else {
            self.save(account, key, window, cx);
            return;
        };

        let command = Command::CheckAccount {
            kind: account.kind.clone(),
            key: checked,
        };
        let answer = self.network.read(cx).request(command);
        self.check = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(_) => this.save(account, key, window, cx),
                Err(error) => {
                    this.may_skip_check = is_unavailable(&error);
                    this.fail(&error, cx);
                }
            });
        }));
    }

    /// Goes on to its end when the dialog closes, so that no account is left
    /// without its key.
    fn save(
        &self,
        account: Account,
        key: Option<Secret>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.id;
        let network = self.network.clone();
        cx.spawn_in(window, async move |this, cx| {
            let request = |command: Command, cx: &mut AsyncWindowContext| {
                network.update(cx, |network, _| network.request(command))
            };
            let added = set(SettingId::Account(id), &account);
            let save = Command::ChangeSettings {
                changes: vec![added.clone()],
                based_on: vec![(SettingId::Account(id), None)],
            };
            let mut saved = request(save, cx).await;
            if saved.is_ok()
                && let Some(key) = key
            {
                let change = SecretChange::Account {
                    account: id,
                    key: Some(key),
                };
                saved = request(Command::SetSecret(change), cx).await;
                if saved.is_err() {
                    let undo = Command::ChangeSettings {
                        changes: vec![(SettingId::Account(id), None)],
                        based_on: vec![added],
                    };
                    let _ = request(undo, cx).await;
                }
            }

            let _ = this.update_in(cx, |this, window, cx| match saved {
                Ok(_) => this.finish(&account.kind, window, cx),
                Err(error) => this.fail(&error, cx),
            });
        })
        .detach();
    }

    fn cancel_button(cx: &mut Context<Self>) -> Button {
        quiet_button("cancel", "Cancel", cx).on_click(cx.listener(|this, _, window, cx| {
            this.check = None;
            window.close_dialog(cx);
        }))
    }

    fn fail(&mut self, error: &RequestError, cx: &mut Context<Self>) {
        self.is_saving = false;
        self.failure = Some(error.to_string().into());
        cx.notify();
    }

    /// Goes on with the sign-in for a subscription.
    fn finish(&mut self, kind: &AccountKind, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.id;
        let network = self.network.clone();
        network.update(cx, |network, cx| network.refresh(cx));
        window.close_dialog(cx);
        let machine = network.read(cx).this_machine().cloned();
        if let AccountKind::Subscription { harness } = kind
            && let Some(machine) = machine
        {
            let harness = harness.clone();
            window.defer(cx, move |window, cx| {
                Logins::open(network, id, harness, machine, window, cx);
            });
        }
    }

    fn kinds(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |chosen: Chosen, picture: Icon, name: &'static str| {
            choice(name, picture, name, false, cx).on_click(
                cx.listener(move |this, _, window, cx| this.choose(chosen.clone(), window, cx)),
            )
        };
        let subscribing = agents::ALL.into_iter();
        let subscribing = subscribing.filter(|agent| agent.signs_in_to_subscription);
        let subscriptions = subscribing.map(|agent| {
            let harness = HarnessId::new(agent.id);
            let picture = agent_icon(harness.as_str(), cx);
            button(
                Chosen::Subscription(harness, agent.name),
                picture,
                agent.name,
            )
        });
        let offered = providers::ALL.into_iter().filter_map(|provider| {
            let offered = provider.offered.as_ref()?;
            Some(Provider::Offered(provider.id, offered))
        });
        let others = [Provider::OpenaiCompatible, Provider::AnthropicCompatible];
        let keys = offered.chain(others);
        let keys = keys
            .map(|provider| button(Chosen::Key(provider), provider.picture(cx), provider.name()));
        let grid = || div().grid().grid_cols(2).gap_2();
        div()
            .v_flex()
            .gap(px(14.))
            .child(field(
                "Sign in with a subscription",
                grid().children(subscriptions),
                cx,
            ))
            .child(field("Use an API key", grid().children(keys), cx))
            .child(footer().mt(px(2.)).child(Self::cancel_button(cx)))
    }

    fn details(&self, chosen: &Chosen, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (picture, kind, action) = match chosen {
            Chosen::Subscription(harness, name) => {
                (agent_icon(harness.as_str(), cx), *name, "Sign in")
            }
            Chosen::Key(provider) => (provider.picture(cx), provider.name(), "Add account"),
        };
        let provider = match chosen {
            Chosen::Subscription(..) => None,
            Chosen::Key(provider) => Some(provider),
        };
        let asks_address = provider.is_some_and(|provider| provider.address().is_none());
        let submit = main_button("submit", action, cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(false, window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .h_flex()
                    .gap(px(7.))
                    .child(picture.size_4())
                    .child(kind),
            )
            .child(text_field("Name", &self.name, self.name_error.as_ref(), cx))
            .when(asks_address, |this| {
                let error = self.address_error.as_ref();
                this.child(text_field("Address", &self.address, error, cx))
            })
            .when(provider.is_some(), |this| {
                this.child(text_field("Key", &self.key, self.key_error.as_ref(), cx))
            })
            .children(
                self.failure
                    .clone()
                    .map(|failure| problem("account", failure, cx)),
            )
            .child(
                div()
                    .h_flex()
                    .mt(px(2.))
                    .child(
                        unavailable(quiet_button("back", "Back", cx), self.is_saving).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.chosen = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        footer()
                            .child(Self::cancel_button(cx))
                            .when(self.may_skip_check, |this| {
                                this.child(quiet_button("add-anyway", "Add anyway", cx).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.submit(true, window, cx);
                                    }),
                                ))
                            })
                            .child(busy(submit, self.is_saving)),
                    ),
            )
    }
}

impl Render for AccountForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.chosen.clone() {
            None => self.kinds(cx).into_any_element(),
            Some(chosen) => self.details(&chosen, cx).into_any_element(),
        }
    }
}

pub fn is_unavailable(error: &RequestError) -> bool {
    let RequestError::Refused(error) = error else {
        return false;
    };
    matches!(
        error.reason,
        ErrorReason::Unavailable | ErrorReason::Unknown
    )
}
