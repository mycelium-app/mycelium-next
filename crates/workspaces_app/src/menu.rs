//! Menus of buttons: beside the button on a desktop, a sheet from the bottom on a phone.

use std::rc::Rc;

use gpui_kit::{
    component::{
        Icon,
        button::Button,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use ui_chat::{
    menus::with_submenu,
    touch::{self, Sheet},
};

type Act = Rc<dyn Fn(&mut Window, &mut App)>;
type Draw = Rc<dyn Fn(Menu, &App) -> Menu>;

/// Something that can be done, or chosen.
pub struct Choice {
    name: SharedString,
    /// What is chosen in it now. Only a sheet shows it.
    detail: Option<SharedString>,
    picture: Option<Icon>,
    state: State,
    is_off: bool,
    is_danger: bool,
    act: Act,
}

#[derive(Clone, Copy)]
enum State {
    None,
    /// One of several.
    Chosen(bool),
    /// By itself.
    On(bool),
}

enum Line {
    Choice(Choice),
    Separator,
    Inside {
        name: &'static str,
        picture: Icon,
        choices: Rc<dyn Fn() -> Vec<Choice>>,
    },
}

#[derive(Default)]
pub struct Menu {
    lines: Vec<Line>,
    least: Option<Pixels>,
    scrolls: bool,
}

impl Choice {
    pub fn new(
        name: impl Into<SharedString>,
        act: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            detail: None,
            picture: None,
            state: State::None,
            is_off: false,
            is_danger: false,
            act: Rc::new(act),
        }
    }

    pub fn picture(mut self, picture: Icon) -> Self {
        self.picture = Some(picture);
        self
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn chosen(mut self, is_chosen: bool) -> Self {
        self.state = State::Chosen(is_chosen);
        self
    }

    pub fn switch(mut self, is_on: bool) -> Self {
        self.state = State::On(is_on);
        self
    }

    pub fn unavailable(mut self, is_off: bool) -> Self {
        self.is_off = is_off;
        self
    }

    pub fn danger(mut self) -> Self {
        self.is_danger = true;
        self
    }

    fn item(self) -> PopupMenuItem {
        let act = self.act;
        let is_checked = match self.state {
            State::None => false,
            State::Chosen(is_checked) | State::On(is_checked) => is_checked,
        };
        PopupMenuItem::new(self.name)
            .when_some(self.picture, PopupMenuItem::icon)
            .checked(is_checked)
            .disabled(self.is_off)
            .when(self.is_danger, PopupMenuItem::danger)
            .on_click(move |_, window, cx| act(window, cx))
    }

    fn entry(self) -> touch::Entry {
        let act = self.act;
        let entry = touch::Entry::new(self.name, move |window, cx| act(window, cx));
        let entry = match self.picture {
            Some(picture) => entry.icon(picture),
            None => entry,
        };
        let entry = match self.detail {
            Some(detail) => entry.detail(detail),
            None => entry,
        };
        match self.state {
            State::None => entry,
            State::Chosen(is_chosen) => entry.chosen(is_chosen),
            State::On(is_on) => entry.switch(is_on),
        }
    }
}

impl Menu {
    pub fn choice(self, choice: Choice) -> Self {
        self.choices([choice])
    }

    pub fn choices(mut self, choices: impl IntoIterator<Item = Choice>) -> Self {
        self.lines.extend(choices.into_iter().map(Line::Choice));
        self
    }

    pub fn separator(mut self) -> Self {
        self.lines.push(Line::Separator);
        self
    }

    /// Choices under a name of their own.
    pub fn inside(
        mut self,
        name: &'static str,
        picture: Icon,
        choices: impl Fn() -> Vec<Choice> + 'static,
    ) -> Self {
        let choices = Rc::new(choices);
        self.lines.push(Line::Inside {
            name,
            picture,
            choices,
        });
        self
    }

    /// Beside its button it is at least this wide.
    pub fn least_width(mut self, width: Pixels) -> Self {
        self.least = Some(width);
        self
    }

    /// It may be higher than the window.
    pub fn scrolls(mut self) -> Self {
        self.scrolls = true;
        self
    }

    fn popup(self, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let menu = menu
            .when_some(self.least, PopupMenu::min_w)
            .when(self.scrolls, |menu| menu.scrollable(true));
        self.lines.into_iter().fold(menu, |menu, line| match line {
            Line::Choice(choice) => menu.item(choice.item()),
            Line::Separator => menu.separator(),
            Line::Inside {
                name,
                picture,
                choices,
            } => with_submenu(
                menu,
                Some(picture),
                name,
                None,
                window,
                cx,
                move |menu, _, _| {
                    let choices = choices().into_iter().map(Choice::item);
                    choices.fold(menu, PopupMenu::item)
                },
            ),
        })
    }

    fn sheet(self, name: SharedString) -> Sheet {
        self.lines
            .into_iter()
            .fold(Sheet::new(name), |sheet, line| match line {
                Line::Choice(choice) if choice.is_off => sheet,
                Line::Choice(choice) => sheet.entry(choice.entry()),
                Line::Separator => sheet,
                Line::Inside {
                    name,
                    picture,
                    choices,
                } => {
                    let open = move |window: &mut Window, cx: &mut App| {
                        let choices = choices.clone();
                        let sheet = move |_: &App| {
                            let choices = choices().into_iter().map(Choice::entry);
                            Sheet::new(name).heading(name).entries(choices)
                        };
                        touch::open_sheet(sheet, window, cx);
                    };
                    sheet.entry(touch::Entry::new(name, open).icon(picture))
                }
            })
    }
}

/// Opens a menu as a sheet, on a phone.
pub fn open_menu(
    name: impl Into<SharedString>,
    draw: impl Fn(Menu, &App) -> Menu + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let name = name.into();
    let sheet = move |cx: &App| draw(Menu::default(), cx).sheet(name.clone());
    touch::open_sheet(sheet, window, cx);
}

/// A button that opens a menu. `name` says what the menu is for.
#[derive(IntoElement)]
pub struct MenuButton {
    button: Button,
    name: SharedString,
    anchor: Anchor,
    draw: Draw,
}

impl MenuButton {
    pub fn new(
        button: Button,
        name: impl Into<SharedString>,
        anchor: Anchor,
        draw: impl Fn(Menu, &App) -> Menu + 'static,
    ) -> Self {
        Self {
            button,
            name: name.into(),
            anchor,
            draw: Rc::new(draw),
        }
    }
}

impl RenderOnce for MenuButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            button,
            name,
            anchor,
            draw,
        } = self;
        if !touch::is_on(cx) {
            let menu = button.dropdown_menu_with_anchor(anchor, move |menu, window, cx| {
                draw(Menu::default(), cx).popup(menu, window, cx)
            });
            return menu.into_any_element();
        }

        let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let draw = draw.clone();
            open_menu(name.clone(), move |menu, cx| draw(menu, cx), window, cx);
        };
        button.on_click(open).into_any_element()
    }
}

/// Opens a menu of the options, each with whether it is chosen. `name` says of what.
pub fn pick<T: Clone + 'static>(
    name: &'static str,
    button: Button,
    options: Vec<(SharedString, T, bool)>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> MenuButton {
    let options = options.into_iter();
    let options = options.map(|(name, value, is_chosen)| (None, name, value, is_chosen));
    pick_pictured(name, button, options.collect(), choose)
}

/// As [`pick`], with a picture before the options that have one.
pub fn pick_pictured<T: Clone + 'static>(
    name: &'static str,
    button: Button,
    options: Vec<(Option<Icon>, SharedString, T, bool)>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> MenuButton {
    let choose = Rc::new(choose);
    MenuButton::new(button, name, Anchor::TopLeft, move |menu, _| {
        let options = options.iter().map(|(picture, name, value, is_chosen)| {
            let (choose, value) = (choose.clone(), value.clone());
            let choice = Choice::new(name.clone(), move |window, cx| {
                choose(value.clone(), window, cx);
            });
            let choice = choice.chosen(*is_chosen);
            match picture {
                Some(picture) => choice.picture(picture.clone()),
                None => choice,
            }
        });
        menu.scrolls().choices(options)
    })
}
