//! Screen probes without their rays, on a host without ray queries
//! (`LARP_SCREEN_PROBES=title` keeps the title's programs).
//!
//! On such a host every probe ray misses. The ray programs cost about 5.7 ms
//! a frame at 1920x1088, most of it the activation of rays. Here they are
//! left out (`crate::pipeline::make`, by entry name: [`LEFT_OUT`]), and the
//! two filters that turned their results into the probes' state, the inject
//! and the spatial filter, are not run: our pass writes, at each of their
//! dispatches, every output a later program reads.
//!
//! | program | view | bytes a probe | value |
//! |---|---|---|---|
//! | inject | t1+10 | 2 | 63 (read by both final gathers) |
//! | inject | t1+11 | 2 | 0 (flags; the responsiveness filters ping-pong it) |
//! | inject | t1+12 | 4 | 0 (means before the filter) |
//! | spatial filter | t1+10 | 2 | flags: x the samples / 8 of a traced probe, y 0 |
//! | spatial filter | t1+11 | 4 | the probe's mean light, R9G9B9E5 |
//! | spatial filter | t1+12 | 1 | 16 (ages) |
//! | spatial filter | t1+13 | image | the probes' light, 8 x 8 texels a probe |
//!
//! The light (`LARP_SCREEN_PROBES_TRACE`, on unless 0; with it the ambient
//! fill behind the combine is not drawn, its measures of the light, which
//! the holds read, still are) is traced in screen
//! space: each texel's direction is marched against the scene's depth, and
//! a hit takes the colour the upscaler was given last frame at that pixel
//! (kept at half size, [`lit`]). A ray that leaves the screen or reaches no
//! surface takes, outside a room, the sky where the camera saw it in that
//! direction, else the mean of the sky seen; inside a room (stencil bit 3 at
//! the probe's pixel, as the title marks it), the sky where the ray crossed it
//! on screen (out through a window or a door), else the mean of the probe's hits.
//! Before the trace the probes are placed as the activation of rays did:
//! to each 32 x 32 tile with a probe up to three more, at the centres of its
//! 16 x 16 quarters that the tile's probes do not represent (another plane
//! or a normal more than about 25 degrees away).
//!
//! The title's units: the light is stored x 1 / k (the 16-byte buffer the
//! filter reads at t0+23: k, 1 / k, 8, 1 / 8); the upscaler's colour is in
//! the same unit (pre-exposure 1), scaled from last frame's k (t0+38) to
//! this frame's. Records: word 0 pixel x in bits 0-12, y in 13-25 (as the
//! title's gathers read them), flags in 26-31 (bit 31: traced); word 1 the linear view depth (negative: none);
//! word 2 the world normal's bytes (255 x (n / 2 + 1 / 2)), z up. The camera
//! (ActivateProbes' t1+1, 288 bytes): A and B at 8 (depth = A / (B + 1 - d)),
//! the ray basis's rows at 16, 28 and 40 (camera-relative world direction of
//! a pixel = R (ndc, 1)), the render size at 68.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::View;
use crate::host::HostList;
use crate::lighting::PerLight;
use crate::object::This;
use windows::core::Interface;

#[path = "screenprobes_sky.rs"]
mod sky;
pub(crate) use sky::{openings_on, reflections_filled};

/// Entry names of the ray programs left out.
pub(crate) const LEFT_OUT: [&str; 6] = [
    "CS_ScreenProbes_ActivateRays",
    "CS_ScreenProbes_EvaluateRayRequests",
    "CS_ScreenProbes_GenerateRayBins",
    "CS_ScreenProbes_TraceRays",
    "CS_ScreenProbes_GenerateShaderBins",
    "CS_ScreenProbe_RayMiss",
];

/// `CS_ScreenProbes_ActivateProbes`: the scene's depth and the camera are taken at its dispatch.
const ACTIVATE: &str = "b538852f58c99307";
/// `CS_ScreenProbes_Inject`.
/// The first program of a frame that binds the title's lamps (records at t0+27, colours at t0+30, their count in
/// the constants at t1+2), after the activation and before the filter.
const LAMPS: &str = "e18931c72af42e46";
const LAMP_BYTES: u64 = 512;
const LAMPS_MOST: u32 = 384;
const INJECT: &str = "6bb493a39685ddcc";
/// `CS_ScreenProbes_RadianceSpatialFilter`.
const FILTER: &str = "8cb27ccf2d50c606";

/// A dispatch of a group a probe, in rows of the shader's `GROUPS_ROW`: a dispatch takes 65,535 groups along one side at
/// most, and the title's grid at ultra has 129,600 probes at 3840 x 2160.
fn probe_groups(probes: u64) -> (u32, u32) {
    (probes.min(GROUPS_ROW) as u32, probes.div_ceil(GROUPS_ROW) as u32)
}
const GROUPS_ROW: u64 = 32768;

/// A fill of `len` bytes: whole words, and the mask of the bytes left in one more.
fn fill_words(len: u64) -> (u32, u32) {
    ((len / 4) as u32, (1u32 << (len % 4 * 8)) - 1)
}

/// The value the inject writes a probe of t1+10 (both final gathers read it).
const MISSED: u32 = 0x003f_003f;
/// A probe's age byte after the spatial filter.
const AGES: u32 = 0x1010_1010;
/// The title's probe grids by its global illumination quality: a tile's side in pixels and the probes a tile has (the
/// activation's base probes come first, then the other sets). Medium and high, low, ultra (its table of levels).
const GRIDS: [(u32, u32); 3] = [(32, 4), (32, 2), (8, 1)];

/// The grid (tile, sets) of `probes` probes over a view of `width` x `height`. A count none of [`GRIDS`] gives is
/// taken for the first's, if it can be: the view may be smaller than the one the title sized its buffers for.
fn grid(probes: u64, width: u32, height: u32) -> Option<(u32, u32)> {
    let of = |(tile, sets): (u32, u32)| u64::from(width.div_ceil(tile)) * u64::from(height.div_ceil(tile)) * u64::from(sets);
    let found = GRIDS.into_iter().find(|g| of(*g) == probes);
    found.or((probes % u64::from(GRIDS[0].1) == 0).then_some(GRIDS[0]))
}

mod carshade;
mod histfill;
mod kept;
mod lampterm;
mod score;
mod simple;
mod street;
mod switch;
mod terms;
mod worldcache;
pub(crate) use score::{
    LIT_PROGRAM as SCORE_LIT_PROGRAM, after_wanted as score_after, dispatched as score_dispatched, drawn as score_drawn, on as score_on,
    upscaled as score_upscaled,
};
pub(crate) use histfill::{after_wanted as history_fill_after, dispatched as history_fill_dispatched};
pub(crate) use worldcache::{emitters as cache_emitters, emitters_wanted as cache_emitters_wanted};

static TAKEN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static TRACED: AtomicU64 = AtomicU64::new(0);
static UNTRACED: AtomicU64 = AtomicU64::new(0);

/// Whether the probes' rays are left out and our pass writes for their filters.
pub(crate) fn fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let kept = std::env::var("LARP_SCREEN_PROBES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("title"));
        let on = !kept && !larp_shader::emit::host_ray_queries();
        if on {
            tracing::info!(
                trace = trace(),
                "screen probes: rays left out, our pass writes their filters' outputs (LARP_SCREEN_PROBES=title keeps them)"
            );
        }
        on
    })
}

/// Whether our pass traces the probes' light (`LARP_SCREEN_PROBES_TRACE=0`: the light is left at zero).
fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_SCREEN_PROBES_TRACE").is_ok_and(|v| v.trim() == "0"))
}

/// Whether the probes' light is traced: the ambient fill behind the combine is then not drawn (`crate::ambient`).
pub(crate) fn lights() -> bool {
    fast() && trace()
}

/// Whether a dispatch of `hash` is one our pass writes for.
pub(crate) fn replaced(hash: &str) -> bool {
    fast() && (hash == INJECT || hash == FILTER)
}

/// Whether the views of a dispatch of `hash` are wanted ([`noted`]).
pub(crate) fn watched(hash: &str) -> bool {
    fast()
        && trace()
        && ((hash == ACTIVATE && worldcache::on())
            || (hash == LAMPS && lamp_term())
            || ((hash == GATHER || resolves(hash)) && (loop_share() > 0.0 || sky::refl_share() > 0.0 || lamp_term() || simple::on()))
            || (hash == RAY_MISS && (sky_cube() || sky::wants_cube()))
            || lampterm::watched(hash)
            || worldcache::watched(hash))
}

/// `CS_FinalGather_1_1_1_0`: reads the G-buffer's colour (its one view of an RGBA8 typeless texture, sRGB).
const GATHER: &str = "940c2635dc1312f4";
/// `CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`: writes the resolved diffuse light (t1+22, R9G9B9E5 in
/// 32-bit words), which the next frame's resolve reads as its history and the tiled light as its ambient diffuse.
const RESOLVE: &str = "34fb51b8a0312e82";
/// `CS_ScreenProbes_TemporalResolve`: the same without the caustics, in its place at the low quality.
const RESOLVE_PLAIN: &str = "2fc5d11ece80c884";

fn resolves(hash: &str) -> bool {
    hash == RESOLVE || hash == RESOLVE_PLAIN
}

/// `CS_RayMiss`: runs without ray tracing too, and binds the title's sky cubes; the one of sky plus ground
/// (128 x 128 x 6, R11G11B10F) is what [`sky_cube`] reads.
const RAY_MISS: &str = "06bb6e728c7c99bf";

/// The host copy of a title texture a dispatch bound, held weakly (a frame reset makes the pools anew). The title's own
/// object is not kept: a reset frees it while lists in flight still hold the copy, and a lookup of its address then
/// waits for ever on a lock that is no lock any more.
struct Held {
    copy: std::sync::Weak<crate::resource::HostTexture>,
}
/// The G-buffer's colour as the final gather binds it, and the resolved diffuse light the probes' resolve wrote
/// last ([`loop_share`]).
static ALBEDO: Mutex<Option<Held>> = Mutex::new(None);
static RESOLVED: Mutex<Option<Held>> = Mutex::new(None);
/// The title's sky cube of sky plus ground, as its ray misses bind it ([`sky_cube`]).
static SKY_CUBE: Mutex<Option<Held>> = Mutex::new(None);

/// The views of the title's ray misses: its sky cube of sky plus ground, the one of six faces in R11G11B10F.
fn noted_sky(views: &Views) {
    let found = views.iter().find_map(|v| {
        if matches!(v.3, View::Unordered(..) | View::Placed(true, ..)) {
            return None;
        }
        let (r, t) = texture(views, v.1, v.2)?;
        // SAFETY: a live resource.
        let d = unsafe { t.texture.GetDesc() };
        (d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 6 && d.Width == u64::from(d.Height) && d.Format == DXGI_FORMAT_R11G11B10_FLOAT)
            .then_some((r, t))
    });
    let mut kept = SKY_CUBE.lock().unwrap_or_else(|e| e.into_inner());
    let new = found.as_ref().is_some_and(|(_, t)| !kept.as_ref().is_some_and(|h| h.copy.upgrade().is_some_and(|k| Arc::ptr_eq(&k, t))));
    if found.is_some() || kept.as_ref().is_none_or(|h| h.copy.upgrade().is_none()) {
        *kept = found.map(|(_, t)| Held { copy: Arc::downgrade(&t) });
    }
    if new {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 4 {
            tracing::info!("screen probes: the title's sky cube found (the set's sky cube)");
        }
    }
}

fn held(slot: &Mutex<Option<Held>>) -> Option<Arc<crate::resource::HostTexture>> {
    let kept = slot.lock().unwrap_or_else(|e| e.into_inner());
    kept.as_ref().and_then(|h| h.copy.upgrade())
}

/// The views of the final gather or the probes' resolve: what the loop's break reads ([`loop_share`]).
fn noted_loop(hash: &str, views: &Views) {
    let found = if resolves(hash) {
        texture(views, 1, 22).filter(|(_, t)| {
            // SAFETY: a live resource.
            let d = unsafe { t.texture.GetDesc() };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && matches!(d.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
        })
    } else {
        views.iter().find_map(|v| {
            let (r, t) = texture(views, v.1, v.2)?;
            // SAFETY: a live resource.
            let d = unsafe { t.texture.GetDesc() };
            (!matches!(v.3, View::Unordered(..) | View::Placed(true, ..)) && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format == DXGI_FORMAT_R8G8B8A8_TYPELESS)
                .then_some((r, t))
        })
    };
    let slot = if resolves(hash) { &RESOLVED } else { &ALBEDO };
    let mut kept = slot.lock().unwrap_or_else(|e| e.into_inner());
    let new = found.as_ref().is_some_and(|(_, t)| !kept.as_ref().is_some_and(|h| h.copy.upgrade().is_some_and(|k| Arc::ptr_eq(&k, t))));
    *kept = found.map(|(_, t)| Held { copy: Arc::downgrade(&t) });
    if new {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 6 {
            tracing::info!(hash, "screen probes: a texture for the loop's break found (the set's loop break)");
        }
    }
}

/// A buffer a dispatch binds: its host copy, title address and bytes.
#[derive(Clone)]
struct Words {
    shadow: Arc<crate::shadow::Shadow>,
    address: u64,
    len: u64,
}

impl Words {
    fn gpu(&self) -> u64 {
        self.shadow.gpu(self.address)
    }
}

type Views = [(&'static str, u8, u32, View)];

fn view(views: &Views, slot: u8, entry: u32) -> Option<&View> {
    views.iter().find(|v| v.1 == slot && v.2 == entry).map(|v| &v.3)
}

/// The buffer at `slot`/`entry`; `unordered`: only an unordered access view.
fn words(views: &Views, slot: u8, entry: u32, unordered: bool) -> Option<Words> {
    let view = view(views, slot, entry)?;
    if unordered && !matches!(view, View::Unordered(..) | View::Placed(true, ..)) {
        return None;
    }
    words_of(view)
}

fn words_of(view: &View) -> Option<Words> {
    let (copy, address, len) = crate::descriptor::host::buffer_copy(view)?;
    let shadow: Arc<crate::shadow::Shadow> = (*copy).clone();
    Some(Words { shadow, address, len })
}

/// The texture of the view at `slot`/`entry`: the title's resource and its host copy.
fn texture(views: &Views, slot: u8, entry: u32) -> Option<(This, Arc<crate::resource::HostTexture>)> {
    texture_of(view(views, slot, entry)?)
}

fn texture_of(view: &View) -> Option<(This, Arc<crate::resource::HostTexture>)> {
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    let resource = match view {
        View::Unordered(r, _, _) | View::Shader(r, _) => *r as This,
        _ => return None,
    };
    if crate::resource::buffer_bytes(resource).is_some() {
        return None;
    }
    Some((resource, crate::resource::host_copy_made(resource)?))
}

fn image(views: &Views, slot: u8, entry: u32) -> Option<Arc<crate::resource::HostTexture>> {
    let (_, texture) = texture(views, slot, entry)?;
    // SAFETY: a live resource.
    let d = unsafe { texture.texture.GetDesc() };
    let ok = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1
        && matches!(d.Format, DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_UINT)
        && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0;
    ok.then_some(texture)
}

/// The scene's depth in the table the title shares between a frame's programs (slot 0).
const DEPTH_AT: (u8, u32) = (0, 58);

/// Views the pass for `hash` takes from the title's shared table that the title's program does not name.
///
/// ActivateProbes and the filter are recorded in lists of their own, on whichever threads take them: which of the two
/// is recorded first is not the order the card runs them in. So nothing of the filter's inputs is remembered from
/// ActivateProbes' dispatch; both bind the same table for the frame, and the filter names the rest itself.
pub(crate) fn shared_views(hash: &str) -> &'static [(u8, u32)] {
    if hash == FILTER { &[DEPTH_AT] } else { &[] }
}

/// The frame's views the trace reads, all of the filter's own dispatch ([`shared_views`]).
struct Bound<'a> {
    depth: &'a View,
    /// ActivateProbes' t1+1.
    camera: &'a View,
    /// The probe records ActivateProbes wrote this frame (its t1+5), which the later programs read. The filter's
    /// t1+4 is the frame's before.
    records: &'a View,
    /// The title's frame constants: the camera's world position at byte 944.
    globals: Option<&'a View>,
}

fn bound(views: &Views) -> Result<Bound<'_>, &'static str> {
    Ok(Bound {
        depth: view(views, DEPTH_AT.0, DEPTH_AT.1).ok_or("no depth at t0+58")?,
        camera: view(views, 1, 3).ok_or("no camera at t1+3")?,
        records: view(views, 0, 35).ok_or("no records at t0+35")?,
        globals: view(views, 0, 28),
    })
}

/// The title's lamps as last bound: records, colours, count and the frame.
static LAMPS_SEEN: Mutex<Option<(Words, Words, u32, u64)>> = Mutex::new(None);

/// the set's lamps' level: a ray of a probe inside a room that reaches nothing on screen takes the level the
/// room's bounce of the title's lamps reaches (`screenprobes_lamps.hlsli`). With `LARP_LIGHT_SET`, else off.
pub(crate) fn lamp_term() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("lamps' level", "1").is_some_and(|v| v.trim() == "1"))
}

/// A dispatch whose bindings the layer's lighting takes something from ([`watched`]), with the views of its tables.
pub(crate) fn noted(hash: &str, views: &Views) {
    if hash == GATHER || resolves(hash) {
        noted_loop(hash, views);
        return;
    }
    if hash == RAY_MISS {
        noted_sky(views);
        return;
    }
    if lampterm::noted(hash, views) {
        return;
    }
    if worldcache::watched(hash) {
        worldcache::noted(hash, views);
        return;
    }
    if hash == LAMPS {
        let records = words(views, 0, 27, false);
        let colours = words(views, 0, 30, false).filter(|w| w.len >= u64::from(LAMPS_MOST) * 16);
        let count = match view(views, 1, 2) {
            // SAFETY: title memory of a constants view of at least 16 bytes, the block the title wrote for this
            // dispatch (the layer reads constants from title memory the same way).
            Some(View::Constant(address, size)) if *address != 0 && *size >= 16 => Some(unsafe { ((*address + 12) as *const u32).read_unaligned() }),
            _ => None,
        };
        let mut seen = LAMPS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        *seen = match (records, colours, count) {
            (Some(r), Some(c), Some(n)) if n <= LAMPS_MOST && r.len >= u64::from(n) * LAMP_BYTES => Some((r, c, n, crate::frame::current())),
            _ => None,
        };
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(found = seen.is_some(), count = ?count, "screen probes: the title's lamps for the probes (the set's lamps' level)"));
        return;
    }
    worldcache::note_globals(&words(views, 0, 28, false).filter(|w| w.len >= 956));
}

/// What one dispatch writes: buffers with a value, an image cleared, and for the filter the trace.
struct Plan {
    fills: Vec<(Words, u32)>,
    clear: Option<Arc<crate::resource::HostTexture>>,
    probes: u64,
    /// The filter's trace, or why this dispatch has none (its probes are left at zero).
    trace: Option<Result<Trace, &'static str>>,
}

/// The trace's inputs and outputs.
struct Trace {
    /// The title's grid of these probes: a tile's side in pixels, the probes a tile has ([`grid`]).
    grid: (u32, u32),
    records: Words,
    k_now: Words,
    k_before: Words,
    means: Words,
    flags: Words,
    camera: Words,
    depth: This,
    depth_copy: Arc<crate::resource::HostTexture>,
    /// The title's lamps of this frame: records, colours and count.
    lamps: Option<(Words, Words, u32)>,
    /// The title's frame constants, for the camera's eye (reprojection, the occupancy grid).
    globals: Option<Words>,
}

/// The plan for a dispatch of `hash` with `views`, or why there is none.
fn plan(hash: &str, views: &Views) -> Result<Plan, String> {
    let need = |entry: u32| words(views, 1, entry, true).ok_or_else(|| format!("no buffer at t1+{entry}"));
    let (a, b, c) = (need(10)?, need(11)?, need(12)?);
    let probes = a.len / 2;
    let (per_b, per_c, value_c) = if hash == INJECT { (2, 4, 0) } else { (4, 1, AGES) };
    let lens = [a.len, b.len, c.len];
    if probes == 0 || b.len != per_b * probes || c.len != per_c * probes {
        return Err(format!("t1+10..12 hold {lens:?} bytes, not {probes} probes' 2, {per_b} and {per_c}"));
    }
    let value_a = if hash == INJECT { MISSED } else { 0 };
    let clear = if hash == FILTER { Some(image(views, 1, 13).ok_or("no 32-bit image at t1+13")?) } else { None };
    if let Some(t) = &clear {
        // The trace writes the probes in rows of the image's width / 8; those past its end are left out.
        // SAFETY: a live resource.
        let d = unsafe { t.texture.GetDesc() };
        let room = (d.Width / 8) * u64::from(d.Height / 8);
        if probes > room {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(probes, room, width = d.Width, height = d.Height, "screen probes: more probes than the probes' image holds; those past its end are not written"));
        }
    }
    let trace = if hash == FILTER && trace() { Some(traced(views, probes, &a, &b)) } else { None };
    Ok(Plan { fills: vec![(a, value_a), (b, 0), (c, value_c)], clear, probes, trace })
}

/// The trace for the filter's dispatch, or which of its inputs is missing.
fn traced(views: &Views, probes: u64, flags: &Words, means: &Words) -> Result<Trace, &'static str> {
    let bound = bound(views)?;
    let (depth, depth_copy) = texture_of(bound.depth).ok_or("no host texture of the depth")?;
    let camera = words_of(bound.camera).filter(|w| w.len >= 96).ok_or("no host copy of the camera")?;
    let records = words_of(bound.records).filter(|w| w.len == probes * 12).ok_or("no records of these probes")?;
    let globals = bound.globals.and_then(words_of).filter(|w| w.len >= 956);
    let k_now = words(views, 0, 23, false).filter(|w| w.len >= 16).ok_or("no exposure at t0+23")?;
    let k_before = words(views, 0, 38, false).filter(|w| w.len >= 16).ok_or("no exposure at t0+38")?;
    // SAFETY: a live resource.
    let d = unsafe { depth_copy.texture.GetDesc() };
    let grid = grid(probes, d.Width as u32, d.Height).ok_or("no probe grid of this count")?;
    static GRID: Mutex<Option<(u64, (u32, u32))>> = Mutex::new(None);
    if GRID.lock().unwrap_or_else(|e| e.into_inner()).replace((probes, grid)) != Some((probes, grid)) {
        tracing::info!(probes, tile = grid.0, sets = grid.1, width = d.Width, height = d.Height, "screen probes: the title's probe grid");
    }
    let lamps = LAMPS_SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|l| lamp_term() && crate::frame::current().saturating_sub(l.3) <= 1)
        .map(|l| (l.0.clone(), l.1.clone(), l.2));
    Ok(Trace {
        grid,
        records,
        k_now,
        k_before,
        means: means.clone(),
        flags: flags.clone(),
        camera,
        depth,
        depth_copy,
        lamps,
        globals: globals.filter(|_| reproject() || sky::occ_wanted() || worldcache::on() || simple::on()),
    })
}

/// A dispatch of `hash` (one [`replaced`] answers for) with the views of its
/// tables: writes what it would have written and answers true, or answers
/// false and the title's program runs.
pub(crate) fn dispatched(list: &HostList, state: &mut crate::draw::State, hash: &str, views: &Views) -> bool {
    let _light = crate::lighting::hold();
    let plan = match plan(hash, views) {
        Ok(plan) => plan,
        Err(why) => {
            if REFUSED.fetch_add(1, Relaxed) < 4 {
                tracing::warn!(hash, why, "screen probes: our pass not run, the title's filter is (LARP_SCREEN_PROBES=title keeps them)");
            }
            return false;
        }
    };
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    if TAKEN.fetch_add(1, Relaxed) < 2 {
        tracing::info!(hash, probes = plan.probes, "screen probes: our pass writes the filter's outputs");
    }
    if let Some(trace) = &plan.trace {
        let n = if trace.is_ok() { TRACED.fetch_add(1, Relaxed) } else { UNTRACED.fetch_add(1, Relaxed) };
        if let Err(why) = trace
            && (n + 1).is_power_of_two()
        {
            tracing::info!(missed = n + 1, traced = TRACED.load(Relaxed), why, "screen probes: a filter without a trace (its probes left at zero)");
        }
        if n == 0 {
            tracing::info!(
                traced = trace.is_ok(),
                "screen probes: the probes' light traced in screen space (or left at zero: an input of this frame's was not bound)"
            );
        }
    }
    record(list, &host.device, pass, &plan);
    state.after_foreign(list);
    true
}

/// Our root signature, pipelines and views.
struct Pass {
    root: ID3D12RootSignature,
    /// The root signature's serialized description (our pipelines' blobs are named by it).
    root_bytes: Vec<u8>,
    fill: ID3D12PipelineState,
    clear: ID3D12PipelineState,
    lit: ID3D12PipelineState,
    sky: ID3D12PipelineState,
    place: ID3D12PipelineState,
    trace: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    keep_view: ID3D12PipelineState,
    lamp_level: ID3D12PipelineState,
    filter: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    /// A buffer of ours for the root views a pipeline does not use.
    spare: ID3D12Resource,
    /// The mean colour of the sky seen (three floats, then a count), carried from frame to frame.
    sky_mean: ID3D12Resource,
    /// Which mirror rays leave the room, a word a cell of 2 x 2 pixels ([`exits`]).
    exits: ID3D12Resource,
    /// The filter's working buffer and the probes it holds the texels of, made where the filter is on.
    filtered: Mutex<Option<(ID3D12Resource, u64)>>,
    /// The light store's room mean, fill, the log's zeroing and the adaptive emitters, made with
    /// `LARP_PROBE_WORLD_CACHE` on ([`worldcache`]).
    cache: Option<[ID3D12PipelineState; 4]>,
    /// The light kept by its place in the world ([`kept`]).
    kept: Option<kept::Kept>,
    /// The street's light by place, with `LARP_PROBE_STREET_LIGHT` ([`street`]).
    street: Option<street::Street>,
    /// The vehicles' shade on the ground, with `LARP_PROBE_CAR_SHADE` ([`carshade`]).
    cars: Option<ID3D12PipelineState>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// Last frame's lit colour at half size, ours: RGBA16F, always in the unordered access layout.
struct History {
    texture: ID3D12Resource,
    width: u32,
    height: u32,
    /// The frame it was last written in.
    frame: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for History {}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

/// Views a pass takes from our heap: t0 depth, t1 stencil, t5 colour, u1 image, u2 history, t9 the G-buffer's
/// colour, t10 the resolved diffuse light, t11 the title's sky cube, u8 the sky term's occupancy grid, t12 the room's openings,
/// t13..t15 the lamps' light list and shadow masks ([`lampterm`]).
const TABLE: u32 = 13;
/// Passes' views in our heap, used as a ring.
const SLOTS: u32 = 64;
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Root parameters: 0 constants, 1 table, then root views.
const P_CONSTANTS: u32 = 0;
const P_TABLE: u32 = 1;
const P_WORDS: u32 = 2; // u0
const P_CAMERA: u32 = 3; // t2
const P_K_NOW: u32 = 4; // t3
const P_K_BEFORE: u32 = 5; // t4
const P_RECORDS: u32 = 6; // u3
const P_MEANS: u32 = 7; // u4
const P_FLAGS: u32 = 8; // u5
const P_SKY: u32 = 9; // u6
const P_LAMPS: u32 = 10; // t6
const P_COLOURS: u32 = 11; // t7
// Root parameter 12 (u7) is no longer read; it stays so the root signature keeps its layout.
const P_GLOBALS: u32 = 13; // t8
const P_G4: u32 = 14; // b1, the sky term's constants
const G4_CONSTANTS: u32 = 10;
/// The sky's and the room's means (256 bytes), then 64 x 64 texels of 16 bytes no longer read (kept so the offsets stay).
/// Then the lamps' level and the openings' share of it (`screenprobes_lamps.hlsli`, 80 bytes), then the street's light
/// by place ([`street`]).
const SKY_BYTES: u64 = 256 + 64 * 64 * 16 + 96 + kept::BYTES + street::BYTES;
const CONSTANTS: u32 = 28;
/// The hygiene bits of the trace's constant 24 (the shader's `HY_*`).
const HY_RESET: u32 = 1;

const SOURCE: &str = include_str!("screenprobes.hlsl");
/// The pass's source with `screenprobes_sky.hlsli` and the lamps' level pasted where they are named (the compiler
/// is given no files), the set's opening plane and its log turned on in the text where their switches are, and the
/// definitions of the parts that are on in front: each a text of its own, so our passes' cache keeps another entry for it.
fn source() -> &'static str {
    static S: PerLight<String> = PerLight::new();
    S.get_or_init(|| {
        let defined: Vec<&str> = [(worldcache::switched(), "WORLD_CACHE"), (terms::on(), "PROBE_TERMS"), (sky::occ_own(), "OCC_OWN"), (sky::occ_start(), "OCC_START"), (sky::occ_thin(), "OCC_THIN"), (sky::occ_no_bodies(), "OCC_NO_BODIES"), (kept::on(), "KEPT_LIGHT"), (street::on(), "STREET_LIGHT"), (carshade::on(), "CAR_SHADE")]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
        source_with(sky::opening_plane(), sky::opening_plane_log(), &defined)
    })
}

/// The shader and its pasted includes can have different checkout line endings. A splice
/// must not pick CRLF for a multi-line anchor just because an unrelated include has CRLF.
/// Keep uniform inputs unchanged; canonicalise only genuinely mixed text, only for an
/// enabled splice. Callers still return the original bytes if any anchor is not unique.
fn splice_input(text: &str) -> (String, &'static str) {
    if !text.contains("\r\n") {
        return (text.to_owned(), "\n");
    }
    if text.split_inclusive('\n').any(|line| line.ends_with('\n') && !line.ends_with("\r\n")) {
        return (text.replace("\r\n", "\n"), "\n");
    }
    (text.to_owned(), "\r\n")
}

/// The pass's text: the opening plane and its log as given, and a `#define NAME 1` line for each of `defined` before
/// it; with none of them, the text as it is. With `WORLD_CACHE` the world cache's part is pasted at its end
/// (`screenprobes_cache.hlsli`), and the trace's rays that reach nothing inside read its store
/// ([`worldcache::trace_part`]).
fn source_with(plane: bool, log: bool, defined: &[&str]) -> String {
    let mut text = lampterm::included(&SOURCE.replace("#include \"screenprobes_sky.hlsli\"", include_str!("screenprobes_sky.hlsli")));
    if plane {
        text = text.replace("static const bool OPEN_PLANE = false;", "static const bool OPEN_PLANE = true;");
    }
    if plane && log {
        text = text.replace("static const bool OPEN_PLANE_LOG = false;", "static const bool OPEN_PLANE_LOG = true;");
    }
    // (With the light kept by place the store is the emitters' alone.)
    if defined.contains(&"WORLD_CACHE") && !defined.contains(&"KEPT_LIGHT") {
        text = worldcache::trace_part(&text);
    }
    if defined.contains(&"PROBE_TERMS") {
        text = terms::trace_part(&text);
    }
    let mut head: String = defined.iter().map(|name| format!("#define {name} 1\r\n")).collect();
    if defined.contains(&"WORLD_CACHE") {
        head.push_str(include_str!("screenprobes_cache_trace.hlsli"));
    }
    if defined.contains(&"PROBE_TERMS") {
        head.push_str(include_str!("screenprobes_terms.hlsli"));
    }
    head.push_str(&text);
    if defined.contains(&"WORLD_CACHE") {
        head.push_str(include_str!("screenprobes_cache.hlsli"));
    }
    if defined.contains(&"KEPT_LIGHT") {
        kept::with(&mut head);
    }
    if defined.contains(&"STREET_LIGHT") {
        head.push_str(include_str!("screenprobes_street.hlsli"));
    }
    head
}

/// The exits' buffer: a word a cell of 2 x 2 pixels, for a scene of up to 3840 x 2176.
const EXITS_BYTES: u64 = 1920 * 1088 * 4;
/// The exits made last: cells across and down, and the frame they were made in.
static EXITS: Mutex<Option<(u32, u32, u64)>> = Mutex::new(None);

/// Whether the reflection of rays that miss is kept whole where the pixel's mirror ray leaves the room
/// through an opening (part of the lighting set): the floor before a door reflects the sky seen
/// through it, as with ray tracing, where otherwise the misses' reflection is scaled down and held
/// everywhere. Made with the probes' trace, from the same depth, stencil and camera.
pub(crate) fn miss_exits() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("reflections through openings", "1").is_some_and(|v| v.trim() == "1"))
}

/// The exits the probes' pass made last, if within two frames (the title records its lists a frame apart
/// at times, and a mask a frame old serves): the buffer (a word a cell, rows of `.1`), and the cells
/// across and down. What it found is said once, and once more if none is found for long.
pub(crate) fn exits() -> Option<(&'static ID3D12Resource, u32, u32)> {
    let _light = crate::lighting::hold();
    if !miss_exits() {
        return None;
    }
    static FOUND: AtomicU64 = AtomicU64::new(0);
    static MISSED: AtomicU64 = AtomicU64::new(0);
    let made = *EXITS.lock().unwrap_or_else(|e| e.into_inner());
    let now = crate::frame::current();
    let found = made.filter(|m| now.abs_diff(m.2) <= 2);
    let Some((across, down, frame)) = found else {
        if MISSED.fetch_add(1, Relaxed) == 600 {
            tracing::warn!(made = ?made, now, "reflections' exits: none made within two frames (the set's reflections through openings); the misses' reflection is scaled everywhere");
        }
        return None;
    };
    if FOUND.fetch_add(1, Relaxed) == 0 {
        tracing::info!(across, down, frame, now, "reflections' exits: the misses' reflection is kept whole where the mirror ray leaves the room (the set's reflections through openings)");
    }
    let host = crate::host::host()?;
    Some((&pass(&host.device)?.exits, across, down))
}

/// Whether a probe ray over an opening in the picture leaves through it only once it is as deep as
/// the opening's frame (on; `LARP_PROBE_EXIT_FRAME=0` leaves it out). Otherwise a ray passing in front
/// of a gap in curtains took the daylight beyond it, and the room showed white spots.
fn exit_frame() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PROBE_EXIT_FRAME").is_ok_and(|v| v.trim() == "0"))
}

/// Whether rays that leave through an opening are held to 8 x the geometric mean of the probe's
/// rays, as bright hits are (on; `LARP_PROBE_EXIT_CAP=0` leaves it out): a probe that caught an
/// opening with a few rays only took its full daylight on them, a spot on the wall.
fn exit_cap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PROBE_EXIT_CAP").is_ok_and(|v| v.trim() == "0"))
}

/// The probes' pass's hygiene, a part of the lighting set: the camera cut's reset, the kept means'
/// expiry (150 frames), the sun's disc out of the sky, light that is not finite taken out, the true exposure
/// ratio, the reprojection, the loop's break (share 1), the rays drawn within their texels and the easings by
/// time ([`frame_steps`]).
fn hygiene() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("hygiene", "1").is_some_and(|v| v.trim() == "1"))
}

/// `LARP_LIGHT_SET`: the probes' lighting set (on; `0` or `off` turns it off; it acts only without ray queries):
/// the hygiene, the loop break, the sky cube, the lamps' level, the sky term, the openings, the reflections' fill,
/// the probe filter, the fill for rejected hits, the robustness rules, the openings' solid-angle fill, the window
/// exit rules, the ceiling and firefly clamp, the quick occupancy carve, the local hold, the lamps' level held steady
/// and capped against single probes, and the reflections through openings.
fn light_set() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        // Not with the simple light, which takes the place of all of it.
        !simple::on() && std::env::var("LARP_LIGHT_SET").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
    })
}

/// A part of the lighting set (named for the log and the code): `set` under [`light_set`], else none.
fn switch(_part: &str, set: &str) -> Option<String> {
    light_set().then(|| set.to_string())
}

/// A part of the hygiene (named for the code): on with [`hygiene`].
fn hygiene_part(_part: &str) -> bool {
    hygiene()
}

/// Whether a reset the upscaler is asked for (a camera cut) also resets the probes' pass
/// (part of the lighting set): the next trace reads no kept colour, and the sky's, the room's and the
/// outdoor surfaces' kept means are dropped. Otherwise the first frames after a cut are lit by the view before it.
fn cut_reset() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| hygiene_part("cut reset"))
}

/// How many traces a kept mean (the sky's, the room's, the outdoor surfaces', the lamps' level) lasts without
/// being refreshed before it is dropped ([`MEAN_LIFE`] with the hygiene; without it 0, kept for ever while nothing
/// of its kind is in view, as a day sky was held at night).
fn mean_expire() -> u32 {
    static FRAMES: PerLight<u32> = PerLight::new();
    *FRAMES.get_or_init(|| if hygiene() { MEAN_LIFE } else { 0 })
}
/// Whether the pass's easings and the kept means' ages go by the time between traces, not by the trace
/// (part of the lighting set): the shader takes the time since the trace before as
/// frames at 30 a second (between a quarter and 8), so at 8 frames a second a kept mean follows a change as fast in
/// seconds as at 30, and a mean's life ([`MEAN_LIFE`]) is five seconds at any rate. Otherwise 0: a step a trace.
fn frame_steps() -> f32 {
    static ON: PerLight<bool> = PerLight::new();
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if !*ON.get_or_init(|| hygiene_part("time steps")) {
        return 0.0;
    }
    let now = std::time::Instant::now();
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
    last.map_or(1.0, |l| (now.duration_since(l).as_secs_f32() * 30.0).clamp(0.25, 8.0))
}

/// A kept mean's life with the hygiene: five seconds at 30 frames a second.
const MEAN_LIFE: u32 = 150;
const HY_EXPIRE: u32 = 2;

/// Whether the sky the probes read is held under four times the sky's kept mean, as the ambient pass's sky
/// level is (part of the lighting set): in the kept mean and where a ray reads the sky on screen. Otherwise a
/// texel looking at the sun took the sun's disc, and the mean carried it.
fn sun_clamp() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| hygiene_part("sun clamp"))
}
const HY_SUN: u32 = 4;

/// Whether light that is not finite is taken as none, where a probe ray reads it and before the probes' light
/// is written for the title's filters and resolve (part of the lighting set). One NaN or infinity spreads
/// through a probe's cap and mean, and through the resolve's history.
fn scrub() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| hygiene_part("scrub"))
}
const HY_SCRUB: u32 = 8;

/// Whether the kept colour is brought to this frame's units by the true ratio of the two frames' exposures
/// (part of the lighting set). Off, a ratio past 0.25..4 (an exposure jump of 2 EV or more between two
/// frames: a door, a cut) is taken as 1, and the bounce light is that many times too bright or too dark for
/// a frame, which the title's resolve then keeps for some 16 frames. On, a ratio past 8 EV or not finite is a
/// unit read wrong, and the kept colour is not read that frame.
fn true_scale() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| hygiene_part("true scale"))
}
const HY_SCALE: u32 = 16;

/// Whether a probe ray reads last frame's colour where what it reached was in last frame's view
/// (part of the lighting set): reprojected with last frame's camera (its basis, its world position from
/// the title's frame constants) and checked against last frame's depth within 5%; a surface last frame did not
/// show there counts as reaching nothing. Off, hits, exits through openings and the sky on screen read last
/// frame's colour at this frame's pixel, and a moving camera fetched another surface's light. The simple light keeps
/// the picture's light by place the same way.
fn reproject() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| simple::on() || hygiene_part("reproject"))
}
const HY_REPROJECT: u32 = 32;
const HY_EYE: u32 = 64;

/// The share of our own indirect light taken out of what a probe ray reads back
/// (0.75 in the lighting set; off: 0). The colour the rays read is last frame's lit picture,
/// and its light is the title's direct light plus the albedo times the diffuse light the title's probe
/// resolve made from our probes: our own light comes round again, frame after frame (a loop gain of 0.3 to 0.7
/// was measured in a room), which slows every change of light by that loop and holds a room at a dark fixed
/// point. With this, a ray reads last frame's colour less the share x the G-buffer's colour (this frame's, at
/// the pixel the ray reached) x the resolved diffuse light (last frame's, where that surface was), never below
/// zero: what is left is the direct light, the sky and the emissive surfaces.
fn loop_share() -> f32 {
    static SHARE: PerLight<f32> = PerLight::new();
    *SHARE.get_or_init(|| {
        match switch("loop break", "0.75").and_then(|v| v.trim().parse::<f32>().ok()) {
            Some(s) if s.is_finite() && s > 0.0 => s.min(1.0),
            Some(_) => 0.0,
            None => if hygiene() { 1.0 } else { 0.0 },
        }
    })
}
const HY_LOOP: u32 = 128;

/// Whether each probe ray is drawn at a place within its texel's cell, another each frame and probe
/// (part of the lighting set): the title's temporal resolve (up to 16 frames) then averages each texel over
/// its solid angle. Off, the 64 directions of a probe are the same every frame, and the resolve has nothing to
/// average: the grain stays fixed in place.
fn jitter() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| hygiene_part("jitter"))
}
const HY_JITTER: u32 = 256;

/// Whether a probe ray outside that reaches nothing takes the title's sky cube in its direction where no kept
/// sky mean is held (part of the lighting set): before any sky was seen,
/// after a cut's reset, or once the hygiene's expiry dropped the mean (looking down for long outdoors).
/// Otherwise those rays take no light, and outdoor probes go dark. The cube is the one the title's ray misses
/// bind (sky plus distant ground), at the title's own scale of 8 to the scene's units.
fn sky_cube() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("sky cube", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_SKY_CUBE: u32 = 512;

/// The probes' spatial filter (the radius in tiles; with the lighting set 2 at a render height of
/// [`FILTER_WIDE_ROWS`] or more and 1 below, else 0, off): each probe's texels are blended with those
/// of its neighbours in the tiles about (the same plane, a close normal, the same side of a room's wall and of the
/// player's figure), each neighbour's texel weighted by how close the direction to its hit is to the texel's. The
/// trace's grain spread over a few probes, its light moved, not made. A tile is 32 pixels at any size, so at a low
/// render height the radius is less.
fn filter_on() -> bool {
    light_set()
}
/// The filter's radius at a render height of `height` rows.
fn filter_radius(height: u32) -> u32 {
    if !light_set() { 0 } else if height >= FILTER_WIDE_ROWS { 2 } else { 1 }
}
const FILTER_WIDE_ROWS: u32 = 900;
const HY_FILTER1: u32 = 1 << 10;
const HY_FILTER2: u32 = 1 << 11;
/// The filter's working buffer: 8 bytes a texel of 64 for this many probes to begin with (ultra has more on a large
/// screen: [`Pass::filter_words`]), and at most for [`FILTER_MOST`] (64 MB; the title's largest is 129,600 at 4K).
const FILTER_PROBES: u64 = 32768;
const FILTER_MOST: u64 = 131_072;

/// The probes the filter's buffer is made for, where it holds `have` and `probes` are asked: none past the most.
fn filter_room(have: u64, probes: u64) -> Option<u64> {
    if probes <= have { Some(have) } else { (probes <= FILTER_MOST).then(|| probes.next_multiple_of(FILTER_PROBES)) }
}

/// Whether a probe ray whose hit last frame did not show (part of the lighting set), and outside a hit with no kept
/// colour, takes the brighter of the probe's valid hits' mean and the surface's G-buffer colour times its level (inside
/// the room's level, outside the sky cube's ground level) in place of the rule of a ray that reaches nothing
/// (part of the lighting set): a surface the player's figure covered last frame no
/// longer reads as a hole in the room's light.
fn reject_fill() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("reject fill", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_REJECT_FILL: u32 = 1 << 12;

/// The pass's robustness (part of the lighting set): a camera cut takes the room's level
/// whole from that frame (it was left at zero for a frame); a trace whose camera is more than [`EYE_JUMP`] metres from
/// the main view's, with no cut, reads the kept state but adds nothing to it (no occupancy grid, kept view, sums or
/// means) until the jump is a cut or lasts [`EYE_FRAMES`] traces, and the openings uploaded are those about the trace's
/// own camera; the sun is held under the sky cube's level where no sky mean is kept; a gap of more than half a second
/// between traces (a loading screen) is taken as a cut; openings of rooms left are let go ([`crate::portals`]).
pub(crate) fn robust() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("robust", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_ROBUST: u32 = 1 << 13;

/// Whether the openings' light in the room's level is worked out from their solid angles (the sum over the openings a
/// probe inside sees of the share left open x the solid angle x their light / 2 pi), not from the probe's rays that
/// reach nothing on screen, and a ray out of the room through the grid keeps the room's level where that is brighter
/// (part of the lighting set). Otherwise the room's daylight followed what was on
/// screen, and an opening was dropped for a probe whose ray that looked at it hit a surface. Its own fitted fill.
fn open_solid() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("open solid", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_OPEN_SOLID: u32 = 1 << 15;
const HY_HOLD: u32 = 1 << 14;

/// Whether a probe ray inside that reaches a surface, or leaves through an opening, is held under a soft ceiling of the
/// light the room's rays are known to get (part of the lighting set): 12 x the room's
/// level on the room's own surfaces, 8 x the brighter of it and the street's or the sky's level that way through an
/// opening. Otherwise a ray through a window at night that met a
/// street lamp, a car's lights or a sign took its whole colour: white spots on the walls.
fn ceiling() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("ceiling", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_CEIL: u32 = 1 << 20;

/// Whether the probes' filter holds each sample of a probe inside a room under 4 x the texel's robust mean over the probe and its neighbours
/// (part of the lighting set): a lone bright texel
/// is spread as a mild one, not as a speck.
fn firefly() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("firefly", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_FIREFLY: u32 = 1 << 21;

/// Whether the occupancy grid's carve takes a quarter of its pixels a frame, another quarter each frame, stepped a
/// whole cell at a time and not writing a cell already empty (part of the lighting set). Otherwise every fourth pixel's ray each frame, at half a cell.
fn occ_quick() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("occ quick", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_OCC_QUICK: u32 = 1 << 22;

/// Whether a probe ray's hit is held under 8 x the light around the probe on screen (part of the lighting set): the brighter of the kept colour's geometric mean about
/// the probe's pixel, the probe's own hits' where it has 8 or more, and the room's level inside, by a soft knee.
/// Otherwise a probe facing open air, with few hits, took a lamp's disc seen on screen whole: white spots that came
/// and went on the surfaces near a bright lamp.
fn local_cap() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("local cap", "1").is_some_and(|v| v.trim() == "1"))
}
const HY_LOCAL_CAP: u32 = 1 << 23;

/// Whether the room's and the street's levels hold steady (part of the lighting set; `LARP_PROBE_STEADY_LEVEL=0` leaves it out): the lamps' level is
/// worked out over the same probes every frame, not another eighth of them each frame, and the lamps' level, the
/// room's colour and the openings' light inside follow a change of less than 1 EV by 0.08 a frame (at 30 a second),
/// a larger one as before. Otherwise at night the whole indirect light stepped up and down by a few hundredths of an
/// EV every frame, up to 0.2, as the probes near a lamp came into the sample and went out of it.
fn steady_level() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| light_set() && !std::env::var("LARP_PROBE_STEADY_LEVEL").is_ok_and(|v| v.trim() == "0"))
}
const HY_STEADY: u32 = 1 << 24;

/// Whether one probe's lamps' light may count for at most 4 times the frame's mean of its side, inside or outside
/// (part of the lighting set; `LARP_PROBE_LAMP_OUTLIER=0` leaves it out): otherwise one probe on or beside a lamp (a street light, a car's headlight)
/// carried the street's level up by as much as 9 EV in a frame as the camera turned, and with it the whole indirect
/// light, the player's figure left dark behind it for a second.
fn lamp_outlier() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| light_set() && !std::env::var("LARP_PROBE_LAMP_OUTLIER").is_ok_and(|v| v.trim() == "0"))
}
const HY_LAMP_OUTLIER: u32 = 1 << 25;
/// How far (metres) the camera may move between traces and stay the main view, and how many traces a jump must last
/// to be taken as the main view.
const EYE_JUMP: f32 = 8.0;
const EYE_FRAMES: u32 = 3;
/// A gap between traces taken as a cut (seconds).
const GAP_CUT: f32 = 0.5;

/// The main view's camera, and how many traces in a row were away from it.
#[derive(Default)]
struct MainEye {
    at: Option<[f32; 3]>,
    away: u32,
}

impl MainEye {
    /// The trace's camera `eye` (None: not read), a cut or not: whether the trace only reads the kept state.
    fn hold(&mut self, eye: Option<[f32; 3]>, cut: bool) -> bool {
        let Some(e) = eye else { return false };
        let jumped = self.at.is_some_and(|m| (0..3).map(|k| (e[k] - m[k]).powi(2)).sum::<f32>() > EYE_JUMP * EYE_JUMP);
        if jumped && !cut && self.away + 1 < EYE_FRAMES {
            self.away += 1;
            return true;
        }
        *self = MainEye { at: Some(e), away: 0 };
        false
    }
}

/// The camera's world position in the title's frame constants (byte 944), read from title memory now; None where it
/// cannot be read or is not finite.
fn eye_of(globals: &Words) -> Option<[f32; 3]> {
    if globals.len < 956 {
        return None;
    }
    let from = crate::pieces::readable(globals.address + 944, 12, crate::pieces::Reader::Constants);
    let mut b = [0u8; 12];
    if !crate::safecopy::copy_known(from as *const u8, b.as_mut_ptr(), 12) {
        return None;
    }
    let e: [f32; 3] = std::array::from_fn(|k| f32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap_or_default()));
    e.iter().all(|v| v.is_finite()).then_some(e)
}

/// Seconds since the trace before (0 for the first).
fn trace_gap() -> f32 {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now).map_or(0.0, |l| now.duration_since(l).as_secs_f32())
}

/// A reset asked of the upscaler since the last trace ([`lit`], [`cut_reset`]).
static CUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the pass, and the sky term's pipelines, where this run uses them (`crate::ours::warm`); whether it did.
pub(crate) fn warm(device: &ID3D12Device) -> bool {
    if !fast() {
        return false;
    }
    let made = pass(device);
    if let Some(pass) = made {
        sky::warm(device, pass);
        simple::pipe(device, pass);
    }
    made.is_some()
}

/// Makes everything `light` is drawn with (`crate::lighting`): whether it can be.
pub(crate) fn make(light: crate::lighting::Light) -> bool {
    if !lights() {
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    let _light = crate::lighting::hold_to(light);
    let Some(pass) = pass(&host.device) else { return false };
    sky::warm(&host.device, pass);
    !simple::on() || simple::pipe(&host.device, pass).is_some()
}

/// The pass of the light held (`crate::lighting`).
fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: PerLight<Option<Pass>> = PerLight::new();
    PASS.get_or_init(|| {
        crate::lighting::used();
        // One root signature for both lights' passes: what they share is made with either's.
        let root = PASS.any().and_then(Option::as_ref).map(|p| (p.root.clone(), p.root_bytes.clone()));
        Pass::with(device, root)
            .map_err(|e| tracing::error!("screen probes: our pass could not be made ({e}); the title's filters run"))
            .ok()
    })
    .as_ref()
}

fn root_view(kind: D3D12_ROOT_PARAMETER_TYPE, register: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn buffer(device: &ID3D12Device, bytes: u64) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    // SAFETY: a plain creation; the out pointer is ours.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut made,
        )?;
    }
    let made = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::Bind, &heap, &made);
    Ok(made)
}

impl Pass {
    #[cfg(test)]
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        Pass::with(device, None)
    }

    /// With the root signature `root` and its description where there is one already.
    fn with(device: &ID3D12Device, root: Option<(ID3D12RootSignature, Vec<u8>)>) -> windows::core::Result<Pass> {
        use windows::core::s;
        let range = |kind, register, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: register,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 2, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 5, 1, 2),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 2, 3),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 9, 2, 5),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 11, 1, 7),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 8, 1, 8),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 12, 1, 9),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 13, 3, 10),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 2),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 3),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 4),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 3),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 4),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 5),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 6),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 6),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 7),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 7),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 8),
            crate::host::root_param_constants(1, G4_CONSTANTS),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let entries = [
            s!("fill"),
            s!("clear"),
            s!("lit"),
            s!("sky_mean"),
            s!("place"),
            s!("trace"),
            s!("reflect_exits"),
            s!("keep_view"),
            s!("lamp_level"),
            s!("filter"),
        ];
        let codes = crate::ours::codes(source(), &entries, s!("cs_5_1"))?;
        // SAFETY: the descriptions point at live parameters, ranges and code;
        // the blob's bytes are used before it is dropped; plain creations
        // and queries.
        unsafe {
            let (root, root_bytes) = if let Some(have) = root {
                have
            } else {
                let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
                let blob = blob.ok_or_else(windows::core::Error::empty)?;
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
                (root, bytes.to_vec())
            };
            let made = |code: &[u8]| crate::pipeline::ours_compute(device, &root, &root_bytes, code);
            let [fill, clear, lit, sky, place, trace, reflect, keep_view, lamp_level, filter] = [
                made(&codes[0])?,
                made(&codes[1])?,
                made(&codes[2])?,
                made(&codes[3])?,
                made(&codes[4])?,
                made(&codes[5])?,
                made(&codes[6])?,
                made(&codes[7])?,
                made(&codes[8])?,
                made(&codes[9])?,
            ];
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SLOTS * TABLE,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = views.GetGPUDescriptorHandleForHeapStart().ptr;
            let spare = buffer(device, 256)?;
            let sky_mean = buffer(device, SKY_BYTES)?;
            let exits = buffer(device, if miss_exits() { EXITS_BYTES } else { 256 })?;
            let filtered = Mutex::new(if filter_on() { Some((buffer(device, FILTER_PROBES * 64 * 8)?, FILTER_PROBES)) } else { None });
            let cache = worldcache::pipelines(device, &root, &root_bytes);
            let kept = kept::made(device, &root, &root_bytes);
            let cars = carshade::pipeline(device, &root, &root_bytes);
            let street = street::made(device, &root, &root_bytes);
            Ok(Pass { root, root_bytes, fill, clear, lit, sky, place, trace, reflect, keep_view, lamp_level, filter, views, cpu, gpu, step, spare, sky_mean, exits, filtered, cache, kept, street, cars })
        }
    }

    /// The next table's slots, each made a null view of its kind.
    /// The filter's working buffer for `probes` probes, made larger once where a quality or a screen has more (the lists
    /// that use the one before keep it); none where the filter is off or the memory is not to be had.
    fn filter_words(&self, device: &ID3D12Device, probes: u64) -> Option<ID3D12Resource> {
        let mut kept = self.filtered.lock().unwrap_or_else(|e| e.into_inner());
        let have = kept.as_ref()?.1;
        let room = filter_room(have, probes);
        if let Some(room) = room.filter(|r| *r != have)
            && let Ok(made) = buffer(device, room * 64 * 8)
        {
            tracing::info!(probes, room, "screen probes: a larger buffer for the probes' filter (more probes than before)");
            *kept = Some((made, room));
        }
        kept.as_ref().filter(|(_, room)| probes <= *room).map(|(b, _)| b.clone())
    }

    fn table(&self, device: &ID3D12Device) -> (usize, u64) {
        let slot = (NEXT.fetch_add(1, Relaxed) % u64::from(SLOTS)) as u32 * TABLE;
        let cpu = self.cpu + (slot * self.step) as usize;
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * self.step) as usize };
        // SAFETY: slots of our heap; null views.
        unsafe {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R16G16B16A16_FLOAT, 0)), at(2));
            device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                at(4),
            );
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R32_UINT, 0)), at(6));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
            sky::null_views(device, at(8), at(9));
            lampterm::null_views(device, at(10), at(11), at(12));
        }
        (cpu, self.gpu + u64::from(slot * self.step))
    }
}

/// A view of the six faces of a cube as an array (read by face and texel, no sampler).
fn srv_faces(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: 6, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    }
}

fn srv(format: DXGI_FORMAT, plane: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: plane, ResourceMinLODClamp: 0.0 },
        },
    }
}

fn uav(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    }
}

/// The views of a depth texture of `format`: its depth as floats, and its stencil plane if it has one.
fn depth_views(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, Option<DXGI_FORMAT>)> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some((DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)))
        }
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => Some((DXGI_FORMAT_R32_FLOAT, None)),
        _ => None,
    }
}

/// A readable format of the upscaler's colour.
fn colour_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        _ => None,
    }
}

fn global(before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC) -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    }
}

fn barrier(list7: &ID3D12GraphicsCommandList7, before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC) {
    let g = global(before, after);
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g } };
    // SAFETY: an open list; a group pointing at a live barrier.
    unsafe { list7.Barrier(&[group]) };
}

/// Binds our heap and root signature and sets every root view: `views` by parameter, the spare buffer elsewhere.
///
/// # Safety
/// An open list; live buffers.
unsafe fn bind(l: &ID3D12GraphicsCommandList, pass: &Pass, table: u64, views: &[(u32, u64)]) {
    // SAFETY: as the function's.
    unsafe {
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRootDescriptorTable(P_TABLE, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
        let spare = pass.spare.GetGPUVirtualAddress();
        for p in P_WORDS..=P_GLOBALS {
            let own = spare;
            let at = views.iter().find(|v| v.0 == p).map_or(own, |v| v.1);
            if matches!(p, P_CAMERA | P_K_NOW | P_K_BEFORE | P_LAMPS | P_COLOURS | P_GLOBALS) {
                l.SetComputeRootShaderResourceView(p, at);
            } else {
                l.SetComputeRootUnorderedAccessView(p, at);
            }
        }
        l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, [0u32; G4_CONSTANTS as usize].as_ptr().cast(), 0);
    }
}

/// Records `plan` into `list`, between global barriers.
fn record(list: &HostList, device: &ID3D12Device, pass: &Pass, plan: &Plan) {
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return };
    let (cpu, table) = pass.table(device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    crate::cardzones::own(list, "layer: screen probes written");
    let l = &list.list();
    // The depth for the trace, readable by shaders.
    if let Some(Ok(t)) = &plan.trace {
        crate::list::uses(list, t.depth, 0x40);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; live buffers and textures the
    // list holds; our heap, root signature and pipelines, live for the
    // process.
    unsafe {
        if let Some(texture) = &plan.clear {
            device.CreateUnorderedAccessView(&texture.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
        }
        bind(l, pass, table, &[]);
        l.SetPipelineState(&pass.fill);
        for (words, value) in &plan.fills {
            let (count, tail) = fill_words(words.len);
            let constants = [*value, count, tail, 0];
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
            l.SetComputeRootUnorderedAccessView(P_WORDS, words.gpu());
            l.Dispatch((count + u32::from(tail != 0)).div_ceil(64), 1, 1);
            list.hold_copy(&words.shadow);
        }
        if let Some(texture) = &plan.clear {
            let d = texture.texture.GetDesc();
            let (width, height) = (d.Width as u32, d.Height);
            let constants = [0u32, 0, width, height];
            l.SetPipelineState(&pass.clear);
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
            l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.keep(&texture.texture);
        }
    }
    if let Some(Ok(t)) = &plan.trace {
        barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        traced_pass(list, device, pass, &list7, t, plan.probes, table, at);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    list.keep(&pass.spare);
}

/// Whether a ray of a probe inside a room also leaves through an opening that shows a surface outside
/// the room, not the sky (part of the lighting set): it takes the light seen
/// there. Without it a room whose door and windows show trees and houses gets no daylight by them.
fn exit_outdoors() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("exit outdoors", "1").is_some_and(|v| v.trim() == "1"))
}

/// Whether a ray leaves through an opening only once it is clearly behind the opening's frame, the frame
/// looked for up to 320 pixels away (part of the lighting set). Without it a ray
/// that passes in front of a wide door or window, far from its frame on screen, counts as having left through it, and
/// the room takes daylight it does not get.
fn exit_deep() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("exit deep", "1").is_some_and(|v| v.trim() == "1"))
}

/// The placement and the trace, after the fills and the image's clear (the image's view is in the table's slot 3).
#[allow(clippy::too_many_arguments)]
fn traced_pass(
    list: &HostList,
    device: &ID3D12Device,
    pass: &Pass,
    list7: &ID3D12GraphicsCommandList7,
    t: &Trace,
    probes: u64,
    table: u64,
    at: impl Fn(u32) -> D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    // SAFETY: a live resource.
    let d = unsafe { t.depth_copy.texture.GetDesc() };
    let Some((depth_format, stencil_format)) = depth_views(d.Format) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(format = d.Format.0, "screen probes: the scene's depth is of a format not read; no trace"));
        return;
    };
    let (width, height) = (d.Width as u32, d.Height);
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let history = history.as_ref().filter(|h| h.width == width.div_ceil(2) && h.height == height.div_ceil(2));
    // The first trace since the light was switched: it starts with nothing kept, and as after a cut, as the run's first does.
    let (begun, switched) = switch::began();
    if switched {
        switch::cleared(list, device, pass, list7);
    }
    // A camera cut since the last trace: the colour kept is of the view before it (and lit by its probes).
    let gap = trace_gap();
    let cut = begun || ((cut_reset() || simple::on()) && CUT.swap(false, Relaxed)) || (robust() && gap > GAP_CUT);
    // The trace's camera, and whether it only reads the kept state (away from the main view).
    let eye = if robust() || sky::occ_wanted() || simple::on() { t.globals.as_ref().and_then(eye_of) } else { None };
    static MAIN: Mutex<MainEye> = Mutex::new(MainEye { at: None, away: 0 });
    let hold = (robust() || simple::on()) && MAIN.lock().unwrap_or_else(|e| e.into_inner()).hold(eye, cut);
    // The occupancy grid's window moves only when the camera's cell does: its scroll is left out otherwise.
    static OCC_WINDOW_CELL: Mutex<Option<[i64; 3]>> = Mutex::new(None);
    let cell = eye.map(|e| e.map(|c| (c / sky::OCC_CELL).floor() as i64));
    let scroll = hold || cell.is_none() || OCC_WINDOW_CELL.lock().unwrap_or_else(|e| e.into_inner()).replace(cell.unwrap_or_default()) != cell || switched;
    // What keeps light by its place reads the kept colour after a cut too (it is the cut's own frame): without it the
    // frame had nothing to light the probes by.
    let kept_history = history.is_some_and(|h| crate::queue::presented().saturating_sub(h.frame) <= 2);
    let have_history = (!cut || simple::on()) && kept_history;
    let (history_w, history_h) = history.map_or((0, 0), |h| (h.width, h.height));
    let (tile, sets) = t.grid;
    let tiles = (probes / u64::from(sets)) as u32;
    let mut hygiene = if cut { HY_RESET } else { 0 };
    if mean_expire() > 0 {
        hygiene |= HY_EXPIRE;
    }
    if sun_clamp() {
        hygiene |= HY_SUN;
    }
    if scrub() {
        hygiene |= HY_SCRUB;
    }
    if true_scale() {
        hygiene |= HY_SCALE;
    }
    if reproject() {
        hygiene |= HY_REPROJECT | if t.globals.is_some() { HY_EYE } else { 0 };
    }
    // The loop's break: the G-buffer's colour and the resolved diffuse light, where both are bound and alive.
    let own = if loop_share() > 0.0 { held(&ALBEDO).zip(held(&RESOLVED)) } else { None };
    if own.is_some() {
        hygiene |= HY_LOOP;
    }
    if jitter() || simple::on() {
        hygiene |= HY_JITTER;
    }
    let cube = if sky_cube() || sky::wants_cube() { held(&SKY_CUBE) } else { None };
    if light_set() && sky::wants_cube() {
        // The set's sky and openings take their light from the title's sky cube: say once if it is not found.
        static WITHOUT: AtomicU64 = AtomicU64::new(0);
        if cube.is_none() && WITHOUT.fetch_add(1, Relaxed) == 300 {
            tracing::warn!("screen probes: no sky cube seen in 300 traces; the lighting set's sky term and openings give no light (LARP_LIGHT_SET)");
        }
    }
    if cube.is_some() && sky_cube() {
        hygiene |= HY_SKY_CUBE;
    }
    // The filter, where its buffer holds this frame's probes.
    let radius = filter_radius(height);
    let filtered = if radius > 0 { pass.filter_words(device, probes) } else { None };
    let filtered = filtered.as_ref();
    if filtered.is_some() {
        hygiene |= if radius >= 2 { HY_FILTER2 } else { HY_FILTER1 };
    } else if filter_on() && radius > 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(probes, most = FILTER_MOST, "screen probes: more probes than the filter's buffer holds; not filtered (the set's probe filter)"));
    }
    if reject_fill() {
        hygiene |= HY_REJECT_FILL;
    }
    if open_solid() {
        hygiene |= HY_OPEN_SOLID;
    }
    if ceiling() {
        hygiene |= HY_CEIL;
    }
    if firefly() && filtered.is_some() {
        hygiene |= HY_FIREFLY;
    }
    if occ_quick() || simple::on() {
        hygiene |= HY_OCC_QUICK;
    }
    if local_cap() {
        hygiene |= HY_LOCAL_CAP;
    }
    // The light kept by place: where the camera's own is known.
    let keeps = pass.kept.as_ref().filter(|_| simple::on() || (eye.is_some() && stencil_format.is_some()));
    if keeps.is_some() {
        hygiene |= kept::HY_KEPT;
    }
    // The street's light by place, likewise; it needs the cube for the time of day.
    let street = pass.street.as_ref().filter(|_| !simple::on() && keeps.is_some() && cube.is_some());
    if street.is_some() {
        hygiene |= street::HY_STREET;
    }
    if steady_level() {
        hygiene |= HY_STEADY;
    }
    if lamp_outlier() {
        hygiene |= HY_LAMP_OUTLIER;
    }
    if robust() {
        hygiene |= HY_ROBUST;
    }
    if hold && (robust() || simple::on()) {
        hygiene |= HY_HOLD;
    }
    if hold {
        static HELD: AtomicU64 = AtomicU64::new(0);
        let n = HELD.fetch_add(1, Relaxed);
        if n < 4 || (n + 1).is_power_of_two() {
            tracing::info!(traces = n + 1, eye = ?eye, "screen probes: a trace away from the main view reads the kept state only (the set's robust)");
        }
    }
    // The lamps' level: its inputs, bound below where they were seen.
    let lamp_inputs = if lamp_term() && t.lamps.is_some() { lampterm::inputs(width, height) } else { None };
    if let Some(i) = &lamp_inputs {
        hygiene |= i.bits;
    }
    // The room's level: the lamps' light, and with the openings (and the sky cube) the daylight they let in.
    let room_level = lamp_inputs.is_some() || (!simple::on() && sky::openings_on() && cube.is_some());
    if room_level && (own.is_some() || held(&ALBEDO).is_some()) {
        hygiene |= lampterm::HY_ALBEDO;
    }
    if carshade::on() && simple::on() {
        hygiene |= carshade::HY_CAR_SKY;
    }
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                cut_reset = cut_reset(),
                mean_expire = mean_expire(),
                sun_clamp = sun_clamp(),
                scrub = scrub(),
                true_scale = true_scale(),
                reproject = reproject(),
                loop_share = loop_share(),
                jitter = jitter(),
                sky_cube = sky_cube(),
                filter = radius,
                reject_fill = reject_fill(),
                robust = robust(),
                open_solid = open_solid(),
                ceiling = ceiling(),
                firefly = firefly(),
                occ_quick = occ_quick(),
                exit_outdoors = exit_outdoors(),
                exit_deep = exit_deep(),
                "screen probes: the pass's hygiene (the lighting set's hygiene)"
            )
        });
    }
    let constants: [u32; CONSTANTS as usize] = [
        // The frame, for the passes that draw a number by it (the fills set their own value here).
        crate::frame::current() as u32,
        // The fills' count (the trace reads none here).
        0,
        width,
        height,
        probes as u32,
        tiles,
        u32::from(have_history),
        u32::from(stencil_format.is_some()),
        STEPS,
        REACH.to_bits(),
        history_w,
        history_h,
        INTERIOR_BITS,
        u32::from(exit_frame()),
        u32::from(exit_cap()),
        u32::from(exit_outdoors()),
        tile,
        u32::from(exit_deep()),
        // The lamps' records bound: none past them is read.
        t.lamps.as_ref().map_or(0, |l| (l.0.len / LAMP_BYTES).min(u64::from(LAMPS_MOST)) as u32),
        u32::from(kept_history),
        // A slot the trace no longer reads, kept so the layout stays.
        0,
        // The world cache's store (LARP_PROBE_WORLD_CACHE; 0 without the switch).
        worldcache::trace_bits(device, t.globals.is_some()),
        // The probes' light by term counted this trace (LARP_PROBE_TERMS_LOG; 0 without the switch).
        terms::bit(),
        sets,
        hygiene,
        mean_expire(),
        loop_share().to_bits(),
        // The simple light eases what it keeps by time too.
        if simple::on() { (gap * 30.0).clamp(0.0, 8.0) } else { frame_steps() }.to_bits(),
    ];
    // SAFETY: our live buffer.
    let sky = unsafe { pass.sky_mean.GetGPUVirtualAddress() };
    let mut views = vec![
        (P_CAMERA, t.camera.gpu()),
        (P_K_NOW, t.k_now.gpu()),
        (P_K_BEFORE, t.k_before.gpu()),
        (P_RECORDS, t.records.gpu()),
        (P_MEANS, t.means.gpu()),
        (P_FLAGS, t.flags.gpu()),
        (P_SKY, sky),
    ];
    if let Some((records, colours, _)) = &t.lamps {
        views.push((P_LAMPS, records.gpu()));
        views.push((P_COLOURS, colours.gpu()));
        list.hold_copy(&records.shadow);
        list.hold_copy(&colours.shadow);
    }
    if let Some(f) = filtered {
        // SAFETY: our live buffer.
        views.push((P_WORDS, unsafe { f.GetGPUVirtualAddress() }));
        list.keep(f);
    }
    if let Some(globals) = &t.globals {
        views.push((P_GLOBALS, globals.gpu()));
        list.hold_copy(&globals.shadow);
    }
    // The world cache's store, which the trace's rays that reach nothing inside read (u7, which the trace does not
    // otherwise read) where constant 21 says so.
    if worldcache::on()
        && let Some(store) = worldcache::store(device)
    {
        // SAFETY: our live buffer.
        views.push((worldcache::P_TARGET, unsafe { store.GetGPUVirtualAddress() }));
        list.keep(store);
    }
    // the set's sky term, the set's openings: their constants, the occupancy grid and the openings.
    let mut g4 = sky::frame(list, device, pass, cube.is_some(), t.globals.is_some(), eye, at(8), at(9));
    if hold {
        // The grid's window is the main view's: not read or filled away from it.
        g4.no_grid();
    }
    sky::note_depth(&t.depth_copy);
    // What the placement writes in the records reaches the title's readers after the list.
    t.records.shadow.gpu_writes(list, t.records.address, t.records.len);
    let l = &list.list();
    // SAFETY: an open list; slots of our heap; live buffers and textures the
    // list holds; our heap, root signature and pipelines.
    unsafe {
        device.CreateShaderResourceView(&t.depth_copy.texture, Some(&srv(depth_format, 0)), at(0));
        if let Some(stencil) = stencil_format {
            device.CreateShaderResourceView(&t.depth_copy.texture, Some(&srv(stencil, 1)), at(1));
        }
        if let Some(h) = history {
            device.CreateUnorderedAccessView(&h.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
            list.keep(&h.texture);
        }
        if let Some((albedo_copy, resolved_copy)) = &own {
            crate::list::reads_kept(list, albedo_copy);
            crate::list::reads_kept(list, resolved_copy);
            device.CreateShaderResourceView(&albedo_copy.texture, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
            device.CreateShaderResourceView(&resolved_copy.texture, Some(&srv(DXGI_FORMAT_R32_UINT, 0)), at(6));
            list.keep(&albedo_copy.texture);
            list.keep(&resolved_copy.texture);
        } else if let Some(albedo_copy) = held(&ALBEDO).filter(|_| room_level || simple::on()) {
            crate::list::reads_kept(list, &albedo_copy);
            device.CreateShaderResourceView(&albedo_copy.texture, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
            list.keep(&albedo_copy.texture);
        }
        if let Some(i) = &lamp_inputs {
            lampterm::bind(list, device, i, at(10), at(11), at(12));
        }
        if let Some(cube_copy) = &cube {
            crate::list::reads_kept(list, cube_copy);
            device.CreateShaderResourceView(&cube_copy.texture, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
            list.keep(&cube_copy.texture);
        }
        bind(l, pass, table, &views);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.constants.as_ptr().cast(), 0);
        crate::cardzones::own(list, "layer: screen probes, sky mean and placement");
        // (The simple light reads no mean of the sky on screen.)
        if !hold && !simple::on() {
            l.SetPipelineState(&pass.sky);
            l.Dispatch(1, 1, 1);
        }
        l.SetPipelineState(&pass.place);
        l.Dispatch(tiles.div_ceil(64), 1, 1);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    if room_level && !hold {
        // The room's level from this frame's placed probes, before the trace reads it.
        crate::cardzones::own(list, "layer: screen probes, room level");
        // SAFETY: as above.
        unsafe {
            l.SetPipelineState(&pass.lamp_level);
            l.Dispatch(1, 1, 1);
        }
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    }
    crate::cardzones::own(list, "layer: screen probes, grids");
    // (Beside the grid's passes, which touch nothing of it.)
    if let Some(pipe) = pass.cars.as_ref().filter(|_| !hold && t.globals.is_some() && stencil_format.is_some()) {
        carshade::record(list, device, pipe, &constants);
        // The filter's buffer again, which the trace writes.
        // SAFETY: an open list with our root signature bound; live buffers.
        unsafe { l.SetComputeRootUnorderedAccessView(P_WORDS, filtered.unwrap_or(&pass.spare).GetGPUVirtualAddress()) };
    }
    sky::fill(&g4, list, list7, width, height, scroll, hygiene & HY_OCC_QUICK != 0);
    if let Some(s) = street.filter(|_| !hold) {
        crate::cardzones::own(list, "layer: screen probes, street light");
        s.record(l, || barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING));
    }
    if let Some(k) = keeps.filter(|_| !hold) {
        crate::cardzones::own(list, "layer: screen probes, light kept by place");
        k.record(l, (width, height), hygiene & HY_RESET != 0, || barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING));
    }
    crate::cardzones::own(list, "layer: screen probes, trace");
    // The simple light writes every probe itself, in the trace's place.
    // SAFETY: as above.
    unsafe {
        l.SetPipelineState(simple::pipe(device, pass).unwrap_or(&pass.trace));
        let (x, y) = probe_groups(probes);
        l.Dispatch(x, y, 1);
    }
    if filtered.is_some() {
        // The filter reads every probe's texels the trace wrote.
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        crate::cardzones::own(list, "layer: screen probes, filter");
        // SAFETY: as above.
        unsafe {
            l.SetPipelineState(&pass.filter);
            let (x, y) = probe_groups(probes);
            l.Dispatch(x, y, 1);
        }
    }
    // The probes' light by term (LARP_PROBE_TERMS_LOG), on the trace that counted: copied back and set to zero.
    if constants[22] != 0 {
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        terms::after(list, pass, list7, constants[0]);
    }
    if reproject() && history.is_some() && !hold {
        // This frame's view and depth kept for the next frame's reprojection (after the trace has read last frame's).
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        crate::cardzones::own(list, "layer: screen probes, view kept");
        // SAFETY: as above.
        unsafe {
            l.SetPipelineState(&pass.keep_view);
            l.Dispatch(history_w.div_ceil(8), history_h.div_ceil(8), 1);
        }
    }
    let (across, down) = (width.div_ceil(2), height.div_ceil(2));
    if miss_exits() && stencil_format.is_some() && u64::from(across) * u64::from(down) * 4 <= EXITS_BYTES {
        crate::cardzones::own(list, "layer: screen probes, mirror rays' exits");
        // SAFETY: as above; our live buffer.
        unsafe {
            l.SetComputeRootUnorderedAccessView(P_WORDS, pass.exits.GetGPUVirtualAddress());
            l.SetPipelineState(&pass.reflect);
            l.Dispatch(across.div_ceil(8), down.div_ceil(8), 1);
        }
        list.keep(&pass.exits);
        *EXITS.lock().unwrap_or_else(|e| e.into_inner()) = Some((across, down, crate::frame::current()));
    }
    // The opening plane's log: the openings' words the trace wrote.
    sky::plane_log(&g4, list, list7, constants[0]);
    // The title's world cache from this trace's probes (LARP_PROBE_WORLD_CACHE), with the views above still bound.
    if !hold {
        worldcache::fill(list, pass, list7);
    }
    for w in [&t.camera, &t.k_now, &t.k_before, &t.records, &t.means, &t.flags] {
        list.hold_copy(&w.shadow);
    }
    list.keep(&t.depth_copy.texture);
    list.keep(&pass.sky_mean);
}

/// Steps of a ray, and how far it reaches in metres (the steps closer together near the probe).
const STEPS: u32 = 16;
const REACH: f32 = 6.0;
/// The stencil bit the title marks a pixel inside a room with.
const INTERIOR_BITS: u32 = 0x08;

/// The upscaler's colour this frame (`crate::dlss`, `crate::fsr`; the title's resource): kept at half size for
/// the next frame's trace. `reset`: the title asked the upscaler for a reset this frame (a camera cut).
pub(crate) fn lit(list: &HostList, state: &mut crate::draw::State, colour: This, reset: bool) {
    if !fast() || !trace() || colour.is_null() {
        return;
    }
    let _light = crate::lighting::hold();
    if reset && (cut_reset() || simple::on()) {
        CUT.store(true, Relaxed);
        static CUTS: AtomicU64 = AtomicU64::new(0);
        if CUTS.fetch_add(1, Relaxed) < 4 {
            tracing::info!("screen probes: a camera cut; the next trace reads no kept colour and drops the kept means (the set's cut reset)");
        }
    }
    let Some(copy) = crate::resource::host_copy_made(colour) else { return };
    // SAFETY: a live resource.
    let d = unsafe { copy.texture.GetDesc() };
    let Some(format) = colour_view(d.Format).filter(|_| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(format = d.Format.0, "screen probes: the upscaler's colour is of a format not read; no bounce light"));
        return;
    };
    let Some(host) = crate::host::host() else { return };
    let Some(pass) = pass(&host.device) else { return };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return };
    let (width, height) = (d.Width as u32, d.Height);
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let mut kept = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_none_or(|k| k.width != w || k.height != h) {
        let Some(texture) = history_texture(&host.device, w, h) else { return };
        *kept = Some(History { texture, width: w, height: h, frame: 0 });
    }
    let Some(history) = kept.as_mut() else { return };
    crate::list::uses(list, colour, 0x40);
    let (cpu, table) = pass.table(&host.device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    let mut constants = [0u32; CONSTANTS as usize];
    constants[2] = width;
    constants[3] = height;
    constants[10] = w;
    constants[11] = h;
    // The alpha (last frame's depth) is left as it is for the reprojection.
    constants[24] = if reproject() { HY_REPROJECT } else { 0 };
    crate::cardzones::own(list, "layer: screen probes, the lit colour kept");
    let l = &list.list();
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; the title's live texture the
    // list holds and ours; our heap, root signature and pipeline.
    unsafe {
        host.device.CreateShaderResourceView(&copy.texture, Some(&srv(format, 0)), at(2));
        host.device.CreateUnorderedAccessView(&history.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
        bind(l, pass, table, &[]);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&pass.lit);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    list.keep(&copy.texture);
    list.keep(&history.texture);
    list.keep(&pass.spare);
    history.frame = crate::queue::presented();
    state.after_foreign(list);
}

/// Our half-size colour, RGBA16F, made in the unordered access layout it stays in.
/// `CS_TAA2_Resolve`, plain and upscaling: the title's own upscaler, which runs where the player's upscaler is off.
const OWN_UPSCALER: [&str; 2] = ["22f4971293b8fdcc", "df11dcd012cd7382"];

/// Whether a dispatch of `hash` is followed by [`own_upscaled`].
pub(crate) fn own_upscaler(hash: &str) -> bool {
    OWN_UPSCALER.contains(&hash) && fast() && trace()
}

/// After the title's own upscaler: its scene colour (t1+7) kept as the other upscalers' is ([`lit`]), without which
/// the probes get no light from the picture at all with the upscaler off. On a reset the title gives it that colour in
/// its history's place (t1+14).
pub(crate) fn own_upscaled(list: &HostList, state: &mut crate::draw::State, views: &Views) {
    static SAID: std::sync::Once = std::sync::Once::new();
    let Some((colour, _)) = texture(views, 1, 7) else {
        SAID.call_once(|| tracing::warn!("screen probes: the title's own upscaler without its colour at t1+7; no light from the picture"));
        return;
    };
    let reset = texture(views, 1, 14).is_some_and(|(before, _)| std::ptr::eq(before, colour));
    SAID.call_once(|| tracing::info!("screen probes: the picture's light taken at the title's own upscaler (the upscaler is off)"));
    lit(list, state, colour, reset);
}

fn history_texture(device: &ID3D12Device, width: u32, height: u32) -> Option<ID3D12Resource> {
    let device: ID3D12Device10 = device.cast().ok()?;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    // SAFETY: a plain creation; the out pointer is ours.
    let result = unsafe {
        device.CreateCommittedResource3(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            None,
            None::<&ID3D12ProtectedResourceSession>,
            None,
            &mut made,
        )
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, "screen probes: the kept colour could not be made; no bounce light");
        return None;
    }
    if let Some(made) = &made {
        crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, made);
    }
    made
}

#[cfg(test)]
mod tests {
    #[test]
    fn trace_splices_survive_mixed_include_endings() {
        let lf = super::source_with(false, false, &[]).replace("\r\n", "\n");
        let terms = super::terms::trace_part;
        let cache = super::worldcache::trace_part;
        let reference_cache = cache(&lf);
        let reference_terms = terms(&lf);
        let reference_both = terms(&reference_cache);
        assert_eq!(reference_cache.matches("from_cache = wc_ray(origin, dir, inv_k, light);").count(), 1);
        assert_eq!(reference_terms.matches("InterlockedAdd(t_gn[primary], 1);").count(), 1);
        for text in [
            lf.clone(),
            lf.replace('\n', "\r\n"),
            lf.replacen('\n', "\r\n", 1),
            lf.replace('\n', "\r\n").replacen("\r\n", "\n", 1),
        ] {
            let c = cache(&text);
            assert_eq!(c.replace("\r\n", "\n"), reference_cache);
            assert_eq!(terms(&text).replace("\r\n", "\n"), reference_terms);
            assert_eq!(terms(&c).replace("\r\n", "\n"), reference_both);
        }
        // A real missing or duplicate anchor must still reject the entire splice,
        // including on mixed input: no partially instrumented shader on failure.
        let mixed = lf.replacen('\n', "\r\n", 1);
        for (splice, anchor) in [
            (cache as fn(&str) -> String, "            light = hit_mean;\n        } else if (dir.z > -0.05) {"),
            (terms as fn(&str) -> String, "    if (gi == 0 && active) {\n        float3 s = lights[0].rgb + lights[1].rgb;"),
        ] {
            assert!(mixed.contains(anchor));
            let missing = mixed.replacen(anchor, "/* missing anchor */", 1);
            let duplicate = format!("{mixed}\n{}", anchor.replace('\n', "\r\n"));
            assert_eq!(splice(&missing), missing);
            assert_eq!(splice(&duplicate), duplicate);
        }
    }

    use windows::core::s;

    use super::*;

    /// Two frames' lists are recorded in any order between them; the filter's trace takes its own frame's depth,
    /// camera, records and constants whichever ActivateProbes was recorded last, or none yet.
    #[test]
    fn the_filter_takes_its_own_frames_views_in_any_recording_order() {
        // Stand-ins that name the frame and the place of the view.
        let at = |frame: u64, what: u64| View::Constant(frame << 8 | what, 4096);
        let shared = |frame: u64| [(28, at(frame, 1)), (35, at(frame, 2)), (58, at(frame, 3))];
        let activate = |frame: u64| {
            let mut v: Vec<(&'static str, u8, u32, View)> = shared(frame).into_iter().map(|(k, w)| ("cs", 0, k, w)).collect();
            v.extend([("cs", 1, 1, at(frame, 4)), ("cs", 1, 5, at(frame, 2))]);
            v
        };
        let filter = |frame: u64| {
            // What the title's program names, then what the pass asks of the shared table.
            let mut v: Vec<(&'static str, u8, u32, View)> =
                shared(frame).into_iter().filter(|(k, _)| *k != 58).map(|(k, w)| ("cs", 0, k, w)).collect();
            v.extend([("cs", 1, 3, at(frame, 4)), ("cs", 1, 4, at(frame - 1, 2))]);
            for &(slot, entry) in shared_views(FILTER) {
                let (_, w) = shared(frame).into_iter().find(|(k, _)| (slot, *k) == (0, entry)).unwrap();
                v.push(("cs", slot, entry, w));
            }
            v
        };
        let address = |v: &View| if let View::Constant(a, _) = v { *a } else { 0 };
        // (Frame, whether ActivateProbes): in order; the filter first; the next frame's activation between.
        for order in [[(1, true), (1, false), (2, true), (2, false)], [(1, false), (1, true), (2, false), (2, true)], [(1, true), (2, true), (1, false), (2, false)]] {
            for (frame, activation) in order {
                if activation {
                    noted(ACTIVATE, &activate(frame));
                    continue;
                }
                let views = filter(frame);
                let b = bound(&views).unwrap();
                let got = [b.globals.map_or(0, address), address(b.records), address(b.depth), address(b.camera)];
                assert_eq!(got, [1, 2, 3, 4].map(|what| frame << 8 | what), "{order:?}");
            }
        }
        assert!(shared_views(ACTIVATE).is_empty());
        assert!(bound(&filter(1)[..4]).is_err(), "a missing depth is told, not taken from another frame");
    }

    /// The title's grids at its global illumination qualities, by the probes its buffers hold (1920 x 1072 on screen);
    /// a count of another view's size is read as medium's.
    #[test]
    fn the_grid_follows_the_probes_count() {
        for (probes, grid) in [(8160, (32, 4)), (4080, (32, 2)), (32160, (8, 1))] {
            assert_eq!(super::grid(probes, 1920, 1072), Some(grid), "{probes}");
        }
        for (w, h) in [(1280u32, 720u32), (1600, 896), (2560, 1440), (3840, 2160)] {
            for (tile, sets) in super::GRIDS {
                let probes = u64::from(w.div_ceil(tile) * h.div_ceil(tile) * sets);
                assert_eq!(super::grid(probes, w, h), Some((tile, sets)), "{w} x {h}");
            }
        }
        assert_eq!(super::grid(8160, 1280, 720), Some((32, 4)));
        assert_eq!(super::grid(8161, 1920, 1072), None);
    }

    /// Every entry of the pass compiles for the profile the pass makes it with (one that does not gives the pass up
    /// for the run, only in a game).
    /// Every grid at every render size: the buffers' tails are filled to their last byte and no further, no dispatch is
    /// past Direct3D's limit, every probe has its group, and the filter's buffer has room.
    #[test]
    fn every_quality_runs_at_every_render_size() {
        for (w, h) in [(432, 240), (640, 360), (736, 416), (848, 480), (1280, 720), (1920, 1072), (1920, 1088), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for (tile, sets) in GRIDS {
                let probes = u64::from(u32::div_ceil(w, tile)) * u64::from(u32::div_ceil(h, tile)) * u64::from(sets);
                assert_eq!(grid(probes, w, h), Some((tile, sets)), "{w} x {h}");
                for len in [probes, probes * 2, probes * 4] {
                    let (words, tail) = fill_words(len);
                    assert_eq!(u64::from(words) * 4 + u64::from(tail.count_ones() / 8), len);
                    assert!(words.div_ceil(64) < 65_535);
                }
                let (x, y) = probe_groups(probes);
                assert!(x <= 65_535 && u64::from(x) * u64::from(y) >= probes, "{w} x {h}: {x} x {y}");
                assert!(filter_room(FILTER_PROBES, probes).is_some_and(|r| r >= probes), "{w} x {h}: {probes} probes unfiltered");
            }
        }
        assert_eq!((fill_words(598), fill_words(8)), ((149, 0xffff), (2, 0)));
        assert_eq!(super::source().split("GROUPS_ROW = ").nth(1).and_then(|t| t.split(';').next()), Some("32768"));
    }

    /// With the upscaler off the title's own runs, in either of its two programs, and the picture is kept there.
    #[test]
    fn the_titles_own_upscaler_is_known() {
        assert!(OWN_UPSCALER.contains(&"22f4971293b8fdcc") && OWN_UPSCALER.contains(&"df11dcd012cd7382"));
        // Its sharpening and its entity mask's passes read no scene colour of this frame's.
        assert!(!OWN_UPSCALER.contains(&"5d95d7d0aba73426") && !OWN_UPSCALER.contains(&"dfd921deb14c6503"));
    }

    /// The fill writes a buffer of a byte a probe to its last byte, whatever its length, and nothing past it.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored the_fill"]
    fn the_fill_ends_with_the_buffer() {
        use super::worldcache::tests::Card;
        let card = Card::new();
        let pso = card.pso(source(), windows::core::s!("fill"));
        for len in [256u64, 598, 810, 1023, 8160] {
            let words = card.buffer(&vec![0xaau8; 8192]);
            let (_, table) = card.pass.table(&card.device);
            let (count, tail) = fill_words(len);
            let constants = [AGES, count, tail, 0];
            // SAFETY: an open list; our root signature, pipeline and buffer.
            unsafe {
                bind(&card.list, &card.pass, table, &[(P_WORDS, words.GetGPUVirtualAddress())]);
                card.list.SetPipelineState(&pso);
                card.list.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
                card.list.Dispatch((count + u32::from(tail != 0)).div_ceil(64), 1, 1);
            }
            card.run();
            let got = card.read(&words, 0, 8192);
            for (i, b) in got.iter().enumerate() {
                assert_eq!(*b, if (i as u64) < len { 0x10 } else { 0xaa }, "byte {i} of a buffer of {len}");
            }
        }
    }

    #[test]
    fn the_passes_entries_compile() {
        let entries = [
            s!("fill"),
            s!("clear"),
            s!("lit"),
            s!("sky_mean"),
            s!("place"),
            s!("trace"),
            s!("filter"),
            s!("reflect_exits"),
            s!("keep_view"),
            s!("lamp_level"),
            s!("occ_scroll"),
            s!("occ_carve"),
            s!("occ_solid"),
            s!("reflection_fill"),
        ];
        crate::host::compile(&super::source_with(true, false, &["WORLD_CACHE", "OCC_OWN"]), s!("trace"), s!("cs_5_1")).expect("the trace compiles with OCC_OWN");
        crate::host::compile(&super::source_with(true, false, &["OCC_NO_BODIES"]), s!("occ_solid"), s!("cs_5_1")).expect("the grid's marks compile without bodies");
        // Side by side (`crate::ours::codes`, as the pass makes them) each is the code compiled alone.
        let together = crate::ours::codes(super::source(), &entries, s!("cs_5_1")).expect("the entries compile");
        for (entry, code) in entries.into_iter().zip(&together) {
            // SAFETY: a static string.
            let name = unsafe { entry.to_string() }.unwrap_or_default();
            match crate::host::compile(super::source(), entry, s!("cs_5_1")) {
                Ok(alone) => {
                    assert!(!alone.is_empty(), "{name}: empty");
                    assert_eq!(&alone, code, "{name}: compiled side by side differs");
                }
                Err(e) => panic!("{name} did not compile: {e}"),
            }
        }
    }

    /// The opening plane: the trace compiles with it and with its log; with it off the trace is the code it was
    /// without the test at all (the text's switch leaves no code behind).
    #[test]
    fn the_opening_plane_compiles_and_leaves_no_code_when_off() {
        let off = super::source_with(false, false, &[]).replace("\r\n", "\n");
        let call = off.find("                if (OPEN_PLANE) {").expect("the test's call");
        let end = call + off[call..].find("\n                }\n").expect("its end") + "\n                }\n".len();
        let without = format!("{}{}", &off[..call], &off[end..]);
        let without = without.replace("static const bool OPEN_PLANE = false;", "").replace("static const bool OPEN_PLANE_LOG = false;", "");
        assert!(!without.contains("if (OPEN_PLANE)"));
        let trace = |text: &str| crate::host::compile(text, s!("trace"), s!("cs_5_1")).expect("the trace compiles");
        assert_eq!(trace(&off), trace(&without), "with the opening plane off the trace is its code without the test");
        for (plane, log) in [(true, false), (true, true)] {
            let text = super::source_with(plane, log, &[]);
            assert!(text.contains("static const bool OPEN_PLANE = true;"));
            assert_eq!(text.contains("static const bool OPEN_PLANE_LOG = true;"), log);
            assert_ne!(trace(&text), trace(&off), "plane {plane} log {log}: the test is in the code");
            for entry in [s!("occ_scroll"), s!("occ_carve"), s!("occ_solid"), s!("reflection_fill"), s!("sky_mean"), s!("place")] {
                crate::host::compile(&text, entry, s!("cs_5_1")).expect("the entry compiles");
            }
        }
    }

    /// Without a definition the pass's text is the file's with its parts pasted, no line added (so the programs, and
    /// the names they are kept under, are those of the file).
    #[test]
    fn the_text_is_the_files_without_a_definition() {
        let pasted = super::lampterm::included(
            &super::SOURCE.replace("#include \"screenprobes_sky.hlsli\"", include_str!("screenprobes_sky.hlsli")),
        );
        assert_eq!(super::source_with(false, false, &[]), pasted);
    }

    /// A mirror ray that crossed an opening looks for no other: the tests for it are in the exits' code, and only there.
    #[test]
    fn a_mirror_ray_that_crossed_looks_for_no_other_opening() {
        let first = super::source_with(false, false, &[]);
        assert_eq!(first.matches("[branch] if (!crossed)").count(), 2);
        let every = first.replace("[branch] if (!crossed)", "");
        for entry in [s!("trace"), s!("filter"), s!("reflect_exits"), s!("place")] {
            // SAFETY: a static string.
            let label = unsafe { entry.to_string() }.unwrap_or_default();
            let a = crate::host::compile(&every, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{label} with every search: {e}"));
            let b = crate::host::compile(&first, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(a != b, label == "reflect_exits", "{label}");
        }
    }


    /// A jump of the camera is held off for two traces, then taken; a cut takes it at once; small moves follow.
    #[test]
    fn the_main_view_holds_through_a_jump() {
        let mut m = super::MainEye::default();
        assert!(!m.hold(Some([0.0, 0.0, 0.0]), false));
        assert!(!m.hold(Some([3.0, 0.0, 0.0]), false));
        assert!(m.hold(Some([100.0, 0.0, 0.0]), false));
        assert!(!m.hold(Some([4.0, 0.0, 0.0]), false), "back near the main view");
        assert!(m.hold(Some([100.0, 0.0, 0.0]), false));
        assert!(m.hold(Some([100.0, 0.0, 0.0]), false));
        assert!(!m.hold(Some([100.0, 0.0, 0.0]), false), "the third trace takes it");
        assert!(!m.hold(Some([0.0, 0.0, 0.0]), true), "a cut takes it at once");
        assert!(!m.hold(None, false));
    }
}
