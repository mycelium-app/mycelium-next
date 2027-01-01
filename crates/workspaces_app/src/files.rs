//! The Files part of the side panel: the folder as a tree, and the start of a file.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    ops::Range,
    path::PathBuf,
};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui_kit::{
    component::{StyledExt, button::Button},
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{ChatId, Timestamp};
use ui_appearance::{busy, palette, problem};
use ui_chat::{rows::document, touch};
use workspaces_protocol::files::{Entry, Preview, Reply, Request};

use crate::{
    code::{Code, Rows},
    controls::{icon_button, list_entry, quiet_button, text},
    git::Git,
    git_panel::{empty, waiting},
    header::{show_error, show_failure},
    icons::{self, icon},
    phone::file_header,
    reach::Reach,
    servers::ODD_ANSWER,
    widgets::{folder_name, one_line},
};

const NOT_DOWNLOADED: &str = "The file was not downloaded";

/// A file was pressed, on a phone.
pub struct OpenFile;

pub struct Files {
    reach: Reach,
    chat: ChatId,
    /// Shows how many lines each file has gained. Without it, the files show when
    /// they changed.
    git: Option<Entity<Git>>,
    /// What is in each folder that was opened, by its path.
    folders: BTreeMap<String, Vec<Entry>>,
    open: BTreeSet<String>,
    problem: Option<String>,
    shown: Option<Shown>,
    downloading: Option<String>,
}

struct Shown {
    path: String,
    preview: Option<Result<(Preview, Code), String>>,
}

/// One line of the tree.
#[derive(Clone)]
struct Line {
    path: String,
    depth: u16,
    is_folder: bool,
    changed_at: Option<Timestamp>,
}

impl EventEmitter<OpenFile> for Files {}

impl Files {
    pub fn new(
        reach: Reach,
        chat: ChatId,
        git: Option<Entity<Git>>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(git) = &git {
            cx.observe(git, |_, _, cx| cx.notify()).detach();
        }

        let mut this = Self {
            reach,
            chat,
            git,
            folders: BTreeMap::new(),
            open: BTreeSet::from([String::new()]),
            problem: None,
            shown: None,
            downloading: None,
        };
        this.read(cx);
        this
    }

    /// Reads the open folders and the shown file again.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        for path in self.open.clone() {
            self.list(path, cx);
        }

        if let Some(path) = self.shown.as_ref().map(|shown| shown.path.clone()) {
            self.show(path, cx);
        }
    }

    fn list(&mut self, path: String, cx: &mut Context<Self>) {
        let request = Request::List { path: path.clone() };
        let answer = self.reach.files(self.chat, request, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Entries(entries)) => {
                        this.folders.insert(path, entries);
                    }
                    Ok(_) => this.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) if path.is_empty() => this.problem = Some(message),
                    Err(_) => {
                        this.open.remove(&path);
                        this.folders.remove(&path);
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.open.remove(&path) {
            self.open.insert(path.clone());
            self.list(path, cx);
        }

        cx.notify();
    }

    fn show(&mut self, path: String, cx: &mut Context<Self>) {
        if self.shown.as_ref().is_none_or(|shown| shown.path != path) {
            self.shown = Some(Shown {
                path: path.clone(),
                preview: None,
            });
            cx.notify();
        }

        let request = Request::Preview { path: path.clone() };
        let answer = self.reach.files(self.chat, request, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let shown = this.shown.as_mut().filter(|shown| shown.path == path);
                if let Some(shown) = shown {
                    shown.take(answer);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn lines(&self) -> Vec<Line> {
        let mut lines = Vec::new();
        self.add_lines("", 0, &mut lines);
        lines
    }

    fn add_lines(&self, folder: &str, depth: u16, lines: &mut Vec<Line>) {
        for entry in self.folders.get(folder).into_iter().flatten() {
            let path = if folder.is_empty() {
                entry.name.clone()
            } else {
                format!("{folder}/{}", entry.name)
            };
            let is_open = entry.is_folder && self.open.contains(&path);
            lines.push(Line {
                path: path.clone(),
                depth,
                is_folder: entry.is_folder,
                changed_at: entry.changed_at,
            });
            if is_open {
                self.add_lines(&path, depth + 1, lines);
            }
        }
    }

    /// The lines that changes added to a file, staged or not.
    fn added(&self, path: &str, cx: &App) -> Option<u32> {
        let repository = self.git.as_ref()?.read(cx).repository()?;
        let files = repository.staged.iter().chain(&repository.unstaged);
        let added = files.filter(|file| file.path == path);
        let added: u32 = added.filter_map(|file| file.added).sum();
        (added > 0).then_some(added)
    }

    fn rows(&self, range: Range<usize>, lines: &[Line], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lines = lines.iter().skip(range.start).take(range.len());
        lines.map(|line| self.row(line, cx)).collect()
    }

    fn row(&self, line: &Line, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let name = folder_name(&line.path).to_owned();
        let picture = if line.is_folder {
            icons::FOLDER
        } else {
            icons::FILE
        };
        let shown = self.shown.as_ref();
        let is_touch = touch::is_on(cx);
        let is_shown = !is_touch && shown.is_some_and(|shown| shown.path == line.path);
        let added = self.added(&line.path, cx).map(|added| {
            div()
                .flex_none()
                .text_color(colours.good)
                .child(format!("+{added}"))
        });
        let changed_at = line.changed_at;
        let changed_at = changed_at.filter(|_| self.git.is_none() && !line.is_folder);
        let changed = changed_at.map(|at| {
            div()
                .flex_none()
                .text_size(text(px(12.5), cx))
                .text_color(colours.muted)
                .child(self.reach.moment(at, cx))
        });
        let clicked = line.clone();
        let id = ElementId::Name(format!("tree-{}", line.path).into());
        let entry = list_entry(id, line.path.clone(), is_shown, cx)
            .w_full()
            .gap(px(if is_touch { 12. } else { 7. }))
            .pl(px(10.) + px(if is_touch { 24. } else { 16. }) * f32::from(line.depth))
            .when(is_touch, |this| this.text_color(colours.text))
            .pr(px(10.))
            .text_size(text(px(13.), cx))
            .when(line.is_folder, |this| {
                this.aria_expanded(self.open.contains(&line.path))
            })
            .child(
                icon(picture)
                    .size(px(if is_touch { 18. } else { 15. }))
                    .flex_none(),
            )
            .child(one_line(name).flex_1())
            .children(added)
            .children(changed)
            .on_click(cx.listener(move |this, _, _, cx| {
                if clicked.is_folder {
                    this.toggle(clicked.path.clone(), cx);
                } else {
                    this.show(clicked.path.clone(), cx);
                    if touch::is_on(cx) {
                        cx.emit(OpenFile);
                    }
                }
            }));
        div().px(px(8.)).child(entry).into_any_element()
    }

    fn preview(&self, shown: &Shown, cx: &mut Context<Self>) -> Div {
        let name = folder_name(&shown.path).to_owned();
        let local = self.reach.chats.read(cx).local_folder(self.chat);
        let open = local.map(|folder| folder.join(&shown.path)).map(|file| {
            quiet_button("open-file", "Open", cx)
                .accessibility_label(format!("Open {name}"))
                .on_click(move |_, _, cx| cx.open_with_system(&file))
        });
        let download = quiet_button("download", "Download", cx)
            .accessibility_label(format!("Download {name}"));
        let download = self.downloads(download, &shown.path, cx);
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .mt(px(14.))
            .bg(palette(cx).code)
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .pl(px(16.))
                    .pr(px(12.))
                    .py(px(10.))
                    .text_size(text(px(13.), cx))
                    .child(one_line(name).flex_1().font_semibold())
                    .children(open)
                    .child(download),
            )
            .child(div().v_flex().flex_1().min_h_0().child(contents(shown, cx)))
    }

    fn downloads(&self, button: Button, path: &str, cx: &mut Context<Self>) -> Button {
        let is_busy = self.downloading.as_deref() == Some(path);
        let path = path.to_owned();
        busy(button, is_busy).on_click(cx.listener(move |this, _, window, cx| {
            this.download(path.clone(), window, cx);
        }))
    }

    /// The shown file as a page of its own.
    pub(crate) fn page(&self, back: Button, cx: &mut Context<Self>) -> Div {
        let whole = div().v_flex().size_full();
        let Some(shown) = &self.shown else {
            return whole;
        };
        let label = format!("Download {}", folder_name(&shown.path));
        let download = icon_button("download", icons::DOWNLOAD, label, cx);
        let download = self.downloads(download, &shown.path, cx);
        whole
            .child(file_header(back, shown.path.clone(), Some(download), cx))
            .child(div().v_flex().flex_1().min_h_0().child(contents(shown, cx)))
    }

    /// Asks where the file goes, and saves it there.
    fn download(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloading.is_some() {
            return;
        }

        let place = cx.prompt_for_new_path(&downloads(), Some(folder_name(&path)));
        cx.spawn_in(window, async move |this, cx| {
            let place = match place.await {
                Ok(Ok(Some(place))) => place,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        show_error(NOT_DOWNLOADED, error.to_string(), window, cx);
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| this.save(path, place, window, cx));
        })
        .detach();
    }

    fn save(&mut self, path: String, place: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.downloading = Some(path.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let saved = save(&this, &path, &place, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.downloading = None;
                cx.notify();
                if let Err(message) = saved {
                    let this = cx.weak_entity();
                    let again = move |window: &mut Window, cx: &mut App| {
                        let (path, place) = (path.clone(), place.clone());
                        let _ = this.update(cx, |this, cx| this.save(path, place, window, cx));
                    };
                    show_failure(NOT_DOWNLOADED, message, again, window, cx);
                }
            });
        })
        .detach();
    }
}

/// What is in the file, or why that does not show.
fn contents(shown: &Shown, cx: &App) -> AnyElement {
    match &shown.preview {
        None => waiting().into_any_element(),
        Some(Err(message)) => div()
            .p(px(14.))
            .child(problem("preview", message.clone(), cx))
            .into_any_element(),
        Some(Ok((Preview::None { size }, _))) => {
            let size = format!("This file cannot be shown here. It has {}", bytes(*size));
            div()
                .p(px(14.))
                .text_size(text(px(13.), cx))
                .text_color(palette(cx).muted)
                .child(size)
                .into_any_element()
        }
        Some(Ok((Preview::Text { text, .. }, _))) if is_document(&shown.path) => {
            let id = ElementId::Name(format!("document-{}", shown.path).into());
            div()
                .id("document")
                .size_full()
                .overflow_y_scroll()
                .px_4()
                .pb_4()
                .child(document(id, text, cx))
                .into_any_element()
        }
        Some(Ok((Preview::Text { .. }, code))) => code.show(|_, _| None, cx),
    }
}

/// The folder that a person is first offered for something they download.
pub fn downloads() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let folder = [home.join("Downloads"), home];
    let folder = folder.into_iter().find(|folder| folder.is_dir());
    folder.unwrap_or_else(|| PathBuf::from("/"))
}

/// Only a whole file appears at the place.
async fn save(
    files: &WeakEntity<Files>,
    path: &str,
    place: &std::path::Path,
    cx: &mut AsyncWindowContext,
) -> Result<(), String> {
    let folder = place.parent().unwrap_or(place);
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    let mut from = 0;
    loop {
        let request = Request::Read {
            path: path.to_owned(),
            from,
        };
        let part = files.update(cx, |this, cx| this.reach.files(this.chat, request, cx));
        let part = part.map_err(|error| error.to_string())?.await?;
        let Reply::Part { bytes, .. } = part else {
            return Err(ODD_ANSWER.to_owned());
        };
        let bytes = BASE64.decode(bytes).map_err(|error| error.to_string())?;
        if bytes.is_empty() {
            break;
        }

        from += u64::try_from(bytes.len()).unwrap_or_default();
        file.write_all(&bytes).map_err(|error| error.to_string())?;
    }

    file.persist(place).map_err(|error| error.to_string())?;
    let finished = files.update(cx, |_, cx| touch::finish_saving(place.to_owned(), cx));
    finished.map_err(|error| error.to_string())?.await
}

impl Shown {
    fn take(&mut self, answer: Result<Reply, String>) {
        let preview = match answer {
            Ok(Reply::Preview(preview)) => preview,
            Ok(_) => {
                self.preview = Some(Err(ODD_ANSWER.to_owned()));
                return;
            }
            Err(message) => {
                self.preview = Some(Err(message));
                return;
            }
        };
        let is_known = matches!(&self.preview, Some(Ok((known, _))) if *known == preview);
        if !is_known {
            let rows = match &preview {
                Preview::Text { text, is_cut } => Rows::default().text(text, *is_cut),
                Preview::None { .. } => Rows::default(),
            };
            self.preview = Some(Ok((preview, Code::new(rows))));
        }
    }
}

fn is_document(path: &str) -> bool {
    let kind = path.rsplit_once('.').map(|(_, kind)| kind);
    kind.is_some_and(|kind| kind.eq_ignore_ascii_case("md"))
}

/// Such as "3.2 MB".
fn bytes(size: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    let unit = UNITS.iter().find(|(unit, _)| size >= *unit);
    match unit {
        Some((unit, name)) => {
            let tenths = size.saturating_mul(10) / unit;
            format!("{}.{} {name}", tenths / 10, tenths % 10)
        }
        None => format!("{size} bytes"),
    }
}

impl Render for Files {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let whole = div().v_flex().size_full().min_h_0();
        if let Some(message) = &self.problem {
            let again = quiet_button("list-again", "Try again", cx)
                .on_click(cx.listener(|this, _, _, cx| this.read(cx)));
            return whole
                .items_start()
                .gap(px(10.))
                .px(px(14.))
                .child(problem("files", message.clone(), cx))
                .child(again);
        }

        let lines = self.lines();
        let tree = match self.folders.get("") {
            None => waiting().into_any_element(),
            Some(entries) if entries.is_empty() => {
                empty("This folder is empty", cx).into_any_element()
            }
            Some(_) => {
                let count = lines.len();
                let draw = cx.processor(move |this: &mut Self, range: Range<usize>, _, cx| {
                    this.rows(range, &lines, cx)
                });
                uniform_list("tree", count, draw)
                    .flex_1()
                    .min_h_0()
                    .into_any_element()
            }
        };
        let shown = self.shown.as_ref().filter(|_| !touch::is_on(cx));
        let preview = shown.map(|shown| self.preview(shown, cx));
        whole.child(tree).children(preview)
    }
}

#[cfg(test)]
mod tests {
    use super::bytes;

    #[test]
    fn a_size_is_given_in_the_largest_unit_that_fits() {
        assert_eq!(bytes(999), "999 bytes");
        assert_eq!(bytes(3_250_000), "3.2 MB");
        assert_eq!(bytes(1_000_000_000), "1.0 GB");
    }
}
