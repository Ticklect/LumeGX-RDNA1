//! Optional companion of the frame timeline. CPU times use the timeline clock. Only the
//! gap payloads use GPU ticks. See docs/plano-fps-i3-10105-rx5700xt.md for the schema.

use std::io::{BufWriter, Write};
use std::sync::{Arc, Mutex, OnceLock};

#[inline]
pub(crate) fn on() -> bool {
    super::on() && crate::cardzones::times()
}

#[derive(Default)]
pub(crate) struct Row {
    pub event: &'static str,
    pub list: u64,
    pub call: u64,
    pub host: u64,
    pub card: u64,
    pub queue: u32,
    pub data: [u64; 4],
}

struct Event {
    tag: u64,
    tid: u32,
    ns: u64,
    row: Row,
}

// One producer per buffer. Only the window drain shares its lock. Bound memory even if
// presentation stalls, and retain the last events of threads which exit between windows.
// One submission thread recorded 62,413 events in a five-second window, including
// the GPU gaps appended at report time; the settle trace (`crate::thin`) adds about one row
// a list submitted, some 40,000 more. Grow in blocks without copying earlier events.
const BLOCK: usize = 2_048;
const LIMIT: usize = 262_144;
#[derive(Default)]
struct Buffer {
    blocks: Vec<Vec<Event>>,
    lost: Option<Event>,
}

impl Buffer {
    fn push(&mut self, e: Event) {
        if let Some(block) = self.blocks.last_mut().filter(|block| block.len() < BLOCK) {
            block.push(e);
            return;
        }
        if self.blocks.len() == LIMIT / BLOCK {
            // Retain the first missing event's timestamp, tag and thread. x counts the
            // missing rows as before, y is the last missing timestamp in the same clock.
            let lost = self.lost.get_or_insert_with(|| Event {
                tid: e.tid,
                tag: e.tag,
                ns: e.ns,
                row: Row {
                    event: "lost",
                    ..Row::default()
                },
            });
            lost.row.data[0] += 1;
            lost.row.data[1] = e.ns;
            return;
        }
        let mut block = Vec::with_capacity(BLOCK);
        block.push(e);
        self.blocks.push(block);
    }
}

static BUFFERS: Mutex<Vec<Arc<Mutex<Buffer>>>> = Mutex::new(Vec::new());
thread_local! {
    static LOCAL: Arc<Mutex<Buffer>> = {
        let b = Arc::new(Mutex::new(Buffer::default()));
        BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).push(b.clone());
        b
    };
}

#[inline]
pub(crate) fn record(row: impl FnOnce() -> Row) {
    if on() {
        push(row());
    }
}

thread_local! {
    /// The title submission (`execute` row's call) whose own sends this thread makes now.
    static CALL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// While it lives, the thread's `submit`, `run`, `skip` and `send` rows that carry no call
/// carry `call`: the title submission they were made for. Only around the sends made at once
/// for that submission; a held submission sent later joins through its `part` rows.
pub(crate) struct CallScope(u64);

pub(crate) fn call_scope(call: u64) -> CallScope {
    CallScope(if call == 0 { CALL.get() } else { CALL.replace(call) })
}

impl Drop for CallScope {
    fn drop(&mut self) {
        CALL.set(self.0);
    }
}

#[cold]
fn push(mut row: Row) {
    if row.call == 0 && matches!(row.event, "submit" | "run" | "skip" | "send") {
        row.call = CALL.get();
    }
    let event = Event {
        ns: super::now(),
        tag: super::tag(),
        tid: super::tid(),
        row,
    };
    LOCAL.with(|b| b.lock().unwrap_or_else(|e| e.into_inner()).push(event));
}

fn output() -> std::io::Result<std::fs::File> {
    let mut name = super::file_path().into_os_string();
    name.push(".links.csv");
    let mut f = std::fs::File::create(&name)?;
    writeln!(f, "event,tag,tid,cpu_ns,list,call,host,card,queue,x,y,z,w")?;
    tracing::info!(path = ?name, "CPU and GPU list links");
    let (qpc, frequency) = clock_origin();
    tracing::info!(
        qpc_at_zero = qpc,
        frequency,
        "frame timeline clock: its 0 ns as a performance counter value (for joining a system trace)"
    );
    Ok(f)
}

/// The performance counter's value at the timeline clock's 0 and its frequency: a system
/// trace's times (which are on that counter) less the value, over the frequency, are the
/// timeline's. Read once, with the counter and the clock read back to back.
fn clock_origin() -> (i64, i64) {
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: plain queries into locals.
    unsafe {
        QueryPerformanceFrequency(&mut frequency);
        QueryPerformanceCounter(&mut count);
    }
    let ns = super::now() as i128;
    let at_zero = i128::from(count) - ns * i128::from(frequency) / 1_000_000_000;
    (at_zero as i64, frequency)
}

fn write_rows(out: &mut impl Write, batch: &Buffer) -> std::io::Result<()> {
    for e in batch.blocks.iter().flatten().chain(&batch.lost) {
        let r = &e.row;
        let [x, y, z, w] = r.data;
        writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{x},{y},{z},{w}",
            r.event, e.tag, e.tid, e.ns, r.list, r.call, r.host, r.card, r.queue
        )?;
    }
    Ok(())
}

pub(super) fn window() {
    if !on() {
        return;
    }
    let mut batches = Vec::new();
    BUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|b| {
            let mut buffer = b.lock().unwrap_or_else(|e| e.into_inner());
            if !buffer.blocks.is_empty() {
                batches.push(std::mem::take(&mut *buffer));
            }
            Arc::strong_count(b) > 1
        });
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| match output() {
        Ok(f) => Some(Mutex::new(f)),
        Err(e) => {
            tracing::warn!("cannot open CPU and GPU list links: {e}");
            None
        }
    }) else {
        return;
    };
    let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = BufWriter::new(&mut *file);
    for loss in batches.iter().filter_map(|b| b.lost.as_ref()) {
        tracing::warn!(
            tid = loss.tid,
            lost = loss.row.data[0],
            "timeline links: incomplete window"
        );
    }
    let result = batches
        .iter()
        .try_for_each(|batch| write_rows(&mut out, batch));
    if let Err(e) = result.and_then(|()| out.flush()) {
        tracing::warn!("cannot write CPU and GPU list links: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gpu_gaps_fit_after_a_busy_submission_window() {
        let mut batch = Buffer::default();
        for i in 0..62_413 {
            batch.push(Event {
                tid: 4,
                tag: 2,
                ns: i,
                row: Row {
                    event: if i < 45_000 { "part" } else { "gap" },
                    ..Row::default()
                },
            });
        }
        assert!(batch.lost.is_none());
        let mut csv = Vec::new();
        write_rows(&mut csv, &batch).unwrap();
        let text = std::str::from_utf8(&csv).unwrap();
        assert_eq!(text.lines().count(), 62_413);
        assert!(text.lines().last().unwrap().starts_with("gap,2,4,62412,"));
    }

    #[test]
    fn a_submission_scope_names_its_own_sends_only() {
        let mark = |event| Row { event, ..Row::default() };
        push(mark("send"));
        {
            let _scope = call_scope(41);
            push(mark("submit"));
            push(mark("gap"));
            push(Row { event: "send", call: 3, ..Row::default() });
            {
                // (A submission with no number of its own leaves the outer one.)
                let _inner = call_scope(0);
                push(mark("run"));
            }
        }
        push(mark("skip"));
        let calls: Vec<(&str, u64)> = LOCAL.with(|b| {
            b.lock().unwrap().blocks.iter().flatten().map(|e| (e.row.event, e.row.call)).collect()
        });
        assert_eq!(calls, [("send", 0), ("submit", 41), ("gap", 0), ("send", 3), ("run", 41), ("skip", 0)]);
    }

    #[test]
    fn bounded_capture_reports_loss_and_distinct_ids() {
        let mut batch = Buffer::default();
        for i in 0..LIMIT + 3 {
            batch.push(Event {
                tid: 4,
                tag: 2,
                ns: 79 + i as u64,
                row: Row {
                    event: "send",
                    host: 12,
                    card: 16,
                    data: [i as u64, 0, 0, 0],
                    ..Row::default()
                },
            });
        }
        assert_eq!(batch.blocks.iter().map(Vec::len).sum::<usize>(), LIMIT);
        batch.blocks.truncate(1);
        batch.blocks[0].truncate(1);
        let mut csv = Vec::new();
        write_rows(&mut csv, &batch).unwrap();
        assert_eq!(
            String::from_utf8(csv).unwrap(),
            format!(
                "send,2,4,79,0,0,12,16,0,0,0,0,0\nlost,2,4,{},0,0,0,0,0,3,{},0,0\n",
                LIMIT + 79,
                LIMIT + 81
            )
        );
    }
}
