//! The files an agent works on, from the machine its chat is on.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use runtime_protocol::id::{AppId, MachineId};
use swarm_protocol::{
    TAG,
    id::AgentId,
    window::{File, FromServer, FromWindow},
};
use ui_appearance::{code_size, icon_button, list_entry, palette, problem, row, text};
use ui_chat::chats::Chats;

use crate::{
    channel::{Channel, Heard, To},
    icons::{self, icon},
    parts::code_font,
    words::last_part,
};

const INDENT: f32 = 14.;

enum Wanted {
    Folder(String),
    File(String),
}

/// The file that is open, with its text once it is here.
struct Reading {
    path: String,
    text: Option<Result<SharedString, String>>,
}

pub struct Files {
    pub agent: AgentId,
    /// The machine that has them, if it was known.
    pub machine: Option<MachineId>,
    channel: Entity<Channel<FromServer>>,
    /// What is in each folder that was opened. The first one has no name.
    folders: BTreeMap<String, Vec<File>>,
    unfolded: BTreeSet<String>,
    reading: Option<Reading>,
    requests: u64,
    wanted: BTreeMap<u64, Wanted>,
    problem: Option<String>,
}

impl Files {
    pub fn new(
        chats: Entity<Chats>,
        agent: AgentId,
        machine: Option<MachineId>,
        cx: &mut Context<Self>,
    ) -> Self {
        let to = machine.clone().map_or(To::Any, To::Machine);
        let channel = cx.new(|cx| Channel::new(chats, AppId::new(TAG), to, cx));
        cx.subscribe(&channel, |this, _, heard: &Heard<FromServer>, cx| {
            this.hear(heard.clone(), cx);
        })
        .detach();
        Self {
            agent,
            machine,
            channel,
            folders: BTreeMap::new(),
            unfolded: BTreeSet::from([String::new()]),
            reading: None,
            requests: 0,
            wanted: BTreeMap::new(),
            problem: None,
        }
    }

    fn hear(&mut self, heard: Heard<FromServer>, cx: &mut Context<Self>) {
        match heard {
            Heard::Opened => {
                self.problem = None;
                self.wanted.clear();
                for folder in self.unfolded.clone() {
                    self.ask(Wanted::Folder(folder), cx);
                }

                if let Some(reading) = &self.reading {
                    self.ask(Wanted::File(reading.path.clone()), cx);
                }
            }
            Heard::Unreachable(reason) => self.problem = Some(reason),
            Heard::Said(FromServer::Files { request, files }) => {
                if let Some(Wanted::Folder(folder)) = self.wanted.remove(&request) {
                    self.folders.insert(folder, files);
                }
            }
            Heard::Said(FromServer::File { request, text }) => {
                let text = text.map(SharedString::from);
                let reason = "It is not text, or too long to show here.";
                self.read(request, text.ok_or_else(|| reason.to_owned()));
            }
            Heard::Said(FromServer::Refused { request, message }) => {
                if matches!(self.wanted.get(&request), Some(Wanted::Folder(_))) {
                    self.wanted.remove(&request);
                    self.problem = Some(message);
                } else {
                    self.read(request, Err(message));
                }
            }
            Heard::Said(
                FromServer::Records { .. }
                | FromServer::Reach(_)
                | FromServer::Done { .. }
                | FromServer::InMycelium { .. }
                | FromServer::MyceliumNeeds { .. },
            ) => {}
        }

        cx.notify();
    }

    fn read(&mut self, request: u64, text: Result<SharedString, String>) {
        let wanted = self.wanted.remove(&request);
        if let (Some(Wanted::File(path)), Some(reading)) = (wanted, &mut self.reading)
            && reading.path == path
        {
            reading.text = Some(text);
        }
    }

    fn ask(&mut self, wanted: Wanted, cx: &mut Context<Self>) {
        self.requests += 1;
        let (request, agent) = (self.requests, self.agent);
        let message = match &wanted {
            Wanted::Folder(folder) => FromWindow::ListFiles {
                request,
                agent,
                folder: folder.clone(),
            },
            Wanted::File(path) => FromWindow::ReadFile {
                request,
                agent,
                path: path.clone(),
            },
        };
        self.wanted.insert(request, wanted);
        self.channel.read(cx).send(&message);
    }

    fn fold(&mut self, folder: String, cx: &mut Context<Self>) {
        if !self.unfolded.remove(&folder) {
            self.unfolded.insert(folder.clone());
            self.ask(Wanted::Folder(folder), cx);
        }

        self.problem = None;
        cx.notify();
    }

    fn open(&mut self, path: String, cx: &mut Context<Self>) {
        self.reading = Some(Reading {
            path: path.clone(),
            text: None,
        });
        self.ask(Wanted::File(path), cx);
        cx.notify();
    }

    fn rows(&self, folder: &str, depth: usize, rows: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let files = self.folders.get(folder).cloned().unwrap_or_default();
        for file in files {
            let path = if folder.is_empty() {
                file.name.clone()
            } else {
                format!("{folder}/{}", file.name)
            };
            let is_unfolded = file.is_folder && self.unfolded.contains(&path);
            rows.push(self.file_row(&file, path.clone(), depth, is_unfolded, cx));
            if is_unfolded {
                self.rows(&path, depth + 1, rows, cx);
            }
        }
    }

    fn file_row(
        &self,
        file: &File,
        path: String,
        depth: usize,
        is_unfolded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_folder = file.is_folder;
        let colours = *palette(cx);
        let picture = if is_unfolded {
            icons::DOWN
        } else {
            icons::RIGHT
        };
        let row = list_entry(format!("file-{path}"), file.name.clone(), false, cx)
            .when(is_folder, |this| this.aria_expanded(is_unfolded))
            .h(row(px(28.), cx))
            .pl(px(10. + depth as f32 * INDENT))
            .gap(px(7.))
            .text_size(text(px(13.), cx))
            .child(div().flex_none().w(px(14.)).when(is_folder, |this| {
                this.child(icon(picture).size(px(14.)).text_color(colours.muted))
            }))
            .child(div().min_w_0().truncate().child(file.name.clone()));
        row.on_click(cx.listener(move |this, _, _, cx| {
            if is_folder {
                this.fold(path.clone(), cx);
            } else {
                this.open(path.clone(), cx);
            }
        }))
        .into_any_element()
    }

    fn open_file(&self, reading: &Reading, cx: &mut Context<Self>) -> Div {
        let shown = match &reading.text {
            None => None,
            Some(Ok(text)) => Some(
                div()
                    .font_family(code_font(cx))
                    .text_size(code_size(cx))
                    .child(text.clone())
                    .into_any_element(),
            ),
            Some(Err(reason)) => Some(problem("file", reason.clone(), cx).into_any_element()),
        };
        div()
            .v_flex()
            .size_full()
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap_1()
                    .px_2()
                    .pb_2()
                    .child(
                        icon_button("back-to-files", icons::CLOSE, "Close the file", cx).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.reading = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_semibold()
                            .child(last_part(&reading.path).to_owned()),
                    ),
            )
            .child(
                div()
                    .id("file-text")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .children(shown),
            )
    }
}

impl Render for Files {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(reading) = &self.reading {
            return self.open_file(reading, cx).into_any_element();
        }

        let mut rows = Vec::new();
        self.rows("", 0, &mut rows, cx);
        let is_empty = self.folders.get("").is_some_and(Vec::is_empty);
        div()
            .id("files")
            .size_full()
            .overflow_y_scroll()
            .px_2()
            .children(rows)
            .when(is_empty, |this| {
                this.child(
                    div()
                        .px_2()
                        .text_color(palette(cx).muted)
                        .child("The folder is empty"),
                )
            })
            .children(
                self.problem
                    .clone()
                    .map(|reason| div().px_2().pt_2().child(problem("files", reason, cx))),
            )
            .into_any_element()
    }
}
