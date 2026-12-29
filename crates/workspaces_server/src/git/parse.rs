use std::ops::Range;

use workspaces_protocol::git::{
    ChangedFile, FileChange, FileDiff, Hunk, Line, LineKind, Repository,
};

/// Reads `git status --porcelain=v2 --branch -z`. The numbers of lines are left
/// out.
pub fn status(fields: &[String]) -> Repository {
    let mut repository = Repository::default();
    let mut fields = fields.iter();
    while let Some(field) = fields.next() {
        let Some((kind, rest)) = field.split_once(' ') else {
            continue;
        };
        match kind {
            "#" => read_branch(&mut repository, rest),
            "1" => {
                if let Some(path) = rest.splitn(8, ' ').nth(7) {
                    add_change(&mut repository, rest, path, None);
                }
            }
            "2" => {
                let old_path = fields.next();
                if let Some(path) = rest.splitn(9, ' ').nth(8) {
                    add_change(&mut repository, rest, path, old_path);
                }
            }
            "u" => {
                if let Some(path) = rest.splitn(10, ' ').nth(9) {
                    let file = changed(path, None, FileChange::Conflicted);
                    repository.unstaged.push(file);
                }
            }
            "?" => {
                let file = changed(rest, None, FileChange::Added);
                repository.unstaged.push(file);
            }
            _ => {}
        }
    }

    repository
}

fn read_branch(repository: &mut Repository, header: &str) {
    match header.split_once(' ') {
        Some(("branch.head", "(detached)")) => {}
        Some(("branch.head", name)) => repository.branch = Some(name.to_owned()),
        Some(("branch.upstream", name)) => repository.upstream = Some(name.to_owned()),
        Some(("branch.ab", counts)) => {
            let mut counts = counts
                .split(' ')
                .map(|count| count.trim_start_matches(['+', '-']).parse().unwrap_or(0));
            repository.ahead = counts.next().unwrap_or(0);
            repository.behind = counts.next().unwrap_or(0);
        }
        _ => {}
    }
}

fn add_change(repository: &mut Repository, entry: &str, path: &str, old_path: Option<&String>) {
    let mut sides = entry.chars();
    let staged = sides.next().and_then(file_change);
    let unstaged = sides.next().and_then(file_change);
    let sides = [
        (staged, &mut repository.staged),
        (unstaged, &mut repository.unstaged),
    ];
    for (change, files) in sides {
        if let Some(change) = change {
            let is_renamed = change == FileChange::Renamed;
            let old_path = old_path.filter(|_| is_renamed).cloned();
            files.push(changed(path, old_path, change));
        }
    }
}

fn file_change(letter: char) -> Option<FileChange> {
    match letter {
        'M' | 'T' => Some(FileChange::Changed),
        'A' | 'C' => Some(FileChange::Added),
        'D' => Some(FileChange::Deleted),
        'R' => Some(FileChange::Renamed),
        _ => None,
    }
}

fn changed(path: &str, old_path: Option<String>, change: FileChange) -> ChangedFile {
    ChangedFile {
        path: path.to_owned(),
        old_path,
        change,
        added: None,
        removed: None,
    }
}

/// Puts the numbers of `git diff --numstat -z` into the files.
pub fn count_lines(files: &mut [ChangedFile], numbers: &[String]) {
    let mut numbers = numbers.iter();
    while let Some(entry) = numbers.next() {
        let mut parts = entry.splitn(3, '\t');
        let added = parts.next().and_then(|count| count.parse().ok());
        let removed = parts.next().and_then(|count| count.parse().ok());
        let path = match parts.next() {
            Some("") => {
                numbers.next();
                numbers.next().map(String::as_str)
            }
            path => path,
        };
        let file = files
            .iter_mut()
            .find(|file| Some(file.path.as_str()) == path);
        if let Some(file) = file {
            file.added = added;
            file.removed = removed;
        }
    }
}

/// A file of a diff, with the bytes that Git wrote for it.
pub struct Patch {
    pub diff: FileDiff,
    /// Everything before the first hunk.
    pub header: Range<usize>,
    pub hunks: Vec<Range<usize>>,
}

/// Reads what `git diff` or `git show` prints.
pub fn patches(bytes: &[u8]) -> Vec<Patch> {
    let mut reader = Reader {
        bytes,
        at: 0,
        patches: Vec::new(),
    };
    while let Some(line) = reader.line() {
        let text = String::from_utf8_lossy(&bytes[line.clone()]);
        if let Some(names) = text.strip_prefix("diff --git ") {
            reader.patches.push(Patch {
                diff: FileDiff {
                    path: name_in_both(names),
                    old_path: None,
                    hunks: Vec::new(),
                    is_cut: false,
                    is_binary: false,
                },
                header: line.start..reader.at,
                hunks: Vec::new(),
            });
        } else if let Some(hunk) = hunk_header(&text) {
            reader.hunk(line.start, hunk);
        } else {
            reader.header_line(&text);
        }
    }

    reader.patches
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    patches: Vec<Patch>,
}

impl Reader<'_> {
    /// Where the next line is, without its end.
    fn line(&mut self) -> Option<Range<usize>> {
        let rest = &self.bytes[self.at..];
        if rest.is_empty() {
            return None;
        }

        let start = self.at;
        let end = rest.iter().position(|byte| *byte == b'\n');
        self.at = start + end.map_or(rest.len(), |end| end + 1);
        Some(start..start + end.unwrap_or(rest.len()))
    }

    fn header_line(&mut self, text: &str) {
        let end = self.at;
        let Some(patch) = self.patches.last_mut() else {
            return;
        };
        if !patch.hunks.is_empty() {
            return;
        }

        patch.header.end = end;
        let diff = &mut patch.diff;
        if let Some(path) = text.strip_prefix("rename from ") {
            diff.old_path = Some(unquote(path));
        } else if let Some(path) = text.strip_prefix("rename to ") {
            diff.path = unquote(path);
        } else if let Some(path) = text.strip_prefix("+++ ").and_then(name_of_side) {
            diff.path = path;
        } else if let Some(path) = text.strip_prefix("--- ").and_then(name_of_side) {
            diff.path = path;
        } else if text.starts_with("Binary files ") {
            diff.is_binary = true;
        }
    }

    fn hunk(&mut self, start: usize, mut hunk: Hunk) {
        let mut old_left = hunk.old_lines;
        let mut new_left = hunk.new_lines;
        while old_left > 0 || new_left > 0 {
            let Some(line) = self.line() else {
                break;
            };
            let content = &self.bytes[line];
            let kind = match content.first() {
                Some(b'+') => LineKind::Added,
                Some(b'-') => LineKind::Removed,
                Some(b'\\') => {
                    end_file(&mut hunk);
                    continue;
                }
                _ => LineKind::Same,
            };
            if kind != LineKind::Added {
                old_left = old_left.saturating_sub(1);
            }

            if kind != LineKind::Removed {
                new_left = new_left.saturating_sub(1);
            }

            let text = String::from_utf8_lossy(content.get(1..).unwrap_or_default());
            hunk.lines.push(Line {
                kind,
                text: text.into_owned(),
                ends_file: false,
            });
        }

        if self.bytes[self.at..].starts_with(b"\\") {
            self.line();
            end_file(&mut hunk);
        }

        let end = self.at;
        if let Some(patch) = self.patches.last_mut() {
            patch.hunks.push(start..end);
            patch.diff.hunks.push(hunk);
        }
    }
}

fn end_file(hunk: &mut Hunk) {
    if let Some(line) = hunk.lines.last_mut() {
        line.ends_file = true;
    }
}

/// Reads `@@ -11,5 +11,13 @@`.
fn hunk_header(text: &str) -> Option<Hunk> {
    let (ranges, _) = text.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let (old_start, old_lines) = line_range(old)?;
    let (new_start, new_lines) = line_range(new)?;
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

fn line_range(text: &str) -> Option<(u32, u32)> {
    let (start, lines) = text.split_once(',').unwrap_or((text, "1"));
    Some((start.parse().ok()?, lines.parse().ok()?))
}

/// The name in `a/name b/name`, for a file that has no other line with it.
fn name_in_both(names: &str) -> String {
    let half = names.len().saturating_sub(1) / 2;
    let first = names.get(..half).unwrap_or(names);
    name_of_side(first).unwrap_or_default()
}

/// `None` for the side on which there is no file.
fn name_of_side(name: &str) -> Option<String> {
    let name = unquote(name.trim_end_matches('\t'));
    if name == "/dev/null" {
        return None;
    }

    let short = name.strip_prefix("a/").or_else(|| name.strip_prefix("b/"));
    Some(short.unwrap_or(&name).to_owned())
}

/// Undoes how Git writes a name with a quote, a backslash or a control character.
fn unquote(name: &str) -> String {
    let quoted = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'));
    let Some(quoted) = quoted else {
        return name.to_owned();
    };
    let mut bytes = Vec::new();
    let mut rest = quoted.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }

        let Some(escaped) = rest.next() else {
            break;
        };
        bytes.push(match escaped {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'3' => {
                let digits = [
                    escaped,
                    rest.next().unwrap_or(b'0'),
                    rest.next().unwrap_or(b'0'),
                ];
                digits.iter().fold(0, |byte: u8, digit| {
                    byte.wrapping_mul(8).wrapping_add(digit & 7)
                })
            }
            other => other,
        });
    }

    String::from_utf8_lossy(&bytes).into_owned()
}
