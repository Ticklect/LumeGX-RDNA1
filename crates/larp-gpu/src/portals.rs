//! The room's openings, for the screen probes' openings term (part of the lighting set). Inside a room the title marks the room in bit 3 of the
//! scene's stencil with a full-screen triangle (`crate::ambient::room_marked`), then clears it again over the room's
//! windows and doors with one draw of `VS_BlitInteriorStencilQuads` ([`PROGRAM`]). That draw's vertices are the
//! openings themselves: one float4 `POSITION` each, a world position relative to the camera (`.w` above 0: the
//! program puts the vertex on the near plane), drawn through the 4x4 matrix at byte 0x160 of its first constant view;
//! byte 0xc0 of that view holds minus the camera's world position. The set is the room's, not the view's (it is drawn
//! whole in every frame inside one room).
//!
//! With the term on:
//! - each draw's vertices are read when its list is submitted (as rectangle expansion reads them), turned into world
//!   positions and kept in a world list of openings ([`Portal`], deduplicated by position, [`world`]), for a later
//!   pass to upload ([`Portal::record`]);
//! - the log has a line each time the set of openings drawn changes (a room entered or left), with the count.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use crate::descriptor::View;
use crate::host::HostList;
use crate::lighting::PerLight;

/// `VS_BlitInteriorStencilQuads`.
pub(crate) const PROGRAM: &str = "b1c7b63699659817";

/// The console's rectangle and quad topologies (`crate::pipeline::host`); any other is read as a triangle list (4).
const RECTANGLES: u32 = 19;
const QUADS: u32 = 32;

/// Bytes of the first constant view kept (the block is 480 bytes).
pub(crate) const CB0_BYTES: usize = 480;
/// Where the first view holds minus the camera's position (the matrix the program draws with is at 0x160).
const CAMERA_AT: usize = 0xc0;
/// The most vertices one draw is read for.
const MOST_VERTICES: u32 = 1 << 16;
/// The world list's size at most; the openings seen longest ago go first.
const MOST_PORTALS: usize = 8192;
/// Openings this close (metres, each corner) are one.
const SAME: f32 = 0.05;

/// Whether the openings are read: with the probes' openings term (part of the lighting set).
pub fn on() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = crate::screenprobes::openings_on();
        if on {
            tracing::info!("portals: the room's openings are read from the title's stencil draw (the set's openings)");
        }
        on
    })
}

/// `len` bytes at `offset` of a constant view, read from title memory now (as the layer reads constants).
pub(crate) fn constant_bytes(view: &View, offset: usize, len: usize) -> Option<Vec<u8>> {
    let View::Constant(address, size) = *view else { return None };
    let len = len.min((size as usize).checked_sub(offset)?);
    if address == 0 || len == 0 {
        return None;
    }
    let from = crate::pieces::readable(address + offset as u64, len as u64, crate::pieces::Reader::Constants);
    let mut out = vec![0u8; len];
    crate::safecopy::copy_known(from as *const u8, out.as_mut_ptr(), len).then_some(out)
}

fn f32_at(b: &[u8], at: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The camera's world position from the first constant view's bytes (minus byte 0xc0's three floats).
pub(crate) fn camera_of(cb0: &[u8]) -> Option<[f32; 3]> {
    Some([-f32_at(cb0, CAMERA_AT)?, -f32_at(cb0, CAMERA_AT + 4)?, -f32_at(cb0, CAMERA_AT + 8)?])
}

/// A draw of [`PROGRAM`] as recorded: where its vertices are, how they are laid out, its constants.
pub(crate) struct Draw {
    pub(crate) frame: u64,
    pub(crate) topology: u32,
    pub(crate) count: u32,
    pub(crate) first: u32,
    /// The vertex buffer's address, size and stride, and the position element's offset and format (DXGI).
    pub(crate) address: u64,
    pub(crate) size: u32,
    pub(crate) stride: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) cb0: Vec<u8>,
}

static REFUSED: AtomicU64 = AtomicU64::new(0);

fn refused(why: &str) {
    if REFUSED.fetch_add(1, Relaxed) < 4 {
        tracing::warn!("portals: a draw not read: {why}");
    }
}

/// A draw of [`PROGRAM`] on `list`: its vertices are read at the list's submission.
pub(crate) fn drawn(list: &HostList, d: Draw) {
    let stride = u64::from(d.stride);
    let from = d.address + u64::from(d.first) * stride;
    let len = u64::from(d.count) * stride;
    if d.address == 0 || stride == 0 || d.count == 0 || d.count > MOST_VERTICES || u64::from(d.first + d.count) * stride > u64::from(d.size) {
        return refused("vertices outside their buffer");
    }
    if crate::shadow::find(from, len).is_none() {
        return refused("vertices in no buffer the layer knows");
    }
    if crate::regions::touches_owned(from as usize, len as usize) {
        return refused("vertices in memory the card owns");
    }
    let pending = Mutex::new(Some(d));
    list.defer_host_read(from as *const u8, len as usize, move || {
        let Some(d) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        // A piece's address is not memory: its system copy is read (`crate::pieces`), with a read that fails
        // instead of faulting.
        let at = crate::pieces::readable(from, len, crate::pieces::Reader::Rects);
        let _mapped = crate::watch::title_memory_reading(at as usize, len as usize);
        let mut bytes = vec![0u8; len as usize];
        if !crate::safecopy::copy_known(at as *const u8, bytes.as_mut_ptr(), bytes.len()) {
            return refused("vertices gone at the submission");
        }
        delivered(d, bytes);
    });
}

/// The positions of `count` vertices of `stride` bytes, the element at `offset` of DXGI `format` (xyz and w, w 0
/// when it has none).
pub(crate) fn positions(bytes: &[u8], count: u32, stride: u32, offset: u32, format: u32) -> Option<Vec<[f32; 4]>> {
    const RGBA32F: u32 = 2;
    const RGB32F: u32 = 6;
    let n = match format {
        RGBA32F => 4,
        RGB32F => 3,
        _ => return None,
    };
    (0..count as usize)
        .map(|i| {
            let at = i * stride as usize + offset as usize;
            let mut v = [0f32; 4];
            for (k, c) in v.iter_mut().take(n).enumerate() {
                *c = f32_at(bytes, at + k * 4)?;
            }
            Some(v)
        })
        .collect()
}

/// One opening as drawn: 3 or 4 corners (xyz, and the near-plane flag in w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shape {
    pub(crate) corners: [[f32; 4]; 4],
    pub(crate) n: usize,
}

fn same_point(a: &[f32; 4], b: &[f32; 4]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= 1e-4 * (1.0 + a[k].abs()))
}

/// The openings of a draw's vertices: a rectangle a 3 vertices (the 4th corner v1 + v2 - v0), a quad a 4, two
/// triangles of a list that share an edge one quad, else a triangle each.
pub(crate) fn shapes(v: &[[f32; 4]], topology: u32) -> Vec<Shape> {
    let mut out = Vec::new();
    match topology {
        RECTANGLES => {
            for t in v.chunks_exact(3) {
                let mut d = [0f32; 4];
                for k in 0..3 {
                    d[k] = t[1][k] + t[2][k] - t[0][k];
                }
                d[3] = t[0][3].max(t[1][3]).max(t[2][3]);
                out.push(Shape { corners: [t[0], t[1], d, t[2]], n: 4 });
            }
        }
        QUADS => {
            for q in v.chunks_exact(4) {
                out.push(Shape { corners: [q[0], q[1], q[2], q[3]], n: 4 });
            }
        }
        _ => {
            let tris: Vec<&[[f32; 4]]> = v.chunks_exact(3).collect();
            let mut i = 0;
            while i < tris.len() {
                let a = tris[i];
                if let Some(b) = tris.get(i + 1)
                    && let Some(q) = joined(a, b)
                {
                    out.push(q);
                    i += 2;
                    continue;
                }
                out.push(Shape { corners: [a[0], a[1], a[2], a[2]], n: 3 });
                i += 1;
            }
        }
    }
    out
}

/// Two triangles sharing exactly one edge as a quad, its corners in order round it.
fn joined(a: &[[f32; 4]], b: &[[f32; 4]]) -> Option<Shape> {
    let in_b = |p: &[f32; 4]| b.iter().any(|q| same_point(p, q));
    let shared: Vec<usize> = (0..3).filter(|&i| in_b(&a[i])).collect();
    if shared.len() != 2 {
        return None;
    }
    let lone_a = (0..3).find(|i| !shared.contains(i))?;
    let lone_b = b.iter().find(|q| !a.iter().any(|p| same_point(p, q)))?;
    // Round the quad: a's lone corner, the next shared corner, b's lone corner, the other shared one.
    let s0 = (lone_a + 1) % 3;
    let s1 = (lone_a + 2) % 3;
    Some(Shape { corners: [a[lone_a], a[s0], *lone_b, a[s1]], n: 4 })
}

/// An opening in the world list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Portal {
    /// World positions (metres, z up) of its corners; a triangle repeats its last.
    pub corners: [[f32; 3]; 4],
    pub n: u8,
    /// Some corner was on the near plane (the camera stands in the opening).
    pub near: bool,
    pub centre: [f32; 3],
    /// The unit normal of its plane (from the first three corners; its sign is the drawing order's).
    pub normal: [f32; 3],
    /// Width and height: the lengths of its first two edges.
    pub size: [f32; 2],
    pub first_frame: u64,
    pub last_frame: u64,
    /// Frames it was drawn in.
    pub seen: u32,
}

/// The bytes a record of [`Portal::record`] takes.
pub const RECORD_BYTES: usize = 64;

impl Portal {
    fn new(s: &Shape, camera: [f32; 3], frame: u64) -> Portal {
        let mut corners = [[0f32; 3]; 4];
        for (c, p) in corners.iter_mut().zip(s.corners.iter()) {
            *c = [p[0] + camera[0], p[1] + camera[1], p[2] + camera[2]];
        }
        let n = s.n as f32;
        let centre = std::array::from_fn(|k| corners[..s.n].iter().map(|c| c[k]).sum::<f32>() / n);
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let len = |a: [f32; 3]| (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
        let (e0, e1) = (sub(corners[1], corners[0]), sub(corners[2], corners[1]));
        let cross = [e0[1] * e1[2] - e0[2] * e1[1], e0[2] * e1[0] - e0[0] * e1[2], e0[0] * e1[1] - e0[1] * e1[0]];
        let l = len(cross);
        let normal = if l > 0.0 { cross.map(|c| c / l) } else { [0.0; 3] };
        Portal {
            corners,
            n: s.n as u8,
            near: s.corners[..s.n].iter().any(|c| c[3] > 0.0),
            centre,
            normal,
            size: [len(e0), len(e1)],
            first_frame: frame,
            last_frame: frame,
            seen: 1,
        }
    }

    fn same(&self, o: &Portal) -> bool {
        self.n == o.n && self.corners.iter().zip(o.corners.iter()).all(|(a, b)| (0..3).all(|k| (a[k] - b[k]).abs() <= SAME))
    }

    /// Its record for a buffer on the card, 64 bytes: four float4s, each a corner's xyz, then in w: the corner
    /// count, the near flag, the frames seen, the last frame (as floats).
    pub fn record(&self) -> [f32; 16] {
        let w = [f32::from(self.n), if self.near { 1.0 } else { 0.0 }, self.seen as f32, self.last_frame as f32];
        let mut r = [0f32; 16];
        for i in 0..4 {
            r[i * 4..i * 4 + 3].copy_from_slice(&self.corners[i]);
            r[i * 4 + 3] = w[i];
        }
        r
    }
}

/// The openings seen so far, deduplicated by position (a grid of 0.1 m cells over their centres).
#[derive(Default)]
pub struct PortalList {
    portals: Vec<Portal>,
    cells: HashMap<[i32; 3], Vec<usize>>,
}

fn cell(p: [f32; 3]) -> [i32; 3] {
    p.map(|c| (c / 0.1).floor() as i32)
}

impl PortalList {
    pub fn len(&self) -> usize {
        self.portals.len()
    }

    pub fn is_empty(&self) -> bool {
        self.portals.is_empty()
    }

    pub fn portals(&self) -> &[Portal] {
        &self.portals
    }

    /// Adds an opening seen in `frame`, or marks the one already there seen; whether it was new.
    pub fn add(&mut self, p: Portal) -> bool {
        self.add_from(p).is_none()
    }

    /// [`PortalList::add`], answering the frame the opening was last drawn in before (None: it is new).
    pub fn add_from(&mut self, p: Portal) -> Option<u64> {
        let c = cell(p.centre);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(at) = self.cells.get(&[c[0] + dx, c[1] + dy, c[2] + dz]) else { continue };
                    if let Some(&i) = at.iter().find(|&&i| self.portals[i].same(&p)) {
                        let q = &mut self.portals[i];
                        let before = q.last_frame;
                        if q.last_frame != p.last_frame {
                            q.seen += 1;
                        }
                        q.last_frame = q.last_frame.max(p.last_frame);
                        q.near |= p.near;
                        return Some(before);
                    }
                }
            }
        }
        if self.portals.len() >= MOST_PORTALS {
            self.drop_oldest(MOST_PORTALS / 8);
        }
        self.cells.entry(c).or_default().push(self.portals.len());
        self.portals.push(p);
        None
    }

    /// Removes the `n` openings seen longest ago.
    fn drop_oldest(&mut self, n: usize) {
        let mut order: Vec<u64> = self.portals.iter().map(|p| p.last_frame).collect();
        order.sort_unstable();
        let Some(&cut) = order.get(n.min(order.len().saturating_sub(1))) else { return };
        self.portals.retain(|p| p.last_frame > cut);
        self.reindex();
    }

    /// Removes the openings not seen since `frame`.
    pub fn expire(&mut self, frame: u64) {
        self.portals.retain(|p| p.last_frame >= frame);
        self.reindex();
    }

    fn reindex(&mut self) {
        self.cells.clear();
        for (i, p) in self.portals.iter().enumerate() {
            self.cells.entry(cell(p.centre)).or_default().push(i);
        }
    }

    /// The openings whose centre lies within `radius` metres of `at`.
    pub fn near(&self, at: [f32; 3], radius: f32) -> impl Iterator<Item = &Portal> {
        self.portals.iter().filter(move |p| (0..3).map(|k| (p.centre[k] - at[k]).powi(2)).sum::<f32>() <= radius * radius)
    }

    /// The records of the openings within `radius` of `at` ([`Portal::record`]), at most `most`, for an upload.
    pub fn records(&self, at: [f32; 3], radius: f32, most: usize) -> Vec<[f32; 16]> {
        self.near(at, radius).take(most).map(Portal::record).collect()
    }
}

/// What is known now: the world list, and the openings drawn in the frame in hand.
#[derive(Default)]
struct Live {
    world: PortalList,
    frame: u64,
    draws: u32,
    shapes: u32,
    vertices: u32,
    /// The frame's set, as a sum of its openings' cells (order does not count).
    sign: u64,
    camera: [f32; 3],
    /// The last set logged (0: none drawn).
    logged: u64,
    /// The frame the room in view was entered in: the first frame whose openings drawn were none of them drawn since
    /// the room before was entered (0: none yet). Openings the title culls from its draw at some angles were drawn
    /// in it, so a culled draw does not start another.
    room_since: u64,
    /// Some opening of the frame in hand was drawn since `room_since`.
    same_room: bool,
    /// Presents and their times over the last [`FORGET_SECONDS`], for the openings' expiry.
    times: std::collections::VecDeque<(u64, std::time::Instant)>,
}

/// With the probes' robustness (part of the lighting set): an opening not drawn since the room in view was entered and not
/// for this long is let go (the world list otherwise kept every room's openings within reach for ever).
const FORGET_SECONDS: f32 = 10.0;

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A snapshot of the world list.
pub fn world() -> Vec<Portal> {
    lock(&LIVE).as_ref().map(|l| l.world.portals().to_vec()).unwrap_or_default()
}

/// The records within `radius` metres of `at`, at most `most` ([`PortalList::records`]).
pub fn records(at: [f32; 3], radius: f32, most: usize) -> Vec<[f32; 16]> {
    lock(&LIVE).as_ref().map(|l| l.world.records(at, radius, most)).unwrap_or_default()
}

/// The records within `radius` metres of `at`, or where it is None of the camera of the last opening drawn, at most
/// `most`, nearest first.
pub(crate) fn records_near_camera(at: Option<[f32; 3]>, radius: f32, most: usize) -> Vec<[f32; 16]> {
    let g = lock(&LIVE);
    let Some(l) = g.as_ref() else { return Vec::new() };
    let at = at.unwrap_or(l.camera);
    let mut near: Vec<&Portal> = l.world.near(at, radius).collect();
    let d2 = |p: &Portal| (0..3).map(|k| (p.centre[k] - at[k]).powi(2)).sum::<f32>();
    near.sort_by(|a, b| d2(a).total_cmp(&d2(b)));
    near.into_iter().take(most).map(Portal::record).collect()
}

fn sign_of(p: &Portal) -> u64 {
    // Cells of 0.25 m, hashed.
    let c = p.centre.map(|c| (c / 0.25).round() as i64 as u64);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for v in c {
        h = (h ^ v).wrapping_mul(0x100_0000_01b3);
    }
    h | 1
}

impl Live {
    /// The present of `frame` at `now`: every 30 frames, the openings not drawn since the room in view was entered nor
    /// for [`FORGET_SECONDS`] are let go.
    fn forget(&mut self, frame: u64, now: std::time::Instant) {
        self.times.push_back((frame, now));
        while self.times.len() >= 2 && now.duration_since(self.times[1].1).as_secs_f32() >= FORGET_SECONDS {
            self.times.pop_front();
        }
        if frame % 30 != 0 || self.room_since == 0 {
            return;
        }
        let Some(&(old, at)) = self.times.front() else { return };
        if now.duration_since(at).as_secs_f32() < FORGET_SECONDS {
            return;
        }
        let before = self.world.len();
        self.world.expire(old.min(self.room_since));
        if self.world.len() != before {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                tracing::info!(frame, let_go = before - self.world.len(), kept = self.world.len(), "portals: openings of rooms left let go (the set's robust)");
            }
        }
    }

    /// The frame in hand is done: a line when its set differs from the last logged.
    fn close(&mut self) {
        if self.draws == 0 {
            return;
        }
        if self.shapes > 0 && (!self.same_room || self.room_since == 0) {
            self.room_since = self.frame;
        }
        self.same_room = false;
        let sign = self.sign.wrapping_add(u64::from(self.shapes)) | 1;
        if sign != self.logged {
            self.logged = sign;
            tracing::info!(
                frame = self.frame,
                openings = self.shapes,
                vertices = self.vertices,
                draws = self.draws,
                camera = ?self.camera,
                kept = self.world.len(),
                "portals: the room's openings changed"
            );
        }
        (self.draws, self.shapes, self.vertices, self.sign) = (0, 0, 0, 0);
    }
}

/// A draw's vertices, read: into the world list and the frame's set.
fn delivered(d: Draw, bytes: Vec<u8>) {
    let camera = camera_of(&d.cb0);
    let verts = positions(&bytes, d.count, d.stride, d.offset, d.format);
    {
        let mut g = lock(&LIVE);
        let live = g.get_or_insert_with(Live::default);
        if live.frame != d.frame {
            live.close();
            live.frame = d.frame;
        }
        live.draws += 1;
        live.vertices += d.count;
        if let (Some(camera), Some(v)) = (camera, &verts) {
            live.camera = camera;
            for s in shapes(v, d.topology) {
                let p = Portal::new(&s, camera, d.frame);
                live.sign = live.sign.wrapping_add(sign_of(&p));
                live.shapes += 1;
                if live.world.add_from(p).is_some_and(|before| before >= live.room_since && before < d.frame) {
                    live.same_room = true;
                }
            }
        } else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(format = d.format, stride = d.stride, cb0 = d.cb0.len(), "portals: positions not read (format or constants)"));
        }
    }
}

/// After the present of `frame` (`crate::queue`): a set not drawn for a while is gone (the camera left the room).
pub(crate) fn presented(frame: u64) {
    if !on() {
        return;
    }
    let mut g = lock(&LIVE);
    let Some(live) = g.as_mut() else { return };
    if crate::screenprobes::robust() {
        live.forget(frame, std::time::Instant::now());
    }
    if live.frame + 4 < frame {
        live.close();
        if live.logged != 0 && live.frame + 30 < frame {
            live.logged = 0;
            tracing::info!(frame, kept = live.world.len(), "portals: no openings drawn (no room marked)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRIANGLES: u32 = 4;

    fn rgba(v: &[[f32; 4]]) -> Vec<u8> {
        v.iter().flat_map(|p| p.iter().flat_map(|c| c.to_le_bytes())).collect()
    }

    #[test]
    fn positions_read() {
        let v = [[1.0, 2.0, 3.0, 0.0], [4.0, 5.0, 6.0, 1.0]];
        assert_eq!(positions(&rgba(&v), 2, 16, 0, 2), Some(v.to_vec()));
        // xyz at offset 4 of a 20-byte vertex
        let mut b = vec![0u8; 40];
        for (i, p) in v.iter().enumerate() {
            for k in 0..3 {
                b[i * 20 + 4 + k * 4..][..4].copy_from_slice(&p[k].to_le_bytes());
            }
        }
        assert_eq!(positions(&b, 2, 20, 4, 6), Some(vec![[1.0, 2.0, 3.0, 0.0], [4.0, 5.0, 6.0, 0.0]]));
        assert_eq!(positions(&b, 3, 20, 4, 6), None);
        assert_eq!(positions(&b, 2, 20, 4, 28), None);
    }

    /// A window of 2 x 1 m in the plane y = 5, as two triangles of a list, as a rectangle and as a quad.
    #[test]
    fn shapes_of_topologies() {
        let (a, b, c, d) = ([0.0, 5.0, 0.0, 0.0], [2.0, 5.0, 0.0, 0.0], [2.0, 5.0, 1.0, 0.0], [0.0, 5.0, 1.0, 1.0]);
        let tri = shapes(&[a, b, c, a, c, d], TRIANGLES);
        assert_eq!(tri.len(), 1);
        assert_eq!(tri[0].n, 4);
        let corners: Vec<[f32; 4]> = tri[0].corners.to_vec();
        for p in [a, b, c, d] {
            assert!(corners.iter().any(|q| same_point(&p, q)), "{p:?} in {corners:?}");
        }
        let rect = shapes(&[a, b, d], RECTANGLES);
        assert_eq!(rect.len(), 1);
        assert!(same_point(&rect[0].corners[2], &c));
        assert_eq!(shapes(&[a, b, c, d], QUADS)[0].corners, [a, b, c, d]);
        // Two triangles that share one corner stay two.
        assert_eq!(shapes(&[a, b, c, [5.0, 5.0, 0.0, 0.0], [6.0, 5.0, 0.0, 0.0], c], TRIANGLES).len(), 2);
    }

    #[test]
    fn world_list_dedups() {
        let camera = [100.0, -50.0, 2.0];
        let quad = |x: f32| Shape { corners: [[x, 5.0, 0.0, 0.0], [x + 2.0, 5.0, 0.0, 0.0], [x + 2.0, 5.0, 1.0, 0.0], [x, 5.0, 1.0, 0.0]], n: 4 };
        let mut l = PortalList::default();
        assert!(l.add(Portal::new(&quad(0.0), camera, 1)));
        assert!(l.add(Portal::new(&quad(3.0), camera, 1)));
        // The same openings next frame, seen from a camera 1 m on (camera-relative positions 1 m less).
        let moved = [101.0, -50.0, 2.0];
        let back = |s: Shape| Shape { corners: s.corners.map(|c| [c[0] - 1.0, c[1], c[2], c[3]]), n: 4 };
        assert!(!l.add(Portal::new(&back(quad(0.0)), moved, 2)));
        assert!(!l.add(Portal::new(&back(quad(3.0)), moved, 2)));
        assert_eq!(l.len(), 2);
        let p = &l.portals()[0];
        assert_eq!((p.seen, p.first_frame, p.last_frame), (2, 1, 2));
        assert_eq!(p.centre, [101.0, -45.0, 2.5]);
        assert_eq!(p.size, [2.0, 1.0]);
        assert!((p.normal[1].abs() - 1.0).abs() < 1e-6);
        assert_eq!(l.near([101.0, -45.0, 2.5], 1.0).count(), 1);
        let r = l.records([101.0, -45.0, 2.5], 10.0, 8);
        assert_eq!(r.len(), 2);
        assert_eq!(&r[0][0..4], &[100.0, -45.0, 2.0, 4.0]);
        assert_eq!(std::mem::size_of_val(&r[0]), RECORD_BYTES);
        l.expire(3);
        assert!(l.is_empty());
    }

    /// The openings of a room left go once not drawn since another room was entered and for long enough; a draw the
    /// title culled to a few of the room's openings starts no other room.
    #[test]
    fn rooms_left_are_let_go() {
        let quad = |x: f32| Shape { corners: [[x, 5.0, 0.0, 0.0], [x + 2.0, 5.0, 0.0, 0.0], [x + 2.0, 5.0, 1.0, 0.0], [x, 5.0, 1.0, 0.0]], n: 4 };
        let mut live = Live::default();
        let draw = |live: &mut Live, frame: u64, xs: &[f32]| {
            if live.frame != frame {
                live.close();
                live.frame = frame;
            }
            live.draws += 1;
            for &x in xs {
                let p = Portal::new(&quad(x), [0.0; 3], frame);
                live.shapes += 1;
                if live.world.add_from(p).is_some_and(|b| b >= live.room_since && b < frame) {
                    live.same_room = true;
                }
            }
        };
        let t0 = std::time::Instant::now();
        let at = |s: f32| t0 + std::time::Duration::from_secs_f32(s);
        // The first room: three openings, then a draw culled to one of them.
        draw(&mut live, 1, &[0.0, 3.0, 6.0]);
        draw(&mut live, 2, &[3.0]);
        draw(&mut live, 3, &[3.0]);
        live.close();
        assert_eq!(live.room_since, 1);
        for f in 1..=600 {
            live.forget(f, at(f as f32 / 30.0));
        }
        assert_eq!(live.world.len(), 3, "a culled draw keeps the room's openings");
        // Another room: none of its openings drawn before.
        draw(&mut live, 601, &[50.0, 53.0]);
        draw(&mut live, 602, &[50.0]);
        live.close();
        assert_eq!(live.room_since, 601);
        live.forget(630, at(21.0));
        assert_eq!(live.world.len(), 2);
        assert!(live.world.portals().iter().all(|p| p.centre[0] > 40.0));
    }

    #[test]
    fn camera_and_constants() {
        let mut cb0 = vec![0u8; CB0_BYTES];
        for (k, v) in [5366.29f32, -3484.22, -67.33].iter().enumerate() {
            cb0[CAMERA_AT + k * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(camera_of(&cb0), Some([-5366.29, 3484.22, 67.33]));
        assert_eq!(camera_of(&cb0[..0xc4]), None);
        let block = cb0.clone();
        let view = View::Constant(block.as_ptr() as u64, block.len() as u32);
        assert_eq!(constant_bytes(&view, CAMERA_AT, 12).as_deref(), Some(&block[CAMERA_AT..CAMERA_AT + 12]));
        assert_eq!(constant_bytes(&view, 470, 64).map(|b| b.len()), Some(10));
        assert_eq!(constant_bytes(&view, 500, 4), None);
    }

    /// A synthetic draw of a room's size through the whole path but the list: the frame's set and the world list.
    #[test]
    fn delivered_into_the_world_list() {
        let mut verts = Vec::new();
        for i in 0..189 {
            let x = i as f32 * 0.5;
            let (a, b, c, d) = ([x, 5.0, 0.0, 0.0], [x + 0.4, 5.0, 0.0, 0.0], [x + 0.4, 5.0, 1.0, 0.0], [x, 5.0, 1.0, 0.0]);
            verts.extend_from_slice(&[a, b, c, a, c, d]);
        }
        let mut cb0 = vec![0u8; CB0_BYTES];
        cb0[CAMERA_AT..CAMERA_AT + 4].copy_from_slice(&(-10.0f32).to_le_bytes());
        let d = Draw { frame: 77, topology: TRIANGLES, count: verts.len() as u32, first: 0, address: 0, size: 0, stride: 16, offset: 0, format: 2, cb0 };
        delivered(d, rgba(&verts));
        {
            let mut g = lock(&LIVE);
            let live = g.as_mut().unwrap();
            assert_eq!((live.shapes, live.vertices), (189, 1134));
            live.close();
            assert_ne!(live.logged, 0);
        }
        let w = world();
        assert!(w.len() >= 189);
        assert!(w.iter().any(|p| (p.centre[0] - 10.2).abs() < 1e-4 && p.centre[1] == 5.0 && p.centre[2] == 0.5));
    }
}
