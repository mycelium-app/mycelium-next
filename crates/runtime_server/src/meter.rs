use std::{
    io::{self, Read},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};

use runtime_protocol::command::ProgressAmount;
use tokio::io::AsyncWrite;

pub const LOOKED_AT_EVERY: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Counts {
    done: AtomicU64,
    total: AtomicU64,
    /// Transfers of which nobody knows how long they are.
    unknown: AtomicUsize,
}

/// Counts the bytes of one or more transfers.
#[derive(Clone, Default)]
pub struct Meter(Arc<Counts>);

impl Meter {
    /// A transfer starts. [`Meter::expect`] says how long it is.
    pub fn begin(&self) {
        self.0.unknown.fetch_add(1, Ordering::Relaxed);
    }

    pub fn expect(&self, bytes: u64) {
        self.0.total.fetch_add(bytes, Ordering::Relaxed);
        self.0.unknown.fetch_sub(1, Ordering::Relaxed);
    }

    /// `None` while nobody knows how much there is to do.
    pub fn amount(&self) -> Option<ProgressAmount> {
        let total = self.0.total.load(Ordering::Relaxed);
        let is_known = total > 0 && self.0.unknown.load(Ordering::Relaxed) == 0;
        is_known.then(|| ProgressAmount {
            done: self.done().min(total),
            total,
        })
    }

    pub fn done(&self) -> u64 {
        self.0.done.load(Ordering::Relaxed)
    }

    pub fn count<T>(&self, inner: T) -> Counted<T> {
        Counted {
            inner,
            meter: self.clone(),
        }
    }
}

/// A reader or writer whose bytes are counted.
pub struct Counted<T> {
    inner: T,
    meter: Meter,
}

impl<T> Counted<T> {
    pub fn into_inner(self) -> T {
        self.inner
    }

    fn add(&self, bytes: usize) {
        self.meter.0.done.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

impl<T: Read> Read for Counted<T> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(to)?;
        self.add(read);
        Ok(read)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        from: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.inner).poll_write(context, from))?;
        self.add(written);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}
