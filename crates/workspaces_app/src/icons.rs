//! The pictures of the design.

use gpui_kit::component::Icon;

pub const ADD: &[u8] = include_bytes!("../icons/add.svg");
pub const ALL_GROUPS: &[u8] = include_bytes!("../icons/all_groups.svg");
pub const APPEARANCE: &[u8] = include_bytes!("../icons/appearance.svg");
pub const ARCHIVE: &[u8] = include_bytes!("../icons/archive.svg");
pub const ARTEFACTS: &[u8] = include_bytes!("../icons/artefacts.svg");
pub const BELL: &[u8] = include_bytes!("../icons/bell.svg");
pub const BRANCH: &[u8] = ui_chat::rows::BRANCH;
pub const CHECK: &[u8] = include_bytes!("../icons/check.svg");
pub const CLOSE: &[u8] = include_bytes!("../icons/close.svg");
pub const COMMENTS: &[u8] = include_bytes!("../icons/comments.svg");
pub const DELETE: &[u8] = include_bytes!("../icons/delete.svg");
pub const DESKTOP: &[u8] = include_bytes!("../icons/desktop.svg");
pub const DIFF: &[u8] = include_bytes!("../icons/diff.svg");
pub const DOWN: &[u8] = include_bytes!("../icons/down.svg");
pub const DOWNLOAD: &[u8] = include_bytes!("../icons/download.svg");
pub const EDIT: &[u8] = include_bytes!("../icons/edit.svg");
pub const EXPAND: &[u8] = include_bytes!("../icons/expand.svg");
pub const FAILED: &[u8] = include_bytes!("../icons/failed.svg");
pub const FILE: &[u8] = include_bytes!("../icons/file.svg");
pub const FLAG: &[u8] = include_bytes!("../icons/flag.svg");
pub const FOLDER: &[u8] = ui_chat::rows::FOLDER;
pub const GOAL: &[u8] = include_bytes!("../icons/goal.svg");
pub const HISTORY: &[u8] = include_bytes!("../icons/history.svg");
pub const IMPORT: &[u8] = include_bytes!("../icons/import.svg");
pub const KEY: &[u8] = include_bytes!("../icons/key.svg");
pub const LAPTOP: &[u8] = include_bytes!("../icons/laptop.svg");
pub const LEFT: &[u8] = include_bytes!("../icons/left.svg");
pub const LINK: &[u8] = include_bytes!("../icons/link.svg");
pub const MORE: &[u8] = include_bytes!("../icons/more.svg");
pub const MORE_UPRIGHT: &[u8] = include_bytes!("../icons/more_upright.svg");
pub const MOVE: &[u8] = include_bytes!("../icons/move.svg");
pub const NEEDS_INPUT: &[u8] = include_bytes!("../icons/needs_input.svg");
pub const NO_FOLDER: &[u8] = include_bytes!("../icons/no_folder.svg");
pub const OPEN_IN: &[u8] = include_bytes!("../icons/open_in.svg");
pub const OPEN_STEP: &[u8] = include_bytes!("../icons/open_step.svg");
pub const PERSON: &[u8] = include_bytes!("../icons/person.svg");
pub const PUBLIC: &[u8] = include_bytes!("../icons/public.svg");
pub const PUSH: &[u8] = include_bytes!("../icons/push.svg");
pub const RESTART: &[u8] = include_bytes!("../icons/restart.svg");
pub const REVIEW: &[u8] = include_bytes!("../icons/review.svg");
pub const RIGHT: &[u8] = include_bytes!("../icons/right.svg");
pub const ROUTE: &[u8] = include_bytes!("../icons/route.svg");
pub const RUN: &[u8] = include_bytes!("../icons/run.svg");
pub const RUNTIME: &[u8] = include_bytes!("../icons/runtime.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const SERVER: &[u8] = include_bytes!("../icons/server.svg");
pub const SETTINGS: &[u8] = include_bytes!("../icons/settings.svg");
pub const SIDE_PANEL: &[u8] = include_bytes!("../icons/side_panel.svg");
pub const SIDEBAR: &[u8] = include_bytes!("../icons/sidebar.svg");
pub const STAR: &[u8] = include_bytes!("../icons/star.svg");
pub const STARRED: &[u8] = include_bytes!("../icons/starred.svg");
pub const STEPS: &[u8] = include_bytes!("../icons/steps.svg");
pub const STOP: &[u8] = include_bytes!("../icons/stop.svg");
pub const SYNC: &[u8] = include_bytes!("../icons/sync.svg");
pub const TAKE_OVER: &[u8] = include_bytes!("../icons/take_over.svg");
pub const TODO: &[u8] = include_bytes!("../icons/todo.svg");
pub const UP: &[u8] = include_bytes!("../icons/up.svg");
pub const UPLOAD: &[u8] = include_bytes!("../icons/upload.svg");
pub const WARNING: &[u8] = include_bytes!("../icons/warning.svg");
pub const WORKING: &[u8] = include_bytes!("../icons/working.svg");

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}
