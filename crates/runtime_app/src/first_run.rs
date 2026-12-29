//! What shows until this machine is in a network.

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
    },
    *,
};
use runtime_client::Connection;
use runtime_protocol::command::{Command, Picture, Reply};

use crate::{
    icons::{self, icon},
    network::Network,
    pictures::picture,
    restore::{GoBack, RestoreForm},
    theme,
    widgets::{busy, problem, text_field},
};

enum Step {
    Join,
    Start,
    Compare {
        pictures: Vec<Picture>,
        /// Closing it cancels the join.
        joining: Connection,
    },
    Restore(Entity<RestoreForm>),
}

/// What an error is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Code,
    Name,
}

pub struct FirstRun {
    network: Entity<Network>,
    step: Step,
    code: Entity<InputState>,
    name: Entity<InputState>,
    error: Option<(Field, SharedString)>,
    asking: Option<Task<()>>,
}

impl FirstRun {
    pub fn new(network: Entity<Network>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let computer = rustix::system::uname();
        let computer = computer.nodename().to_string_lossy().into_owned();
        let code = cx.new(|cx| InputState::new(window, cx));
        let name = cx.new(|cx| InputState::new(window, cx).default_value(computer));
        for field in [&code, &name] {
            cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.go_on(cx);
                }
            })
            .detach();
        }

        cx.observe(&network, |this, network, cx| {
            let machines = network.read(cx).machines();
            if machines.is_some_and(|machines| !machines.is_empty()) {
                this.step = Step::Join;
                this.asking = None;
                this.error = None;
            }
        })
        .detach();
        Self {
            network,
            step: Step::Join,
            code,
            name,
            error: None,
            asking: None,
        }
    }

    fn show(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let field = match &step {
            Step::Join => Some(&self.code),
            Step::Start => Some(&self.name),
            Step::Compare { .. } | Step::Restore(_) => None,
        };
        if let Some(field) = field {
            field.update(cx, |field, cx| field.focus(window, cx));
        }

        self.step = step;
        self.error = None;
        self.asking = None;
        cx.notify();
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (network, name) = (self.network.clone(), self.name.clone());
        let form = cx.new(|cx| RestoreForm::new(network, name, window, cx));
        cx.subscribe_in(&form, window, |this, _, _: &GoBack, window, cx| {
            this.show(Step::Join, window, cx);
        })
        .detach();
        self.show(Step::Restore(form), window, cx);
    }

    fn go_on(&mut self, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            return;
        }

        let typed = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let (code, name) = (typed(&self.code), typed(&self.name));
        let command = match &self.step {
            Step::Join | Step::Start if name.is_empty() => {
                Err((Field::Name, "Enter a name for this computer"))
            }
            Step::Join if code.is_empty() => {
                Err((Field::Code, "Enter the code from the other computer"))
            }
            Step::Join => Ok(Command::JoinNetwork {
                code,
                name: Some(name),
            }),
            Step::Start => Ok(Command::CreateNetwork { name }),
            Step::Compare { .. } => Ok(Command::ConfirmNetwork),
            Step::Restore(_) => return,
        };
        cx.notify();
        let command = match command {
            Ok(command) => command,
            Err((field, error)) => {
                self.error = Some((field, error.into()));
                return;
            }
        };

        self.error = None;
        let connection = self.network.read(cx).connection();
        let connection = match &self.step {
            Step::Join => connection.apart(),
            Step::Start | Step::Restore(_) => connection.clone(),
            Step::Compare { joining, .. } => joining.clone(),
        };
        let answer = connection.request(command);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Joining { pictures, .. }) => {
                        let joining = connection;
                        this.step = Step::Compare { pictures, joining };
                        this.asking = None;
                    }
                    Ok(_) => this.network.update(cx, Network::refresh),
                    Err(error) => {
                        let field = match this.step {
                            Step::Start => Field::Name,
                            Step::Join | Step::Compare { .. } | Step::Restore(_) => Field::Code,
                        };
                        this.error = Some((field, error.to_string().into()));
                        this.asking = None;
                    }
                }

                cx.notify();
            });
        }));
    }

    fn main_button(&self, label: &'static str, cx: &mut Context<Self>) -> Button {
        let button = Button::new("go-on")
            .primary()
            .label(label)
            .on_click(cx.listener(|this, _, _, cx| this.go_on(cx)));
        busy(button, self.asking.is_some())
    }
}

impl Render for FirstRun {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = |of: Field| {
            let error = self.error.as_ref().filter(|(field, _)| *field == of);
            error.map(|(_, error)| error)
        };
        let name = text_field("Name of this computer", &self.name, error(Field::Name), cx);
        let step = div().v_flex().gap(px(18.));
        let step = match &self.step {
            Step::Join => step
                .child(question("Join your network", cx))
                .child(name)
                .child(text_field(
                    "Code from another computer",
                    &self.code,
                    error(Field::Code),
                    cx,
                ))
                .child(div().flex().child(self.main_button("Join", cx)))
                .child(
                    div().flex().child(
                        Button::new("start-new")
                            .link()
                            .px_0()
                            .label("Start a new network")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show(Step::Start, window, cx);
                            })),
                    ),
                )
                .child(
                    div().flex().child(
                        Button::new("restore")
                            .link()
                            .px_0()
                            .label("Restore from a backup")
                            .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
                    ),
                ),
            Step::Start => step
                .child(question("Start a new network", cx))
                .child(name)
                .child(div().flex().child(self.main_button("Start network", cx)))
                .child(
                    div().flex().child(
                        Button::new("join-instead")
                            .link()
                            .px_0()
                            .label("Join your network")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show(Step::Join, window, cx);
                            })),
                    ),
                ),
            Step::Compare { pictures, .. } => step
                .child(question(
                    "Do these match the ones on your other computer?",
                    cx,
                ))
                .child(pictures_to_compare(pictures, cx))
                .children(
                    error(Field::Code)
                        .cloned()
                        .map(|error| problem("pictures", error, cx)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.main_button("They match", cx))
                        .child(
                            Button::new("no-match")
                                .secondary()
                                .label("They don't match")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.show(Step::Join, window, cx);
                                    this.error = Some((
                                        Field::Code,
                                        "Someone may be in between. Get a new code and try again"
                                            .into(),
                                    ));
                                })),
                        ),
                ),
            Step::Restore(form) => step.child(form.clone()),
        };
        welcome(step, cx)
    }
}

/// The start of the app, around what it asks for first.
pub fn welcome<T: IntoElement>(content: T, cx: &App) -> impl IntoElement + use<T> {
    div()
        .id("welcome")
        .role(Role::Main)
        .v_flex()
        .size_full()
        .overflow_y_scroll()
        .items_center()
        .child(div().flex_1())
        .child(
            div()
                .v_flex()
                .flex_none()
                .w(px(380.))
                .max_w_full()
                .gap(px(18.))
                .py(px(30.))
                .child(
                    div()
                        .v_flex()
                        .items_center()
                        .gap_3()
                        .pb(px(14.))
                        .child(
                            icon(icons::MYCELIUM)
                                .size(px(72.))
                                .text_color(rgb(theme::BRAND)),
                        )
                        .child(
                            div()
                                .id("app-name")
                                .role(Role::Heading)
                                .aria_label("Mycelium Runtime")
                                .text_size(ui_appearance::text(px(26.), cx))
                                .font_weight(FontWeight::BOLD)
                                .child("Mycelium Runtime"),
                        ),
                )
                .child(content),
        )
        .child(div().flex_1())
}

pub fn question(text: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    div()
        .id("question")
        .test_support()
        .role(Role::Heading)
        .aria_label(text.clone())
        .text_size(theme::dialog_title(cx))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

pub fn pictures_to_compare(pictures: &[Picture], cx: &App) -> impl IntoElement + use<> {
    div()
        .id("pictures")
        .role(Role::List)
        .aria_label("Pictures to compare")
        .flex()
        .gap_1()
        .py(px(6.))
        .children(
            pictures
                .iter()
                .enumerate()
                .map(|(place, picture)| shown(place, picture, cx)),
        )
}

fn shown(place: usize, shown: &Picture, cx: &App) -> impl IntoElement + use<> {
    let name = SharedString::from(shown.name.clone());
    div()
        .id(("picture", place))
        .test_support()
        .role(Role::ListItem)
        .aria_label(name.clone())
        .v_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(32.))
                .line_height(px(40.))
                .children(picture(shown.number)),
        )
        .child(
            div()
                .text_size(ui_appearance::text(px(11.), cx))
                .whitespace_nowrap()
                .child(name),
        )
}
