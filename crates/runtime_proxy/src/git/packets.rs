//! The parts of Git's protocol that say what a command does.
//!
//! See `gitprotocol-pack` and `gitprotocol-common` in Git's documentation.

use std::collections::BTreeSet;

use runtime_protocol::git::GitRef;
use runtime_proxy::messages::git::{Change, ChangeKind, Push};

const LENGTH: usize = 4;
const LONGEST_NAME: usize = 4096;

/// The largest band of `side-band`, which is the smaller one of the two.
const SMALLEST_BAND: usize = 995;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Runtime cannot read what Git sent")]
pub struct Unreadable;

/// One line, or `None` for the end of a list, and how many bytes it takes. Nothing if
/// more has to be read first.
type Next<'a> = Option<(Option<&'a [u8]>, usize)>;

fn next(bytes: &[u8]) -> Result<Next<'_>, Unreadable> {
    let Some(length) = bytes.get(..LENGTH) else {
        return Ok(None);
    };

    let is_hex = length.iter().all(u8::is_ascii_hexdigit);
    let length = str::from_utf8(length)
        .ok()
        .filter(|_| is_hex)
        .and_then(|length| usize::from_str_radix(length, 16).ok())
        .ok_or(Unreadable)?;
    match length {
        0..=2 => Ok(Some((None, LENGTH))),
        3 => Err(Unreadable),
        length => Ok(bytes.get(LENGTH..length).map(|line| (Some(line), length))),
    }
}

/// A text that a person sees as it is. Nothing in it is invisible or changes its order.
fn text(line: &[u8]) -> Result<&str, Unreadable> {
    let line = str::from_utf8(line).map_err(|_| Unreadable)?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let is_shown = !line.chars().any(is_hidden);

    is_shown.then_some(line).ok_or(Unreadable)
}

/// Whether a letter is invisible, looks like a space or changes the order of a text.
pub fn is_hidden(letter: char) -> bool {
    letter.is_control()
        || (letter.is_whitespace() && letter != ' ')
        || matches!(
            letter,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// What Git understands in an answer to its push.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Abilities(BTreeSet<String>);

impl Abilities {
    /// Git finds an ability with a value too, and separates them by these letters only.
    fn read(line: &[u8]) -> Result<Self, Unreadable> {
        let line = str::from_utf8(line).map_err(|_| Unreadable)?;
        if line.contains('\0') {
            return Err(Unreadable);
        }

        let names = line
            .split([' ', '\t', '\r', '\n'])
            .filter_map(|ability| ability.split('=').next());

        Ok(Self(names.map(str::to_owned).collect()))
    }

    fn has(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// Reads what Git says before the pack of a push, as it arrives.
#[derive(Default)]
pub struct Start {
    /// All that arrived, also of the pack.
    pub sent: Vec<u8>,
    /// None is there if Git only asks whether it may send a large push.
    pub push: Push,
    pub abilities: Abilities,
    position: usize,
    is_past_changes: bool,
}

impl Start {
    /// Whether everything before the pack is there.
    pub fn read(&mut self, part: &[u8]) -> Result<bool, Unreadable> {
        self.sent.extend_from_slice(part);
        while let Some((line, length)) = next(&self.sent[self.position..])? {
            self.position += length;
            match line {
                Some(line) if self.is_past_changes => {
                    self.push.options.push(text(line)?.to_owned());
                }
                Some(line) if line.starts_with(b"shallow ") => {}
                Some(line) => {
                    let mut parts = line.splitn(2, |byte| *byte == 0);
                    let named = parts.next().unwrap_or_default();
                    if let Some(abilities) = parts.next() {
                        if !self.push.changes.is_empty() {
                            return Err(Unreadable);
                        }

                        self.abilities = Abilities::read(abilities)?;
                    }

                    self.push.changes.push(change(text(named)?)?);
                }
                None if self.is_past_changes => return Ok(true),
                None => {
                    self.is_past_changes = true;
                    if self.push.changes.is_empty() || !self.abilities.has("push-options") {
                        return Ok(true);
                    }
                }
            }
        }

        Ok(false)
    }
}

fn change(line: &str) -> Result<Change, Unreadable> {
    let mut parts = line.splitn(3, ' ');
    let (Some(old), Some(new), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Unreadable);
    };
    let is_id =
        |id: &str| matches!(id.len(), 40 | 64) && id.bytes().all(|digit| digit.is_ascii_hexdigit());
    let is_name = name.starts_with("refs/")
        && !name
            .chars()
            .any(|letter| letter.is_control() || letter == ' ');
    if !is_id(old) || !is_id(new) || !is_name {
        return Err(Unreadable);
    }

    let is_nothing = |id: &str| id.bytes().all(|digit| digit == b'0');
    let kind = match (is_nothing(old), is_nothing(new)) {
        (_, true) => ChangeKind::Delete,
        (true, false) => ChangeKind::Create,
        (false, false) => ChangeKind::Update,
    };

    Ok(Change {
        reference: reference(name)?,
        kind,
    })
}

fn reference(name: &str) -> Result<GitRef, Unreadable> {
    if !name.starts_with("refs/") || name.contains(' ') {
        return Err(Unreadable);
    }

    Ok(if let Some(branch) = name.strip_prefix("refs/heads/") {
        GitRef::Branch(branch.to_owned())
    } else if let Some(tag) = name.strip_prefix("refs/tags/") {
        GitRef::Tag(tag.to_owned())
    } else {
        GitRef::Other(name.to_owned())
    })
}

/// The branch or tag that Git LFS names. Git itself allows no longer one.
pub fn named(name: &str) -> Result<GitRef, Unreadable> {
    if name.len() > LONGEST_NAME {
        return Err(Unreadable);
    }

    reference(text(name.as_bytes())?)
}

fn name_of(reference: &GitRef) -> String {
    match reference {
        GitRef::Branch(branch) => format!("refs/heads/{branch}"),
        GitRef::Tag(tag) => format!("refs/tags/{tag}"),
        GitRef::Other(name) => name.clone(),
    }
}

fn add(packets: &mut Vec<u8>, line: &[u8]) {
    packets.extend_from_slice(format!("{:04x}", line.len() + LENGTH).as_bytes());
    packets.extend_from_slice(line);
}

/// Git prints `reason` for each branch. `None` if this Git reads no reasons.
pub fn refusal(push: &Push, abilities: &Abilities, reason: &str) -> Option<Vec<u8>> {
    if !abilities.has("report-status") && !abilities.has("report-status-v2") {
        return None;
    }

    let reason: Vec<&str> = reason.split_whitespace().collect();
    let reason = reason.join(" ");
    let mut report = Vec::new();
    add(&mut report, b"unpack ok\n");
    for change in &push.changes {
        let name = name_of(&change.reference);
        add(&mut report, format!("ng {name} {reason}\n").as_bytes());
    }

    report.extend_from_slice(b"0000");
    if !abilities.has("side-band") && !abilities.has("side-band-64k") {
        return Some(report);
    }

    let mut bands = Vec::new();
    for part in report.chunks(SMALLEST_BAND) {
        add(&mut bands, &[&[1], part].concat());
    }

    bands.extend_from_slice(b"0000");

    Some(bands)
}

/// Reads which branches the Git server did not take, as its answer passes by.
#[derive(Default)]
pub struct Report {
    in_bands: bool,
    unread: Vec<u8>,
    report: Vec<u8>,
    is_unreadable: bool,
}

const LONGEST_REPORT: usize = 16 * 1024 * 1024;

impl Report {
    pub fn new(abilities: &Abilities) -> Self {
        Self {
            in_bands: abilities.has("side-band") || abilities.has("side-band-64k"),
            ..Self::default()
        }
    }

    pub fn read(&mut self, bytes: &[u8]) {
        if self.is_unreadable || self.report.len() > LONGEST_REPORT {
            self.is_unreadable = true;

            return;
        }

        if !self.in_bands {
            self.report.extend_from_slice(bytes);

            return;
        }

        self.unread.extend_from_slice(bytes);
        let mut position = 0;
        loop {
            match next(&self.unread[position..]) {
                Ok(Some((line, length))) => {
                    if let Some([1, line @ ..]) = line {
                        self.report.extend_from_slice(line);
                    }

                    position += length;
                }
                Ok(None) => break,
                Err(Unreadable) => {
                    self.is_unreadable = true;
                    break;
                }
            }
        }

        self.unread.drain(..position);
    }

    /// `None` if there is no report, so that nobody knows.
    pub fn rejected(self) -> Option<Vec<GitRef>> {
        let mut rejected = Vec::new();
        let mut has_report = false;
        let mut position = 0;
        while let Ok(Some((Some(line), length))) = next(&self.report[position..]) {
            position += length;
            has_report |= line.starts_with(b"unpack ");
            let name = line
                .strip_prefix(b"ng ")
                .and_then(|line| line.split(|byte| *byte == b' ').next());
            rejected.extend(name.and_then(|name| reference(text(name).ok()?).ok()));
        }

        (has_report && !self.is_unreadable).then_some(rejected)
    }
}

/// What a request for `git-upload-pack` wants. `None` if it only lists branches.
pub fn is_clone(sent: &[u8]) -> Result<Option<bool>, Unreadable> {
    let mut wants = false;
    let mut has = false;
    let mut position = 0;
    while position < sent.len() {
        let (line, length) = next(&sent[position..])?.ok_or(Unreadable)?;
        position += length;
        let line = line.unwrap_or_default();
        wants |= line.starts_with(b"want");
        has |= line.starts_with(b"have ");
    }

    Ok(wants.then_some(!has))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const OLD: &str = "1111111111111111111111111111111111111111";
    const NEW: &str = "2222222222222222222222222222222222222222";
    const NONE: &str = "0000000000000000000000000000000000000000";

    fn packets(lines: &[&str]) -> Vec<u8> {
        let mut packets = Vec::new();
        for line in lines {
            if line.is_empty() {
                packets.extend_from_slice(b"0000");
            } else {
                add(&mut packets, line.as_bytes());
            }
        }

        packets
    }

    fn push(sent: &[u8]) -> (Push, Abilities) {
        let mut start = Start::default();
        assert_eq!(start.read(sent), Ok(true));

        (start.push, start.abilities)
    }

    fn is_unreadable(sent: &[u8]) -> bool {
        Start::default().read(sent) == Err(Unreadable)
    }

    #[test]
    fn a_push_names_every_change_and_option_before_its_pack() {
        let before_pack = packets(&[
            "shallow 3333333333333333333333333333333333333333",
            &format!("{NONE} {NEW} refs/heads/main\0report-status push-options"),
            &format!("{OLD} {NONE} refs/tags/v1"),
            &format!("{OLD} {NEW} refs/notes/commits"),
            "",
            "merge_request.create",
            "",
        ]);
        let mut start = Start::default();
        let (last, earlier) = before_pack.split_last().unwrap();
        for byte in earlier {
            assert_eq!(start.read(&[*byte]), Ok(false));
        }

        assert_eq!(
            start.read(&[&[*last], &b"PACK and more"[..]].concat()),
            Ok(true)
        );
        assert_eq!(start.sent, [&before_pack, &b"PACK and more"[..]].concat());
        let change = |reference, kind| Change { reference, kind };
        assert_eq!(
            start.push,
            Push {
                changes: vec![
                    change(GitRef::Branch("main".to_owned()), ChangeKind::Create),
                    change(GitRef::Tag("v1".to_owned()), ChangeKind::Delete),
                    change(
                        GitRef::Other("refs/notes/commits".to_owned()),
                        ChangeKind::Update
                    ),
                ],
                options: vec!["merge_request.create".to_owned()],
            }
        );
    }

    #[test]
    fn a_trial_of_a_large_push_has_no_change() {
        assert_eq!(push(b"0000").0, Push::default());
    }

    #[test]
    fn options_cannot_be_hidden() {
        for abilities in ["push-options=1", "a\tpush-options", "a\rpush-options\n"] {
            let line = format!("{OLD} {NEW} refs/heads/main\0{abilities}");
            let sent = packets(&[&line, "", "merge_request.create", ""]);
            assert_eq!(push(&sent).0.options, ["merge_request.create"]);
        }

        for hidden in [
            "report-status push-options\0x",
            "report-status\0 push-options",
        ] {
            let line = format!("{OLD} {NEW} refs/heads/main\0{hidden}");
            assert!(is_unreadable(&packets(&[&line, ""])));
        }
    }

    #[test]
    fn a_push_that_cannot_be_read_is_an_error() {
        for line in [
            "push-cert\0report-status".to_owned(),
            format!("{OLD} {NEW} HEAD"),
            format!("{OLD} {NEW} refs/heads/a\nb"),
            format!("{OLD} {NEW} refs/heads/a\u{202e}b"),
            format!("{OLD} {NEW} refs/heads/a\u{200b}b"),
            format!("{OLD} {NEW} refs/heads/a\u{a0}b"),
            format!("{OLD} {NEW} refs/heads/a\u{3164}"),
            format!("{OLD} {NEW} refs/heads/a\u{e0041}"),
            format!("{OLD} 22 refs/heads/main"),
            format!("{OLD} {NEW}"),
        ] {
            assert!(is_unreadable(&packets(&[&line, ""])), "{line:?}");
        }

        assert!(is_unreadable(b"+123"));
        assert!(is_unreadable(b"0003"));
        let twice = [
            &format!("{OLD} {NEW} refs/heads/a\0report-status") as &str,
            &format!("{OLD} {NEW} refs/heads/b\0x"),
            "",
        ];
        assert!(is_unreadable(&packets(&twice)));
        let option = format!("{OLD} {NEW} refs/heads/a\0push-options");
        assert!(is_unreadable(&packets(&[&option, "", "a\u{202e}b", ""])));
    }

    #[test]
    fn a_name_in_any_language_is_read() {
        for name in ["größe", "gro\u{308}\u{df}e", "日本語", "it's"] {
            let line = format!("{OLD} {NEW} refs/heads/{name}");
            let changes = push(&packets(&[&line, ""])).0.changes;
            assert_eq!(changes[0].reference, GitRef::Branch(name.to_owned()));
        }
    }

    #[test]
    fn a_refusal_is_read_as_a_report_that_rejects_every_change() {
        let branch = "long".repeat(300);
        for bands in ["", " side-band-64k"] {
            let sent = packets(&[
                &format!("{NONE} {NEW} refs/heads/{branch}\0report-status{bands}"),
                &format!("{NONE} {NEW} refs/tags/v2"),
                "",
            ]);
            let (push, abilities) = push(&sent);
            let answer = refusal(&push, &abilities, "Not\nallowed").unwrap();
            let mut report = Report::new(&abilities);
            for byte in answer {
                report.read(&[byte]);
            }

            assert_eq!(
                report.rejected(),
                Some(vec![
                    GitRef::Branch(branch.clone()),
                    GitRef::Tag("v2".to_owned())
                ])
            );
        }
    }

    #[test]
    fn a_git_that_reads_no_reasons_gets_none() {
        let line = format!("{NONE} {NEW} refs/heads/main\0ofs-delta");
        let (push, abilities) = push(&packets(&[&line, ""]));
        assert_eq!(refusal(&push, &abilities, "Not allowed"), None);
    }

    #[test]
    fn an_answer_without_a_report_says_nothing_of_the_branches() {
        let line = format!("{NONE} {NEW} refs/heads/main\0ofs-delta");
        let (_, abilities) = push(&packets(&[&line, ""]));
        assert_eq!(Report::new(&abilities).rejected(), None);
    }

    #[test]
    fn a_clone_has_nothing_yet() {
        let want = format!("want {NEW}\n");
        let have = format!("have {OLD}\n");
        let list = ["command=ls-refs\n", "peel\n", ""];
        assert_eq!(is_clone(&packets(&list)), Ok(None));
        assert_eq!(is_clone(&packets(&[&want, "", "done\n"])), Ok(Some(true)));
        assert_eq!(is_clone(&packets(&[&want, "", &have, ""])), Ok(Some(false)));
    }
}
