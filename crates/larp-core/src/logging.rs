//! One tracing setup for every binary.
//!
//! Filter with `LARP_LOG` (falls back to `RUST_LOG`), e.g.
//! `LARP_LOG=larp_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! # Levels
//!
//! - `error`: something failed and has consequences the layer cannot
//!   cover (the device is removed, a call with no fallback fails).
//! - `warn`: something went wrong or is not supported and the layer fell
//!   back in a way that may show (a feature refused, a file missing, a view
//!   left null). Once per kind, with a count if it repeats; never for an
//!   expected event.
//! - `info`, what a release build shows: what is running (build, console,
//!   title, device, the settings and switches in effect, the upscaler),
//!   milestones (the world is running, the title exited), and the periodic
//!   frame line with the presents' timing. A few dozen lines at the start,
//!   then a few lines each report.
//! - `debug`, what a diagnostics build shows: the periodic reports of
//!   counters, once-per-kind notes, the debugging switches' states, and
//!   events that come at most a few hundred times a run.
//! - `trace`: one line per object, call or frame beyond that; shown only
//!   when `LARP_LOG` asks for it.
//!
//! # Form
//!
//! - A message starts with its subject and a colon (`copy queue: ...`,
//!   `pipelines: ...`): the thing it is about, in plain words, not the
//!   module, which the target already names.
//! - Then what happened, in plain words. A report says what it counts and
//!   over what (`per frame`, `since the last line`).
//! - Every number has a label and a unit (`sent 12.3 MB/frame`,
//!   `waited 0.4 ms`); identifiers are fields (`hash=...`).
//! - No history and no commentary: no "as before", run names, or why the
//!   code is as it is. That is for comments.
//! - A count that shows a wrong premise when it is not 0 says `expected 0`.
//! - A long report continues on lines indented two spaces; no line much
//!   past 200 characters.
//!
//! Logging is synchronous to stderr by default. With `LARP_LOG_ASYNC=1`
//! each formatted line instead goes to a bounded queue drained by a
//! writer thread, so the periodic report burst (the frame line and the
//! counters beside it, formatted on the presenting thread every few
//! seconds) does not also pay the stderr write on that thread. The
//! queue is bounded: under pressure lines are dropped and counted, and
//! the writer thread says how many, rather than the presenting thread
//! blocking behind a slow stderr. That trade is why it is opt-in: a
//! crash can lose the lines still queued, where the synchronous writer
//! loses none. [`flush`] drains the queue (a panic flushes first, when
//! async logging is on); call it before an exit or a device-removed
//! report that must not lose the lines before it.

use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `LARP_LOG`: info, and in a diagnostics build the
/// debug lines of the layer's own crates (every target starting `larp`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,larp=debug"
} else {
    "info"
};

pub fn init() {
    let filter = std::env::var("LARP_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT));
    let async_on = std::env::var("LARP_LOG_ASYNC").is_ok_and(|v| v.trim() == "1");
    let writer = if async_on {
        match async_writer() {
            Some(writer) => BoxMakeWriter::new(writer),
            None => BoxMakeWriter::new(std::io::stderr),
        }
    } else {
        BoxMakeWriter::new(std::io::stderr)
    };
    let started = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(writer),
        )
        .try_init()
        .is_ok();
    if started && async_on && ASYNC.get().is_some() {
        // A panic's own message goes to stderr directly; drain the
        // queue first so the lines before it are not lost behind it.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            flush();
            previous(info);
        }));
        tracing::info!("logging: async log writer on (LARP_LOG_ASYNC); lines drop under pressure, counted");
    }
}

/// One formatted log line on its way to the writer thread, or a barrier
/// [`flush`] waits behind.
enum Msg {
    Line(Vec<u8>),
    Flush(SyncSender<()>),
}

/// The async writer, once [`init`] has started it.
static ASYNC: OnceLock<AsyncMakeWriter> = OnceLock::new();

/// How many formatted lines may wait for the writer thread. The report
/// burst is a few dozen lines; this holds many bursts, and bounds what
/// a crash can lose and what a stalled stderr can pile up.
const QUEUE: usize = 1024;

/// Starts the writer thread (once) and gives the `MakeWriter` that
/// feeds it; `None` if the thread could not be started, and logging
/// stays synchronous.
fn async_writer() -> Option<AsyncMakeWriter> {
    if let Some(writer) = ASYNC.get() {
        return Some(writer.clone());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(QUEUE);
    // Lines the queue had no room for, since the writer thread last
    // said so.
    let dropped = Arc::new(AtomicU64::new(0));
    std::thread::Builder::new()
        .name("larp-log".into())
        .spawn({
            let dropped = dropped.clone();
            // Not `stderr().lock()`: that guard held for the thread's
            // life would block every other stderr writer, the panic
            // message included. The handle locks per write.
            move || run_writer(rx, std::io::stderr(), &dropped)
        })
        .ok()?;
    let writer = AsyncMakeWriter { tx, dropped };
    // A racing initializer may already have published its writer. Use
    // the winner for the subscriber and flush; a losing channel closes.
    let _ = ASYNC.set(writer);
    ASYNC.get().cloned()
}

/// The writer thread: lines to `out` in the order they were logged,
/// drained in batches so a burst is one flush, with the dropped count
/// said whenever it moves.
fn run_writer<W: std::io::Write>(rx: Receiver<Msg>, mut out: W, dropped: &AtomicU64) {
    let mut batch: Vec<Msg> = Vec::new();
    while let Ok(first) = rx.recv() {
        batch.push(first);
        while batch.len() < QUEUE {
            match rx.try_recv() {
                Ok(msg) => batch.push(msg),
                Err(_) => break,
            }
        }
        let mut barriers = Vec::new();
        for msg in batch.drain(..) {
            match msg {
                Msg::Line(line) => {
                    let _ = out.write_all(&line);
                }
                Msg::Flush(done) => barriers.push(done),
            }
        }
        let dropped = dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            let _ = writeln!(
                out,
                "logging: {dropped} log lines dropped (the async log queue was full)"
            );
        }
        let _ = out.flush();
        for done in barriers {
            let _ = done.send(());
        }
    }
}

/// Drains the async log queue, waiting for the writer thread to write
/// what is in it; nothing when logging is synchronous. Bounded: a
/// writer thread that cannot drain (a blocked stderr) does not hold
/// the caller past the deadline, so a panic still reports.
pub fn flush() {
    let Some(writer) = ASYNC.get() else {
        return;
    };
    let tx = &writer.tx;
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut msg = Msg::Flush(done_tx);
    loop {
        match tx.try_send(msg) {
            Ok(()) => break,
            Err(TrySendError::Full(back)) => {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                msg = back;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
    let _ = done_rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
}

#[derive(Clone)]
struct AsyncMakeWriter {
    tx: SyncSender<Msg>,
    dropped: Arc<AtomicU64>,
}

impl<'a> MakeWriter<'a> for AsyncMakeWriter {
    type Writer = AsyncWriter;

    fn make_writer(&'a self) -> Self::Writer {
        AsyncWriter {
            tx: self.tx.clone(),
            dropped: self.dropped.clone(),
            buf: Vec::new(),
        }
    }
}

/// One log event being formatted: buffered whole, queued on drop, so a
/// line never interleaves with another thread's and the formatting
/// thread never writes to stderr itself. A full queue drops the line
/// and counts it instead of blocking the thread that logged -- above
/// all the presenting thread in the report burst.
struct AsyncWriter {
    tx: SyncSender<Msg>,
    dropped: Arc<AtomicU64>,
    buf: Vec<u8>,
}

impl std::io::Write for AsyncWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for AsyncWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let line = std::mem::take(&mut self.buf);
        if self.tx.try_send(Msg::Line(line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn writer(tx: SyncSender<Msg>, dropped: &Arc<AtomicU64>, text: &str) {
        let mut w = AsyncWriter {
            tx,
            dropped: dropped.clone(),
            buf: Vec::new(),
        };
        w.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn lines_arrive_whole_and_in_order_behind_a_flush() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(8);
        let sink = Sink::default();
        let dropped = Arc::new(AtomicU64::new(0));
        let thread = std::thread::spawn({
            let sink = sink.clone();
            let dropped = dropped.clone();
            move || run_writer(rx, sink, &dropped)
        });
        writer(tx.clone(), &dropped, "one\n");
        writer(tx.clone(), &dropped, "two\n");
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(0);
        tx.send(Msg::Flush(done_tx)).unwrap();
        done_rx.recv().unwrap();
        assert_eq!(&*sink.0.lock().unwrap(), b"one\ntwo\n");
        drop(tx);
        thread.join().unwrap();
    }

    #[test]
    fn a_full_queue_drops_and_counts_instead_of_blocking() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(1);
        let dropped = Arc::new(AtomicU64::new(0));
        writer(tx.clone(), &dropped, "kept\n");
        writer(tx.clone(), &dropped, "dropped\n");
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        // The kept line is still there, whole.
        match rx.recv().unwrap() {
            Msg::Line(line) => assert_eq!(line, b"kept\n"),
            Msg::Flush(_) => panic!("a line was queued"),
        }
    }
}
