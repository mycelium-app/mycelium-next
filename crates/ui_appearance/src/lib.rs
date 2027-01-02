//! One look for every desktop app: the options, the saved choice, the theme,
//! the form that shows them, the controls and dialogs, times as the person chose to read them, the
//! names of models, and the pictures of agents and providers.

mod choice;
mod controls;
mod dialog;
mod fields;
mod file;
mod fonts;
mod form;
mod group;
mod makers;
mod names;
mod node;
mod notice;
mod palette;
pub mod sidebar;
mod sign_in;
mod spoken;
mod system;
mod theme;
pub mod times;

pub use choice::{
    Accent, Appearance, ChatWidth, CodeSize, Density, ReduceMotion, TextSize, Theme, Times,
};
pub use controls::{
    busy, delete_button, filled_button, focus_line, focus_line_inside, icon_button, link,
    list_entry, main_button, pick, pick_pictured, quiet_button, select, small_icon_button,
    split_button, unavailable,
};
pub use dialog::{
    FormDialog, TWO_PANE_DIALOG, USUAL_DIALOG, WIDE_DIALOG, confirm, confirm_or, dialog_footer,
    footer,
};
pub use fields::{TextBox, field, problem, text_field, typing_edge};
pub use file::default_file;
pub use form::AppearanceForm;
pub use group::{
    GROUP_COLOURS, GROUP_ICONS, group_colour, group_icon, group_symbol, group_tile,
    no_group_symbol, no_group_tile,
};
pub use makers::{
    AGENT_PICTURE, agent_colours, agent_icon, agent_picture, provider_colour, provider_icon,
};
pub use names::short_model_name;
pub use node::{NODE_ICONS, node_icon, node_symbol, node_tile};
pub use notice::{done_notice, failure_notice};
pub use palette::{Palette, Syntax};
pub use sign_in::{sign_in_steps, working};
pub use spoken::spoken;
pub use theme::{Sizes, appearance, change, code_size, init, palette, row, scale_text, text};
