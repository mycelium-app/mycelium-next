//! What each command of a policy may do, drawn as boxes and links.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use runtime_protocol::settings::{
    CommandRule, Internet, Login, RequestRule, Rule, Runner, TokenLogin,
};

use ui_appearance::{focus_line_inside, palette};

use crate::{
    map::{Link, diagram},
    theme,
};

const BOX_HEIGHT: f32 = 52.;
const ROW: f32 = 74.;

/// Where the boxes begin and how wide they are.
struct Columns {
    agent_width: f32,
    first: f32,
    first_width: f32,
    /// Commands that only other commands run come in columns of their own.
    next: f32,
    next_width: f32,
    next_step: f32,
    reached_width: f32,
    padding: Pixels,
}

const WIDE: Columns = Columns {
    agent_width: 110.,
    first: 172.,
    first_width: 134.,
    next: 336.,
    next_width: 94.,
    next_step: 138.,
    reached_width: 194.,
    padding: px(12.),
};

const NARROW: Columns = Columns {
    agent_width: 90.,
    first: 112.,
    first_width: 128.,
    next: 256.,
    next_width: 86.,
    next_step: 102.,
    reached_width: 166.,
    padding: px(10.),
};

/// What a box stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Agent,
    Command(String),
    /// Where this command may go.
    ReachedBy(String),
    /// The commands without a rule.
    Others,
    ReachedByOthers,
}

#[derive(Clone, Debug, PartialEq)]
struct Arrangement {
    boxes: Vec<(Shape, Bounds<Pixels>)>,
    links: Vec<Link>,
    size: Size<Pixels>,
}

/// Gives each command a row, and puts it right of whoever runs it.
fn arrange(rules: &BTreeMap<String, CommandRule>, columns: &Columns) -> Arrangement {
    let mut rows = Rows {
        rules,
        placed: BTreeMap::new(),
        next_row: 0,
    };
    let of_agent = |rule: &CommandRule| rule.run_by.contains(&Runner::Agent);
    for (name, _) in rules.iter().filter(|(_, rule)| of_agent(rule)) {
        let row = rows.next_row;
        rows.place(name, 0, row);
    }

    for name in rules.keys() {
        let row = rows.next_row;
        rows.place(name, 0, row);
    }

    let others = rows.next_row;
    let last = rows.placed.values().map(|(column, _)| *column).max();
    let reached = columns.next + last.unwrap_or(0).max(1) as f32 * columns.next_step;
    let at = |x: f32, y: f32, width: f32| Bounds {
        origin: point(px(x), px(y)),
        size: size(px(width), px(BOX_HEIGHT)),
    };
    let line = |row: usize| row as f32 * ROW;

    let agent = at(0., line(others) / 2., columns.agent_width);
    let mut boxes = vec![(Shape::Agent, agent)];
    let mut links = Vec::new();
    let mut place_of = BTreeMap::new();
    for (name, (column, row)) in &rows.placed {
        let place = match column {
            0 => at(columns.first, line(*row), columns.first_width),
            _ => {
                let x = columns.next + (*column - 1) as f32 * columns.next_step;
                at(x, line(*row), columns.next_width)
            }
        };
        let own = boxes.len();
        place_of.insert(*name, own);
        boxes.push((Shape::Command((*name).to_owned()), place));
        if !reached_by(&rules[*name]).is_empty() {
            let to = boxes.len();
            links.push(Link { from: own, to });
            let shape = Shape::ReachedBy((*name).to_owned());
            boxes.push((shape, at(reached, line(*row), columns.reached_width)));
        }
    }

    for (name, rule) in rules {
        let to = place_of[name.as_str()];
        for runner in &rule.run_by {
            let from = match runner {
                Runner::Agent => Some(0),
                Runner::Command(runner) => place_of.get(runner.as_str()).copied(),
            };
            links.extend(from.map(|from| Link { from, to }));
        }
    }

    let own = boxes.len();
    links.push(Link { from: 0, to: own });
    links.push(Link {
        from: own,
        to: own + 1,
    });
    boxes.push((
        Shape::Others,
        at(columns.first, line(others), columns.first_width),
    ));
    let place = at(reached, line(others), columns.reached_width);
    boxes.push((Shape::ReachedByOthers, place));
    Arrangement {
        boxes,
        links,
        size: size(
            px(reached + columns.reached_width),
            px(line(others) + BOX_HEIGHT),
        ),
    }
}

struct Rows<'a> {
    rules: &'a BTreeMap<String, CommandRule>,
    /// The column and row of each command.
    placed: BTreeMap<&'a str, (usize, usize)>,
    next_row: usize,
}

impl<'a> Rows<'a> {
    fn place(&mut self, name: &'a str, column: usize, row: usize) {
        if self.placed.contains_key(name) {
            return;
        }

        self.placed.insert(name, (column, row));
        self.next_row = self.next_row.max(row + 1);
        let mut is_row_free = reached_by(&self.rules[name]).is_empty();
        let runs = Runner::Command(name.to_owned());
        for (other, rule) in self.rules {
            let is_agents = rule.run_by.contains(&Runner::Agent);
            if is_agents || !rule.run_by.contains(&runs) || self.placed.contains_key(other.as_str())
            {
                continue;
            }

            let row = if is_row_free { row } else { self.next_row };
            is_row_free = false;
            self.place(other, column + 1, row);
        }
    }
}

/// The name of the site at an address.
pub fn host_of(address: &str) -> &str {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

/// The sites that a command may go to, the one of its login first.
pub fn reached_by(rule: &CommandRule) -> Vec<&str> {
    let login = match &rule.login {
        Some(Login::Token(login)) => Some(host_of(&login.address)),
        Some(Login::KeyAgent) | None => None,
    };
    let sites = rule.sites.iter().map(String::as_str);
    let sites = sites.filter(|site| Some(*site) != login);
    login.into_iter().chain(sites).collect()
}

fn login_of(rule: &CommandRule) -> &'static str {
    match rule.login {
        _ if rule.run_by.is_empty() => "Nobody can run it",
        Some(Login::Token(_)) => "Its own login",
        Some(Login::KeyAgent) => "Its own key",
        None => "No login",
    }
}

/// "Read, ask before posting".
fn use_of(login: Option<&Login>) -> String {
    let Some(Login::Token(login)) = login else {
        return "Connect".to_owned();
    };

    let mut parts = summaries(login);
    if parts.is_empty() {
        return "Nothing".to_owned();
    }

    if let Some(first) = parts.first_mut() {
        let rest = first.split_off(1);
        *first = first.to_uppercase() + &rest;
    }

    parts.join(", ")
}

fn summaries(login: &TokenLogin) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut parts: Vec<String> = login
        .requests
        .iter()
        .filter(|request| request.rule != login.other_requests)
        .map(|request| summary(request, is_exception(request, login)))
        .filter(|part| seen.insert(part.clone()))
        .collect();
    let has_parts = !parts.is_empty();
    match login.other_requests {
        Rule::Allow if has_parts => parts.push("everything else".to_owned()),
        Rule::Allow => parts.push("everything".to_owned()),
        Rule::Ask => parts.push("ask before anything else".to_owned()),
        Rule::Deny => {}
    }

    parts
}

/// Whether other requests of the same kind have another rule.
fn is_exception(request: &RequestRule, login: &TokenLogin) -> bool {
    let mut requests = login.requests.iter();
    let has_others = requests
        .any(|other| other != request && other.method.eq_ignore_ascii_case(&request.method));
    request.path != "/**" && (has_others || login.other_requests != Rule::Deny)
}

fn summary(request: &RequestRule, is_exception: bool) -> String {
    let (verb, doing) = match request.method.to_uppercase().as_str() {
        "GET" | "HEAD" => ("read", "reading"),
        "POST" => ("post", "posting"),
        "PUT" => ("replace", "replacing"),
        "PATCH" => ("change", "changing"),
        "DELETE" => ("delete", "deleting"),
        _ => ("do some things", "some things"),
    };
    if is_exception {
        let some = format!("some {}", doing.trim_start_matches("some "));
        return match request.rule {
            Rule::Allow => some,
            Rule::Ask => format!("ask before {some}"),
            Rule::Deny => format!("refuse {some}"),
        };
    }

    match request.rule {
        Rule::Allow => verb.to_owned(),
        Rule::Ask => format!("ask before {doing}"),
        Rule::Deny => format!("never {verb}"),
    }
}

/// Draws the rules, closer together if they do not fit in `room`. `open` runs when a box that can be edited is chosen.
pub fn command_rules(
    rules: &BTreeMap<String, CommandRule>,
    internet: Internet,
    room: Pixels,
    can_open: impl Fn(&Shape) -> bool,
    open: impl Fn(&Shape, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let open = std::rc::Rc::new(open);
    let mut columns = &WIDE;
    let mut arrangement = arrange(rules, columns);
    if arrangement.size.width > room {
        columns = &NARROW;
        arrangement = arrange(rules, columns);
    }

    let boxes = arrangement.boxes.into_iter().map(|(shape, place)| {
        let rule = match &shape {
            Shape::Command(name) | Shape::ReachedBy(name) => rules.get(name),
            Shape::Agent | Shape::Others | Shape::ReachedByOthers => None,
        };
        let (title, detail) = words(&shape, rule, internet);
        let is_command = matches!(shape, Shape::Command(_));
        let is_strong = is_command || shape == Shape::Agent;
        let can_open = can_open(&shape);
        let open = open.clone();
        let label = label(&shape, rule, &title, detail.as_deref());
        let content = div()
            .id(ElementId::Name(format!("{shape:?}").into()))
            .test_support()
            .role(if can_open { Role::Button } else { Role::Group })
            .aria_label(SharedString::from(label))
            .v_flex()
            .justify_center()
            .size_full()
            .px(columns.padding)
            .rounded_md()
            .bg(colours.raised)
            .overflow_hidden()
            .child(
                div()
                    .truncate()
                    .when(is_strong, |this| this.font_weight(FontWeight::SEMIBOLD))
                    .when(is_command, |this| {
                        this.font_family(theme::code_font(cx))
                            .text_size(theme::small_text(cx))
                    })
                    .child(title),
            )
            .children(detail.map(|detail| {
                div()
                    .truncate()
                    .text_size(theme::small_text(cx))
                    .line_height(px(16.))
                    .text_color(colours.muted)
                    .child(detail)
            }))
            .when(can_open, |this| {
                let box_of = this
                    .focusable()
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|style| style.bg(colours.hover))
                    .on_click(move |_, window, cx| open(&shape, window, cx));
                focus_line_inside(box_of, cx)
            });
        (place, content.into_any_element())
    });
    diagram(arrangement.size, boxes.collect(), &arrangement.links).into_any_element()
}

fn words(
    shape: &Shape,
    rule: Option<&CommandRule>,
    internet: Internet,
) -> (String, Option<String>) {
    match shape {
        Shape::Agent => ("The agent".to_owned(), None),
        Shape::Command(name) => (name.clone(), rule.map(|rule| login_of(rule).to_owned())),
        Shape::ReachedBy(_) => {
            let sites = rule.map_or(Vec::new(), reached_by);
            let first = sites.first().copied().unwrap_or_default();
            let title = match sites.len() {
                0 | 1 => first.to_owned(),
                more => format!("{first} and {} more", more - 1),
            };
            let detail = rule.map(|rule| use_of(rule.login.as_ref()));
            (title, detail)
        }
        Shape::Others => ("Other commands".to_owned(), Some("No login".to_owned())),
        Shape::ReachedByOthers => {
            let sites = match internet {
                Internet::Any => "Any site",
                Internet::Listed => "Listed sites",
                Internet::Off => "No sites",
            };
            (sites.to_owned(), None)
        }
    }
}

/// Says in words what the links around a box show.
fn label(shape: &Shape, rule: Option<&CommandRule>, title: &str, detail: Option<&str>) -> String {
    let mut label = match shape {
        Shape::ReachedBy(name) => format!("{name} reaches {title}"),
        Shape::ReachedByOthers => format!("Other commands reach: {title}"),
        Shape::Agent | Shape::Command(_) | Shape::Others => title.to_owned(),
    };
    if let Some(detail) = detail {
        label = format!("{label}, {detail}");
    }

    let runners = match (shape, rule) {
        (Shape::Command(_), Some(rule)) => rule.run_by.iter(),
        _ => return label,
    };
    let runners: Vec<&str> = runners
        .map(|runner| match runner {
            Runner::Agent => "the agent",
            Runner::Command(name) => name,
        })
        .collect();
    if runners.is_empty() {
        return label;
    }

    format!("{label}, run by {}", runners.join(" and "))
}
