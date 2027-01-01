//! The whole diff of the folder or of one commit, in place of the chat.

use gpui_kit::{
    component::{StyledExt, button::Button},
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{palette, problem};
use ui_chat::touch;
use workspaces_protocol::git::{
    CommitSummary, FileDiff, LineKind, Reply, Repository, Request, Side,
};

use crate::{
    code::{Code, Place, Rows, counts},
    controls::{icon_button, list_entry, quiet_button, row, select, text},
    editors::{self, Editor},
    git::Git,
    git_panel::{empty, waiting},
    header::editor_menu,
    icons::{self, icon},
    menu::pick,
    servers::ODD_ANSWER,
    widgets::{one_line, title},
    window::WorkspacesWindow,
};

/// The files and a diff fit beside each other.
const FITS_FILES: Pixels = px(860.);

/// The person is done with the page, or goes on to the next one.
pub enum Leave {
    ToChat,
    ToWalkthrough,
}

pub struct Changes {
    git: Entity<Git>,
    commit: Option<Shown>,
    editors: Vec<Editor>,
}

/// A commit, with the file of it that shows.
struct Shown {
    commit: CommitSummary,
    files: Option<Result<Vec<(FileDiff, Code)>, String>>,
    file: usize,
}

impl EventEmitter<Leave> for Changes {}

impl Changes {
    /// Without a commit it shows what is not committed yet.
    pub fn new(git: Entity<Git>, commit: Option<CommitSummary>, cx: &mut Context<Self>) -> Self {
        cx.observe(&git, |_, _, cx| cx.notify()).detach();
        if let Some(commit) = &commit {
            let (reach, chat) = {
                let git = git.read(cx);
                (git.reach.clone(), git.chat)
            };
            let commit = commit.id.clone();
            let answer = reach.git(chat, Request::ShowCommit { commit }, cx);
            cx.spawn(async move |this, cx| {
                let answer = answer.await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if let Some(shown) = &mut this.commit {
                        shown.files = Some(read(answer));
                    }

                    cx.notify();
                });
            })
            .detach();
        }

        let commit = commit.map(|commit| Shown {
            commit,
            files: None,
            file: 0,
        });
        Self {
            git,
            commit,
            editors: editors::installed(),
        }
    }

    fn of_folder(&self, window: &Window, cx: &mut Context<Self>) -> (Div, AnyElement) {
        let repository = self.git.read(cx).repository().cloned();
        let repository = repository.unwrap_or_default();
        let fits = window.viewport_size().width >= FITS_FILES;
        let head = self.folder_head(&repository, fits, cx);
        if repository.staged.is_empty() && repository.unstaged.is_empty() {
            let nothing = empty("No changes since the last commit", cx);
            return (head, nothing.into_any_element());
        }

        let (list, code) = self.git.update(cx, |git, cx| {
            let list = if fits {
                git.file_list(&repository, cx)
            } else {
                Vec::new()
            };
            let side = git.shown.as_ref().map(|shown| shown.side);
            let this = cx.weak_entity();
            let code = git.code(
                move |place, cx| Some(hunk_button(place.clone(), side?, this.clone(), cx)),
                cx,
            );
            (list, code)
        });
        let list = if fits {
            div()
                .id("files")
                .v_flex()
                .w(px(250.))
                .flex_none()
                .h_full()
                .overflow_y_scroll()
                .children(list)
                .into_any_element()
        } else {
            self.file_choice(&repository, cx)
        };
        let shown = self.git.read(cx).shown.as_ref();
        let path = shown.map(|shown| shown.path.clone()).unwrap_or_default();
        let file = shown.and_then(|shown| {
            let mut files = crate::git::files(&repository, shown.side).iter();
            files.find(|file| file.path == shown.path)
        });
        let numbers = file.and_then(|file| counts(file.added, file.removed, cx));
        let right = self.diff(path, numbers, code, cx);
        (head, beside(fits, list, right))
    }

    fn folder_head(&self, repository: &Repository, fits: bool, cx: &mut Context<Self>) -> Div {
        const EXPLAIN: &str = "Walk me through it";
        let explain = if fits {
            quiet_button("walk-through", EXPLAIN, cx).icon(icon(icons::STEPS))
        } else {
            icon_button("walk-through", icons::STEPS, EXPLAIN, cx)
        };
        let files = repository.staged.iter().chain(&repository.unstaged);
        let (added, removed) = files.fold((0, 0), |(added, removed), file| {
            (
                added + file.added.unwrap_or_default(),
                removed + file.removed.unwrap_or_default(),
            )
        });
        self.head("Changes", cx)
            .children(counts(Some(added), Some(removed), cx))
            .child(div().flex_1())
            .child(explain.on_click(cx.listener(|_, _, _, cx| cx.emit(Leave::ToWalkthrough))))
    }

    fn head(&self, name: impl Into<SharedString>, cx: &mut Context<Self>) -> Div {
        div()
            .h_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .child(back_button(cx).on_click(cx.listener(|_, _, _, cx| cx.emit(Leave::ToChat))))
            .child(title(name, px(16.), cx).flex_shrink_1())
    }

    /// The changed files as a menu, for a narrow window.
    fn file_choice(&self, repository: &Repository, cx: &mut Context<Self>) -> AnyElement {
        let git = self.git.clone();
        let shown = git.read(cx).shown.as_ref();
        let chosen = shown.map(|shown| (shown.path.clone(), shown.side));
        let name = chosen.as_ref().map(|(path, _)| path.clone());
        let options = [(Side::Staged, "staged"), (Side::Unstaged, "not staged")];
        let options = options.into_iter().flat_map(|(side, word)| {
            let files = crate::git::files(repository, side).iter();
            files.map(move |file| {
                let name: SharedString = format!("{}, {word}", file.path).into();
                (name, (file.path.clone(), side))
            })
        });
        let button = select("file", "File", None, name.unwrap_or_default(), cx);
        let choose = move |(path, side): (String, Side), _: &mut Window, cx: &mut App| {
            git.update(cx, |git, cx| git.show(path, side, cx));
        };
        let options: Vec<(SharedString, (String, Side), bool)> = options
            .map(|(name, value)| {
                let is_chosen = Some(&value) == chosen.as_ref();
                (name, value, is_chosen)
            })
            .collect();
        div()
            .flex_none()
            .px(px(14.))
            .pb(px(10.))
            .child(pick("File", button, options, choose))
            .into_any_element()
    }

    /// The path of the shown file above its lines.
    fn diff(
        &self,
        path: String,
        numbers: Option<Div>,
        code: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> Div {
        let git = self.git.read(cx);
        let place = git
            .reach
            .chats
            .read(cx)
            .local_folder(git.chat)
            .map(|folder| folder.join(&path));
        let open = place.filter(|_| !self.editors.is_empty()).map(|place| {
            let button =
                quiet_button("open-in-editor", "Open in IDE", cx).icon(icon(icons::OPEN_IN));
            editor_menu(button, &self.editors, &place)
        });
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(palette(cx).code)
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .min_h(px(38.))
                    .gap(px(9.))
                    .px(px(14.))
                    .text_size(text(px(13.), cx))
                    .child(one_line(path).flex_shrink_1())
                    .children(numbers)
                    .child(div().flex_1())
                    .children(open),
            )
            .child(div().v_flex().flex_1().min_h_0().child(code))
    }

    fn of_commit(
        &self,
        shown: &Shown,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Div, AnyElement) {
        let head = self.head(shown.commit.title.clone(), cx);
        let files = match &shown.files {
            None => return (head, waiting().into_any_element()),
            Some(Err(message)) => {
                let message = problem("commit-diff", message.clone(), cx);
                return (head, div().p(px(20.)).child(message).into_any_element());
            }
            Some(Ok(files)) => files,
        };
        let Some((diff, code)) = files.get(shown.file) else {
            let nothing = empty("This commit changes no files", cx);
            return (head, nothing.into_any_element());
        };

        let fits = window.viewport_size().width >= FITS_FILES;
        let list = if fits {
            let rows = files.iter().enumerate().map(|(index, (diff, _))| {
                let (added, removed) = changed_lines(diff);
                list_entry(
                    ("commit-file", index),
                    diff.path.clone(),
                    index == shown.file,
                    cx,
                )
                .mx(px(6.))
                .gap(px(9.))
                .text_size(text(px(13.), cx))
                .child(one_line(diff.path.clone()).flex_1())
                .children(counts(added, removed, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_file(index, cx);
                }))
            });
            div()
                .id("files")
                .v_flex()
                .w(px(250.))
                .flex_none()
                .h_full()
                .overflow_y_scroll()
                .children(rows)
                .into_any_element()
        } else {
            let button = select("file", "File", None, diff.path.clone(), cx);
            let chosen = Some(shown.file);
            let options: Vec<(SharedString, usize, bool)> = files
                .iter()
                .enumerate()
                .map(|(index, (diff, _))| (diff.path.clone().into(), index, chosen == Some(index)))
                .collect();
            let this = cx.entity();
            let choose = move |index: usize, _: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| this.show_file(index, cx));
            };
            div()
                .flex_none()
                .px(px(14.))
                .pb(px(10.))
                .child(pick("File", button, options, choose))
                .into_any_element()
        };
        let (added, removed) = changed_lines(diff);
        let numbers = counts(added, removed, cx);
        let right = self.diff(diff.path.clone(), numbers, code.show(|_, _| None, cx), cx);
        (head, beside(fits, list, right))
    }

    fn show_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(shown) = &mut self.commit {
            shown.file = index;
        }

        cx.notify();
    }
}

fn read(answer: Result<Reply, String>) -> Result<Vec<(FileDiff, Code)>, String> {
    match answer? {
        Reply::Diffs(diffs) => {
            let files = diffs.into_iter().map(|diff| {
                let code = Code::new(Rows::default().hunks(&diff, &[], true));
                (diff, code)
            });
            Ok(files.collect())
        }
        _ => Err(ODD_ANSWER.to_owned()),
    }
}

fn changed_lines(diff: &FileDiff) -> (Option<u32>, Option<u32>) {
    if diff.is_binary {
        return (None, None);
    }

    let count = |kind: LineKind| {
        let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
        u32::try_from(lines.filter(|line| line.kind == kind).count()).ok()
    };
    (count(LineKind::Added), count(LineKind::Removed))
}

/// The list at the left of the diff, or above it in a narrow window.
fn beside(fits: bool, list: AnyElement, right: Div) -> AnyElement {
    div()
        .flex()
        .when(!fits, |this| this.flex_col())
        .size_full()
        .min_h_0()
        .child(list)
        .child(right)
        .into_any_element()
}

fn hunk_button(place: Place, side: Side, git: WeakEntity<Git>, cx: &App) -> Button {
    let word = match side {
        Side::Staged => "Unstage",
        Side::Unstaged => "Stage",
    };
    let label = format!("{word} {}", place.lines.to_lowercase());
    quiet_button(("move-hunk", place.hunk), word, cx)
        .h(row(px(24.), cx))
        .accessibility_label(label)
        .on_click(move |_, window, cx| {
            let _ = git.update(cx, |git, cx| git.move_hunk(place.hunk, window, cx));
        })
}

pub fn back_button(cx: &App) -> Button {
    let label = if touch::is_on(cx) {
        "Back"
    } else {
        "Back to the chat"
    };
    icon_button("back-to-chat", icons::LEFT, label, cx)
}

impl Render for Changes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (head, body) = match &self.commit {
            Some(shown) => self.of_commit(shown, window, cx),
            None => self.of_folder(window, cx),
        };
        div()
            .v_flex()
            .size_full()
            .child(WorkspacesWindow::title_bar(head, cx))
            .child(div().v_flex().flex_1().min_h_0().child(body))
    }
}
