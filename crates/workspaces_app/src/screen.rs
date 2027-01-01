//! The picture of a desktop, and what a person who has control does on it.

use std::sync::Arc;

use gpui_kit::{component::ActiveTheme, prelude::FluentBuilder, *};
use image::RgbaImage;
use runtime_protocol::desktop::{Frame, Input};
use ui_chat::touch;
use workspaces_protocol::keysyms::{of_character, of_name};

use crate::{
    desktop::SURROUND,
    keysyms,
    typing::{Typed, Typing, heard},
};

fn rounding(cx: &App) -> Pixels {
    px(if touch::is_on(cx) { 14. } else { 3. })
}

const OUT_OF_REACH: f32 = 0.35;
/// Of a desktop that has not shown anything yet.
const FIRST_SHAPE: f32 = 16. / 10.;
const SCROLL_UP: u8 = 8;
const SCROLL_DOWN: u8 = 16;
/// How far to scroll for one turn of the wheel.
const TURN: Pixels = px(60.);
const TURN_LINES: f32 = 3.;

actions!(desktop, [Leave]);

/// Call it after the keys of the window were bound: of two that are equally close, the
/// later one wins.
pub fn init(cx: &mut App) {
    let context = Some("Desktop");
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, context),
        KeyBinding::new("shift-tab", NoAction, context),
        KeyBinding::new("ctrl-n", NoAction, context),
        KeyBinding::new("ctrl-b", NoAction, context),
        KeyBinding::new("ctrl-shift-tab", Leave, context),
    ]);
}

pub struct Screen {
    picture: Option<Picture>,
    has_control: bool,
    is_out_of_reach: bool,
    /// Where the picture was drawn last.
    place: Bounds<Pixels>,
    held: Modifiers,
    buttons: u8,
    pointer: (u16, u16),
    /// Less than a turn of the wheel.
    scrolled: f32,
    focus: FocusHandle,
    typing: Entity<Typing>,
}

impl EventEmitter<Input> for Screen {}

/// A frame, ready to be drawn.
pub struct Picture {
    image: Arc<RenderImage>,
    width: u16,
    height: u16,
}

impl Picture {
    /// Takes a while. `None` if the frame does not have as many pixels as it says.
    pub fn new(frame: &Frame) -> Option<Self> {
        let Frame { width, height, .. } = *frame;
        let mut pixels = frame.pixels.to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }

        let image = RgbaImage::from_raw(width.into(), height.into(), pixels)?;
        let is_empty = width == 0 || height == 0;
        (!is_empty).then(|| Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
            width,
            height,
        })
    }
}

impl Screen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |this, _, cx| this.let_go(cx))
            .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.let_go(cx);
            }
        })
        .detach();
        let typing = cx.new(|_| Typing::default());
        cx.subscribe(&typing, |this, _, typed: &Typed, cx| this.take(typed, cx))
            .detach();
        Self {
            picture: None,
            has_control: false,
            is_out_of_reach: false,
            place: Bounds::default(),
            held: Modifiers::default(),
            buttons: 0,
            pointer: (0, 0),
            scrolled: 0.,
            focus,
            typing,
        }
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    /// The width for a height of one.
    pub fn shape(&self) -> f32 {
        let picture = self.picture.as_ref();
        picture.map_or(FIRST_SHAPE, |picture| {
            f32::from(picture.width) / f32::from(picture.height)
        })
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    pub fn show(&mut self, picture: Picture, cx: &mut Context<Self>) {
        if let Some(last) = self.picture.replace(picture) {
            cx.drop_image(last.image, None);
        }

        cx.notify();
    }

    /// The desktop is gone, and with it what it showed.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(last) = self.picture.take() {
            cx.drop_image(last.image, None);
            cx.notify();
        }
    }

    /// Without control the person can only look.
    pub fn set_control(&mut self, has_control: bool, cx: &mut Context<Self>) {
        if self.has_control != has_control {
            self.has_control = has_control;
            self.held = Modifiers::default();
            self.buttons = 0;
            cx.notify();
        }
    }

    pub fn set_out_of_reach(&mut self, is_out_of_reach: bool, cx: &mut Context<Self>) {
        if self.is_out_of_reach != is_out_of_reach {
            self.is_out_of_reach = is_out_of_reach;
            cx.notify();
        }
    }

    /// Lifts every key and button that is still down.
    pub fn let_go(&mut self, cx: &mut Context<Self>) {
        self.hold(Modifiers::default(), cx);
        if self.buttons != 0 {
            self.buttons = 0;
            self.point(cx);
        }
    }

    fn send(&self, input: Input, cx: &mut Context<Self>) {
        if self.has_control {
            cx.emit(input);
        }
    }

    fn hold(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let before = keysyms::of_modifiers(self.held);
        let after = keysyms::of_modifiers(modifiers);
        self.held = modifiers;
        for ((keysym, was_down), (_, down)) in before.into_iter().zip(after) {
            if was_down != down {
                self.send(Input::Key { keysym, down }, cx);
            }
        }
    }

    fn press(&self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.strike(keysyms::of_key(&event.keystroke), cx);
        self.typing.update(cx, |typing, _| typing.end());
        cx.stop_propagation();
    }

    /// Presses each key and lifts it again.
    fn strike(&self, keysyms: impl IntoIterator<Item = u32>, cx: &mut Context<Self>) {
        for keysym in keysyms {
            for down in [true, false] {
                self.send(Input::Key { keysym, down }, cx);
            }
        }
    }

    fn take(&self, typed: &Typed, cx: &mut Context<Self>) {
        let backspaces = of_name("backspace").into_iter().cycle();
        self.strike(backspaces.take(typed.backspaces), cx);
        let keys = typed.text.chars().filter_map(|character| match character {
            '\n' => of_name("enter"),
            _ => Some(of_character(character)),
        });
        self.strike(keys, cx);
    }

    fn point(&self, cx: &mut Context<Self>) {
        let ((x, y), buttons) = (self.pointer, self.buttons);
        self.send(Input::Pointer { x, y, buttons }, cx);
    }

    /// Says whether the pointer is at another pixel of the desktop now.
    fn follow(&mut self, position: Point<Pixels>) -> bool {
        let Some(picture) = &self.picture else {
            return false;
        };
        let pixel = |inside: Pixels, length: Pixels, count: u16| {
            let place = inside / length.max(px(1.)) * f32::from(count);
            place.clamp(0., f32::from(count - 1)) as u16
        };
        let (inside, size) = (position - self.place.origin, self.place.size);
        let pointer = (
            pixel(inside.x, size.width, picture.width),
            pixel(inside.y, size.height, picture.height),
        );
        let has_moved = self.pointer != pointer;
        self.pointer = pointer;
        has_moved
    }

    fn move_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.follow(position) {
            self.point(cx);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        self.follow(event.position);
        self.buttons |= bit(event.button);
        self.point(cx);
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let bit = bit(event.button);
        if self.buttons & bit != 0 {
            self.follow(event.position);
            self.buttons &= !bit;
            self.point(cx);
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.follow(event.position);
        self.scrolled += match event.delta {
            ScrollDelta::Pixels(distance) => distance.y / TURN,
            ScrollDelta::Lines(lines) => lines.y / TURN_LINES,
        };
        let turns = self.scrolled.trunc();
        self.scrolled -= turns;
        let button = if turns > 0. { SCROLL_UP } else { SCROLL_DOWN };
        for _ in 0..turns.abs() as u32 {
            self.buttons |= button;
            self.point(cx);
            self.buttons &= !button;
            self.point(cx);
        }

        cx.stop_propagation();
    }

    fn draw(&self, picture: &Picture, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (image, shape) = (picture.image.clone(), self.shape());
        let has_control = self.has_control;
        let (measured, held) = (cx.weak_entity(), cx.weak_entity());
        canvas(
            move |bounds, _, cx| {
                let place = fitted(bounds, shape);
                let _ = measured.update(cx, |this, _| this.place = place);
                place
            },
            move |_, place, window, cx| {
                let corners = Corners::all(rounding(cx));
                if let Err(error) = window.paint_image(place, place, corners, image, 0, false) {
                    log::warn!("A desktop could not be drawn: {error}");
                }

                if !has_control {
                    return;
                }

                let lifted = held.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    let _ = held.update(cx, |this, cx| {
                        if phase == DispatchPhase::Bubble && this.buttons != 0 {
                            this.move_to(event.position, cx);
                        }
                    });
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = lifted.update(cx, |this, cx| this.mouse_up(event, cx));
                    }
                });
            },
        )
        .size_full()
    }
}

/// The largest place of this shape, in the middle.
fn fitted(room: Bounds<Pixels>, shape: f32) -> Bounds<Pixels> {
    let width = room.size.width.min(room.size.height * shape);
    let size = size(width, width * (1. / shape));
    Bounds::centered_at(room.center(), size)
}

/// As the RFB protocol numbers the buttons.
fn bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 4,
        MouseButton::Navigate(_) => 0,
    }
}

impl Render for Screen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picture = self.picture.as_ref();
        let picture = picture.map(|picture| self.draw(picture, cx));
        let screen = div()
            .id("desktop-screen")
            .test_support()
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .children(picture);
        if !self.has_control {
            return screen
                .role(Role::Image)
                .aria_label("The desktop of this chat")
                .when(self.is_out_of_reach, |this| this.opacity(OUT_OF_REACH));
        }

        let is_focused = self.focus.is_focused(window);
        screen
            .role(Role::Application)
            .aria_label("The desktop of this chat. Ctrl+Shift+Tab leaves it")
            .key_context("Desktop")
            .tab_index(0)
            .children(touch::is_on(cx).then(|| heard(&self.typing, &self.focus)))
            .bg(rgb(SURROUND))
            .rounded(rounding(cx))
            .when(is_focused, |this| {
                this.shadow(vec![BoxShadow {
                    color: cx.theme().ring,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: false,
                }])
            })
            .on_action(cx.listener(|_, _: &Leave, window, cx| window.focus_prev(cx)))
            .on_key_down(cx.listener(|this, event, _, cx| this.press(event, cx)))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.hold(event.modifiers, cx);
            }))
            .on_any_mouse_down(cx.listener(|this, event, window, cx| {
                this.mouse_down(event, window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.buttons == 0 {
                    this.move_to(event.position, cx);
                }
            }))
            .on_scroll(cx.listener(|this, event, _, cx| this.scroll(event, cx)))
    }
}
