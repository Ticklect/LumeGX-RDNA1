//! Uploads into title texture objects' host copies (the video planes of `crate::texevents`)
//! on the copy queue: `LARP_TEX_UPLOAD_QUEUE=copy`. `graphics`, the default, keeps them in the
//! sends ahead on the graphics queue, behind every compute flight in the air
//! (`crate::host::Host::object_send`). And, for one run to show the effect, the window's line
//! of the waits the host queues were put behind for each other, by reason: how many, and how
//! long the card stood at them.
//!
//! The ordering rule of the copy form:
//! - An upload's bytes are final at the title's event (the video write-back), and no list
//!   still to run reads what the texture held before it: the title fills that memory once the
//!   lists that read it before have run, as on the console, where the CPU writes the memory
//!   the GPU reads. So the copy queue waits for neither host queue, as for the fed heap's
//!   copies (`crate::queues`).
//! - Every list of the submission the upload goes ahead of, and of every later one, on either
//!   host queue, goes behind it: the queue waits for the copy queue's fence before the lists'
//!   call (`Host::behind_copies`), as views picked from a heap do not say which list reads it.
//! - Only a texture that can take it goes ([`choose`]): every subresource in the common layout
//!   (the one a copy queue's list writes with no barrier), no target, depth or unordered-access
//!   flag (nothing on the card writes it), named by no flight in the air of either host queue
//!   (no list in flight uses it in a way the layer tracks), and no upload of it in the sends
//!   ahead of a submission not yet finished ([`Ledger`]). Any other goes as before.
//! - An upload on the graphics queue of a texture whose last upload went on the copy queue in
//!   a submission not yet finished puts the graphics queue behind the copy queue first.
//! - In one send, a copy into a subresource that a later copy of the send writes in the same
//!   shape is left out (it holds older bytes); copies into one subresource still left go in
//!   calls of their own, in order ([`runs`]): no barrier on the copy queue
//!   (`LARP_COPY_ENHANCED_BARRIER`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Whether the switch was given (either value): the window's line is written then.
fn asked() -> Option<String> {
    std::env::var("LARP_TEX_UPLOAD_QUEUE").ok().map(|v| v.trim().to_ascii_lowercase())
}

/// `LARP_TEX_UPLOAD_QUEUE=copy`: uploads into texture objects go on the copy queue where
/// their texture can take it (read once; the start-up line says which form is on).
pub(crate) fn copy_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = asked();
        let on = asked.as_deref() == Some("copy");
        if on {
            tracing::info!(
                target: "larp_gpu::host",
                "uploads into texture objects (the video planes): on the copy queue (LARP_TEX_UPLOAD_QUEUE=copy), \
                 where every subresource is in the common layout, the card writes none and no flight in the air \
                 names it; the rest on the graphics queue behind the compute flights"
            );
        } else {
            tracing::info!(
                target: "larp_gpu::host",
                "uploads into texture objects (the video planes): on the graphics queue behind the compute flights \
                 (LARP_TEX_UPLOAD_QUEUE={})",
                asked.as_deref().unwrap_or("graphics, the default")
            );
        }
        on
    })
}

/// Why an upload did not go on the copy queue ([`choose`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refused {
    /// A subresource is in a layout other than the common one.
    Layout = 0,
    /// The texture may be a target, depth or unordered access: the card may write it.
    Written = 1,
    /// A flight in the air of either host queue names it.
    Named = 2,
    /// An upload of it on the graphics queue, in a submission not yet finished.
    Pending = 3,
}

/// The resource flags that let the card write a texture: target, depth, unordered access.
const CARD_WRITES: u32 = 0x7;

/// Whether an upload into a texture goes on the copy queue: `common`, every subresource in
/// the common layout; `flags`, its resource flags; `named`, a flight in the air names it;
/// `pending`, an upload of it on the graphics queue in a submission not yet finished.
pub(crate) fn choose(common: bool, flags: u32, named: bool, pending: bool) -> Result<(), Refused> {
    if flags & CARD_WRITES != 0 {
        return Err(Refused::Written);
    }
    if !common {
        return Err(Refused::Layout);
    }
    if pending {
        return Err(Refused::Pending);
    }
    if named {
        return Err(Refused::Named);
    }
    Ok(())
}

/// The queue an upload went on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Went {
    Copy,
    Graphics,
}

/// The last upload of each texture (by host copy) whose submission may not have finished:
/// the queue it went on and the submission.
#[derive(Default)]
pub(crate) struct Ledger {
    last: HashMap<usize, (Went, u64)>,
}

impl Ledger {
    /// Whether texture `key`'s last upload went on `queue` in a submission after `finished`.
    pub(crate) fn pending(&self, key: usize, queue: Went, finished: u64) -> bool {
        matches!(self.last.get(&key), Some(&(went, number)) if went == queue && number > finished)
    }

    /// Texture `key` went up on `queue` ahead of submission `number`.
    pub(crate) fn note(&mut self, key: usize, queue: Went, number: u64) {
        self.last.insert(key, (queue, number));
    }

    /// Forgets the uploads of submissions up to `finished`.
    pub(crate) fn prune(&mut self, finished: u64) {
        self.last.retain(|_, &mut (_, number)| number > finished);
    }
}

/// The ledger of the host's uploads into texture objects (under the submission lock).
pub(crate) static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);

/// The calls of one send on the copy queue: `copies` are (texture, subresource, the shape its
/// footprint writes) in event order; each call is the copies' places in it, in order. A copy
/// whose subresource a later copy writes in the same shape is left out; a subresource two
/// copies left write starts a new call at the second, so no call writes one twice.
pub(crate) fn runs(copies: &[(usize, u32, [u32; 3])]) -> Vec<Vec<usize>> {
    let mut later = HashSet::new();
    let mut kept = vec![false; copies.len()];
    for (i, c) in copies.iter().enumerate().rev() {
        kept[i] = later.insert(*c);
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut written = HashSet::new();
    for (i, &(key, sub, _)) in copies.iter().enumerate() {
        if !kept[i] {
            continue;
        }
        if runs.is_empty() || !written.insert((key, sub)) {
            runs.push(Vec::new());
            written.clear();
            written.insert((key, sub));
        }
        runs.last_mut().expect("a call").push(i);
    }
    runs
}

// The window's counts: per host queue, the waits for the other by reason (`crate::queues`'s
// `WHY_` places) and the microseconds the card stood at them; the waits for the copy queue;
// the uploads into texture objects by the queue they went on, their bytes, and why the
// others did not go on the copy queue; the graphics queue's waits for the copy queue those
// asked; the copies left out.
const WHYS: usize = 6;
const WAITS: usize = 0;
const STOOD: usize = WAITS + 2 * WHYS;
const COPY_WAITS: usize = STOOD + 2 * WHYS;
const UP_COPY: usize = COPY_WAITS + 2;
const UP_COPY_BYTES: usize = UP_COPY + 1;
const UP_GRAPHICS: usize = UP_COPY_BYTES + 1;
const UP_GRAPHICS_BYTES: usize = UP_GRAPHICS + 1;
const REFUSED: usize = UP_GRAPHICS_BYTES + 1;
const BEHIND: usize = REFUSED + 4;
const LEFT_OUT: usize = BEHIND + 1;
const CALLS: usize = LEFT_OUT + 1;
const CELLS: usize = CALLS + 1;

static COUNTS: [AtomicU64; CELLS] = [const { AtomicU64::new(0) }; CELLS];

fn add(cell: usize, n: u64) {
    COUNTS[cell].fetch_add(n, Relaxed);
}

/// Host queue `queue` was told to wait for the other, for `why`.
pub(crate) fn waited(queue: usize, why: usize) {
    if queue < 2 && why < WHYS {
        add(WAITS + queue * WHYS + why, 1);
    }
}

/// Host queue `queue` stood `us` at a wait for the other put on it for `why` (the card's
/// clock, `crate::host`'s `card_clock_held`).
pub(crate) fn stood(queue: usize, why: usize, us: u64) {
    if queue < 2 && why < WHYS {
        add(STOOD + queue * WHYS + why, us);
    }
}

/// Host queue `queue` was told to wait for the copy queue.
pub(crate) fn copy_waited(queue: usize) {
    if queue < 2 {
        add(COPY_WAITS + queue, 1);
    }
}

/// An upload of `bytes` into a texture object went on `queue`; `refused`, why it did not go
/// on the copy queue with the copy form on.
pub(crate) fn uploaded(queue: Went, bytes: u64, refused: Option<Refused>) {
    match queue {
        Went::Copy => {
            add(UP_COPY, 1);
            add(UP_COPY_BYTES, bytes);
        }
        Went::Graphics => {
            add(UP_GRAPHICS, 1);
            add(UP_GRAPHICS_BYTES, bytes);
        }
    }
    if let Some(r) = refused {
        add(REFUSED + r as usize, 1);
    }
}

/// An upload on the graphics queue put it behind the copy queue (its texture's last upload
/// went there).
pub(crate) fn behind_copy() {
    add(BEHIND, 1);
}

/// The bytes of a copy into a texture by its footprint: rows of blocks for block-compressed
/// formats, of texels otherwise.
pub(crate) fn footprint_bytes(f: &windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> u64 {
    let format = f.Footprint.Format.0;
    // BC1-BC5 (70-84) and BC6H-BC7 (94-99): four rows of texels a row of blocks.
    let blocks = (70..=84).contains(&format) || (94..=99).contains(&format);
    let rows = if blocks { f.Footprint.Height.div_ceil(4) } else { f.Footprint.Height };
    u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth.max(1))
}

/// A send on the copy queue: its calls, and the copies it left out.
pub(crate) fn sent(calls: u64, left_out: u64) {
    add(CALLS, calls);
    add(LEFT_OUT, left_out);
}

/// The window's line, per frame: written where the switch was given.
pub(crate) fn window(frames: f64) {
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    if asked().is_none() {
        return;
    }
    let frames = frames.max(1.0);
    let f = |i: usize| c[i] as f64 / frames;
    let ms = |i: usize| c[i] as f64 / 1000.0 / frames;
    let queue = |q: usize| {
        let n: f64 = (0..WHYS).map(|w| f(WAITS + q * WHYS + w)).sum();
        let t: f64 = (0..WHYS).map(|w| ms(STOOD + q * WHYS + w)).sum();
        let by = (0..WHYS)
            .map(|w| format!("{:.2} {:.3}", f(WAITS + q * WHYS + w), ms(STOOD + q * WHYS + w)))
            .collect::<Vec<_>>()
            .join(" / ");
        format!("{n:.2} waits, the card standing at them {t:.3} ms (by why, waits and ms: {by})")
    };
    tracing::info!(
        target: "larp_gpu::host",
        "cross-queue waits per frame (LARP_TEX_UPLOAD_QUEUE {}): graphics behind compute {}; compute behind graphics \
         {} (why: title value / shared / sends / could not tell / setup / fetch); behind the copy queue: graphics {:.2}, \
         compute {:.2}; uploads into texture objects: copy queue {:.1} ({:.2} MB) in {:.1} calls, {:.1} copies left \
         out, graphics queue {:.1} ({:.2} MB): not in the common layout {:.1}, the card may write it {:.1}, named by a \
         flight in the air {:.1}, an upload of it on the graphics queue not finished {:.1}; graphics put behind the \
         copy queue for one {:.2}",
        if copy_on() { "copy" } else { "graphics" },
        queue(crate::queues::GRAPHICS),
        queue(crate::queues::COMPUTE),
        f(COPY_WAITS),
        f(COPY_WAITS + 1),
        f(UP_COPY),
        c[UP_COPY_BYTES] as f64 / 1e6 / frames,
        f(CALLS),
        f(LEFT_OUT),
        f(UP_GRAPHICS),
        c[UP_GRAPHICS_BYTES] as f64 / 1e6 / frames,
        f(REFUSED + Refused::Layout as usize),
        f(REFUSED + Refused::Written as usize),
        f(REFUSED + Refused::Named as usize),
        f(REFUSED + Refused::Pending as usize),
        f(BEHIND),
    );
}

#[cfg(test)]
mod tests;
