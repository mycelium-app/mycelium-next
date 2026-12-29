//! Adds a model to a route, or changes one: first the account and its model,
//! then how to run it.

use gpui_kit::{
    base::{ObservedElement, actions::Confirm},
    component::{
        Sizable, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        spinner::Spinner,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    account::{AccountModels, OfferedModel},
    id::{AccountId, HarnessId, ModelId},
    settings::{Account, AccountKind, Route, RouteChoice, RouteStep, SettingId},
};

use ui_appearance::{appearance, palette, short_model_name, times::moment};

use crate::{
    icons::{self, icon},
    network::{Models, Network, is_free, with_free_account},
    routes::{self, Place, Seen, Target},
    theme,
    widgets::{
        self, DIALOG_WIDTH, cancel, choice, dialog_button, dialog_footer, dollars, field,
        open_dialog, problem, select, state, text_field, whole,
    },
};

const LIST_WIDTH: Pixels = px(840.);
const ABOUT_OPENCODE_FREE: &str = "https://opencode.ai/v2/docs/console/models/";
/// More than anyone reads. A search narrows it down.
const MOST_SHOWN: usize = 100;

pub struct AddModel {
    network: Entity<Network>,
    /// The route as it was when the form last showed it.
    seen: Seen,
    /// The choice that is changed.
    replaced: Option<Place>,
    account: AccountId,
    search: Entity<InputState>,
    /// For an account without a list, or with one that leaves models out.
    entered: Entity<InputState>,
    entered_error: Option<SharedString>,
    model: Option<ModelId>,
    /// Although the account has a list.
    enters_id: bool,
    shows_all: bool,
    harness: Option<HarnessId>,
    effort: Option<String>,
    target: Target,
    route_error: Option<SharedString>,
    is_closing: bool,
}

impl AddModel {
    pub fn open(seen: Seen, replaced: Option<Place>, window: &mut Window, cx: &mut App) {
        let network = seen.network.clone();
        let steps = seen.steps.len();
        let old = replaced.and_then(|place| choice_at(&seen.steps, place).cloned());
        let accounts = network.read(cx).accounts();
        let mut accounts = accounts.iter().filter(|(_, account)| !is_free(account));
        let first = accounts.next().map(|(id, _)| *id);
        let account = old.as_ref().map(|old| old.account).or(first);
        let account = account.unwrap_or(AccountId::OPENCODE_FREE);
        let view = cx.new(|cx| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models"));
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
            cx.observe(&network, |_, _, cx| cx.notify()).detach();
            let model = old.as_ref().map(|old| old.model.clone());
            let entered = model.as_ref().map(ToString::to_string).unwrap_or_default();
            Self {
                network,
                seen,
                replaced,
                account,
                search,
                entered: cx.new(|cx| InputState::new(window, cx).default_value(entered)),
                entered_error: None,
                model,
                enters_id: false,
                shows_all: false,
                harness: old.as_ref().map(|old| old.harness.clone()),
                effort: old.and_then(|old| old.effort),
                target: replaced.map_or(Target::Before(steps), |place| Target::With(place.step)),
                route_error: None,
                is_closing: false,
            }
        });
        view.update(cx, |this, cx| this.show_account(account, cx));
        Self::show_list(view, window, cx);
    }

    fn show_list(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        view.update(cx, |this, _| this.is_closing = false);
        let this = view.read(cx);
        let route = this.known_route(cx);
        let name = route.map_or("the route".to_owned(), |route| route.name);
        let title = match this.replaced {
            Some(_) => format!("Change a model in {name}"),
            None => format!("Add a model to {name}"),
        };
        let search = this.search.clone();
        let submit = view.clone();
        open_dialog(
            title,
            LIST_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.next(window, cx)),
            |_| {},
            window,
            cx,
        );
        search.update(cx, |search, cx| search.focus(window, cx));
    }

    fn show_account(&mut self, account: AccountId, cx: &mut Context<Self>) {
        self.account = account;
        self.network.update(cx, |network, cx| {
            network.load_models(account, false, cx);
        });
        cx.notify();
    }

    fn choose_account(&mut self, id: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        self.model = None;
        self.enters_id = false;
        self.entered_error = None;
        self.entered
            .update(cx, |entered, cx| entered.set_value("", window, cx));
        self.show_account(id, cx);
    }

    fn enter_id(&mut self, enters_id: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.enters_id = enters_id;
        self.entered_error = None;
        let input = if enters_id {
            &self.entered
        } else {
            &self.search
        };
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn read<'a>(&self, cx: &'a App) -> Option<&'a AccountModels> {
        match self.network.read(cx).models(self.account)? {
            Models::Read(models) => Some(models),
            Models::Reading | Models::Failed(_) => None,
        }
    }

    fn offered<'a>(&self, cx: &'a App) -> Option<&'a [OfferedModel]> {
        self.read(cx)?.models.as_deref()
    }

    fn chosen_account(&self, cx: &App) -> Option<Account> {
        let accounts = self.network.read(cx).accounts_with_models();
        let mut accounts = accounts.into_iter();
        let account = accounts.find(|(id, _)| *id == self.account);
        account.map(|(_, account)| account)
    }

    /// The harnesses that can run the chosen model.
    fn runners(&self, cx: &App) -> Vec<HarnessId> {
        let own = self.chosen_account(cx);
        if let Some(harness) = own.as_ref().and_then(|own| own.kind.harness()) {
            return vec![harness.clone()];
        }

        let able = self.read(cx).map(|models| models.harnesses.clone());
        able.filter(|able| !able.is_empty()).unwrap_or_else(|| {
            let known = self.network.read(cx).harnesses().into_iter();
            known.map(|(id, _)| id).collect()
        })
    }

    fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.entered_error = None;
        let models = self.network.read(cx).models(self.account);
        if self.is_closing || matches!(models, None | Some(Models::Reading)) {
            return;
        }

        let offered = self.offered(cx).filter(|_| !self.enters_id);
        if let Some(offered) = offered {
            let mut offered = offered.iter();
            if !offered.any(|offered| Some(&offered.model) == self.model.as_ref()) {
                self.entered_error = Some("Choose a model".into());
                cx.notify();
                return;
            }
        } else {
            let entered = self.entered.read(cx).value().trim().to_owned();
            if entered.is_empty() {
                self.entered_error = Some("Enter the model's ID".into());
                cx.notify();
                return;
            }

            self.model = Some(ModelId::new(entered));
        }

        let runners = self.runners(cx);
        let mut known = runners.iter();
        if !known.any(|runner| Some(runner) == self.harness.as_ref()) {
            self.harness = runners.first().cloned();
        }

        if !self
            .efforts(cx)
            .contains(self.effort.as_ref().unwrap_or(&String::new()))
        {
            self.effort = None;
        }

        self.is_closing = true;
        window.close_dialog(cx);
        let view = cx.entity();
        window.defer(cx, move |window, cx| Self::show_settings(view, window, cx));
    }

    fn show_settings(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        view.update(cx, |this, _| this.is_closing = false);
        let title = view.read(cx).model_name(cx);
        let settings = cx.new(|cx| {
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            RunSettings(view.clone())
        });
        open_dialog(
            title,
            DIALOG_WIDTH,
            settings,
            move |window, cx| view.update(cx, |this, cx| this.save(window, cx)),
            |_| {},
            window,
            cx,
        );
    }

    fn model_name(&self, cx: &App) -> String {
        let Some(model) = &self.model else {
            return String::new();
        };
        let mut offered = self.offered(cx).unwrap_or_default().iter();
        let offered = offered.find(|offered| offered.model == *model);
        offered.map_or_else(
            || model.to_string(),
            |offered| short_model_name(&offered.name).to_owned(),
        )
    }

    fn efforts(&self, cx: &App) -> Vec<String> {
        let mut offered = self.offered(cx).unwrap_or_default().iter();
        let offered = offered.find(|offered| Some(&offered.model) == self.model.as_ref());
        offered.map_or(Vec::new(), |offered| offered.efforts.clone())
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_closing {
            return;
        }

        self.is_closing = true;
        window.close_dialog(cx);
        let view = cx.entity();
        window.defer(cx, move |window, cx| Self::show_list(view, window, cx));
    }

    fn known_route(&self, cx: &App) -> Option<Route> {
        let id = SettingId::Route(self.seen.id);
        self.network.read(cx).setting(&id)
    }

    /// Whether the model can go where the form says. If the route has changed so
    /// that it cannot, the form shows the route as it is now.
    fn check_route(&mut self, cx: &mut Context<Self>) -> bool {
        self.route_error = None;
        let route = self.known_route(cx);
        let steps = route.map_or(Vec::new(), |route| route.steps);
        if *steps == *self.seen.steps {
            return true;
        }

        let old = self.replaced.take();
        let old = old.and_then(|place| choice_at(&self.seen.steps, place).cloned());
        self.replaced = old.and_then(|old| place_of(&steps, &old));
        self.target = Target::Before(steps.len());
        self.seen.steps = steps.into();
        if self.replaced.is_none() {
            let error = "The route has changed. Check the position and try again";
            self.route_error = Some(error.into());
            cx.notify();
        }

        self.replaced.is_some()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_closing {
            return;
        }

        let account = self.account;
        let (Some(model), Some(harness)) = (self.model.clone(), self.harness.clone()) else {
            return;
        };

        let chosen = RouteChoice {
            harness,
            model,
            account,
            effort: self.effort.clone(),
        };
        if !self.check_route(cx) {
            return;
        }

        let (replaced, target) = (self.replaced, self.target);
        let change = move |route: &mut Route| {
            let old = replaced.and_then(|place| {
                let step = route.steps.get_mut(place.step)?;
                step.choices.get_mut(place.choice)
            });
            match old {
                Some(old) => *old = chosen.clone(),
                None => routes::insert(route, chosen.clone(), target),
            }
        };
        let others = move |network: &Network| with_free_account(network, account);
        self.seen.change_with(others, change, cx);
        self.is_closing = true;
        window.close_dialog(cx);
    }

    fn accounts(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let accounts = network.accounts_with_models();
        let mut lists = [Vec::new(), Vec::new(), Vec::new()];
        for (id, account) in &accounts {
            let id = *id;
            let is_shown = self.account == id;
            let (picture, kind, list) = match &account.kind {
                AccountKind::Subscription { harness } => (
                    icons::of_harness(harness, cx),
                    Some(network.harness_name(harness)),
                    0,
                ),
                AccountKind::ApiKey { address, .. } => (icons::of_provider(address, cx), None, 1),
                AccountKind::Free { harness } => (icons::of_harness(harness, cx), None, 2),
            };
            let entry = widgets::list_entry(
                format!("models-of-{id}"),
                account.name.clone(),
                Some(picture.size_4().flex_none().into_any_element()),
                is_shown,
                cx,
            )
            .children(kind.map(|kind| {
                div()
                    .flex_none()
                    .text_size(theme::small_text(cx))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(colours.muted)
                    .child(kind)
            }))
            .on_action(cx.listener(move |this, _: &Confirm, window, cx| {
                this.choose_account(id, window, cx);
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_account(id, window, cx);
            }));
            lists[list].push(entry);
        }

        let [subscriptions, keys, free] = lists;
        let part = |title: &'static str, entries: Vec<ObservedElement<Stateful<Div>>>| {
            (!entries.is_empty()).then(|| {
                div()
                    .v_flex()
                    .gap(px(1.))
                    .child(
                        div()
                            .px(px(10.))
                            .pb_1()
                            .text_size(theme::small_text(cx))
                            .text_color(colours.muted)
                            .child(title),
                    )
                    .children(entries)
            })
        };
        div()
            .id("model-accounts")
            .v_flex()
            .flex_none()
            .gap_4()
            .w(px(226.))
            .overflow_y_scroll()
            .children(part("Subscriptions", subscriptions))
            .children(part("API keys", keys))
            .children(part("Free", free))
    }

    fn models(&self, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let account = self.account;
        match self.network.read(cx).models(account) {
            None | Some(Models::Reading) => div()
                .id("reading-models")
                .test_support()
                .role(Role::Status)
                .aria_label("Getting the list of models")
                .h_flex()
                .gap_2()
                .text_color(colours.muted)
                .child(Spinner::new())
                .child("Getting the list of models")
                .into_any_element(),
            Some(Models::Failed(reason)) => self.enter_model(reason.clone(), cx),
            Some(Models::Read(models)) => match &models.models {
                Some(_) if self.enters_id => self.enter_other_model(cx),
                Some(offered) => {
                    let (offered, may_have_more) = (offered.clone(), models.may_have_more);
                    self.table(&offered, may_have_more, cx)
                }
                None => {
                    let reason = "This account's models can't be listed. Enter a model ID.";
                    self.enter_model(reason.to_owned(), cx)
                }
            },
        }
    }

    fn enter_model(&self, reason: String, cx: &mut Context<Self>) -> AnyElement {
        let account = self.account;
        div()
            .v_flex()
            .gap_4()
            .child(problem("models", reason, cx))
            .child(
                div().flex().child(
                    dialog_button("list-again", "Get the list again", cx)
                        .icon(icon(icons::REFRESH))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.network.update(cx, |network, cx| {
                                network.load_models(account, true, cx);
                            });
                        })),
                ),
            )
            .child(self.model_id(cx))
            .into_any_element()
    }

    /// For a model that the account's list leaves out.
    fn enter_other_model(&self, cx: &mut Context<Self>) -> AnyElement {
        let back = text_link("choose-listed", "Choose from the list")
            .on_click(cx.listener(|this, _, window, cx| this.enter_id(false, window, cx)));
        div()
            .v_flex()
            .gap_3()
            .child(self.model_id(cx))
            .child(div().flex().child(back))
            .into_any_element()
    }

    fn model_id(&self, cx: &App) -> Div {
        text_field("Model ID", &self.entered, self.entered_error.as_ref(), cx)
    }

    fn table(
        &self,
        offered: &[OfferedModel],
        may_have_more: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let own = self.chosen_account(cx);
        let is_free = own.as_ref().is_some_and(is_free);
        let has_context = offered.iter().any(|model| model.context_tokens.is_some());
        let search = self.search.read(cx).value().trim().to_lowercase();
        let words: Vec<&str> = search.split_whitespace().collect();
        let has_prices = offered.iter().any(|model| model.input_price.is_some());
        let cannot_use_tools = |model: &OfferedModel| model.can_use_tools == Some(false);
        let has_hidden = offered.iter().any(cannot_use_tools);
        let mut found = offered.iter().filter(|model| {
            let text = format!("{} {}", model.name, model.model).to_lowercase();
            (self.shows_all || !cannot_use_tools(model))
                && words.iter().all(|word| text.contains(word))
        });
        let rows: Vec<AnyElement> = found
            .by_ref()
            .take(MOST_SHOWN)
            .map(|model| {
                self.model_row(model, has_context, has_prices, cx)
                    .into_any_element()
            })
            .collect();
        let more = found.count();
        let nothing = rows.is_empty();
        let context = has_context.then(|| "Context".to_owned());
        let prices = has_prices.then(|| ["In, per 1M", "Out, per 1M"].map(str::to_owned));
        div()
            .v_flex()
            .size_full()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .bg(colours.raised)
                    .border_b_1()
                    .border_color(colours.control)
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .prefix(icon(icons::SEARCH).size_4())
                            .aria_label("Search models"),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .flex_wrap()
                    .px(px(10.))
                    .min_h(ui_appearance::row(px(28.), cx))
                    .text_size(theme::small_text(cx))
                    .text_color(colours.muted)
                    .child(beside_numbers(div(), cx).child("Model"))
                    .child(numbers(context, prices, cx)),
            )
            .child(
                div()
                    .id("models")
                    .role(Role::ListBox)
                    .aria_label("Models")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(nothing, |this| {
                        this.child(
                            div()
                                .p(px(10.))
                                .text_color(colours.muted)
                                .child("No model matches"),
                        )
                    })
                    .when(more > 0, |this| {
                        this.child(
                            div()
                                .p(px(10.))
                                .text_color(colours.muted)
                                .child(format!("{more} more. Search to find them")),
                        )
                    }),
            )
            .children(
                self.entered_error
                    .clone()
                    .map(|error| problem("model", error, cx)),
            )
            .when(is_free, |this| {
                this.child(
                    div()
                        .h_flex()
                        .flex_none()
                        .flex_wrap()
                        .gap_1()
                        .child("Some of these models use your prompts for training.")
                        .child(
                            text_link("about-free", "See which")
                                .on_click(|_, _, cx| cx.open_url(ABOUT_OPENCODE_FREE)),
                        ),
                )
            })
            .when(may_have_more, |this| {
                this.child(div().flex().flex_none().child(
                    text_link("enter-id", "Enter a model ID").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.enter_id(true, window, cx);
                        },
                    )),
                ))
            })
            .when(has_hidden, |this| {
                this.child(
                    Switch::new("show-all")
                        .checked(self.shows_all)
                        .label("Show models that can't use tools")
                        .on_change(cx.listener(|this, shows: &bool, _, cx| {
                            this.shows_all = *shows;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn model_row(
        &self,
        model: &OfferedModel,
        has_context: bool,
        has_prices: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let id = model.model.clone();
        let confirmed = id.clone();
        let chosen = self.model.as_ref() == Some(&id);
        let name = SharedString::from(short_model_name(&model.name).to_owned());
        let label: SharedString = if model.is_unconfirmed {
            format!("{name}, not confirmed for this account").into()
        } else {
            name.clone()
        };
        let unconfirmed = model.is_unconfirmed.then(|| {
            state(
                icons::WARNING,
                colours.warning,
                "Not confirmed for this account",
            )
        });
        let context = model.context_tokens.map_or_else(String::new, tokens);
        let prices = [model.input_price, model.output_price];
        let prices = prices.map(|price| price.map_or_else(String::new, dollars));
        div()
            .id(ElementId::Name(format!("model-{id}").into()))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(chosen)
            .focusable()
            .tab_index(0)
            .h_flex()
            .flex_wrap()
            .min_h(ui_appearance::row(px(36.), cx))
            .px(px(10.))
            .py(px(6.))
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(colours.hover))
            .focus_visible(|style| style.bg(colours.hover))
            .when(chosen, |this| this.bg(colours.selected))
            .child(beside_numbers(
                whole("name", name).children(unconfirmed),
                cx,
            ))
            .child(numbers(
                has_context.then_some(context),
                has_prices.then_some(prices),
                cx,
            ))
            .on_action(cx.listener(move |this, _: &Confirm, _, cx| {
                this.model = Some(confirmed.clone());
                this.entered_error = None;
                cx.notify();
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.model = Some(id.clone());
                this.entered_error = None;
                cx.notify();
                if event.click_count() > 1 {
                    this.next(window, cx);
                }
            }))
    }

    /// Where the list came from, and when. `None` if the list is not shown.
    fn source(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let colours = *palette(cx);
        if self.enters_id {
            return None;
        }

        let account = self.account;
        let read_at = self.read(cx)?.read_at?;
        let own = self.chosen_account(cx)?;
        let network = self.network.read(cx);
        let name = own
            .kind
            .harness()
            .map(|harness| network.harness_name(harness));
        let name = name.unwrap_or(own.name);
        let when = moment(read_at.0, &widgets::now(), appearance(cx).times);
        let line = div()
            .h_flex()
            .gap_2()
            .text_color(colours.muted)
            .child(format!("From {name}, {when}"))
            .child(
                Button::new("list-again")
                    .ghost()
                    .small()
                    .icon(icon(icons::REFRESH))
                    .accessibility_label("Get the list again")
                    .tooltip("Get the list again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.network.update(cx, |network, cx| {
                            network.load_models(account, true, cx);
                        });
                    })),
            );
        Some(line)
    }
}

impl Render for AddModel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = (window.viewport_size().height - px(240.)).clamp(px(180.), px(380.));
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .flex()
                    .gap(px(20.))
                    .h(height)
                    .child(self.accounts(cx))
                    .child(div().flex_1().min_w_0().child(self.models(cx))),
            )
            .child(
                div()
                    .h_flex()
                    .children(self.source(cx))
                    .child(div().flex_1())
                    .child(
                        dialog_footer().child(cancel(cx)).child(
                            Button::new("next")
                                .primary()
                                .label("Next")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.next(window, cx);
                                })),
                        ),
                    ),
            )
    }
}

/// The second dialog: how the model runs, and where it goes.
struct RunSettings(Entity<AddModel>);

impl RunSettings {
    fn runners(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let form = self.0.read(cx);
        let network = form.network.read(cx);
        let chosen = form.harness.clone();
        let runners: Vec<(HarnessId, String)> = form
            .runners(cx)
            .into_iter()
            .map(|harness| {
                let name = network.harness_name(&harness);
                (harness, name)
            })
            .collect();
        let view = self.0.clone();
        let buttons = runners.into_iter().map(|(harness, name)| {
            let view = view.clone();
            let is_chosen = chosen.as_ref() == Some(&harness);
            let picture = icons::of_harness(&harness, cx);
            let id = ElementId::Name(format!("run-in-{harness}").into());
            choice(id, picture, name, is_chosen, cx).on_click(move |_, _, cx| {
                view.update(cx, |form, cx| {
                    form.harness = Some(harness.clone());
                    cx.notify();
                });
            })
        });
        let buttons: Vec<Button> = buttons.collect();
        div().grid().grid_cols(2).gap_2().children(buttons)
    }

    fn effort(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let form = self.0.read(cx);
        let efforts = form.efforts(cx);
        if efforts.is_empty() {
            return None;
        }

        let harness = form.harness.as_ref();
        let harness = harness.map(|harness| form.network.read(cx).harness_name(harness));
        let own = format!("From {} settings", harness.unwrap_or_default());
        let chosen = form.effort.clone();
        let mut choices = vec![(own.clone(), None)];
        choices.extend(
            efforts
                .into_iter()
                .map(|effort| (effort.clone(), Some(effort))),
        );
        let value = chosen.clone().unwrap_or(own);
        let choose = |form: &mut AddModel, effort| form.effort = effort;
        Some(self.picker(
            "effort",
            "Reasoning effort",
            value,
            choices,
            chosen,
            choose,
            cx,
        ))
    }

    fn position(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let form = self.0.read(cx);
        if form.replaced.is_some() {
            return None;
        }

        let network = form.network.read(cx);
        let names: Vec<String> = form
            .seen
            .steps
            .iter()
            .map(|step| {
                let names = step.choices.iter();
                let names: Vec<String> = names
                    .map(|choice| network.harness_name(&choice.harness))
                    .collect();
                names.join(" and ")
            })
            .collect();
        let mut choices = vec![("First, as step 1".to_owned(), Target::Before(0))];
        for (step, name) in names.iter().enumerate() {
            let after = format!("After {name}, as step {}", step + 2);
            choices.push((after, Target::Before(step + 1)));
        }

        for (step, name) in names.iter().enumerate() {
            let with = format!("Share work with {name}, in step {}", step + 1);
            choices.push((with, Target::With(step)));
        }

        let chosen = form.target;
        let mut known = choices.iter();
        let value = known.find(|(_, target)| *target == chosen);
        let value = value.map_or_else(String::new, |(name, _)| name.clone());
        let choose = |form: &mut AddModel, target| form.target = target;
        Some(self.picker("position", "Position", value, choices, chosen, choose, cx))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each is a part of the one control that both callers need"
    )]
    fn picker<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        value: String,
        choices: Vec<(String, T)>,
        chosen: T,
        choose: fn(&mut AddModel, T),
        cx: &mut Context<Self>,
    ) -> Div {
        let form = self.0.clone();
        let menu = select(id, label, value, cx).dropdown_menu(move |menu, _, _| {
            choices
                .iter()
                .fold(menu.scrollable(true), |menu, (name, value)| {
                    let (form, value) = (form.clone(), value.clone());
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(value == chosen)
                            .on_click(move |_, _, cx| {
                                form.update(cx, |form, cx| {
                                    choose(form, value.clone());
                                    cx.notify();
                                });
                            }),
                    )
                })
        });
        field(label, menu, cx)
    }
}

impl Render for RunSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self.0.read(cx);
        let action = match form.replaced {
            Some(_) => "Save",
            None => "Add to route",
        };
        let account = form.chosen_account(cx).map(|account| account.name);
        let route_error = form.route_error.clone();
        let back = self.0.clone();
        let save = self.0.clone();
        div()
            .v_flex()
            .gap_4()
            .children(account)
            .child(field("Run it in", self.runners(cx), cx))
            .children(self.effort(cx))
            .children(self.position(cx))
            .children(route_error.map(|error| problem("route", error, cx)))
            .child(
                div()
                    .h_flex()
                    .child(
                        dialog_button("back", "Back", cx).on_click(move |_, window, cx| {
                            back.update(cx, |form, cx| form.back(window, cx));
                        }),
                    )
                    .child(div().flex_1())
                    .child(dialog_footer().child(cancel(cx)).child(
                        Button::new("save").primary().label(action).on_click(
                            move |_, window, cx| {
                                save.update(cx, |form, cx| form.save(window, cx));
                            },
                        ),
                    )),
            )
    }
}

fn choice_at(steps: &[RouteStep], place: Place) -> Option<&RouteChoice> {
    steps.get(place.step)?.choices.get(place.choice)
}

fn place_of(steps: &[RouteStep], choice: &RouteChoice) -> Option<Place> {
    steps.iter().enumerate().find_map(|(step, known)| {
        let mut choices = known.choices.iter();
        let choice = choices.position(|known| known == choice)?;
        Some(Place { step, choice })
    })
}

fn text_link(id: &'static str, label: &'static str) -> Button {
    Button::new(id).link().px_0().label(label)
}

/// The first column of the models. If it gets too narrow, the numbers go below it.
fn beside_numbers<E: Styled>(name: E, cx: &App) -> E {
    name.min_w_0()
        .flex_grow(1.)
        .flex_basis(ui_appearance::text(px(160.), cx))
}

fn numbers(context: Option<String>, prices: Option<[String; 2]>, cx: &App) -> Div {
    let cell = |width: Pixels, text: String| {
        div()
            .w(ui_appearance::text(width, cx))
            .flex_none()
            .text_right()
            .child(text)
    };
    let prices = prices.into_iter().flatten();
    div()
        .flex()
        .flex_none()
        .ml_auto()
        .children(context.map(|context| cell(px(74.), context)))
        .children(prices.map(|price| cell(px(84.), price)))
}

/// "1M" or "262K".
fn tokens(count: u64) -> String {
    match count {
        1_000_000.. => format!("{}M", count / 1_000_000),
        1_000.. => format!("{}K", count / 1_000),
        _ => count.to_string(),
    }
}
