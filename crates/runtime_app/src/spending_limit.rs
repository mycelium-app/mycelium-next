//! The most that an API account may cost in a month.

use gpui_kit::{
    component::{StyledExt, input::InputState},
    *,
};
use runtime_protocol::{
    id::AccountId,
    settings::{Account, SettingId},
};
use ui_appearance::{dialog_footer, main_button, quiet_button, text_field};

use crate::{
    network::{Network, changing},
    origin::Origin,
    widgets::{DialogTitle, dollars, is_closing},
};

const CENT: u64 = 10_000;

/// In millionths of a dollar, which is how Runtime keeps it. `None` if the text is
/// not an amount above zero in dollars and cents.
fn read_amount(text: &str) -> Option<u64> {
    let text = text.trim();
    let text = text.strip_prefix('$').unwrap_or(text);
    let (whole, cents) = text.split_once('.').unwrap_or((text, "0"));
    let are_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !are_digits(whole) || !are_digits(cents) || cents.len() > 2 {
        return None;
    }

    let whole: u64 = whole.parse().ok()?;
    let cents: u64 = format!("{cents:0<2}").parse().ok()?;
    let amount = whole.checked_mul(100)?.checked_add(cents)?;
    amount.checked_mul(CENT).filter(|amount| *amount > 0)
}

pub struct SpendingLimitForm {
    account: AccountId,
    name: String,
    amount: Entity<InputState>,
    has_limit: bool,
    error: Option<SharedString>,
    origin: Entity<Origin>,
}

impl SpendingLimitForm {
    pub fn open(network: Entity<Network>, id: AccountId, window: &mut Window, cx: &mut App) {
        let setting = network.read(cx).setting(&SettingId::Account(id));
        let Some(Account {
            name,
            monthly_limit,
            ..
        }) = setting
        else {
            return;
        };

        let again = network.clone();
        let load = move |window: &mut Window, cx: &mut App| {
            Self::open(again.clone(), id, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let shown = monthly_limit.map(|limit| dollars(limit).replace('$', ""));
        let view = cx.new(|cx| Self {
            account: id,
            name,
            amount: cx
                .new(|cx| InputState::new(window, cx).default_value(shown.unwrap_or_default())),
            has_limit: monthly_limit.is_some(),
            error: None,
            origin,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = view.clone();
        let title = format!("Spending limit for {}", view.read(cx).name);
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let limit = read_amount(&self.amount.read(cx).value());
        if limit.is_none() {
            self.error = Some("Enter an amount above 0, such as 25 or 25.50".into());
            cx.notify();
            return;
        }

        self.save(limit, window, cx);
    }

    fn save(&mut self, limit: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        self.error = None;
        let id = SettingId::Account(self.account);
        let edit = changing(id, move |account: &mut Account| {
            account.monthly_limit = limit;
        });
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }
}

impl Render for SpendingLimitForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let remove = quiet_button("remove-limit", "Remove limit", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(None, window, cx)));
        let origin = self.origin.read(cx);
        let changed = origin.problem(cx);
        let remove = (self.has_limit && changed.is_none()).then_some(remove);
        let label = "Dollars a month, UTC";
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field(label, &self.amount, self.error.as_ref(), cx))
            .children(changed)
            .child(
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .mt(px(2.))
                    .children(remove)
                    .child(div().flex_1())
                    .child(dialog_footer(origin.button(save, cx), cx).mt_0()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::read_amount;

    #[test]
    fn an_amount_is_read_in_dollars_and_cents() {
        for (text, amount) in [
            ("25", 25_000_000),
            ("25.00", 25_000_000),
            (" $25.5 ", 25_500_000),
            ("0.05", 50_000),
        ] {
            assert_eq!(read_amount(text), Some(amount), "{text}");
        }
    }

    #[test]
    fn what_is_not_an_amount_above_zero_is_refused() {
        for text in [
            "",
            "0",
            "0.00",
            "-5",
            "+5",
            "25,00",
            "1.234",
            ".5",
            "ten",
            "1e3",
            "99999999999999999",
        ] {
            assert_eq!(read_amount(text), None, "{text}");
        }
    }
}
