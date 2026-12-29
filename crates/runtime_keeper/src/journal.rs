use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};

use crate::{
    frame::{LENGTHS_BYTES, Lengths, encode_head, invalid},
    protocol::{Cause, Ended, EntryKind},
};

const FORMAT: u32 = 1;
const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Each time the journal is opened to write, its entries get a range of numbers
/// of their own. Numbers that went missing with the machine are never reused.
const NUMBERS_IN_A_RANGE: u64 = 1 << 32;
const CHECKSUM_BYTES: usize = 4;
const PREFIX_BYTES: usize = CHECKSUM_BYTES + LENGTHS_BYTES;
const WRITE_BUFFER_BYTES: usize = 1024 * 1024;

/// The first record of a segment file. It repeats what trimming earlier
/// segments would otherwise lose.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SegmentStart {
    format: u32,
    last_input: u64,
    running: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct EntryHead {
    number: u64,
    kind: EntryKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub number: u64,
    pub kind: EntryKind,
    pub body: Vec<u8>,
}

/// Where a recorded body can be read again, even after its segment is trimmed.
pub(crate) struct StoredBody {
    file: Arc<File>,
    offset: u64,
    length: usize,
}

impl StoredBody {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        let mut body = vec![0; self.length];
        self.file.read_exact_at(&mut body, self.offset)?;

        Ok(body)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Position {
    pub oldest_after: u64,
    pub last: u64,
    pub last_input: u64,
    /// The number the next entry gets.
    pub next: u64,
}

#[derive(Clone)]
pub(crate) struct Journal {
    folder: PathBuf,
    writer: Arc<Mutex<Writer>>,
    last: Arc<watch::Sender<u64>>,
    failure: Arc<watch::Sender<Option<String>>>,
}

struct Writer {
    folder: PathBuf,
    /// The segment being written. Segments of an earlier opening are only read.
    open: Option<OpenSegment>,
    firsts: VecDeque<u64>,
    next: u64,
    last: u64,
    last_input: u64,
    running: bool,
    takes_input: bool,
    failure: Option<String>,
}

struct OpenSegment {
    file: Arc<File>,
    length: u64,
}

impl Journal {
    pub fn exists(folder: &Path) -> bool {
        folder.join("journal").exists()
    }

    /// Opens the journal. If the last process has no end, [`Journal::lost`]
    /// gives the one to record before anything else.
    pub fn open(folder: &Path) -> io::Result<Self> {
        let folder = folder.join("journal");
        let writer = Writer::open(&folder)?;

        Ok(Self {
            folder,
            last: Arc::new(watch::channel(writer.last).0),
            failure: Arc::new(watch::channel(None).0),
            writer: Arc::new(Mutex::new(writer)),
        })
    }

    pub async fn lost(&self) -> Option<Record> {
        let writer = self.writer.lock().await;
        let ended = Ended {
            exit: None,
            cause: Cause::KeeperLost,
        };

        writer.running.then(|| Record {
            number: writer.next,
            kind: EntryKind::Ended(ended),
            body: Vec::new(),
        })
    }

    pub fn last(&self) -> watch::Receiver<u64> {
        self.last.subscribe()
    }

    /// Why the journal cannot be written, once that has happened.
    pub fn failure(&self) -> watch::Receiver<Option<String>> {
        self.failure.subscribe()
    }

    pub async fn position(&self) -> Position {
        let writer = self.writer.lock().await;

        Position {
            oldest_after: writer.firsts.front().map_or(writer.last, |first| first - 1),
            last: writer.last,
            last_input: writer.last_input,
            next: writer.next,
        }
    }

    /// Records entries together, and none of them counts if it fails. Once this
    /// returns they survive the end of this program. They may not survive the
    /// machine going down, because waiting for the disk each time would slow
    /// the process down to its speed. After a failure only an end is recorded.
    pub async fn append(&self, entries: Vec<(EntryKind, Vec<u8>)>) -> io::Result<()> {
        self.with_writer(move |writer| {
            writer.append_all(entries.iter().map(|(kind, body)| (kind, body.as_slice())))?;

            Ok(())
        })
        .await
    }

    /// Records a line for the process and hands over where it is stored, unless
    /// its number was used before or no process takes input. The hand-over happens
    /// even when the caller stops waiting.
    pub async fn append_input(
        &self,
        number: u64,
        line: Vec<u8>,
        recorded: impl FnOnce(StoredBody) + Send + 'static,
    ) -> io::Result<()> {
        self.with_writer(move |writer| {
            if number <= writer.last_input || !writer.takes_input {
                return Ok(());
            }

            let stored = writer.append(EntryKind::Input { number }, &line)?;
            recorded(stored);

            Ok(())
        })
        .await
    }

    /// Ignores every later line, so its number stays free.
    pub async fn close_input(&self) {
        self.writer.lock().await.takes_input = false;
    }

    pub async fn trim(&self, through: u64) -> io::Result<()> {
        self.with_writer(move |writer| writer.trim(through)).await
    }

    pub fn follow(&self, after: u64) -> Follower {
        Follower {
            folder: self.folder.clone(),
            segment: None,
            next: after + 1,
        }
    }

    async fn with_writer<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Writer) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let mut writer = self.writer.clone().lock_owned().await;
        let last = self.last.clone();
        let failure = self.failure.clone();

        tokio::task::spawn_blocking(move || {
            let result = work(&mut writer);
            last.send_if_modified(|last| std::mem::replace(last, writer.last) != writer.last);
            failure.send_if_modified(|failure| {
                std::mem::replace(failure, writer.failure.clone()) != writer.failure
            });

            result
        })
        .await?
    }
}

impl Writer {
    fn open(folder: &Path) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let found = segments(folder)?;
        let newest_name = found.last().map(|(first, _)| *first);
        let next = newest_name.map_or(1, |first| {
            (first / NUMBERS_IN_A_RANGE + 1) * NUMBERS_IN_A_RANGE
        });
        let firsts: VecDeque<u64> = found
            .into_iter()
            .filter(|(_, length)| *length > 0)
            .map(|(first, _)| first)
            .collect();
        let mut newest = None;
        for first in firsts.iter().rev() {
            newest = Scanned::read(folder, *first)?;
            if newest.is_some() {
                break;
            }
        }

        let newest = newest.unwrap_or(Scanned {
            last: 0,
            last_input: 0,
            running: newest_name.is_some(),
        });

        Ok(Self {
            folder: folder.to_owned(),
            open: None,
            firsts,
            next,
            last: newest.last,
            last_input: newest.last_input,
            running: newest.running,
            takes_input: false,
            failure: None,
        })
    }

    fn append(&mut self, kind: EntryKind, body: &[u8]) -> io::Result<StoredBody> {
        let mut stored = self.append_all([(&kind, body)])?;

        stored.pop().ok_or_else(|| invalid("nothing was recorded"))
    }

    fn append_all<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (&'a EntryKind, &'a [u8])>,
    ) -> io::Result<Vec<StoredBody>> {
        let entries: Vec<_> = entries.into_iter().collect();
        let only_an_end = matches!(entries.as_slice(), [(EntryKind::Ended(_), _)]);
        if let Some(failure) = &self.failure
            && !only_an_end
        {
            return Err(io::Error::other(failure.clone()));
        }

        let result = self.try_append_all(&entries);
        if let Err(error) = &result {
            self.failure = Some(error.to_string());
            if let Some(open) = &self.open {
                let _ = open.file.set_len(open.length);
            }

            if !self.running {
                let _ = fs::remove_file(segment_path(&self.folder, self.next));
            }
        }

        result
    }

    fn try_append_all(&mut self, entries: &[(&EntryKind, &[u8])]) -> io::Result<Vec<StoredBody>> {
        let (file, mut length) = self.segment_with_room()?;
        let mut output = BufWriter::with_capacity(WRITE_BUFFER_BYTES, &*file);
        let mut stored = Vec::with_capacity(entries.len());
        let mut number = self.next;
        let written = entries.iter().try_for_each(|(kind, body)| {
            let head = EntryHead {
                number,
                kind: (*kind).clone(),
            };
            let head_length = write_record(&mut output, &head, body)?;
            stored.push(StoredBody {
                file: file.clone(),
                offset: length + head_length,
                length: body.len(),
            });
            length += head_length + body.len() as u64;
            number += 1;

            Ok(())
        });
        let written = written.and_then(|()| output.flush());
        let (_, _unwritten) = output.into_parts();
        written?;

        self.open = Some(OpenSegment { file, length });
        self.next = number;
        self.last = number - 1;
        for (kind, _) in entries {
            match kind {
                EntryKind::Started => {
                    self.running = true;
                    self.takes_input = true;
                }
                EntryKind::Ended(_) => self.running = false,
                EntryKind::Input { number } => self.last_input = *number,
                EntryKind::Output { .. } | EntryKind::Paused | EntryKind::Resumed => {}
            }
        }

        Ok(stored)
    }

    fn segment_with_room(&mut self) -> io::Result<(Arc<File>, u64)> {
        if let Some(open) = &self.open
            && open.length < SEGMENT_BYTES
        {
            return Ok((open.file.clone(), open.length));
        }

        let first_of_this_opening = self.open.is_none();
        let start = SegmentStart {
            format: FORMAT,
            last_input: self.last_input,
            running: self.running || first_of_this_opening,
        };
        let (file, length) = create_segment(&self.folder, self.next, &start)?;
        if first_of_this_opening {
            let kept = keep_through_power_loss(&self.folder, &file);
            if kept.is_err() {
                let _ = fs::remove_file(segment_path(&self.folder, self.next));
            }

            kept?;
            remove_older_names(&self.folder, self.next)?;
        }

        let file = Arc::new(file);
        self.firsts.push_back(self.next);
        self.open = Some(OpenSegment {
            file: file.clone(),
            length,
        });

        Ok((file, length))
    }

    /// The first segment of a range is emptied but keeps its name, because that
    /// name is on disk and keeps the range from being used again.
    fn trim(&mut self, through: u64) -> io::Result<()> {
        while let Some(next_first) = self.firsts.get(1)
            && next_first - 1 <= through
        {
            let first = self.firsts[0];
            if first % NUMBERS_IN_A_RANGE <= 1 {
                empty_segment(&self.folder, first)?;
            } else {
                fs::remove_file(segment_path(&self.folder, first))?;
            }

            self.firsts.pop_front();
        }

        Ok(())
    }
}

/// Reads entries in order from wherever it starts.
pub(crate) struct Follower {
    folder: PathBuf,
    segment: Option<(u64, File)>,
    next: u64,
}

impl Follower {
    pub fn next(&self) -> u64 {
        self.next
    }

    /// Reads up to and including entry `through`, stopping early once it has
    /// about `enough` bytes. Every entry up to `through` must be recorded.
    pub fn read(&mut self, through: u64, enough: usize) -> io::Result<Vec<Record>> {
        let mut records = Vec::new();
        let mut size = 0;
        while self.next <= through && size < enough {
            let record = self.read_next()?;
            size += record.body.len() + PREFIX_BYTES;
            records.push(record);
        }

        Ok(records)
    }

    /// A segment that was damaged when the machine went down is read as far as
    /// it goes.
    fn read_next(&mut self) -> io::Result<Record> {
        loop {
            let (first, segment) = match self.segment.take() {
                Some(segment) => segment,
                None => self.open_holding_next()?,
            };
            let Some((head, body)) = read_record::<EntryHead>(&segment)? else {
                self.segment = Some(self.open_after(first)?);
                continue;
            };
            self.segment = Some((first, segment));
            if head.number < self.next {
                continue;
            }

            self.next = head.number + 1;

            return Ok(Record {
                number: head.number,
                kind: head.kind,
                body,
            });
        }
    }

    fn open_holding_next(&self) -> io::Result<(u64, File)> {
        let mut firsts = segments(&self.folder)?.into_iter().map(|(first, _)| first);

        match firsts.rfind(|first| *first <= self.next) {
            Some(first) => self.open_segment(first),
            None => self.open_after(self.next),
        }
    }

    fn open_after(&self, first: u64) -> io::Result<(u64, File)> {
        let mut firsts = segments(&self.folder)?.into_iter().map(|(first, _)| first);
        let next = firsts
            .find(|other| *other > first)
            .ok_or_else(|| invalid("the journal ends too early"))?;

        self.open_segment(next)
    }

    fn open_segment(&self, first: u64) -> io::Result<(u64, File)> {
        let file = File::open(segment_path(&self.folder, first))?;
        read_record::<SegmentStart>(&file)?;

        Ok((first, file))
    }
}

/// What holds after the last entry of a segment that can be read.
struct Scanned {
    last: u64,
    last_input: u64,
    running: bool,
}

impl Scanned {
    /// Nothing when the segment has no start.
    fn read(folder: &Path, first: u64) -> io::Result<Option<Self>> {
        let file = File::open(segment_path(folder, first))?;
        let Some((start, _)) = read_record::<SegmentStart>(&file)? else {
            return Ok(None);
        };
        if start.format > FORMAT {
            return Err(invalid("the journal was written by a newer keeper"));
        }

        let mut scanned = Self {
            last: first - 1,
            last_input: start.last_input,
            running: start.running,
        };
        while let Some((head, _)) = read_record::<EntryHead>(&file)? {
            scanned.last = head.number;
            match head.kind {
                EntryKind::Started => scanned.running = true,
                EntryKind::Ended(_) => scanned.running = false,
                EntryKind::Input { number } => scanned.last_input = number,
                EntryKind::Output { .. } | EntryKind::Paused | EntryKind::Resumed => {}
            }
        }

        Ok(Some(scanned))
    }
}

fn segment_path(folder: &Path, first: u64) -> PathBuf {
    folder.join(format!("{first:020}.log"))
}

/// The first number and the length of every segment file, in order.
fn segments(folder: &Path) -> io::Result<Vec<(u64, u64)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let first = path
            .file_stem()
            .and_then(|stem| stem.to_str()?.parse::<u64>().ok());
        if path.extension() == Some(OsStr::new("log"))
            && let Some(first) = first
        {
            found.push((first, entry.metadata()?.len()));
        }
    }

    found.sort_unstable();

    Ok(found)
}

/// Whoever has the segment open keeps its contents.
fn empty_segment(folder: &Path, first: u64) -> io::Result<()> {
    let empty = folder.join("empty");
    File::create(&empty)?;

    fs::rename(empty, segment_path(folder, first))
}

fn keep_through_power_loss(journal: &Path, segment: &File) -> io::Result<()> {
    segment.sync_all()?;
    for folder in journal.ancestors().take(2) {
        File::open(folder)?.sync_all()?;
    }

    Ok(())
}

fn remove_older_names(folder: &Path, newest: u64) -> io::Result<()> {
    for (first, length) in segments(folder)? {
        if length == 0 && first < newest {
            fs::remove_file(segment_path(folder, first))?;
        }
    }

    Ok(())
}

fn create_segment(folder: &Path, first: u64, start: &SegmentStart) -> io::Result<(File, u64)> {
    let path = segment_path(folder, first);
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let created = write_record(&mut file, start, &[]);
    if created.is_err() {
        let _ = fs::remove_file(path);
    }

    Ok((file, created?))
}

/// Returns how many bytes come before the body.
fn write_record(output: &mut impl Write, head: &impl Serialize, body: &[u8]) -> io::Result<u64> {
    let head = encode_head(head, body.len())?;
    let mut checksum = crc32fast::Hasher::new();
    checksum.update(&head);
    checksum.update(body);
    output.write_all(&checksum.finalize().to_le_bytes())?;
    output.write_all(&head)?;
    output.write_all(body)?;

    Ok((CHECKSUM_BYTES + head.len()) as u64)
}

/// The next record, or nothing when no complete one follows.
fn read_record<H: for<'de> Deserialize<'de>>(mut file: &File) -> io::Result<Option<(H, Vec<u8>)>> {
    let position = file.stream_position()?;
    let left = file.metadata()?.len().saturating_sub(position);
    if left < PREFIX_BYTES as u64 {
        return Ok(None);
    }

    let mut checksum = [0; CHECKSUM_BYTES];
    file.read_exact(&mut checksum)?;
    let mut lengths = [0; LENGTHS_BYTES];
    file.read_exact(&mut lengths)?;
    let Ok(parsed) = Lengths::parse(lengths) else {
        return Ok(None);
    };
    if left < (PREFIX_BYTES + parsed.total()) as u64 {
        return Ok(None);
    }

    let mut head = vec![0; parsed.head];
    file.read_exact(&mut head)?;
    let mut body = vec![0; parsed.body];
    file.read_exact(&mut body)?;
    let mut actual = crc32fast::Hasher::new();
    actual.update(&lengths);
    actual.update(&head);
    actual.update(&body);
    if actual.finalize().to_le_bytes() != checksum {
        return Ok(None);
    }

    Ok(Some((serde_json::from_slice(&head)?, body)))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    struct Fixture {
        folder: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                folder: TempDir::new().unwrap(),
            }
        }

        async fn open(&self) -> Journal {
            let journal = Journal::open(self.folder.path()).unwrap();
            if let Some(lost) = journal.lost().await {
                journal.append(vec![(lost.kind, lost.body)]).await.unwrap();
            }

            journal
        }

        fn segments(&self) -> Vec<(u64, u64)> {
            segments(&self.folder.path().join("journal")).unwrap()
        }

        /// Cuts a segment, as a machine going down can.
        fn cut(&self, first: u64, length: u64) {
            let path = segment_path(&self.folder.path().join("journal"), first);
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_len(length).unwrap();
        }

        /// The length of a segment that has a start and no entries.
        fn length_of_a_start(&self) -> u64 {
            let mut bytes = Vec::new();
            let start = SegmentStart {
                format: FORMAT,
                last_input: 0,
                running: true,
            };
            write_record(&mut bytes, &start, &[]).unwrap()
        }
    }

    async fn all(journal: &Journal) -> Vec<Record> {
        let position = journal.position().await;
        let mut follower = journal.follow(position.oldest_after);

        follower.read(position.last, usize::MAX).unwrap()
    }

    fn bodies(records: &[Record]) -> Vec<&[u8]> {
        records
            .iter()
            .filter(|record| matches!(record.kind, EntryKind::Output { .. }))
            .map(|record| &*record.body)
            .collect()
    }

    fn started() -> (EntryKind, Vec<u8>) {
        (EntryKind::Started, Vec::new())
    }

    fn output(line: &[u8]) -> (EntryKind, Vec<u8>) {
        (EntryKind::Output { complete: true }, line.to_vec())
    }

    fn is_loss(record: &Record) -> bool {
        matches!(&record.kind, EntryKind::Ended(ended) if ended.cause == Cause::KeeperLost)
    }

    /// Three segments: a start with a line that fills it, another such line,
    /// and a short line.
    async fn three_segments(fixture: &Fixture) -> u64 {
        let full = vec![b'x'; SEGMENT_BYTES as usize];
        let journal = fixture.open().await;
        journal
            .append(vec![started(), output(&full)])
            .await
            .unwrap();
        journal.append(vec![output(&full)]).await.unwrap();
        journal.append(vec![output(b"short")]).await.unwrap();
        assert_eq!(fixture.segments().len(), 3);

        journal.position().await.last
    }

    #[tokio::test]
    async fn a_half_written_last_entry_is_dropped_and_its_number_never_used_again() {
        let fixture = Fixture::new();
        let journal = fixture.open().await;
        let entries = vec![started(), output(b"whole"), output(b"torn")];
        journal.append(entries).await.unwrap();
        let seen = journal.position().await.last;
        fixture.cut(1, fixture.segments()[0].1 - 1);

        let journal = fixture.open().await;

        let records = all(&journal).await;
        assert_eq!(bodies(&records), [b"whole"]);
        assert!(is_loss(&records[2]));
        assert!(records[2].number > seen);
        let last = records[2].number;
        assert_eq!(journal.follow(seen).read(last, 1).unwrap(), records[2..]);
    }

    #[tokio::test]
    async fn work_after_a_loss_in_the_middle_is_still_there_the_next_time() {
        let fixture = Fixture::new();
        three_segments(&fixture).await;
        fixture.cut(1, fixture.length_of_a_start() + 10);
        let journal = fixture.open().await;
        let later = vec![started(), output(b"later")];
        journal.append(later).await.unwrap();

        let records = all(&fixture.open().await).await;

        assert_eq!(bodies(&records)[1..], [b"short".as_slice(), b"later"]);
        assert_eq!(records.iter().filter(|record| is_loss(record)).count(), 2);
        assert!(records.is_sorted_by_key(|record| record.number));
    }

    #[tokio::test]
    async fn a_new_segment_without_entries_does_not_stop_a_reader() {
        let fixture = Fixture::new();
        three_segments(&fixture).await;
        let (newest, _) = fixture.segments()[2];
        fixture.cut(newest, fixture.length_of_a_start());

        let records = all(&fixture.open().await).await;

        assert_eq!(bodies(&records).len(), 2);
        assert!(is_loss(records.last().unwrap()));
    }

    #[tokio::test]
    async fn numbers_are_not_reused_when_only_trimmed_segments_reached_the_disk() {
        let fixture = Fixture::new();
        let seen = three_segments(&fixture).await;
        let journal = fixture.open().await;
        journal.append(vec![started()]).await.unwrap();
        journal.trim(seen).await.unwrap();
        let unsynced = fixture.segments();
        let (range, _) = unsynced[unsynced.len() - 1];
        fixture.cut(range, 0);

        let records = all(&fixture.open().await).await;

        assert!(is_loss(records.last().unwrap()));
        assert!(records.last().unwrap().number > range);
    }

    #[tokio::test]
    async fn a_line_still_waiting_for_the_process_survives_trimming() {
        let fixture = Fixture::new();
        let journal = fixture.open().await;
        let (send, recorded) = tokio::sync::oneshot::channel();
        journal.append(vec![started()]).await.unwrap();
        let waiting = journal.append_input(1, b"waiting".to_vec(), move |line| {
            let _ = send.send(line);
        });
        waiting.await.unwrap();
        let full = vec![b'x'; SEGMENT_BYTES as usize];
        journal.append(vec![output(&full)]).await.unwrap();
        journal.append(vec![output(b"next")]).await.unwrap();

        journal.trim(3).await.unwrap();

        assert_eq!(fixture.segments()[0], (1, 0));
        assert_eq!(recorded.await.unwrap().read().unwrap(), b"waiting");
    }

    #[tokio::test]
    async fn a_start_that_could_not_be_recorded_leaves_no_loss_behind() {
        let fixture = Fixture::new();
        let journal = fixture.open().await;
        let too_long = vec![0; crate::frame::MAX_LINE_BYTES + 1];
        let unrecorded = journal.append(vec![(EntryKind::Started, too_long)]).await;
        assert!(unrecorded.is_err());

        assert!(all(&fixture.open().await).await.is_empty());
    }

    #[tokio::test]
    async fn a_clean_end_is_not_reported_as_a_loss() {
        let fixture = Fixture::new();
        let ended = EntryKind::Ended(Ended {
            exit: None,
            cause: Cause::Itself,
        });
        let entries = vec![started(), (ended, Vec::new())];
        fixture.open().await.append(entries).await.unwrap();

        let records = all(&fixture.open().await).await;

        assert_eq!(records.len(), 2);
    }

    #[tokio::test]
    async fn a_failure_is_known_even_when_nobody_waits_for_the_write() {
        let fixture = Fixture::new();
        let journal = fixture.open().await;
        journal.append(vec![started()]).await.unwrap();
        let too_long = vec![0; crate::frame::MAX_LINE_BYTES + 1];
        let mut failure = journal.failure();

        let appending = journal.append_input(1, too_long, |_| {});
        let _ = tokio::time::timeout(std::time::Duration::ZERO, appending).await;

        failure.wait_for(Option::is_some).await.unwrap();
    }
}
