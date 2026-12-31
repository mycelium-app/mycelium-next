//! Writes to the ledger's file one after another, away from the tasks that
//! answer other machines.

use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use rusqlite::Connection;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::spawn_blocking,
    time::Instant,
};

type Work = Box<dyn FnOnce(&mut Connection) -> io::Result<()> + Send>;
type Done = Box<dyn FnOnce(io::Result<()>) + Send>;

struct Job {
    work: Work,
    /// Told once the work has reached the disk, or never will.
    done: Done,
    /// Whether the file is of no more use if this fails.
    is_needed: bool,
}

/// What the writer is doing.
#[derive(Clone, Default)]
pub struct Writes {
    /// When the write began that has not ended yet.
    pub waiting_since: Option<Instant>,
    /// Why nothing is written any more.
    pub failure: Option<Arc<str>>,
}

/// Does what it is given in that order. After a failure of needed work it
/// refuses everything, so that the log never has a hole.
#[derive(Clone)]
pub struct Writer {
    jobs: mpsc::UnboundedSender<Job>,
    writes: watch::Receiver<Writes>,
    #[cfg(test)]
    pub disk: Arc<slow::Disk>,
}

/// Closes the file, then lets go of what shows that it is in use.
struct Open<InUse> {
    database: Connection,
    _in_use: InUse,
}

fn has_ended() -> io::Error {
    io::Error::other("the ledger is closed")
}

impl Writer {
    /// Drops `in_use` after the last write, once the file is closed.
    pub fn start(database: Connection, in_use: impl Send + 'static) -> Self {
        let (jobs, waiting) = mpsc::unbounded_channel();
        #[cfg(test)]
        let disk = Arc::<slow::Disk>::default();
        let (telling, writes) = watch::channel(Writes::default());
        let open = Open {
            database,
            _in_use: in_use,
        };
        tokio::spawn(write_in_order(
            open,
            waiting,
            telling,
            #[cfg(test)]
            disk.clone(),
        ));
        Self {
            jobs,
            writes,
            #[cfg(test)]
            disk,
        }
    }

    pub fn writes(&self) -> watch::Receiver<Writes> {
        self.writes.clone()
    }

    /// Returns at once.
    pub fn begin(
        &self,
        work: impl FnOnce(&mut Connection) -> io::Result<()> + Send + 'static,
        done: impl FnOnce(io::Result<()>) + Send + 'static,
    ) {
        self.give(Job {
            work: Box::new(work),
            done: Box::new(done),
            is_needed: true,
        });
    }

    /// Returns once it has reached the disk.
    pub async fn write(
        &self,
        work: impl FnOnce(&mut Connection) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        self.wait_for(work, true).await
    }

    /// As [`Writer::write`], for work that may fail and be tried again.
    pub async fn attempt(
        &self,
        work: impl FnOnce(&mut Connection) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        self.wait_for(work, false).await
    }

    async fn wait_for(
        &self,
        work: impl FnOnce(&mut Connection) -> io::Result<()> + Send + 'static,
        is_needed: bool,
    ) -> io::Result<()> {
        let (sender, written) = oneshot::channel();
        self.give(Job {
            work: Box::new(work),
            done: Box::new(move |result| {
                let _ = sender.send(result);
            }),
            is_needed,
        });
        written.await.unwrap_or_else(|_| Err(has_ended()))
    }

    fn give(&self, job: Job) {
        if let Err(refused) = self.jobs.send(job) {
            (refused.0.done)(Err(has_ended()));
        }
    }
}

async fn write_in_order(
    mut open: Open<impl Send + 'static>,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    telling: watch::Sender<Writes>,
    #[cfg(test)] disk: Arc<slow::Disk>,
) {
    while let Some(job) = jobs.recv().await {
        let failure = telling.borrow().failure.clone();
        if let Some(first) = failure {
            let error = format!("an earlier write to the ledger failed: {first}");
            (job.done)(Err(io::Error::other(error)));
            continue;
        }

        telling.send_modify(|writes| writes.waiting_since = Some(Instant::now()));
        #[cfg(test)]
        disk.wait().await;

        let work = job.work;
        let worked = spawn_blocking(move || {
            let worked = catch_unwind(AssertUnwindSafe(|| work(&mut open.database)));
            let result = worked.unwrap_or_else(|_| Err(io::Error::other("the write panicked")));
            (open, result)
        });
        let Ok((back, result)) = worked.await else {
            return (job.done)(Err(has_ended()));
        };
        open = back;
        let failure = result.as_ref().err().filter(|_| job.is_needed);
        let failure = failure.map(|error| Arc::from(error.to_string()));
        if let Some(error) = &failure {
            eprintln!("The ledger could not be written, so this machine stops voting: {error}");
        }

        telling.send_replace(Writes {
            waiting_since: None,
            failure,
        });
        (job.done)(result);
    }

    let _ = spawn_blocking(move || drop(open)).await;
}

#[cfg(test)]
pub mod slow {
    use std::{sync::Mutex, time::Duration};

    use tokio::{sync::watch, time::sleep};

    /// Holds up every write before it reaches the file.
    #[derive(Default)]
    pub struct Disk {
        each: Mutex<Duration>,
        stands_still: watch::Sender<bool>,
    }

    impl Disk {
        pub fn takes(&self, each: Duration) {
            *self.each.lock().unwrap() = each;
        }

        pub fn stands_still(&self, stands_still: bool) {
            self.stands_still.send_replace(stands_still);
        }

        pub async fn wait(&self) {
            let each = *self.each.lock().unwrap();
            if !each.is_zero() {
                sleep(each).await;
            }

            let mut stands_still = self.stands_still.subscribe();
            let _ = stands_still.wait_for(|stands_still| !stands_still).await;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn run(sql: &'static str) -> impl FnOnce(&mut Connection) -> io::Result<()> + Send {
        move |database| database.execute_batch(sql).map_err(io::Error::other)
    }

    fn count(database: &mut Connection) -> i64 {
        let count = "SELECT COUNT(*) FROM entry";
        database.query_row(count, [], |row| row.get(0)).unwrap()
    }

    #[tokio::test]
    async fn work_that_was_only_begun_is_done_before_what_follows() {
        let writer = Writer::start(Connection::open_in_memory().unwrap(), ());
        writer.begin(run("CREATE TABLE entry (id INTEGER)"), |_| {});
        writer.begin(run("INSERT INTO entry VALUES (1)"), |_| {});

        let counted = writer.write(|database| {
            assert_eq!(count(database), 1);
            Ok(())
        });
        counted.await.unwrap();
    }

    #[tokio::test]
    async fn nothing_is_written_after_a_write_that_failed() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("entries.db");
        let writer = Writer::start(Connection::open(&path).unwrap(), ());
        let created = writer.write(run("CREATE TABLE entry (id INTEGER)"));
        created.await.unwrap();
        writer.attempt(run("no SQL")).await.unwrap_err();
        let still_works = writer.write(run("INSERT INTO entry VALUES (1)"));
        still_works.await.unwrap();

        writer.begin(run("no SQL"), |result| assert!(result.is_err()));
        for _ in 0..2 {
            let refused = writer.write(run("INSERT INTO entry VALUES (2)"));
            let refused = refused.await.unwrap_err().to_string();
            assert!(refused.contains("syntax error"), "{refused}");
        }

        assert_eq!(count(&mut Connection::open(&path).unwrap()), 1);
    }

    #[tokio::test]
    async fn everything_behind_a_write_that_panicked_is_told_so() {
        let writer = Writer::start(Connection::open_in_memory().unwrap(), ());
        let (sender, mut told) = mpsc::unbounded_channel();
        let behind = sender.clone();
        writer.begin(
            |_| panic!("a test"),
            move |result| sender.send(result.is_err()).unwrap(),
        );
        writer.begin(run("SELECT 1"), move |result| {
            behind.send(result.is_err()).unwrap()
        });
        assert_eq!(told.recv().await, Some(true));
        assert_eq!(told.recv().await, Some(true));

        writer.write(run("SELECT 1")).await.unwrap_err();
    }

    #[tokio::test(start_paused = true)]
    async fn the_file_stays_in_use_until_everything_begun_is_written() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("entries.db");
        let (in_use, closed) = oneshot::channel::<()>();
        let writer = Writer::start(Connection::open(&path).unwrap(), in_use);
        let created = writer.write(run("CREATE TABLE entry (id INTEGER)"));
        created.await.unwrap();
        writer.disk.takes(std::time::Duration::from_secs(3));
        for _ in 0..3 {
            writer.begin(run("INSERT INTO entry VALUES (1)"), |_| {});
        }

        drop(writer);
        assert_eq!(count(&mut Connection::open(&path).unwrap()), 0);
        closed.await.unwrap_err();

        assert_eq!(count(&mut Connection::open(&path).unwrap()), 3);
    }
}
