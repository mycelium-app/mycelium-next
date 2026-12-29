//! One look for every desktop app: the options, the saved choice, the theme,
//! the form that shows them, times as the person chose to read them, and the
//! names of models.

mod choice;
mod file;
mod fonts;
mod form;
mod group;
mod names;
mod palette;
mod system;
mod theme;
pub mod times;

pub use choice::{
    Accent, Appearance, ChatWidth, CodeSize, Density, ReduceMotion, TextSize, Theme, Times,
};
pub use file::default_file;
pub use form::AppearanceForm;
pub use group::{
    GROUP_COLOURS, GROUP_ICONS, group_colour, group_icon, group_symbol, group_tile,
    no_group_symbol, no_group_tile,
};
pub use names::short_model_name;
pub use palette::{Palette, Syntax};
pub use theme::{Sizes, appearance, change, code_size, init, palette, row, text};
