//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::access::ListEpochs;
use larp_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, MeshRecords};
use crate::tablefill::Described;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// While a stage's tables are walked (`State::bind`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes, #335)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration (e4d137db, #335):
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn the_bind_head_filter_keeps_what_the_set_keeps_and_resets_with_the_list() {
    crate::bindhead::set_fast_for_test(true);
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let objects = [heaps[0].host().unwrap().strides_buffer().unwrap(), heaps[1].host().unwrap().strides_buffer().unwrap()];
    for _ in 0..3 {
        // The same object again is skipped by the filter; both are kept.
        for object in objects {
            list.keep(object);
        }
    }
    for object in objects {
        assert!(list.kept_for_test(object));
    }
    list.used_pipeline_by(1, "a");
    list.used_pipeline_by(1, "a");
    list.used_pipeline_by(2, "b");
    assert_eq!(list.pipelines_for_test(), ["a", "b"]);
    list.close();
    list.release();
    for object in objects {
        assert!(!list.kept_for_test(object));
    }
    assert!(list.pipelines_for_test().is_empty());
    // After the reset the filter is empty: the objects are kept and the names noted again.
    for object in objects {
        list.keep(object);
        assert!(list.kept_for_test(object));
    }
    list.used_pipeline_by(1, "a");
    assert_eq!(list.pipelines_for_test(), ["a"]);
    crate::bindhead::set_fast_for_test(false);
}

/// An indirect mesh execution run as records, waiting for its batch
/// ([`State::flush_mesh`]): its compute pass and draw, the root arguments the
/// bind gave each, and its record.
struct DeferredMesh {
    cs: (ID3D12PipelineState, ID3D12RootSignature),
    /// None where the records are not drawn (`MeshRecords::draw`).
    draw: Option<(ID3D12PipelineState, ID3D12RootSignature)>,
    compute_args: Vec<Had>,
    graphics_args: Vec<Had>,
    /// The records' root parameter of the compute pass and of the draw.
    records_cs: u32,
    records_vs: Option<u32>,
    /// The place parameter of the compute pass and of the draw (`SLOT_MESH_PLACE`).
    place_cs: Option<u32>,
    place_vs: Option<u32>,
    /// The group base's parameter and dword (`group_base`).
    base: Option<(u32, u32)>,
    src: (ID3D12Resource, u64),
    count: Option<(ID3D12Resource, u64)>,
    stride: u32,
    /// Groups a part at most, vertices a draw, bytes a group.
    per_part: u32,
    corners: u32,
    rb: u32,
    /// The stencil reference it was gathered under.
    stencil: Option<u32>,
    /// With device-removed data on: its pipeline's name, noted before each of its commands in
    /// the batch ([`note_batched`]).
    note: Option<String>,
}

/// Keep a batch going across stencil reference changes (`LARP_MESH_BATCH_STENCIL=0` turns it off).
fn batch_stencil() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_BATCH_STENCIL").is_ok_and(|v| v.trim() == "0"))
}

/// Notes `phase` of a batched mesh execution `it` before its command (with device-removed data
/// on, [`DeferredMesh::note`]): its notes at the gather all come before the batch's commands, so
/// without these every command of a batch stood under the last execution's pipeline, and a
/// device removal in a batch named that one, whichever execution the card was in.
fn note_batched(list: &HostList, it: &DeferredMesh, phase: &str) {
    let Some(name) = &it.note else { return };
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("records {phase}: indirect mesh {name}{}", batched_detail(it, phase)));
    #[cfg(not(feature = "diagnostics"))]
    list.note_program(|| format!("records {phase}: indirect mesh {name}{}", batched_detail(it, phase)));
}

/// What a batched command of `it` reads by address, for its note ([`note_batched`]): the
/// clamp's argument and count buffers (address, offset, size), the compute pass's and the
/// draw's root arguments as replayed (an unknown one is left as the list had it). A device
/// removal's page fault can then be told against them (the user's removals of 2026-12-11 at
/// mesh 95a773fcf109943d's batched clamp: a fault at 0xfdb10120000, no buffer named).
fn batched_detail(it: &DeferredMesh, phase: &str) -> String {
    // SAFETY: live resources the item holds.
    let (va, width) = (
        |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() },
        |r: &ID3D12Resource| unsafe { r.GetDesc() }.Width,
    );
    let roots = |args: &[Had], skip: Option<u32>| {
        let mut s = String::from(" | roots");
        for (p, h) in args.iter().enumerate() {
            if Some(p as u32) == skip {
                s.push_str(&format!(" {p}:records"));
                continue;
            }
            match h.kind {
                0 => s.push_str(&format!(" {p}:unknown")),
                k if k == Arg::Srv as u8 => s.push_str(&format!(" {p}:srv:{:#x}", h.value)),
                k if k == Arg::Cbv as u8 => s.push_str(&format!(" {p}:cbv:{:#x}", h.value)),
                k if k == Arg::Uav as u8 => s.push_str(&format!(" {p}:uav:{:#x}", h.value)),
                k if k == Arg::Table as u8 => s.push_str(&format!(" {p}:table:{:#x}", h.value)),
                _ => s.push_str(&format!(" {p}:constants[{}]", h.words.len())),
            }
        }
        s
    };
    match phase {
        "clamp" => {
            let (src, at) = (&it.src.0, it.src.1);
            let mut s = format!(" | args {:#x} = {:#x}+{at:#x} of {:#x} bytes", va(src) + at, va(src), width(src));
            if let Some((c, cat)) = &it.count {
                s.push_str(&format!(", count {:#x} = {:#x}+{cat:#x} of {:#x} bytes", va(c) + cat, va(c), width(c)));
            }
            s
        }
        "compute" => roots(&it.compute_args, Some(it.records_cs)),
        "draw" => roots(&it.graphics_args, it.records_vs),
        _ => String::new(),
    }
}

/// The records' root parameter of a pipeline's stages, if one reads them.
fn place_param(p: &HostPipeline) -> Option<u32> {
    p.stages
        .iter()
        .flat_map(|s| s.root_uavs.iter())
        .find(|&&(slot, _)| slot == larp_shader::emit::SLOT_MESH_PLACE)
        .map(|&(_, param)| param)
}

/// The records' root parameter of a pipeline's stages (`SLOT_MESH_RECORDS`).
fn records_param(p: &HostPipeline) -> Option<u32> {
    p.stages
        .iter()
        .flat_map(|s| s.root_uavs.iter())
        .find(|&&(slot, _)| slot == larp_shader::emit::SLOT_MESH_RECORDS)
        .map(|&(_, param)| param)
}

/// Whether a batch's replay leaves out what the item before it set the same
/// (`LARP_MESH_SKIP_BINDS`, on unless `0`): root arguments and the pipeline. In a street some
/// three in four of an item's arguments were the ones of the item before.
fn skip_binds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_SKIP_BINDS").is_ok_and(|v| v.trim() == "0"))
}

/// Whether consecutive batched executions under identical state run as one
/// `ExecuteIndirect` of several records (`LARP_MESH_EXEC_COALESCE=0`: one
/// call a record, as before). See [`exec_run`].
fn exec_coalesce() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_EXEC_COALESCE").is_ok_and(|v| v.trim() == "0"))
}

/// Whether two replays set the same root arguments: the same kind and
/// value (constants: the same words) at every parameter. A parameter
/// neither knows (kind 0) is left as the list had it by both replays, so
/// it is the same whatever value stands in it.
fn same_args(a: &[Had], b: &[Had]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.kind == y.kind && (x.kind == 0 || (x.value == y.value && x.words == y.words))
        })
}

/// Whether `it` runs under exactly the state `head`'s replay leaves, on
/// the compute pass or the draw, so the two records can go in one
/// `ExecuteIndirect`: the same pipeline and root signature, the same root
/// arguments ([`same_args`]), the same records parameter (the signature
/// sets it from each record), the same group base or stencil reference,
/// and no place parameter (its address is each record's own, set as a
/// root argument, so place records always run one a call) and no
/// device-removed note (each noted command keeps its own call).
fn same_exec(head: &DeferredMesh, it: &DeferredMesh, compute: bool) -> bool {
    if head.note.is_some() || it.note.is_some() {
        return false;
    }
    if compute {
        head.place_cs.is_none()
            && it.place_cs.is_none()
            && head.cs.0.as_raw() == it.cs.0.as_raw()
            && head.cs.1.as_raw() == it.cs.1.as_raw()
            && head.records_cs == it.records_cs
            && head.base == it.base
            && same_args(&head.compute_args, &it.compute_args)
    } else {
        head.place_cs.is_none()
            && head.place_vs.is_none()
            && it.place_cs.is_none()
            && it.place_vs.is_none()
            && head.records_vs == it.records_vs
            && head.stencil == it.stencil
            && match (&head.draw, &it.draw) {
                (Some(h), Some(i)) => h.0.as_raw() == i.0.as_raw() && h.1.as_raw() == i.1.as_raw(),
                _ => false,
            }
            && same_args(&head.graphics_args, &it.graphics_args)
    }
}

/// How many records from `head` on run in one `ExecuteIndirect` on the
/// compute pass or the draw: `head` and the records after it that
/// [`same_exec`] answers for and whose clamped arguments lie where the
/// signature's stride ([`crate::indirect::BATCH_RECORD_BYTES`]) reads
/// them, one after another in the same buffer. One where coalescing is
/// off, the head has no arguments, or the next record differs in any of
/// it. The records run in the batch's order under the head's state, which
/// is the state each one's own replay would have left, so the commands
/// the card runs are the ones the separate calls ran.
fn exec_run(
    items: &[DeferredMesh],
    args: &[Option<(ID3D12Resource, u64)>],
    head: usize,
    compute: bool,
    coalesce: bool,
) -> usize {
    let Some((res, at)) = &args[head] else { return 1 };
    if !coalesce {
        return 1;
    }
    let mut run = 1;
    while head + run < items.len() {
        let (it, a) = (&items[head + run], &args[head + run]);
        let Some((next_res, next_at)) = a else { break };
        if next_res.as_raw() != res.as_raw()
            || *next_at != at + crate::indirect::BATCH_RECORD_BYTES * run as u64
            || !same_exec(&items[head], it, compute)
        {
            break;
        }
        run += 1;
    }
    run
}

/// Whether a mesh execution gathered for a batch leaves its pipelines to the batch's replay
/// (`LARP_MESH_DEFER_PIPELINE`, on unless `0`): the gathering bind set both, and the replay
/// set both again.
fn defer_pipeline() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_DEFER_PIPELINE").is_ok_and(|v| v.trim() == "0"))
}

thread_local! {
    /// The bind under way is of an execution gathered for a batch ([`defer_pipeline`]).
    static GATHERING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a stage's own copy of a table's list, and a copy of a list into
/// the chunk a bind reads, are cut to the entries the stage can read
/// ([`trim_len`]; `LARP_LIST_TRIM=0` keeps the whole list, for an A/B).
fn list_trim() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_LIST_TRIM").is_ok_and(|v| v.trim() == "0"))
}

/// How many words of a table's list of `len` words a bind copies for a
/// stage whose reads reach entry `reach - 1` at most (the entries it names
/// and those it selects by a root constant or moves halves through,
/// [`State::stage_lists`]): `reach` itself, at least one, unless the stage
/// takes every entry of the table as a slot alone (`every_slot`: a place
/// the code computes, so any entry may be read) or the trim is off, when
/// the whole list is copied as before. A reach past the list keeps the
/// whole list; the caller pads with the null slot to the reach, as before.
/// The words copied are the list's first words, unchanged: every entry the
/// stage reads lies among them, so what the shader reads is identical.
fn trim_len(len: usize, reach: usize, every_slot: bool, on: bool) -> usize {
    if every_slot || !on || reach >= len {
        len
    } else {
        reach.max(1)
    }
}

#[cfg(test)]
mod trim_tests {
    use super::trim_len;

    #[test]
    fn a_copy_is_cut_to_the_stage_s_reach_and_no_further() {
        assert_eq!(trim_len(150, 71, false, true), 71);
        assert_eq!(trim_len(150, 0, false, true), 1);
        assert_eq!(trim_len(150, 71, true, true), 150);
        assert_eq!(trim_len(150, 71, false, false), 150);
        assert_eq!(trim_len(150, 150, false, true), 150);
        assert_eq!(trim_len(150, 200, false, true), 150);
        assert_eq!(trim_len(1, 0, false, true), 1);
    }

    #[test]
    fn the_words_copied_are_the_list_s_first_words() {
        let list: Vec<u32> = (0..150).collect();
        for reach in [0, 1, 4, 71, 149, 150, 200] {
            let n = trim_len(list.len(), reach, false, true);
            assert!(n >= reach.min(list.len()) || reach == 0);
            assert_eq!(&list[..n], &(0..n as u32).collect::<Vec<_>>()[..]);
        }
    }
}

/// What the item before left on the list for a replay of the same bind point under the same
/// root signature: its arguments, its records' parameter (not known again after an execution
/// whose signature sets it) and its group base (parameter, dword: written 0 after its constants).
type Before<'a> = (&'a [Had], Option<u32>, Option<(u32, u32)>);

/// [`Before`] of `p`, the item replayed before on this bind point.
fn before(p: &DeferredMesh, compute: bool) -> Before<'_> {
    if compute { (&p.compute_args, Some(p.records_cs), p.base) } else { (&p.graphics_args, p.records_vs, None) }
}

/// Whether argument `a` of parameter `param` is what the item before left there.
fn unchanged_arg(a: &Had, param: u32, (old, records, base): Before<'_>) -> bool {
    if Some(param) == records || a.kind == 0 {
        return false;
    }
    let Some(b) = old.get(param as usize) else { return false };
    same_arg(a, b, base.filter(|&(p, _)| p == param).map(|(_, d)| d))
}

#[test]
fn a_replay_leaves_out_only_what_the_item_before_left() {
    let view = |value| Had { kind: Arg::Srv as u8, value, words: Vec::new() };
    let constants = |words: &[u32]| Had { kind: Arg::Constants as u8, value: 0, words: words.to_vec() };
    let old = [view(50), constants(&[11, 12, 13]), Had::default()];
    // The same view stands; another, an unknown one, one past the old arguments do not.
    assert!(unchanged_arg(&view(50), 0, (&old, Some(3), None)));
    assert!(!unchanged_arg(&view(51), 0, (&old, Some(3), None)));
    assert!(!unchanged_arg(&Had::default(), 2, (&old, Some(3), None)));
    assert!(!unchanged_arg(&view(50), 2, (&old, Some(3), None)));
    assert!(!unchanged_arg(&view(50), 7, (&old, Some(3), None)));
    // The records' parameter is never taken as standing.
    assert!(!unchanged_arg(&view(50), 0, (&old, Some(0), None)));
    // Constants stand whole, or as the group base left them: its dword 0.
    assert!(unchanged_arg(&constants(&[11, 12, 13]), 1, (&old, None, None)));
    assert!(!unchanged_arg(&constants(&[11, 12, 13]), 1, (&old, None, Some((1, 1)))));
    assert!(unchanged_arg(&constants(&[11, 0, 13]), 1, (&old, None, Some((1, 1)))));
    assert!(!unchanged_arg(&constants(&[11, 0, 14]), 1, (&old, None, Some((1, 1)))));
    assert!(unchanged_arg(&constants(&[11, 12, 13]), 1, (&old, None, Some((2, 1)))));
    assert!(!unchanged_arg(&constants(&[11, 12]), 1, (&old, None, None)));
}

#[test]
fn coalesced_records_need_the_same_arguments() {
    let view = |value| Had { kind: Arg::Srv as u8, value, words: Vec::new() };
    let constants = |words: &[u32]| Had { kind: Arg::Constants as u8, value: 0, words: words.to_vec() };
    let args = [view(50), constants(&[11, 12]), Had::default()];
    assert!(same_args(&args, &args));
    // An unknown parameter is left standing by both replays, whatever
    // value it carries.
    let unknown = [view(50), constants(&[11, 12]), Had { kind: 0, value: 99, words: vec![1] }];
    assert!(same_args(&args, &unknown));
    // Another view, another constant word, another kind, or another
    // number of parameters: the records run one a call.
    assert!(!same_args(&args, &[view(51), constants(&[11, 12]), Had::default()]));
    assert!(!same_args(&args, &[view(50), constants(&[11, 13]), Had::default()]));
    assert!(!same_args(&args, &[view(50), constants(&[11]), Had::default()]));
    let table = Had { kind: Arg::Table as u8, value: 50, words: Vec::new() };
    assert!(!same_args(&args, &[table, constants(&[11, 12]), Had::default()]));
    assert!(!same_args(&args, &args[..2]));
    assert!(same_args(&[], &[]));
}

/// Sets the root arguments `args` (by parameter) on the bind point
/// (`compute`) of `l`, but `skip`'s, and but those `prior` left the same.
///
/// # Safety
/// An open list with the root signature the arguments were sent under set; `prior`, the item
/// replayed just before on this bind point under that same root signature.
unsafe fn replay_args(l: &ID3D12GraphicsCommandList, compute: bool, args: &[Had], skip: Option<u32>, prior: Option<Before<'_>>) {
    let steps = crate::meshsteps::on();
    for (param, h) in args.iter().enumerate() {
        let param = param as u32;
        if h.kind == 0 || Some(param) == skip {
            continue;
        }
        if prior.is_some_and(|old| unchanged_arg(h, param, old)) {
            continue;
        }
        // SAFETY: the caller's.
        unsafe {
            match (h.kind, compute) {
                (k, false) if k == Arg::Srv as u8 => l.SetGraphicsRootShaderResourceView(param, h.value),
                (k, true) if k == Arg::Srv as u8 => l.SetComputeRootShaderResourceView(param, h.value),
                (k, false) if k == Arg::Cbv as u8 => l.SetGraphicsRootConstantBufferView(param, h.value),
                (k, true) if k == Arg::Cbv as u8 => l.SetComputeRootConstantBufferView(param, h.value),
                (k, false) if k == Arg::Uav as u8 => l.SetGraphicsRootUnorderedAccessView(param, h.value),
                (k, true) if k == Arg::Uav as u8 => l.SetComputeRootUnorderedAccessView(param, h.value),
                (k, false) if k == Arg::Table as u8 => {
                    l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: h.value })
                }
                (k, true) if k == Arg::Table as u8 => {
                    l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: h.value })
                }
                (k, _) if k == Arg::Constants as u8 => {
                    // Only the changed span, where the item before left
                    // this parameter's constants (`changed_span`).
                    let span = prior
                        .filter(|_| crate::perf_flags::root_span())
                        .and_then(|(old, records, base)| {
                            let b = old.get(param as usize)?;
                            (b.kind == Arg::Constants as u8 && Some(param) != records)
                                .then(|| changed_span(&b.words, &h.words, base.filter(|&(p, _)| p == param).map(|(_, d)| d)))
                                .flatten()
                        })
                        .filter(|&(first, last)| first > 0 || last < h.words.len());
                    let (first, last) = span.unwrap_or((0, h.words.len()));
                    if span.is_some() {
                        use crate::tablefill::{N, add};
                        add(N::RootConstantsSpan, 1);
                        add(N::RootConstantsSpanDwords, (h.words.len() - (last - first)) as u64);
                    }
                    if compute {
                        l.SetComputeRoot32BitConstants(param, (last - first) as u32, h.words[first..].as_ptr().cast(), first as u32)
                    } else {
                        l.SetGraphicsRoot32BitConstants(param, (last - first) as u32, h.words[first..].as_ptr().cast(), first as u32)
                    }
                }
                _ => {}
            }
        }
        if steps {
            crate::meshsteps::lap(replay_step(compute, h.kind));
        }
    }
}

/// The `LARP_MESH_STEPS` step of a replayed argument of `kind` ([`Arg`]).
fn replay_step(compute: bool, kind: u8) -> crate::meshsteps::Step {
    use crate::meshsteps::Step::*;
    let k = match kind {
        k if k == Arg::Srv as u8 => 0,
        k if k == Arg::Cbv as u8 => 1,
        k if k == Arg::Uav as u8 => 2,
        k if k == Arg::Table as u8 => 3,
        _ => 4,
    };
    [[G_RA_SRV, G_RA_CBV, G_RA_UAV, G_RA_TABLE, G_RA_CONST], [C_RA_SRV, C_RA_CBV, C_RA_UAV, C_RA_TABLE, C_RA_CONST]][usize::from(compute)][k]
}

/// Whether root argument `a` is the call `b` was, with the dword `zeroed` of `b`'s constants
/// as the group base left it.
fn same_arg(a: &Had, b: &Had, zeroed: Option<u32>) -> bool {
    if a.kind != b.kind {
        return false;
    }
    if a.kind != Arg::Constants as u8 {
        return a.value == b.value;
    }
    if a.words.len() != b.words.len() {
        return false;
    }
    match zeroed.map(|d| d as usize).filter(|&d| d < b.words.len()) {
        Some(d) => a.words[d] == 0 && a.words[..d] == b.words[..d] && a.words[d + 1..] == b.words[d + 1..],
        None => a.words == b.words,
    }
}

/// The span of dwords of `new` that differ from what the list holds
/// (`old`, its dword `zeroed` as a group base left it, 0): the first
/// changed dword and one past the last. None where the blocks are not the
/// same length (the whole block is sent, as before) or nothing differs
/// (nothing is sent, as before). Sending the span alone leaves the list
/// with the same constants as sending the block whole: the dwords outside
/// it already hold `new`'s values.
fn changed_span(old: &[u32], new: &[u32], zeroed: Option<u32>) -> Option<(usize, usize)> {
    if old.len() != new.len() {
        return None;
    }
    // One pass: this runs at every bind of a constants block.
    let (mut first, mut last) = (None, 0);
    for (i, &word) in new.iter().enumerate() {
        if (if zeroed == Some(i as u32) { 0 } else { old[i] }) != word {
            first.get_or_insert(i);
            last = i;
        }
    }
    first.map(|first| (first, last + 1))
}

#[test]
fn a_changed_span_covers_exactly_the_dwords_that_differ_at_its_ends() {
    assert_eq!(changed_span(&[1, 2, 3], &[1, 2, 3], None), None);
    assert_eq!(changed_span(&[1, 2, 3], &[9, 2, 3], None), Some((0, 1)));
    assert_eq!(changed_span(&[1, 2, 3, 4], &[1, 9, 3, 4], None), Some((1, 2)));
    assert_eq!(changed_span(&[1, 2, 3, 4], &[1, 9, 3, 8], None), Some((1, 4)));
    assert_eq!(changed_span(&[1, 2], &[1, 2, 3], None), None);
    assert_eq!(changed_span(&[], &[], None), None);
    // The group base left dword 1 at 0: a block that wants 0 there has
    // nothing to send for it, one that wants the old value does.
    assert_eq!(changed_span(&[1, 2, 3], &[1, 0, 3], Some(1)), None);
    assert_eq!(changed_span(&[1, 2, 3], &[1, 2, 3], Some(1)), Some((1, 2)));
    assert_eq!(changed_span(&[1, 2, 3], &[9, 0, 3], Some(1)), Some((0, 1)));
}

#[test]
fn a_changed_span_applied_to_what_is_held_gives_the_new_block() {
    for (old, new, zeroed) in [
        (&[1, 2, 3, 4][..], &[1, 2, 3, 9][..], None),
        (&[1, 2, 3, 4][..], &[9, 2, 3, 8][..], None),
        (&[1, 2, 3][..], &[9, 0, 3][..], Some(1)),
        (&[1, 2, 3][..], &[1, 2, 9][..], Some(99)),
        (&[0][..], &[7][..], Some(0)),
    ] {
        let mut applied: Vec<u32> = (0..old.len()).map(|i| if zeroed == Some(i as u32) { 0 } else { old[i] }).collect();
        if let Some((first, last)) = changed_span(old, new, zeroed) {
            applied[first..last].copy_from_slice(&new[first..last]);
        }
        assert_eq!(applied, new);
    }
    assert_eq!(changed_span(&[1, 2, 3], &[1, 2], None), None);
}

/// `LARP_MESH_STEPS`: the counters of what a replayed item sets again that the item before had set.
fn mesh_replay_compare(compute: bool, it: &DeferredMesh, prev: Option<&DeferredMesh>, same_root: bool) {
    use crate::meshsteps::{Ctr, add};
    let (set, keep) = if compute { (Ctr::ROOT_SET_C, Ctr::ROOT_KEEP_C) } else { (Ctr::ROOT_SET_G, Ctr::ROOT_KEEP_G) };
    add(if same_root { keep } else { set }, 1);
    let (args, skip) = if compute { (&it.compute_args, Some(it.records_cs)) } else { (&it.graphics_args, it.records_vs) };
    let pv = prev.filter(|_| same_root);
    if let Some(p) = pv {
        let same_pso = if compute { it.cs.0.as_raw() == p.cs.0.as_raw() } else { it.draw.as_ref().map(|d| d.0.as_raw()) == p.draw.as_ref().map(|d| d.0.as_raw()) };
        if same_pso {
            add(if compute { Ctr::PSO_SAME_C } else { Ctr::PSO_SAME_G }, 1);
        }
        if compute && it.base.is_some() && it.base == p.base {
            add(Ctr::BASE_SAME, 1);
        }
    }
    let base = [[Ctr::RR_G_SRV, Ctr::RR_G_CBV, Ctr::RR_G_UAV, Ctr::RR_G_TABLE, Ctr::RR_G_CONST], [Ctr::RR_C_SRV, Ctr::RR_C_CBV, Ctr::RR_C_UAV, Ctr::RR_C_TABLE, Ctr::RR_C_CONST]][usize::from(compute)];
    for (param, h) in args.iter().enumerate() {
        let param = param as u32;
        if h.kind == 0 || Some(param) == skip {
            continue;
        }
        let k = match h.kind {
            k if k == Arg::Srv as u8 => 0,
            k if k == Arg::Cbv as u8 => 1,
            k if k == Arg::Uav as u8 => 2,
            k if k == Arg::Table as u8 => 3,
            k if k == Arg::Constants as u8 => 4,
            _ => continue,
        };
        let c = base[k];
        add(c, 1);
        let Some(p) = pv else { continue };
        let (pargs, pskip, pbase) = if compute { (&p.compute_args, Some(p.records_cs), p.base) } else { (&p.graphics_args, p.records_vs, None) };
        // (what the item before left: its records' parameter is the indirect command's, its group
        // base's dword zeroed)
        if Some(param) == pskip {
            continue;
        }
        let zeroed = pbase.filter(|b| b.0 == param).map(|b| b.1);
        if pargs.get(param as usize).is_some_and(|ph| same_arg(h, ph, zeroed)) {
            // (the "same" counter follows its counter)
            // SAFETY: `Ctr` is a `usize` enum and each of these counters is followed by its "same".
            add(unsafe { std::mem::transmute::<usize, Ctr>(c as usize + 1) }, 1);
        }
    }
}

/// `LARP_MESH_STEPS`: what deferring `item` cloned, and how much of it the item before in the
/// batch (`prev`) had the same.
fn mesh_defer_stats(item: &DeferredMesh, prev: Option<&DeferredMesh>) {
    use crate::meshsteps::{Ctr, add};
    let mut bytes = 0u64;
    for args in [&item.compute_args, &item.graphics_args] {
        add(Ctr::HAD_VEC, u64::from(!args.is_empty()));
        add(Ctr::HAD_ELEMS, args.len() as u64);
        bytes += (args.len() * std::mem::size_of::<Had>()) as u64;
        for h in args.iter() {
            add(Ctr::HAD_KNOWN, u64::from(h.kind != 0));
            if !h.words.is_empty() {
                add(Ctr::HAD_WORDS, 1);
                bytes += h.words.len() as u64 * 4;
            }
        }
    }
    add(Ctr::HAD_BYTES, bytes);
    add(Ctr::COM_CLONES, 2 + 2 * u64::from(item.draw.is_some()) + 1 + u64::from(item.count.is_some()));
    let Some(p) = prev else { return };
    add(Ctr::DEF_PREV, 1);
    let mut same_bytes = 0u64;
    let mut vecs = [false; 2];
    for (i, (a, b)) in [(&item.compute_args, &p.compute_args), (&item.graphics_args, &p.graphics_args)].into_iter().enumerate() {
        let (params, same) = if i == 0 { (Ctr::DEF_PARAMS_C, Ctr::DEF_SAME_C) } else { (Ctr::DEF_PARAMS_G, Ctr::DEF_SAME_G) };
        let n = a.len().max(b.len());
        let none = Had::default();
        let mut all = true;
        for k in 0..n {
            let (x, y) = (a.get(k).unwrap_or(&none), b.get(k).unwrap_or(&none));
            let eq = x.kind == y.kind && (x.kind == 0 || (x.value == y.value && x.words == y.words));
            all &= eq;
            if x.kind != 0 {
                add(params, 1);
                if eq {
                    add(same, 1);
                    same_bytes += std::mem::size_of::<Had>() as u64 + x.words.len() as u64 * 4;
                }
            }
        }
        vecs[i] = all;
        if all {
            add(if i == 0 { Ctr::DEF_VEC_SAME_C } else { Ctr::DEF_VEC_SAME_G }, 1);
        }
    }
    add(Ctr::DEF_BYTES_SAME, same_bytes);
    let draw_same = item.draw.as_ref().map(|d| (d.0.as_raw(), d.1.as_raw())) == p.draw.as_ref().map(|d| (d.0.as_raw(), d.1.as_raw()));
    if vecs[0] && vecs[1] && draw_same && item.cs.0.as_raw() == p.cs.0.as_raw() && item.cs.1.as_raw() == p.cs.1.as_raw() && item.src.0.as_raw() == p.src.0.as_raw() && item.src.1 == p.src.1 {
        add(Ctr::DEF_ITEM_SAME, 1);
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    /// The host list ([`HostList::id`]) the targets above were last set on
    /// with `OMSetRenderTargets` (0: none, or not known to stand there),
    /// and whether every one of them resolved to a host texture then
    /// ([`State::targets_viewed`]): a repeated set of the same handles
    /// naming the same records on that list records nothing again
    /// ([`State::set_targets`]). A set that left a target a typed null
    /// view (no host copy yet) is never skipped: the copy may exist by
    /// the next set.
    targets_on: u64,
    targets_whole: bool,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    /// The stencil reference the last batch left set.
    stencil_batched: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`larp_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// The mesh records' ring in the host list ([`HostList::id`], the next free byte of the
    /// records' buffer): each part of a mesh dispatch run as records writes at a place of its
    /// own, so no barrier stands between a part's draw and the next part's compute pass
    /// ([`State::records_place`], `crate::meshrecords::ring_on`).
    records_ring: (u64, u64),
    /// Records buffer halves: the list, the half its last batch used, and whether that batch
    /// waited (then the next one can skip its wait).
    records_halves: (u64, u8, bool),
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// Indirect mesh executions run as records, gathered to run as one batch
    /// (`crate::meshrecords::batch_size`, [`State::flush_mesh`]), and the
    /// title's heaps they were bound with.
    deferred: Vec<DeferredMesh>,
    deferred_heaps: [usize; 2],
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// The host list that holds the fed heap's copy for this recording's
    /// entries, and the copy ([`hold_fed`]); zeros: none yet.
    fed_held: (u64, usize),
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// Tables bound through their published lists (`crate::tabledirect`).
    direct: direct::OnState,
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        self.find_kept(address, len, asker).cloned()
    }

    /// [`Memo::find`] for a use that ends before the memo is asked again:
    /// the copy by name ([`Named`]).
    #[track_caller]
    fn named(&mut self, address: u64, len: u64, asker: Asker) -> Option<Named<'_>> {
        if crate::fedonce::on() {
            self.find_kept(address, len, asker).map(Named::Kept)
        } else {
            self.find(address, len, asker).map(Named::Taken)
        }
    }

    /// [`Memo::find`]'s copy where it is kept: with the feed, or in its slot here.
    #[track_caller]
    fn find_kept(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        // Bytes of the fed heap: its one copy, which every title buffer in
        // the heap answers with and no change replaces
        // (`crate::descriptor::host::fed_bytes`): no lookup, nothing kept.
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed);
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        // (The answer is lent out of the slot only at the end: lent in one
        // branch, it would keep the other from writing the slot.)
        if let Some((a, l, shadow)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
        } else {
            #[cfg(feature = "diagnostics")]
            drawstat::add(
                match asker {
                    Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                    asker => drawstat::FINDS + asker as usize,
                },
                1,
            );
            let found = crate::shadow::find(address, len)?;
            if self.slots[i].is_none() {
                self.filled += 1;
            }
            self.slots[i] = Some((address, len, found));
        }
        self.slots[i].as_ref().map(|(_, _, shadow)| shadow)
    }
}

/// A [`Memo`]'s answer for a use that ends before the memo is asked again
/// ([`Memo::named`]). `Kept`: the copy where the feed or the memo holds it,
/// with no count taken of it. A copy's count is one line of memory for all
/// recording threads, and most answers are the fed heap's one copy.
/// `Taken`: the copy with a count of its own, as [`Memo::find`] gives it
/// (`crate::fedonce` off).
enum Named<'a> {
    Kept(&'a std::sync::Arc<crate::shadow::Shadow>),
    Taken(std::sync::Arc<crate::shadow::Shadow>),
}

impl std::ops::Deref for Named<'_> {
    type Target = std::sync::Arc<crate::shadow::Shadow>;

    fn deref(&self) -> &Self::Target {
        match self {
            Named::Kept(copy) => copy,
            Named::Taken(copy) => copy,
        }
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// The tables' user-data dwords of a stage that reads its tables
    /// through lists, by root parameter ([`State::table_lists`]).
    made: Vec<(u8, u32)>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, where
    /// the stage reads each table's list, and the entries one table
    /// selects.
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
    /// [`State::stand`] with [`bind_snapshot`]: a build's entries as its layout names them, and
    /// each one's record, read once.
    fill_entries: Vec<u32>,
    fill_records: Vec<Option<[u64; 4]>>,
    /// The entries of the list before whose record the fill has, a bit each.
    fill_matched: Vec<u64>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, made, addresses, constants, rtvs, words, starts, selected, fill_entries, fill_records, fill_matched } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
        fill_entries.reuse();
        fill_records.reuse();
        fill_matched.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.memo.clear();
        self.targets_on = 0;
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        self.held.clear();
        self.root_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        self.table_slots.iter_mut().flatten().for_each(SlotTable::reuse_lists);
        self.direct.clear();
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.list_views.clear();
        self.tables_gone = true;
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too. The root
/// slot also keeps the lists of fills further before ([`SlotTable::shelf`]):
/// one that would stand as the list before would and names more of the new
/// fill's records is built from in its place (the title binds a few
/// materials' tables in turn at a slot).
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table.
    owed: u32,
    owing: Vec<u64>,
    /// With `LARP_ACCESS_GROUPS`: the class masks of the entries not owed,
    /// a bit by slot under how long their work stands (`crate::access`): a
    /// count that moves owes again the entries of its class alone, with no
    /// walk of the others. Made with `owing` ([`Built::owe`]) and kept with
    /// it.
    lasts_bits: crate::access::Sets,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
    /// Built from a published list ([`SharedList`]): an entry taken from it is named by this
    /// list when a stage first reads it ([`State::read_entry`]).
    adopted: bool,
}

/// What a list built from a published one does with an entry ([`SharedList`]).
#[derive(Clone, Copy)]
enum Adopt {
    /// Finds it, as a build does: a view at a slot of the list's own, constants, a view of
    /// per-frame memory or one kept by its words, a record that names no view now.
    Anew,
    /// Takes the word: the null slot of an entry past the heap's end.
    Word,
    /// Takes the word, a staged view's slot a table entry keeps; making its memory readable is
    /// owed at its first read by a stage.
    Staged,
    /// Takes the word, the place of bytes of the fed heap (their address and length), and holds
    /// the heap's copy as a build does ([`bytes_word`]).
    Bytes(u64, u32),
}

/// A persistent table's list as one recording built it, for the other recordings that bind the
/// table (`LARP_TABLE_SHARED`): every title list that reads a persistent table built its list
/// whole, a hundred builds of some 150 entries a frame for the four or so entries a bind reads.
///
/// It stands for another list under what a list of its own stands under across binds: the
/// table's count of writes (`crate::tablefill::writes`) and the count of staged slots moved
/// (`crate::descriptor::stage::moved`), in the same view heap. The words taken are those that
/// are no list's own: slots of staged views kept by table entries, whose every end is counted
/// as moved before the view is retired, so a list live when it reads the same count names the
/// same views, held back for it until it ends; the null slot past the heap's end; places of
/// bytes of the fed heap. Every other entry the taking list finds itself ([`Adopt::Anew`]), and
/// what a list owes per entry it does itself: the fed heap's copy held, an entry's memory made
/// readable at its first read by a stage, as for a standing list's owed entries.
///
/// A list that takes words takes no view ([`crate::descriptor::stage::take`] notes a use): the
/// first to take from it in a frame notes the use of every staged view in it, so none is let go
/// as idle while lists name it.
struct SharedList {
    table: u64,
    heap: usize,
    staged_here: bool,
    writes: u64,
    moved: u64,
    count: u32,
    /// By entry, as [`Built::entries`] of a list that takes it holds them.
    entries: Vec<u32>,
    ways: Vec<Adopt>,
    words: Vec<u32>,
    /// By entry, the 32 bytes of the record its word was found from (none past the heap's end,
    /// or not kept): what a list that takes the word under other counts checks first
    /// ([`revisable`], `LARP_TABLE_REVISION`).
    records: Vec<Option<[u64; 4]>>,
    /// The staged views among its entries, and the frame their use was last noted in.
    uses: Vec<crate::descriptor::stage::Use>,
    used: AtomicU64,
}

/// The published lists, by persistent table.
static SHARED_LISTS: std::sync::Mutex<Option<crate::host::FastMap<u32, std::sync::Arc<SharedList>>>> =
    std::sync::Mutex::new(None);

/// The transient lists published as revisions ([`SharedList::donor`]), by layout, view heap and
/// whether views are staged in it; in shards by layout, as every recording thread asks at every
/// first fill of a root slot. One a key: the layouts are the title's, a few hundred.
type Donors = std::sync::Mutex<Option<crate::host::FastMap<(u64, usize, bool), std::sync::Arc<SharedList>>>>;
static DONORS: [Donors; 16] = [const { std::sync::Mutex::new(None) }; 16];

fn donor_shard(layout: u64) -> usize {
    ((layout >> 4) ^ (layout >> 12)) as usize % DONORS.len()
}

/// `LARP_TABLE_REVISION=check`: the word a revision gives table `table`'s entry `k`, `expect`,
/// is not the word found anew, `found` (the record's 32 bytes `record`). Counted by the caller;
/// the first are said.
fn revision_differs(table: u64, k: u32, expect: u32, found: u32, record: Option<[u64; 4]>) {
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            table = format_args!("{table:#x}"),
            entry = k,
            revision = format_args!("{expect:#x}"),
            found = format_args!("{found:#x}"),
            record = ?record.map(|r| format!("{r:x?}")),
            "table lists (LARP_TABLE_REVISION=check): a revision's word is not the one a build finds (the first 16 are said)"
        );
    }
}

/// Whether a list takes entry `i`'s word `word` from a revision ([`SharedList`]) that was not
/// published under the list's own counts: `way` what the revision says of the entry, `then`
/// the 32 bytes of the record the word was found from and `now` those at the entry now (none
/// past the heap's end); `quick` the slot of a record's staged view now with whether it was
/// carried in the record (`crate::descriptor::stage::quick`).
///
/// - The null slot past the heap's end: where the entry is past it now too.
/// - Bytes of the fed heap named by their place: where the record is the same (the place is
///   the record's, for the run).
/// - A staged view's slot: where the record is the same and the kept view of the table that
///   answers for it now is at that slot. Asked by a list that is live (`stage::Live`), that
///   view stands at the slot until the list ends, as for a word the list found itself.
///
/// Anything else is found anew.
fn revisable(way: Adopt, then: Option<[u64; 4]>, now: Option<[u64; 4]>, word: u32, quick: impl FnOnce(&[u64; 4]) -> Option<(u32, bool)>) -> bool {
    match way {
        Adopt::Anew => false,
        Adopt::Word => now.is_none() && then.is_none(),
        Adopt::Bytes(..) => now.is_some() && now == then,
        Adopt::Staged => match now {
            Some(record) if then == Some(record) => quick(&record).is_some_and(|(index, carried)| index == word && !carried),
            _ => false,
        },
    }
}

#[cfg(test)]
mod revision_tests {
    use super::{Adopt, revisable};

    const A: [u64; 4] = [1, 2, 3, 4];
    const B: [u64; 4] = [1, 2, 3, 5];

    #[test]
    fn a_staged_word_is_taken_only_for_the_same_record_still_at_its_slot() {
        let at = |index: u32, carried: bool| move |_: &[u64; 4]| Some((index, carried));
        assert!(revisable(Adopt::Staged, Some(A), Some(A), 77, at(77, false)));
        // The record rewritten (another view, another generation, other carried words).
        assert!(!revisable(Adopt::Staged, Some(A), Some(B), 77, at(77, false)));
        // The view made again elsewhere, or let go: no answer.
        assert!(!revisable(Adopt::Staged, Some(A), Some(A), 77, at(78, false)));
        assert!(!revisable(Adopt::Staged, Some(A), Some(A), 77, |_| None));
        // A slot carried in the record (per-frame memory) is the list's to find.
        assert!(!revisable(Adopt::Staged, Some(A), Some(A), 77, at(77, true)));
        // No record kept, or none there now.
        assert!(!revisable(Adopt::Staged, None, Some(A), 77, at(77, false)));
        assert!(!revisable(Adopt::Staged, Some(A), None, 77, at(77, false)));
    }

    #[test]
    fn the_other_ways_are_checked_by_the_record_alone() {
        let never = |_: &[u64; 4]| -> Option<(u32, bool)> { panic!("no staged view is asked for") };
        assert!(revisable(Adopt::Word, None, None, 0, never));
        assert!(!revisable(Adopt::Word, None, Some(A), 0, never));
        assert!(revisable(Adopt::Bytes(0x1000, 64), Some(A), Some(A), 5, never));
        assert!(!revisable(Adopt::Bytes(0x1000, 64), Some(A), Some(B), 5, never));
        assert!(!revisable(Adopt::Bytes(0x1000, 64), None, None, 5, never));
        assert!(!revisable(Adopt::Anew, Some(A), Some(A), 5, never));
    }
}

impl SharedList {
    /// The published list of persistent table `i`, if it stands for a list of the table at
    /// `at` (its address, the view heap, whether views are staged in it) under `writes` and
    /// `moved`, with the layout's `entries`.
    fn find(i: u32, at: (u64, usize, bool), writes: u64, moved: u64, count: u32, entries: &[u32]) -> Option<std::sync::Arc<Self>> {
        const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
        let s = SHARED_LISTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&i)?.clone();
        ((s.table, s.heap, s.staged_here) == at
            && s.writes == writes
            && s.moved == moved
            && s.count == count
            && s.entries.len() == entries.len()
            && s.entries.iter().zip(entries).all(|(a, b)| (a ^ b) & SHAPE == 0))
        .then_some(s)
    }

    fn publish(i: u32, list: Self) {
        SHARED_LISTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(i, std::sync::Arc::new(list));
    }

    /// Whether it lists a table of `count` slots at `at` (its address, the view heap, whether
    /// views are staged in it) with the layout's `entries`, whatever its counts.
    fn shaped(&self, at: (u64, usize, bool), count: u32, entries: &[u32]) -> bool {
        const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
        (self.table, self.heap, self.staged_here) == at
            && self.count == count
            && self.entries.len() == entries.len()
            && self.records.len() == entries.len()
            && self.entries.iter().zip(entries).all(|(a, b)| (a ^ b) & SHAPE == 0)
    }

    /// The published list of persistent table `i` under any counts, if it lists the table as
    /// [`SharedList::find`] asks: a revision whose words a list takes entry by entry where the
    /// entry's record is the one the word was found from ([`revisable`]).
    fn find_stale(i: u32, at: (u64, usize, bool), count: u32, entries: &[u32]) -> Option<std::sync::Arc<Self>> {
        let s = SHARED_LISTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&i)?.clone();
        s.shaped(at, count, entries).then_some(s)
    }

    /// The last transient list built anew for `layout` in the view heap `heap` (staged views
    /// in it or not), if it has `count` slots and the layout's `entries`: a revision another
    /// list's first build at a fill of that layout takes words from, entry by entry
    /// ([`revisable`]). Its table's address is another's: it is not compared.
    fn donor(layout: u64, (heap, staged_here): (usize, bool), count: u32, entries: &[u32]) -> Option<std::sync::Arc<Self>> {
        let shard = &DONORS[donor_shard(layout)];
        let s = shard.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&(layout, heap, staged_here))?.clone();
        s.shaped((s.table, heap, staged_here), count, entries).then_some(s)
    }

    /// `list` the revision for fills of `layout` from now on ([`SharedList::donor`]).
    fn donate(layout: u64, list: Self) {
        let key = (layout, list.heap, list.staged_here);
        let shard = &DONORS[donor_shard(layout)];
        shard.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key, std::sync::Arc::new(list));
        crate::tablefill::add(crate::tablefill::N::Donated, 1);
    }

    /// A list takes from it in frame `now`: the first in a frame notes the use of its views.
    fn taken(&self, now: u64) {
        if self.used.swap(now, Ordering::Relaxed) != now {
            self.uses.iter().for_each(|u| u.touch(now));
        }
    }
}

#[cfg(test)]
mod shared_list_tests {
    use super::{Adopt, SharedList};
    use std::sync::atomic::AtomicU64;

    fn list(writes: u64, moved: u64) -> SharedList {
        SharedList {
            table: 0x1000,
            heap: 7,
            staged_here: true,
            writes,
            moved,
            count: 4,
            entries: vec![0, 1 | 1 << crate::tablefill::CLASS_SHIFT, 3],
            ways: vec![Adopt::Staged, Adopt::Anew, Adopt::Word],
            words: vec![10, 11, 0, 13],
            records: vec![None; 3],
            uses: Vec::new(),
            used: AtomicU64::new(0),
        }
    }

    #[test]
    fn a_published_list_stands_only_under_its_own_counts_and_shape() {
        // (A table index no other test uses.)
        const I: u32 = 0xFFFF_0001;
        let at = (0x1000, 7, true);
        let shape = [0, 1 | 1 << crate::tablefill::CLASS_SHIFT, 3];
        assert!(SharedList::find(I, at, 5, 9, 4, &shape).is_none());
        SharedList::publish(I, list(5, 9));
        assert!(SharedList::find(I, at, 5, 9, 4, &shape).is_some());
        // The table written, a staged slot moved, another heap, another size, another layout.
        assert!(SharedList::find(I, at, 6, 9, 4, &shape).is_none());
        assert!(SharedList::find(I, at, 5, 10, 4, &shape).is_none());
        assert!(SharedList::find(I, (0x1000, 8, true), 5, 9, 4, &shape).is_none());
        assert!(SharedList::find(I, at, 5, 9, 5, &shape).is_none());
        assert!(SharedList::find(I, at, 5, 9, 4, &[0, 1, 3]).is_none());
        assert!(SharedList::find(I, at, 5, 9, 4, &shape[..2]).is_none());
        // What a walk adds to an entry (its word's kind, owed work) is no part of the shape.
        let walked = [super::OWED, shape[1] | 2 << super::LASTS_SHIFT, 3];
        assert!(SharedList::find(I, at, 5, 9, 4, &walked).is_some());
        // A later build takes its place.
        SharedList::publish(I, list(6, 9));
        assert!(SharedList::find(I, at, 5, 9, 4, &shape).is_none());
        assert!(SharedList::find(I, at, 6, 9, 4, &shape).is_some());
    }

    #[test]
    fn a_stale_revision_is_found_under_any_counts_but_only_for_its_shape() {
        const I: u32 = 0xFFFF_0002;
        let at = (0x1000, 7, true);
        let shape = [0, 1 | 1 << crate::tablefill::CLASS_SHIFT, 3];
        assert!(SharedList::find_stale(I, at, 4, &shape).is_none());
        SharedList::publish(I, list(5, 9));
        // Written since, a staged slot moved since: no list stands for it, a revision does.
        assert!(SharedList::find(I, at, 6, 10, 4, &shape).is_none());
        assert!(SharedList::find_stale(I, at, 4, &shape).is_some());
        assert!(SharedList::find_stale(I, (0x1000, 8, true), 4, &shape).is_none());
        assert!(SharedList::find_stale(I, at, 5, &shape).is_none());
        assert!(SharedList::find_stale(I, at, 4, &[0, 1, 3]).is_none());
    }

    #[test]
    fn a_layouts_revision_is_found_for_any_table_of_it_in_the_same_heap() {
        // (Layout addresses no other test uses.)
        const LAYOUT: u64 = 0xFFFF_0000_0010;
        let shape = [0, 1 | 1 << crate::tablefill::CLASS_SHIFT, 3];
        assert!(SharedList::donor(LAYOUT, (7, true), 4, &shape).is_none());
        SharedList::donate(LAYOUT, list(0, 9));
        // Another fill's table, at another address: the same revision.
        assert!(SharedList::donor(LAYOUT, (7, true), 4, &shape).is_some());
        assert!(SharedList::donor(LAYOUT, (8, true), 4, &shape).is_none());
        assert!(SharedList::donor(LAYOUT, (7, false), 4, &shape).is_none());
        assert!(SharedList::donor(LAYOUT, (7, true), 5, &shape).is_none());
        assert!(SharedList::donor(LAYOUT + 0x100, (7, true), 4, &shape).is_none());
        // A list without a record by entry is no revision.
        let mut bare = list(0, 9);
        bare.records.clear();
        SharedList::donate(LAYOUT + 0x200, bare);
        assert!(SharedList::donor(LAYOUT + 0x200, (7, true), 4, &shape).is_none());
    }
}

#[cfg(test)]
mod bind_snapshot_tests {
    //! The snapshot's records and the comparisons a build makes with them, against the reads the
    //! build made before (`LARP_BIND_SNAPSHOT` off): a record read at each look.
    use super::{alike_marked, alike_with, fill_records};
    use crate::tablefill::{CLASS_SHIFT, INDEX};

    fn record(n: u64) -> [u64; 4] {
        [n, n ^ 0xFF, n << 8, 7]
    }

    /// The comparison as it was: every record read anew at its slot.
    fn alike_before(entries: &[u32], records: &[Option<[u64; 4]>], heap: &[[u64; 4]], in_heap: u32) -> usize {
        entries
            .iter()
            .zip(records)
            .filter(|&(&e, r)| {
                let k = e & INDEX;
                *r == (k < in_heap).then(|| heap[k as usize])
            })
            .count()
    }

    /// Both ways, for a list (`entries`, `records`) against a fill of `fill` over `heap`.
    fn both(entries: &[u32], records: &[Option<[u64; 4]>], fill: &[u32], heap: &[[u64; 4]], in_heap: u32) -> (usize, usize) {
        let mut snap = Vec::new();
        fill_records(fill, in_heap, |k| heap[k as usize], &mut snap);
        let now = |k: u32| (k < in_heap).then(|| heap[k as usize]);
        (alike_with(entries, records, fill, &snap, now), alike_before(entries, records, heap, in_heap))
    }

    fn found(entries: &[u32], heap: &[[u64; 4]], in_heap: u32) -> Vec<Option<[u64; 4]>> {
        entries.iter().map(|&e| (e & INDEX < in_heap).then(|| heap[(e & INDEX) as usize])).collect()
    }

    #[test]
    fn a_fill_of_the_same_records_matches_every_entry() {
        let heap: Vec<_> = (0..8).map(record).collect();
        let entries = [0, 2, 3 | 1 << CLASS_SHIFT, 5 | 2 << CLASS_SHIFT];
        let records = found(&entries, &heap, 8);
        assert_eq!(both(&entries, &records, &entries, &heap, 8), (4, 4));
    }

    #[test]
    fn slots_past_the_heap_have_no_record_either_way() {
        let heap: Vec<_> = (0..8).map(record).collect();
        let entries = [1, 6, 7];
        // (The view heap ends at slot 6: the last two have no record.)
        let records = found(&entries, &heap, 6);
        let mut snap = Vec::new();
        fill_records(&entries, 6, |k| heap[k as usize], &mut snap);
        assert_eq!(snap, vec![Some(heap[1]), None, None]);
        assert_eq!(both(&entries, &records, &entries, &heap, 6), (3, 3));
        // A list found when the heap reached further: those entries differ now.
        let wider = found(&entries, &heap, 8);
        assert_eq!(both(&entries, &wider, &entries, &heap, 6), (1, 1));
    }

    #[test]
    fn a_partial_rewrite_matches_only_the_entries_left_alone() {
        let mut heap: Vec<_> = (0..8).map(record).collect();
        let entries = [0, 1, 2, 3, 4];
        let records = found(&entries, &heap, 8);
        heap[1] = record(100);
        heap[3] = record(101);
        assert_eq!(both(&entries, &records, &entries, &heap, 8), (3, 3));
    }

    #[test]
    fn a_list_of_another_order_or_shape_is_compared_by_reads_at_its_own_slots() {
        let heap: Vec<_> = (0..8).map(record).collect();
        let fill = [0, 1, 2, 3];
        // Moved: the list's entries at other positions (another layout's order).
        let moved = [3, 2, 1, 0];
        let records = found(&moved, &heap, 8);
        assert_eq!(both(&moved, &records, &fill, &heap, 8), (4, 4));
        // Another class at the same slots: the records alone are compared (the shape is the
        // build's own check), as before.
        let reclassed = [0 | 1 << CLASS_SHIFT, 1, 2 | 2 << CLASS_SHIFT, 3];
        let records = found(&reclassed, &heap, 8);
        assert_eq!(both(&reclassed, &records, &fill, &heap, 8), (4, 4));
        // Longer than the fill: the entries past it are read.
        let longer = [0, 1, 2, 3, 4, 5];
        let records = found(&longer, &heap, 8);
        assert_eq!(both(&longer, &records, &fill, &heap, 8), (6, 6));
    }

    #[test]
    fn the_marks_are_the_entries_a_build_would_find_alike() {
        // The build carries entry i where the list before's record there is the fill's: the
        // marks kept from the comparison are that equality, entry by entry.
        let mut heap: Vec<_> = (0..140).map(record).collect();
        let entries: Vec<u32> = (0..130).collect();
        let records = found(&entries, &heap, 140);
        for k in [3, 64, 65, 129] {
            heap[k] = record(1000 + k as u64);
        }
        let mut snap = Vec::new();
        fill_records(&entries, 140, |k| heap[k as usize], &mut snap);
        let now = |k: u32| Some(heap[k as usize]);
        let mut matched = Vec::new();
        let n = alike_marked(&entries, &records, &entries, &snap, now, &mut matched);
        assert_eq!(n, alike_with(&entries, &records, &entries, &snap, now));
        for (i, r) in records.iter().enumerate() {
            let carried = *r == snap[i];
            assert_eq!(matched[i / 64] >> (i % 64) & 1 != 0, carried, "entry {i}");
        }
        assert_eq!(n, 126);
    }

    #[test]
    fn a_slot_reused_for_another_view_is_not_matched_by_its_old_record() {
        let mut heap: Vec<_> = (0..8).map(record).collect();
        let entries = [2, 4, 6];
        let records = found(&entries, &heap, 8);
        // Freed and made again at slot 4 with another view; slot 6 written back as it was.
        heap[4] = record(400);
        heap[6] = record(6);
        assert_eq!(both(&entries, &records, &entries, &heap, 8), (2, 2));
    }
}

/// `LARP_TABLE_SHARED=0|1` (default 1): [`SharedList`].
pub(crate) mod table_shared {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

    static ON: AtomicU8 = AtomicU8::new(2);

    #[inline]
    pub(crate) fn on() -> bool {
        match ON.load(Relaxed) {
            2 => {
                let on = crate::perf_flags::speed_on("LARP_TABLE_SHARED");
                ON.store(u8::from(on), Relaxed);
                on
            }
            on => on == 1,
        }
    }
}

/// `LARP_TABLE_REVISION=0|1|check` (default 1): a list's build takes words from a revision
/// published under other counts, entry by entry ([`revisable`]): a persistent table's list
/// published before the table was written or a staged slot moved (with `LARP_TABLE_SHARED`),
/// and for a transient table's first fill at a root slot in a list, the last list built anew
/// for its layout in any list ([`SharedList::donor`]). What a list owes per entry it takes is
/// owed at the entry's first read by a stage, as for a word taken from a published list under
/// its own counts. `check`: every entry is found as before, and the word a revision would have
/// given is compared with it.
/// `LARP_BIND_SNAPSHOT` (on; `0` turns it off): a table list's build reads each entry's 32-byte record
/// once, whole (`crate::descriptor::whole_record`), at the build's start, and every look the
/// build takes at it is that read: the shelf's and the list before's comparisons, the revision's,
/// the read-ahead, the entry's own word and its bytes. Before, an entry's record was read up to
/// once for the list before, once a shelved list of its layout, twice for the read-ahead, once for
/// a revision, once for its word and again inside the bytes' and the slot's look-ups. With the
/// list before's records all found again, no shelved list can name more of them: the shelf is
/// not compared.
pub(crate) mod bind_snapshot {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

    /// 2 until asked for; 0 off, 1 on.
    static ON: AtomicU8 = AtomicU8::new(2);

    #[inline]
    pub(crate) fn on() -> bool {
        match ON.load(Relaxed) {
            2 => {
                let on = crate::perf_flags::speed_on("LARP_BIND_SNAPSHOT");
                if on {
                    tracing::info!("table lists: a build reads each entry's record once (LARP_BIND_SNAPSHOT)");
                }
                ON.store(u8::from(on), Relaxed);
                on
            }
            on => on == 1,
        }
    }
}

pub(crate) mod table_revision {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

    /// 3 until asked for; 0 off, 1 on, 2 check.
    static MODE: AtomicU8 = AtomicU8::new(3);

    #[inline]
    pub(crate) fn mode() -> u8 {
        match MODE.load(Relaxed) {
            3 => {
                let mode = match std::env::var("LARP_TABLE_REVISION").as_deref().map(str::trim) {
                    Ok("0" | "off") => 0,
                    Ok("check") => 2,
                    _ => 1,
                };
                if mode != 0 {
                    tracing::info!(
                        check = mode == 2,
                        "table lists: builds take words from revisions published under other counts, entry by entry (LARP_TABLE_REVISION)"
                    );
                }
                MODE.store(mode, Relaxed);
                mode
            }
            mode => mode,
        }
    }

}

/// [`State::stand`] with [`bind_snapshot`]: the records of a fill's `entries` (index and class),
/// each read once with `read` at its slot; None for a slot past the `in_heap` slots the view
/// heap holds (no record).
fn fill_records(entries: &[u32], in_heap: u32, read: impl Fn(u32) -> [u64; 4], out: &mut Vec<Option<[u64; 4]>>) {
    out.clear();
    out.extend(entries.iter().map(|&e| {
        let k = e & crate::tablefill::INDEX;
        (k < in_heap).then(|| read(k))
    }));
}

/// How many of a list's entries (`entries`, with the `records` each was found from) have the
/// record a fill has at their slot now: the fill's snapshot (`fill`, `snap`) where the same
/// position names the same slot, else `now` reads it (another layout's order, or no snapshot).
fn alike_with(
    entries: &[u32],
    records: &[Option<[u64; 4]>],
    fill: &[u32],
    snap: &[Option<[u64; 4]>],
    now: impl Fn(u32) -> Option<[u64; 4]>,
) -> usize {
    use crate::tablefill::INDEX;
    entries
        .iter()
        .zip(records)
        .enumerate()
        .filter(|&(i, (&e, r))| {
            let k = e & INDEX;
            let record = match (fill.get(i), snap.get(i)) {
                (Some(&f), Some(&s)) if f & INDEX == k => s,
                _ => now(k),
            };
            *r == record
        })
        .count()
}

/// [`alike_with`], with the entries that match marked in `matched`, a bit each by position.
fn alike_marked(
    entries: &[u32],
    records: &[Option<[u64; 4]>],
    fill: &[u32],
    snap: &[Option<[u64; 4]>],
    now: impl Fn(u32) -> Option<[u64; 4]>,
    matched: &mut Vec<u64>,
) -> usize {
    use crate::tablefill::INDEX;
    matched.clear();
    matched.resize(entries.len().div_ceil(64), 0);
    let mut n = 0;
    for (i, (&e, r)) in entries.iter().zip(records).enumerate() {
        let k = e & INDEX;
        let record = match (fill.get(i), snap.get(i)) {
            (Some(&f), Some(&s)) if f & INDEX == k => s,
            _ => now(k),
        };
        if *r == record {
            matched[i / 64] |= 1 << (i % 64);
            n += 1;
        }
    }
    n
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    built: Box<Built>,
    /// Lists of fills before at this root slot, kept for a build from the
    /// one that names most of a new fill's records ([`State::stand`],
    /// `LARP_TABLE_SHELF`): the oldest first; one not `made` holds none.
    shelf: Vec<Box<Built>>,
    /// Its fill's published list (`crate::tabledirect`).
    direct: direct::OnSlot,
}

/// How many lists of fills before a root slot keeps for a build from them
/// ([`SlotTable::shelf`]): `LARP_TABLE_SHELF`, 4 unless set; 0 keeps none,
/// and a build is from the list of the fill just before alone.
fn shelf_most() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LARP_TABLE_SHELF").ok().and_then(|v| v.trim().parse::<usize>().ok()).map_or(4, |n| n.min(16))
    })
}

/// Max capacity kept per vector inside a [`Built`] across list resets.
const BUILT_KEEP_BYTES: usize = 4 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

fn reuse_built_vec<T>(v: &mut Vec<T>) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > BUILT_KEEP_BYTES {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

impl Built {
    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    fn reuse(&mut self) {
        self.made = false;
        self.prior = false;
        self.adopted = false;
        self.owed = 0;
        self.lasts_bits.clear();
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
    }

    /// `other`'s list, in this one's room: where it stands, its entries,
    /// words and records (a build's own vectors left empty).
    fn copy_from(&mut self, other: &Built) {
        (self.made, self.part, self.list, self.live, self.heap, self.writes) =
            (other.made, other.part, other.list, other.live, other.heap, other.writes);
        (self.counts, self.count, self.owed, self.chunk, self.offset, self.prior, self.layout) =
            (other.counts, other.count, other.owed, other.chunk, other.offset, other.prior, other.layout);
        self.entries.clone_from(&other.entries);
        self.owing.clone_from(&other.owing);
        self.lasts_bits.clone_from(&other.lasts_bits);
        self.at.clone_from(&other.at);
        self.words.clone_from(&other.words);
        self.bytes.clone_from(&other.bytes);
        self.records.clone_from(&other.records);
        self.before.clear();
        self.before_bytes.clear();
        self.found.clear();
        self.adopted = other.adopted;
    }
}

impl SlotTable {
    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.reuse_lists();
    }

    /// Its list and those on its shelf emptied ([`Built::reuse`]), its published list let go.
    fn reuse_lists(&mut self) {
        self.direct = direct::OnSlot::default();
        self.built.reuse();
        self.shelf.iter_mut().for_each(|b| b.reuse());
    }
}

/// What a bind found of a table's list ([`State::stand`]), for the times
/// `LARP_RECORD_TIMES` sums apart: built at a fill's first bind (anew, from
/// the list of the fill before, or from one kept on the root slot's shelf),
/// standing with entries made readable, standing with nothing owed, or
/// standing and taken again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stood {
    Built,
    Carried,
    Shelved,
    /// A persistent table's, built from a published list ([`SharedList`]).
    Adopted,
    Worked,
    Found,
    Retaken,
}

impl Stood {
    /// The kind of `crate::list::SITES` its time is summed under.
    fn site(self) -> usize {
        match self {
            Stood::Built => crate::list::SITE_TABLES_BUILT,
            Stood::Carried | Stood::Adopted => crate::list::SITE_TABLES_CARRIED,
            Stood::Shelved => crate::list::SITE_TABLES_SHELVED,
            Stood::Worked => crate::list::SITE_TABLES_WORKED,
            Stood::Found => crate::list::SITE_TABLES_FOUND,
            Stood::Retaken => crate::list::SITE_TABLES_RETAKEN,
        }
    }
}

/// `started`'s time summed under kind `site` (`LARP_RECORD_TIMES`), if it
/// was taken.
fn took_at(site: usize, started: Option<std::time::Instant>) {
    if let Some(started) = started {
        crate::list::recorded(site, started);
    }
}

/// [`took_at`] of `n` things at once.
fn took_n(site: usize, started: Option<std::time::Instant>, n: u64) {
    if let Some(started) = started {
        crate::list::recorded_n(site, started, n);
    }
}

/// Now, if `LARP_RECORD_TIMES` sums the layer's parts.
fn time_now() -> Option<std::time::Instant> {
    crate::list::timing().then(std::time::Instant::now)
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
///
/// With `LARP_ACCESS_CLASSES` (`crate::access`) a texture view's read is
/// [`Lasts::Textures`], until a texture of the list is written, and
/// [`Lasts::Counts`] is a buffer view's, until the list's refreshes are
/// emptied: neither is owed again at the other's count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
    Textures = 3,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            3 => Lasts::Textures,
            _ => Lasts::Counts,
        }
    }

    /// The same in `crate::access`'s terms (with `LARP_ACCESS_CLASSES`).
    fn stands(self) -> crate::access::Stands {
        use crate::access::Stands;
        match self {
            Lasts::Counts => Stands::Buffers,
            Lasts::Opening => Stands::Opening,
            Lasts::List => Stands::List,
            Lasts::Textures => Stands::Textures,
        }
    }
}

/// Whether list entry `entry`'s work done, standing as its [`Lasts`] says,
/// is owed again now the counts moved from `was` to `now`.
fn owed_again(entry: u32, was: Counts, now: Counts) -> bool {
    let (buffers, textures) = (was.buffers != now.buffers, was.textures != now.textures);
    match Lasts::of(entry) {
        Lasts::Counts => buffers || textures && !crate::access::classes(),
        Lasts::Textures => textures,
        Lasts::Opening => was.objects != now.objects,
        Lasts::List => false,
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
    /// The word is the slot of a staged view a table entry keeps
    /// (`crate::descriptor::stage::Found::Table`): what another list of the same table may name
    /// as it is ([`SharedList`]).
    shared: bool,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
    /// A published list's words, from this word of the buffer of published lists on
    /// (`crate::tabledirect`).
    Direct(u32),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
    /// What the list did for each access group it bound (`crate::access`),
    /// by the group's dense index: for the published spans' binds.
    #[allow(dead_code)]
    groups: crate::access::Groups,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read => Lasts::Counts,
            // (A view of nothing needs nothing in the list, ever: its slot
            // names the same view while the state stays live.)
            Steady::Any if crate::access::classes() => Lasts::List,
            Steady::Texture if crate::access::classes() => Lasts::Textures,
            Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }

    /// How long the work stands in `crate::access`'s terms, whatever
    /// `LARP_ACCESS_CLASSES` says (an access group's record keeps the
    /// classes apart): what a published span's bind marks.
    #[allow(dead_code)]
    fn stands(self) -> crate::access::Stands {
        use crate::access::Stands;
        match self {
            Steady::Read => Stands::Buffers,
            Steady::Any | Steady::Held { .. } => Stands::List,
            Steady::Object => Stands::Opening,
            Steady::Texture => Stands::Textures,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin<L: ListEpochs + ?Sized>(&mut self, list: &L, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.list_id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_epoch();
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    fn ready<L: ListEpochs + ?Sized>(&mut self, list: &L, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            (kind == ResourceType::Srv && {
                self.textures_now(list);
                self.texture.test(n)
            })
            .then_some(if crate::access::classes() { Lasts::Textures } else { Lasts::Counts })
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready<L: ListEpochs + ?Sized>(&mut self, list: &L, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    fn refreshes_now<L: ListEpochs + ?Sized>(&mut self, list: &L) {
        let epoch = list.refresh_epoch();
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now<L: ListEpochs + ?Sized>(&mut self, list: &L) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    /// A host list as `Seen` reads it.
    struct List {
        id: u64,
        refresh: u64,
        textures: u64,
    }

    impl ListEpochs for List {
        fn list_id(&self) -> u64 {
            self.id
        }
        fn refresh_epoch(&self) -> u64 {
            self.refresh
        }
        fn texture_writes(&self) -> u64 {
            self.textures
        }
    }

    const SRV: ResourceType = ResourceType::Srv;
    const UAV: ResourceType = ResourceType::Uav;

    /// A table's read of slot `n` through `Seen`, as `read_entry` does it:
    /// the work done where the bits say it is not, then marked `steady`.
    fn read(seen: &mut Seen, list: &List, n: usize, kind: ResourceType, texture: bool, steady: Steady, worked: &mut u32) {
        seen.named.set(n);
        if seen.ready(list, n, kind, texture).is_none() {
            *worked += 1;
            seen.made_ready(list, n, steady);
        }
    }

    #[test]
    fn a_slot_named_by_several_tables_is_worked_once() {
        let (mut seen, list) = (Seen::default(), List { id: 1, refresh: 0, textures: 0 });
        seen.begin(&list, 1);
        let mut worked = 0;
        // Three tables of the list name staged slot 7 (a buffer) and 9 (a texture).
        for _ in 0..3 {
            read(&mut seen, &list, 7, SRV, false, Steady::Read, &mut worked);
            read(&mut seen, &list, 9, SRV, true, Steady::Texture, &mut worked);
        }
        assert_eq!(worked, 2);
    }

    #[test]
    fn a_texture_write_redoes_textures_only() {
        let (mut seen, mut list) = (Seen::default(), List { id: 1, refresh: 0, textures: 0 });
        seen.begin(&list, 1);
        let mut worked = 0;
        read(&mut seen, &list, 7, SRV, false, Steady::Read, &mut worked);
        read(&mut seen, &list, 9, SRV, true, Steady::Texture, &mut worked);
        list.textures += 1;
        assert!(seen.ready(&list, 7, SRV, false).is_some());
        assert!(seen.ready(&list, 9, SRV, true).is_none());
    }

    #[test]
    fn emptied_refreshes_redo_buffers_only() {
        let (mut seen, mut list) = (Seen::default(), List { id: 1, refresh: 0, textures: 0 });
        seen.begin(&list, 1);
        let mut worked = 0;
        read(&mut seen, &list, 7, SRV, false, Steady::Read, &mut worked);
        read(&mut seen, &list, 8, SRV, false, Steady::Held { writes: false }, &mut worked);
        read(&mut seen, &list, 9, SRV, true, Steady::Texture, &mut worked);
        list.refresh += 1;
        assert!(seen.ready(&list, 7, SRV, false).is_none());
        // A copy the list holds stands while the list does.
        assert_eq!(seen.ready(&list, 8, SRV, false), Some(Lasts::List));
        assert!(seen.ready(&list, 9, SRV, true).is_some());
    }

    #[test]
    fn another_list_or_live_serial_redoes_all() {
        let (mut seen, list) = (Seen::default(), List { id: 1, refresh: 0, textures: 0 });
        seen.begin(&list, 1);
        let mut worked = 0;
        read(&mut seen, &list, 7, SRV, false, Steady::Read, &mut worked);
        read(&mut seen, &list, 8, SRV, false, Steady::Held { writes: true }, &mut worked);
        read(&mut seen, &list, 9, SRV, true, Steady::Texture, &mut worked);
        // Another list (a reset moves the number): nothing ready; the slots stay named.
        let other = List { id: 2, refresh: 0, textures: 0 };
        seen.begin(&other, 1);
        for (n, texture) in [(7, false), (8, false), (9, true)] {
            assert!(seen.ready(&other, n, SRV, texture).is_none());
            assert!(seen.named.test(n));
        }
        read(&mut seen, &other, 8, SRV, false, Steady::Held { writes: true }, &mut worked);
        // Another live serial: nothing named, nothing ready.
        seen.begin(&other, 2);
        assert!(!seen.named.test(8));
        assert!(seen.ready(&other, 8, SRV, false).is_none());
    }

    #[test]
    fn a_read_never_stands_for_an_unordered_use() {
        let (mut seen, list) = (Seen::default(), List { id: 1, refresh: 0, textures: 0 });
        seen.begin(&list, 1);
        let mut worked = 0;
        read(&mut seen, &list, 7, SRV, false, Steady::Read, &mut worked);
        read(&mut seen, &list, 8, SRV, false, Steady::Held { writes: false }, &mut worked);
        read(&mut seen, &list, 9, SRV, true, Steady::Texture, &mut worked);
        assert!(seen.ready(&list, 7, UAV, false).is_none());
        assert!(seen.ready(&list, 8, UAV, false).is_none());
        assert!(seen.ready(&list, 9, UAV, true).is_none());
        // The fed heap's copy: its shader writes stay, any use stands.
        read(&mut seen, &list, 10, SRV, false, Steady::Held { writes: true }, &mut worked);
        assert_eq!(seen.ready(&list, 10, UAV, false), Some(Lasts::List));
    }

    /// A standing list of slots 0..5: 0 a texture's read, 1 a buffer's
    /// refresh, 2 held, 3 a buffer object's copy, 4 owed.
    fn built() -> Built {
        let mut b = Built::default();
        b.words = vec![0; 5];
        b.at = (1..=5).collect();
        let lasts = [Lasts::Textures, Lasts::Counts, Lasts::List, Lasts::Opening, Lasts::Counts];
        b.entries = (0..5).map(|k| k | (lasts[k as usize] as u32) << LASTS_SHIFT | if k == 4 { OWED } else { 0 }).collect();
        b.owe_with(true);
        b
    }

    fn owing(b: &Built) -> Vec<u32> {
        (0..5).filter(|&k| b.owes(k)).collect()
    }

    #[test]
    fn class_masks_owe_by_class() {
        let was = Counts::default();
        let mut b = built();
        assert_eq!((owing(&b), b.owed), (vec![4], 1));
        b.owe_moved(was, Counts { textures: 1, ..was });
        assert_eq!((owing(&b), b.owed), (vec![0, 4], 2));
        assert!(b.entries[0] & OWED != 0);
        let mut b = built();
        b.owe_moved(was, Counts { buffers: 1, ..was });
        assert_eq!((owing(&b), b.owed), (vec![1, 4], 2));
        let mut b = built();
        b.owe_moved(was, Counts { objects: 1, ..was });
        assert_eq!((owing(&b), b.owed), (vec![3, 4], 2));
        // Owed once only: a second move of the same count adds nothing.
        b.owe_moved(was, Counts { objects: 2, ..was });
        assert_eq!(b.owed, 2);
        // The same entries a walk of every entry owes (by its classes).
        let mut b = built();
        let now = Counts { buffers: 1, textures: 1, objects: 1, moved: 0 };
        b.owe_moved(was, now);
        let mut walked = built();
        for e in &mut walked.entries {
            if Lasts::of(*e) != Lasts::List {
                *e |= OWED;
            }
        }
        walked.owe_with(true);
        assert_eq!((owing(&b), b.owed, b.entries.clone()), (owing(&walked), walked.owed, walked.entries.clone()));
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
pub(crate) const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        crate::host::CARD_CONSTANTS[10].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        crate::host::CARD_CONSTANTS[11].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::At(buffer.to_owned(), offset))
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// At this byte of a buffer of the host's, on 256 bytes with room for
    /// the view: a raw view is made of them at a slot of the list's own.
    At(ID3D12Resource, u64),
}

/// `list` reads `len` bytes at `address` of the fed heap's `copy` where
/// they are: all the list needs is to hold the copy until its reset
/// (`crate::shadow::Shadow::refresh` moves none of this copy's bytes). With
/// `crate::fedonce` it is asked once: `held` names the list that holds the
/// copy, by the number a list has from one reset to the next
/// (`HostList::id`; what a list held goes at its reset and nowhere else).
fn hold_fed(
    held: &mut (u64, usize),
    list: &HostList,
    copy: &std::sync::Arc<crate::shadow::Shadow>,
    address: u64,
    len: u64,
    who: Who,
) {
    if !crate::fedonce::on() {
        copy.refresh(list, address, len, Ask::sized(who, len));
        return;
    }
    let key = (list.id(), std::sync::Arc::as_ptr(copy) as usize);
    if *held != key {
        copy.refresh(list, address, len, Ask::sized(who, len));
        *held = key;
    }
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    fed_held: &mut (u64, usize),
    address: u64,
    size: u32,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // The same answer as below with less asked (`crate::fedonce`): the fed
    // heap's copy with no count taken of it, held by the list once, and the
    // views counted only where their line is printed.
    if crate::fedonce::on()
        && let Some(copy) = crate::heapfeed::copy_holding(address, u64::from(size))
        && let Some(units) = host.heap_view(address, size)
    {
        hold_fed(fed_held, list, copy, address, u64::from(size), Who::TableCbv);
        if tracing::enabled!(tracing::Level::DEBUG) {
            crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
        }
        return Some(Constants::InHeap(units));
    }
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.named(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS[7].fetch_add(1, Ordering::Relaxed);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                crate::host::CARD_CONSTANTS[8].fetch_add(1, Ordering::Relaxed);
                if let Some(at) = piece_constants(list, address, size) {
                    crate::host::CARD_CONSTANTS[9].fetch_add(1, Ordering::Relaxed);
                    return Some(at);
                }
            }
            crate::host::CARD_CONSTANTS[which + 1].fetch_add(1, Ordering::Relaxed);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            crate::host::CARD_CONSTANTS[which + 2].fetch_add(1, Ordering::Relaxed);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
            return Some(Constants::At(shadow.buffer.clone(), offset));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        let (start, len) = shadow.span();
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        if named.len() < 32 && !named.contains(&(address >> 16)) {
            named.push(address >> 16);
            tracing::debug!(
                "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                 the copy of {start:#x}+{len:#x}",
                address - start,
            );
        }
        drop(named);
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.named(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.named(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(&shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(Constants::At(buffer.to_owned(), offset))
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

/// Draws recorded on the host GPU so far, each list's added as it closes
/// (`crate::drawcount`).
pub(crate) static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Heap-pass tail (PR-5): passes by how long they took (microsecond buckets
/// below), the longest pass and the most slots one looked at, and the longest
/// wait for the pass's lock, since the report last took them. The pass lands
/// whole on one arbitrary recorder, so its max/p99 are the lows-relevant
/// numbers, not its mean.
pub(crate) static HEAP_PASS_HIST: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
pub(crate) static HEAP_PASS_MAX_MICROS: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_PASS_SLOTS_MAX: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_PASS_LOCK_WAIT_MAX_MICROS: AtomicU64 = AtomicU64::new(0);
/// Upper bounds of [`HEAP_PASS_HIST`]'s buckets but the last, in microseconds.
pub(crate) const HEAP_PASS_BUCKETS: [u64; 8] =
    [100, 500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000];

/// One heap pass of `micros` over `slots` slots, counted in the tail above.
fn heap_pass_timed(micros: u64, slots: usize) {
    let bucket = HEAP_PASS_BUCKETS
        .iter()
        .position(|&bound| micros < bound)
        .unwrap_or(HEAP_PASS_BUCKETS.len());
    HEAP_PASS_HIST[bucket].fetch_add(1, Ordering::Relaxed);
    HEAP_PASS_MAX_MICROS.fetch_max(micros, Ordering::Relaxed);
    HEAP_PASS_SLOTS_MAX.fetch_max(slots as u64, Ordering::Relaxed);
}

/// The heap-pass tail since the last call: (longest pass, most slots, longest
/// lock wait, bucket counts), microseconds but the slots.
pub(crate) fn take_heap_pass_tail() -> (u64, u64, u64, [u64; 9]) {
    (
        HEAP_PASS_MAX_MICROS.swap(0, Ordering::Relaxed),
        HEAP_PASS_SLOTS_MAX.swap(0, Ordering::Relaxed),
        HEAP_PASS_LOCK_WAIT_MAX_MICROS.swap(0, Ordering::Relaxed),
        std::array::from_fn(|i| HEAP_PASS_HIST[i].swap(0, Ordering::Relaxed)),
    )
}

/// The p99 bucket's upper bound in microseconds from `hist` counts (the last
/// bucket's bound is `max`): 0 with no passes.
pub(crate) fn heap_pass_p99(hist: &[u64; 9], max: u64) -> u64 {
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return 0;
    }
    let rank = (total * 99).div_ceil(100).max(1);
    let mut seen = 0u64;
    for (i, &n) in hist.iter().enumerate() {
        seen += n;
        if seen >= rank {
            return HEAP_PASS_BUCKETS.get(i).copied().unwrap_or(max);
        }
    }
    max
}

/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

/// What the heap pass finds at `slots[n]` of view heap `heap` (its host heap
/// `host`): the view the title's record there names, the host slot made from
/// it, and what the view reads ([`Picked`]). Every 64th look asks whether the
/// device lives while `alive` says it did; a removal is said once, with the
/// views of the 64 slots before it (and `gone` set for the passes after).
fn look_at_slot(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    slots: &[u32],
    n: usize,
    alive: &std::sync::atomic::AtomicBool,
    gone: &std::sync::atomic::AtomicBool,
) -> (Option<View>, Option<Picked>) {
    let index = slots[n];
    let handle = heap.handle(index);
    let mirror_at = time_now();
    let view = handle.and_then(|handle| host.mirror(index, handle, true));
    took_at(crate::list::SITE_LOOK_MIRROR, mirror_at);
    let now = match (&view, handle) {
        (Some(view), Some(handle)) => {
            // Every 64 views while the device lives (a cheap query).
            if n % 64 == 63
                && alive.load(Ordering::Relaxed)
                && let Some(why) = crate::descriptor::host::device_removed()
                && alive.swap(false, Ordering::Relaxed)
            {
                gone.store(true, Ordering::Relaxed);
                let last: Vec<String> = slots[n - 63..=n]
                    .iter()
                    .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                    .map(|s| s.chars().take(200).collect())
                    .collect();
                tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                crate::host::log_removal_context();
            }
            // The copy the slot shows (`buffer_copy`), not the one
            // the view's range alone would find.
            let copy_at = time_now();
            let found = crate::descriptor::host::buffer_copy_watched(view);
            took_at(crate::list::SITE_LOOK_COPY, copy_at);
            found.map(|(found, watch)| {
                let copy = found.map(|((shadow, address, len), _)| {
                    #[cfg(feature = "diagnostics")]
                    if host.shows(index, &shadow.buffer) == Some(false) {
                        HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                    }
                    (shadow.shared(), address, address + len)
                });
                Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
            })
        }
        _ => None,
    };
    (view, now)
}

/// How many threads the heap pass looks at its slots on, its own among them
/// (`LARP_HEAP_PASS_THREADS`, 1 unless set: on its own). On the RX 5700 XT's
/// four-core i3 four threads made the looks slower (play46: 26 us a slot against
/// 11.5 on one, the pass 33 ms a frame against 17): the cores are busy with the
/// title's own threads, and the looks share locks.
#[cfg(not(feature = "diagnostics"))]
fn heap_pass_threads() -> usize {
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        std::env::var("LARP_HEAP_PASS_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).map_or(1, |n| n.clamp(1, 16))
    })
}

/// `LARP_HEAP_PASS_ALTERNATE=n` (2 or more): the experiment of [`State::heap_buffers`].
fn heap_pass_alternate() -> Option<u64> {
    static N: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LARP_HEAP_PASS_ALTERNATE").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n >= 2))
}

/// The fewest slots a thread of the heap pass is given: fewer are looked at
/// on fewer threads (a thread costs some tens of microseconds to start, a
/// slot some 11 us: play45 looked at 800 a frame).
#[cfg(not(feature = "diagnostics"))]
const HEAP_PASS_LEAST: usize = 64;

/// The title's view heap, for the heap pass's helper threads ([`look_at_slots`]).
#[cfg(not(feature = "diagnostics"))]
struct SharedHeap<'a>(&'a crate::descriptor::Heap);

// SAFETY: the title's view heap is one object every title thread uses at once
// through its pointer (`descriptor::heap`), and the pass's helpers use it as they
// do: they read slots' records and make host slots under those slots' locks
// (`HostHeap::mirror`). The helpers end before the pass returns.
#[cfg(not(feature = "diagnostics"))]
unsafe impl Sync for SharedHeap<'_> {}

#[cfg(not(feature = "diagnostics"))]
impl SharedHeap<'_> {
    fn get(&self) -> &crate::descriptor::Heap {
        self.0
    }
}

/// [`look_at_slot`] of every one of `slots`, in their order, each thread
/// ([`heap_pass_threads`]) given a run of them; what each slot's view reads.
/// A look takes only that slot's lock of the host heap (`HostHeap::mirror`)
/// and the copies' own (`buffer_copy_watched`), as title threads writing
/// slots at the same time do.
#[cfg(not(feature = "diagnostics"))]
fn look_at_slots(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    slots: &[u32],
    alive: &std::sync::atomic::AtomicBool,
    gone: &std::sync::atomic::AtomicBool,
) -> Vec<Option<Picked>> {
    let threads = heap_pass_threads().min(slots.len() / HEAP_PASS_LEAST).max(1);
    let heap = SharedHeap(heap);
    let look = |n: usize| look_at_slot(heap.get(), host, slots, n, alive, gone).1;
    if threads == 1 {
        return (0..slots.len()).map(look).collect();
    }
    let share = slots.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let look = &look;
        let helpers: Vec<_> = (1..threads)
            .map(|t| scope.spawn(move || (t * share..((t + 1) * share).min(slots.len())).map(look).collect::<Vec<_>>()))
            .collect();
        let mut found: Vec<Option<Picked>> = Vec::with_capacity(slots.len());
        found.extend((0..share.min(slots.len())).map(look));
        for helper in helpers {
            match helper.join() {
                Ok(part) => found.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        found
    })
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
#[derive(Default)]
pub(crate) struct Picks {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots of each watched range: those of at most [`SHORT_WATCH`]
    /// bytes in the order of their start, so that a change of copies finds its own by a range (a look at every watch of the heap, some 80,000, was
    /// a few ms of every pass); the longer ones apart, looked at each.
    short_watch: std::collections::BTreeMap<(u64, u64), std::collections::BTreeSet<u32>>,
    long_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: crate::host::FastMap<usize, Span>,
    /// The slots whose view reads a copy.
    views: u32,
    /// The copies the last pass only held, for the room the next one's list
    /// needs (`HostList::defer_heap`).
    #[cfg(not(feature = "diagnostics"))]
    held: usize,
}

/// The longest watched range [`Picks`] finds by its start ([`Picks::short_watch`]).
const SHORT_WATCH: u64 = 4 << 20;

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    ends: Ends,
}

/// Ranges `[from, to)` with their number at each beginning and each end, and
/// the lowest beginning and highest end among them, kept as ranges come and
/// go: the heap pass asks it of every copy at every frame.
#[derive(Default)]
struct Ends {
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
    /// `None` with no range.
    outer: Option<(u64, u64)>,
}

impl Ends {
    fn add(&mut self, from: u64, to: u64) {
        *self.from.entry(from).or_default() += 1;
        *self.to.entry(to).or_default() += 1;
        self.outer = Some(self.outer.map_or((from, to), |o| (o.0.min(from), o.1.max(to))));
    }

    fn remove(&mut self, from: u64, to: u64) {
        let mut last = false;
        for (ends, at) in [(&mut self.from, from), (&mut self.to, to)] {
            if let Some(n) = ends.get_mut(&at) {
                *n -= 1;
                if *n == 0 {
                    ends.remove(&at);
                    last = true;
                }
            }
        }
        // Only the last range at a beginning or an end can move the outer ones.
        if last {
            self.outer = self.from.keys().next().copied().zip(self.to.keys().next_back().copied());
        }
    }
}

impl Picked {
    /// Whether it is what `other` is: the same copy and range of it, the
    /// same watch, the same table entry.
    fn same_as(&self, other: &Picked) -> bool {
        let copy = match (&self.copy, &other.copy) {
            (None, None) => true,
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.0, &b.0) && (a.1, a.2) == (b.1, b.2),
            _ => false,
        };
        copy && self.watch == other.watch && self.entry == other.entry
    }
}

impl Picks {
    fn take(&mut self, slot: u32) -> Option<Picked> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                span.ends.remove(*from, *to);
                if span.ends.outer.is_none() {
                    self.spans.remove(&key);
                }
                self.views -= 1;
            }
        }
        if was.watch.1 - was.watch.0 <= SHORT_WATCH {
            if let Some(at) = self.short_watch.get_mut(&was.watch) {
                at.remove(&slot);
                if at.is_empty() {
                    self.short_watch.remove(&was.watch);
                }
            }
        } else if let Some(at) = self.long_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.long_watch.remove(&was.watch);
            }
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let span = self.spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert_with(|| Span {
                shadow: shadow.clone(),
                ends: Ends::default(),
            });
            span.ends.add(*from, *to);
            self.views += 1;
        }
        if picked.watch.1 - picked.watch.0 <= SHORT_WATCH {
            self.short_watch.entry(picked.watch).or_default().insert(slot);
        } else {
            self.long_watch.entry(picked.watch).or_default().insert(slot);
        }
        self.slots.insert(slot, picked);
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked>, alive: bool, now: Option<&Picked>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// One host copy the heap pass refreshes: the copy, where its picked views
/// begin in title memory, and how many bytes they cover.
type HeapAsk = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// What the pass refreshes, taken out of `picks` under its lock: each copy's
/// span with the copy held. The refresh itself is asked after the lock is let
/// go (PR-5), so the next frame's pass is not held behind this one's asks;
/// the once-a-frame claim for unwatched copies is still made under the lock
/// ([`claim_heap_asks`]), in the pass's own order, so no copy is asked twice
/// or skipped by the letting go.
fn heap_spans(picks: &Picks) -> Vec<HeapAsk> {
    picks
        .spans
        .values()
        .filter_map(|span| {
            span.ends
                .outer
                .map(|(from, to)| (span.shadow.clone(), from, to - from))
        })
        .collect()
}

/// `spans` with the unwatched copies claimed for `frame` (`batched` as
/// `crate::heappass` claims them, else the old way's table): the asks, in
/// `spans`' order. A copy that is not write-watched is copied whole by every
/// refresh and asked at most once a frame, never less often: it was once
/// refreshed only every 120 frames and streamed geometry then drew from
/// stale buffers, which ended runs.
fn claim_heap_asks(spans: Vec<HeapAsk>, frame: u64, batched: bool) -> Vec<HeapAsk> {
    if batched {
        return spans
            .into_iter()
            .filter(|(shadow, _, _)| shadow.claim_heap_refresh(frame))
            .collect();
    }
    static WHOLE: std::sync::Mutex<Option<crate::host::FastMap<usize, u64>>> =
        std::sync::Mutex::new(None);
    let mut whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
    let whole = whole.get_or_insert_with(Default::default);
    spans
        .into_iter()
        .filter(|(shadow, _, _)| {
            if !shadow.unwatched() {
                return true;
            }
            // By the copy's number: a copy made where one let go was
            // (`shadow::let_go_idle`) has never been refreshed.
            match whole.get(&(shadow.id() as usize)) {
                Some(&last) if frame < last + 1 => false,
                _ => {
                    whole.insert(shadow.id() as usize, frame);
                    true
                }
            }
        })
        .collect()
}

/// Claimed `asks` put into `list` the old way (`LARP_HEAP_PASS_BATCH=old`,
/// and a diagnostics build, which counts each ask).
fn ask_heap_refreshes(list: &HostList, asks: &[HeapAsk]) {
    let asks: Vec<(&std::sync::Arc<crate::shadow::Shadow>, u64, u64, Ask)> = asks
        .iter()
        .map(|(shadow, from, len)| (shadow, *from, *len, Ask::sized(Who::HeapViews, *len)))
        .collect();
    // Taken into the list under one lock of its deferred steps.
    crate::shadow::Shadow::refresh_many(list, &asks);
}

/// The heap pass's refreshes asked copy by copy: how many copies. (The pass
/// itself snapshots and claims under its lock, then asks unlocked.)
#[cfg(test)]
fn heap_refreshes(list: &HostList, picks: &Picks, frame: u64) -> usize {
    let spans = heap_spans(picks);
    let copies = spans.len();
    ask_heap_refreshes(list, &claim_heap_asks(spans, frame, false));
    copies
}

/// [`heap_refreshes`] with each copy's range put straight into the list under
/// one lock (`crate::heappass`).
#[cfg(all(test, not(feature = "diagnostics")))]
fn heap_refreshes_batched(list: &HostList, picks: &mut Picks, frame: u64) -> usize {
    let spans = heap_spans(picks);
    let copies = picks.spans.len();
    let asks = claim_heap_asks(spans, frame, true);
    picks.held = list.defer_heap(
        picks.held,
        asks.iter().map(|(shadow, from, len)| (shadow, *from, *len)),
    );
    copies
}

/// `slots` in order, each once: sorted only if they are not already.
fn sort_dedup_slots(slots: &mut Vec<u32>) {
    if !slots.is_sorted() {
        slots.sort_unstable();
    }
    slots.dedup();
}

/// Two runs in order, each once, merged into one in order, each once: the
/// heap pass's named slots, whose sources are mostly in order already
/// (written slots, a release's slots, a watch's slots), so the whole set is
/// merged rather than sorted from scratch.
fn merge_dedup_slots(a: Vec<u32>, b: Vec<u32>) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut a, mut b) = (a.into_iter().peekable(), b.into_iter().peekable());
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(&x), Some(&y)) if x <= y => a.next(),
            (Some(_), Some(_)) => b.next(),
            (Some(_), None) => a.next(),
            (None, Some(_)) => b.next(),
            (None, None) => break,
        };
        if let Some(slot) = next
            && out.last() != Some(&slot)
        {
            out.push(slot);
        }
    }
    out
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    if !ranges.is_sorted() {
        ranges.sort_unstable();
    }
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
pub(crate) static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far, as [`DRAWN`].
pub(crate) static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view(list: &HostList, memo: &mut Memo, address: u64, size: u64) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.named(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return Some(gpu);
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(&shadow, address, len) {
            crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias<'a>(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<Named<'a>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        // SAFETY: a live buffer.
        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// Binds host address `gpu` as the root SRV at `param`, or with none the
/// buffer of zeros (`crate::shadow::zeros`): what a null view reads. False
/// if there is nothing to bind.
fn root_srv_at(sent: &mut Sent, list: &HostList, gpu: Option<u64>, param: u32, compute: bool) -> bool {
    let Some(gpu) = gpu.or_else(crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, Arg::Srv, gpu) };
    true
}

/// Binds host address `gpu` as the root constant buffer view at
/// `param`, or with none the buffer of zeros (`crate::shadow::zeros`,
/// as a root view at a null address binds in [`root_view`]): what an
/// unset root view reads. False if there is nothing to bind, and the
/// draw is dropped: leaving the parameter as the previous draw bound
/// it would have the shader read another draw's constants.
fn root_cbv_at(sent: &mut Sent, list: &HostList, gpu: Option<u64>, param: u32, compute: bool) -> bool {
    let Some(gpu) = gpu.or_else(crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, Arg::Cbv, gpu) };
    true
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

impl Clone for Had {
    fn clone(&self) -> Self {
        Had { kind: self.kind, value: self.value, words: self.words.clone() }
    }

    /// Into the constants' memory `self` has (a gathered item's arguments, [`ARGS`]).
    fn clone_from(&mut self, from: &Self) {
        self.kind = from.kind;
        self.value = from.value;
        self.words.clone_from(&from.words);
    }
}

thread_local! {
    /// The argument vectors (compute, graphics) of items a batch has replayed, for the next
    /// gathered: each item cloned both, and a vector of constants for every block in them.
    static ARGS: std::cell::RefCell<Vec<(Vec<Had>, Vec<Had>)>> = const { std::cell::RefCell::new(Vec::new()) };
}
/// The most of them kept: two batches' worth.
const ARGS_KEPT: usize = 256;

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    had: [Vec<Had>; 2],
    /// Whether the last [`Sent::set`] or [`Sent::constants`] found the argument as the list had it
    /// (`LARP_DRAW_CALLS`).
    same: bool,
}

impl Sent {
    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            self.same = true;
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        self.same = false;
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list();
        let call = match kind {
            Arg::Srv => crate::drawcalls::Call::RootSrv,
            Arg::Cbv => crate::drawcalls::Call::RootCbv,
            Arg::Uav => crate::drawcalls::Call::RootUav,
            _ => crate::drawcalls::Call::RootTable,
        };
        // SAFETY: the caller's.
        crate::drawcalls::timed(call, || unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants are set whole (Sent::constants)"),
            }
        })
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let had = self.at(compute, param);
        if had.kind == Arg::Constants as u8 && had.words == values {
            add(N::RootConstantsSame, 1);
            self.same = true;
            return;
        }
        // Only the changed span, where the list holds a block of the same
        // length (`changed_span`, `LARP_ROOT_SPAN`): the constants it ends
        // with are the same as the whole block's.
        let span = (had.kind == Arg::Constants as u8 && crate::perf_flags::root_span())
            .then(|| changed_span(&had.words, values, None))
            .flatten()
            .filter(|&(first, last)| first > 0 || last < values.len());
        self.same = false;
        let (first, last) = span.unwrap_or((0, values.len()));
        if span.is_some() {
            add(N::RootConstantsSpan, 1);
            add(N::RootConstantsSpanDwords, (values.len() - (last - first)) as u64);
        }
        let had = self.at(compute, param);
        had.kind = Arg::Constants as u8;
        if had.words.len() == values.len() {
            had.words[first..last].copy_from_slice(&values[first..last]);
        } else {
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        debug_assert_eq!(had.words, values);
        add(N::RootConstants, 1);
        let (l, count) = (&list.list(), (last - first) as u32);
        // SAFETY: the caller's.
        crate::drawcalls::timed(crate::drawcalls::Call::RootConstants, || unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, values[first..].as_ptr().cast(), first as u32);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, values[first..].as_ptr().cast(), first as u32);
            }
        })
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    if roots[slot] != root {
        roots[slot] = root;
    }
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        self.clear();
        self.pipeline = pipeline as usize;
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            targets_on,
            targets_whole,
            viewports,
            scissors,
            blend,
            stencil,
            stencil_batched,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            records_ring,
            records_halves,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            singles,
            list_views,
            tables_gone,
            deferred,
            deferred_heaps,
            upload_blocks,
            part,
            scratch,
            memo,
            fed_held,
            input_vertex,
            input_index,
            input_copies,
            direct,
        } = self;
        direct.clear();
        for &(heap, first, n) in dynamic.iter() {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        *pipeline = 0;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        *targets_on = 0;
        *targets_whole = false;
        viewports.reuse();
        scissors.reuse();
        *blend = None;
        *stencil = None;
        *stencil_batched = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        *records_ring = (0, 0);
        *records_halves = (0, 0, false);
        // (a list cleared with executions still gathered drops them: its recording ended)
        deferred.clear();
        *deferred_heaps = [0; 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        // (Kept with bounded vectors' room: a list reset forgets them.)
        table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        singles.0 = 0;
        singles.1.reuse();
        list_views.reuse();
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        memo.clear();
        *fed_held = (0, 0);
        *input_vertex = None;
        *input_index = None;
        input_copies.reuse();
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology) {
            emit_topology(list, topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind).
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        let mut next = [0; 2];
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                next[usize::from(samplers)] = h as usize;
            }
        }
        // The same heaps set again: what [`State::heap_buffers`] and
        // [`State::view_shifts`] asked the list about them still stands.
        if next != self.heaps {
            self.heaps = next;
            self.heap_tables = Default::default();
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        if crate::ahead::on() {
            crate::ahead::lines(handle as usize, 256);
            crate::ahead::lines(std::ptr::from_ref::<Built>(&at.built) as usize, size_of::<Built>());
            crate::pipeline::ahead(self.pipeline as This);
        }
        if let Some(layout) = crate::tablefill::noted(handle) {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
            // (Its list is published at its first bind that reads it, `crate::tabledirect`.)
            if crate::tabledirect::on() {
                at.direct.published = None;
            }
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
            if crate::tabledirect::on() {
                at.direct.published = None;
            }
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            if c[offset as usize..end] != *values {
                c[offset as usize..end].copy_from_slice(values);
            }
        }
    }

    /// The title's vertex buffers from slot `start`. A set of the views
    /// already there changes nothing: the host recording of them stands
    /// ([`State::input_buffers`]), as it does for a draw that follows
    /// another with no set between. Only a view that differs undoes it.
    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i)
                && *slot != *v
            {
                *slot = *v;
                self.input_vertex = None;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            if *slot != VertexView::default() {
                *slot = VertexView::default();
                self.input_vertex = None;
            }
        }
    }

    /// As [`State::set_vertex_buffers`], for the index buffer.
    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let view = view.copied().unwrap_or_default();
        if self.index != view {
            self.index = view;
            self.input_index = None;
        }
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        // The same handles, naming the same records (the title may have
        // written another view into a handle since), on the host list
        // they stand on already, every one resolved then: the host list
        // has these targets, and the next draw's note of their use
        // stands too. Nothing is recorded again. Whatever else records
        // its own targets on the list tells the state (`State::set_again`
        // after a foreign pass or a cut, the twin pass at the next bind),
        // so a set after one of those is not skipped.
        if self.targets_set
            && self.targets_whole
            && self.targets_on == list.id()
            && self.target_handles == handles
            && self.depth_handle == depth
            && self.target_views.len() == handles.len()
            && handles
                .iter()
                .zip(&self.target_views)
                .all(|(&h, was)| crate::descriptor::rtv_record(h).is_some_and(|now| now.same(was)))
            && match (crate::descriptor::dsv_record(depth), &self.depth_view) {
                (None, None) => true,
                (Some(now), Some(was)) => now.same(was),
                _ => false,
            }
        {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets_whole = self.target_views.len() == self.target_handles.len();
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                self.targets_whole = false;
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        if self.depth_view.is_some_and(|record| crate::resource::host_resource(record.resource).is_none()) {
            self.targets_whole = false;
        }
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list().OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
        self.targets_on = list.id();
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        true
    }

    /// Like the other state setters below, this only ends a mesh batch when the value changes.
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if self.viewports.is_empty() || !viewports_eq(&self.viewports, viewports) {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_STATE_CHANGE);
            self.flush_mesh(list);
        }
        if self.cache_viewports(viewports) {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if self.scissors.is_empty() || !rects_eq(&self.scissors, rects) {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_STATE_CHANGE);
            self.flush_mesh(list);
        }
        if self.cache_scissors(rects) {
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(prev), Some(next)) = (self.blend, factor)
            && f32_array_eq(&prev, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if !matches!((self.blend, factor), (Some(prev), Some(next)) if f32_array_eq(&prev, next)) {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_STATE_CHANGE);
            self.flush_mesh(list);
        }
        if self.cache_blend_factor(factor) {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.stencil != Some(reference) {
            // Each batched draw sets its own reference.
            if !self.deferred.is_empty() && batch_stencil() {
                self.stencil = Some(reference);
                return;
            }
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_STATE_CHANGE);
            self.flush_mesh(list);
        }
        if self.cache_stencil_ref(reference) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(prev) = self.depth_bounds
            && f32_array_eq(&prev, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if !matches!(self.depth_bounds, Some(prev) if f32_array_eq(&prev, &[min, max])) {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_STATE_CHANGE);
            self.flush_mesh(list);
        }
        if self.cache_depth_bounds(min, max) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            self.targets_on = 0;
            self.targets_whole = false;
            // SAFETY: an open list.
            unsafe { list.list().OMSetRenderTargets(0, None, false, None) };
        }
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`larp_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use larp_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| crate::shadow::find(a, 1).map(Named::Taken));
        }
        if kind.wrapping_sub(larp_shader::emit::sites::USER_RTAS) < u32::from(larp_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("rectangle pipeline: drawn with another topology");
        }
        let p = self.quad_pipeline(p);
        if !self.bind(list, p, false) {
            return false;
        }
        if !self.input_buffers(list, p.slots, indexed) {
            return false;
        }
        self.targets_used(list);
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        true
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let timer = crate::drawcalls::start();
        let l = &list.list();
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        let both_stand = vertex_stands && index_stands;
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                    whole = false;
                    continue;
                };
                shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Vertex, u64::from(v.size)));
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: v.size,
                    StrideInBytes: v.stride,
                };
                self.input_copies.push((false, shadow, v.address, u64::from(v.size)));
            }
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 {
                    crate::drawcalls::timed(crate::drawcalls::Call::VertexBuffers, || l.IASetVertexBuffers(0, Some(&views[..count])));
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Index, u64::from(v.size)));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { crate::drawcalls::timed(crate::drawcalls::Call::IndexBuffer, || l.IASetIndexBuffer(Some(&view))) };
            self.input_copies.push((true, shadow, v.address, u64::from(v.size)));
            self.input_index = Some(index_key);
        }
        crate::drawcalls::piece(crate::drawcalls::Piece::Inputs, both_stand, timer);
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let timer = crate::drawcalls::start();
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            crate::drawcalls::piece(crate::drawcalls::Piece::Targets, true, timer);
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        crate::drawcalls::piece(crate::drawcalls::Piece::Targets, false, timer);
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _census = crate::census::binding(self.pipeline);
        match crate::list::timing().then(std::time::Instant::now) {
            Some(started) => {
                let bound = self.bind_timed(list, p, compute);
                crate::list::recorded(crate::list::SITE_BIND, started);
                bound
            }
            None => self.bind_timed(list, p, compute),
        }
    }

    fn bind_timed(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = larp_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        let timing = crate::list::timing();
        let at = || timing.then(std::time::Instant::now);
        let took = took_at;
        let head_at = at();
        let head_timer = crate::drawcalls::start();
        let mut head_same = true;
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        // An alias pool clear of ours (`LARP_ALIAS_CLEAR_UAV`) set its own descriptor heap.
        if list.heaps_left() {
            self.host_heaps = [0; 2];
            self.host_roots = [0; 2];
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        let l = &list.list();
        CAST_USE.with_borrow_mut(CastUse::clear);
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h != 0
                    && let Some(host_heap) = crate::descriptor::heap(h as This).host()
                {
                    list.keep(&host_heap.heap);
                    if n < heaps.len() {
                        heaps[n] = Some(host_heap.heap.clone());
                        n += 1;
                    }
                }
            }
            // SAFETY: an open list and shader-visible heaps.
            unsafe { crate::drawcalls::timed(crate::drawcalls::Call::SetHeaps, || l.SetDescriptorHeaps(&heaps[..n])) };
            head_same = false;
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            crate::drawcalls::timed(crate::drawcalls::Call::SetRootSignature, || unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            });
            head_same = false;
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if GATHERING.get() {
            // Its batch's replay sets it; none stands as set meanwhile.
            head_same = false;
            self.host_pipeline = 0;
            list.used_pipeline_by(p.pso.as_raw() as usize, &p.name);
            list.keep_pair(&p.pso, &p.root);
        } else if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { crate::drawcalls::timed(crate::drawcalls::Call::SetPipeline, || l.SetPipelineState(&p.pso)) };
            head_same = false;
            self.host_pipeline = p.pso.as_raw() as usize;
            list.used_pipeline_by(p.pso.as_raw() as usize, &p.name);
            // The title may release the pipeline before it submits the list.
            list.keep_pair(&p.pso, &p.root);
        }
        took(crate::list::SITE_BIND_HEAD, head_at);
        crate::drawcalls::piece(crate::drawcalls::Piece::Head, head_same, head_timer);
        for stage in &p.stages {
            crate::ambient::binding(Some(&stage.shader.hash));
            let t = stage.translated();
            let plan = &stage.plan;
            // The title's exposure: its upper bound lowered where asked (`crate::exposure`).
            if plan.exposure {
                self.exposure_constants(plan, compute);
            }
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory && !plan.structures {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            STORES.set(t.stores);
            #[cfg(feature = "diagnostics")]
            self.texture_as_buffer(stage, plan, compute);
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let tables_at = at();
            let tables_timer = crate::drawcalls::start();
            let mut made = std::mem::take(&mut self.scratch.made);
            made.clear();
            let list_view = if plan.lists {
                crate::tablesteps::bind_begin();
                match self.table_lists(list, t, plan, compute, &mut made) {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                let sampler_step = crate::tablesteps::begin();
                self.sampler_tables(list, &plan.table_used, compute);
                if !plan.table_used.is_empty() {
                    crate::tablesteps::end_sampler(sampler_step);
                }
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            took(crate::list::SITE_BIND_TABLES, tables_at);
            let tables_ns = crate::drawcalls::elapsed(tables_timer);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = t.stores;
            // Title memory by address: what the shader finds it by.
            let memory_at = at();
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && t.stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            took(crate::list::SITE_BIND_MEMORY, memory_at);
            let user_at = at();
            let user_timer = crate::drawcalls::start();
            if let Some((param, dwords)) = stage.user_data {
                let mut values = std::mem::take(&mut self.scratch.values);
                values.clear();
                values.resize(dwords as usize, 0);
                // (Laid out once, `Plan::user`: what each dword is.)
                use crate::pipeline::host::UserWord;
                // A stage's user data names a table's dword again and
                // again; the last table found stands for the next word of
                // the same slot (`made` does not change in this loop).
                let mut last_table: Option<(u8, Option<u32>)> = None;
                for &w in &plan.user {
                    match w {
                        UserWord::Bias { index, slot } => {
                            let roots = if compute { &self.compute } else { &self.graphics };
                            values[index as usize] =
                                view_bias(roots, &self.upload_blocks, slot, |a| self.memo.named(a, 1, Asker::ViewBias));
                        }
                        UserWord::Host { index, kind, slot, dword } => {
                            values[index as usize] = self.host_word(compute, kind, slot, dword, memory.as_ref());
                        }
                        UserWord::Table { index, slot, dword } => {
                            let found = match last_table {
                                Some((s, found)) if s == slot => found,
                                _ => {
                                    let found = made.iter().find(|m| m.0 == slot).map(|&(_, offset)| offset);
                                    last_table = Some((slot, found));
                                    found
                                }
                            };
                            values[index as usize] = match found {
                                Some(offset) => offset,
                                None => self.user_value(compute, slot, RootType::Table, dword),
                            };
                        }
                        UserWord::Value { index, slot, root, dword } => {
                            values[index as usize] = self.user_value(compute, slot, root, dword);
                        }
                    }
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, &values) };
                crate::drawcalls::piece(crate::drawcalls::Piece::Constants, self.sent.same, user_timer);
                self.scratch.values = values;
            }
            self.scratch.made = made;
            took(crate::list::SITE_BIND_USER, user_at);
            let roots_at = at();
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; larp_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    let view_at = at();
                    if srv && slot == larp_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        // Without it the shader would read whatever the
                        // previous draw bound at this parameter: dropped.
                        let Some(m) = &memory else {
                            once!("draw: dropped, its shader reads title memory by address and the directory is not there");
                            return false;
                        };
                        // SAFETY: an open list; the directory lives as
                        // long as the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        took(crate::list::SITE_ROOT_OURS, view_at);
                        continue;
                    }
                    if srv && larp_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - larp_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        took(crate::list::SITE_ROOT_STRUCTURES, view_at);
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them. Without the
                        // lists the shader would read the previous draw's
                        // table at this parameter: dropped.
                        let Some(handle) = list_view else {
                            once!("draw: dropped, its shader reads its tables through lists that were not made");
                            return false;
                        };
                        // SAFETY: an open list; the slot is in the bound
                        // view heap and the list holds the chunk.
                        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        crate::drawcalls::piece_ns(crate::drawcalls::Piece::Tables, self.sent.same, tables_ns);
                        crate::tablesteps::classify(self.sent.same, list.id(), std::ptr::from_ref(t) as usize, compute);
                        took(crate::list::SITE_ROOT_OURS, view_at);
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            // Left unbound, the shader would read the
                            // previous draw's stride table: dropped.
                            None => {
                                once!("draw: dropped, a shader picks buffers from a view heap that is not set");
                                return false;
                            }
                        }
                        took(crate::list::SITE_ROOT_HEAP_BUFFERS, view_at);
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match self.view_shifts(list) {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            // Left unbound, the shader would read the
                            // previous draw's shift table: dropped.
                            None => {
                                once!("draw: dropped, a shader reads buffers through a view heap that is not set");
                                return false;
                            }
                        }
                        took(crate::list::SITE_ROOT_SHIFTS, view_at);
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros,
                        // for a constant buffer view as for a shader
                        // resource view. Left unbound, the parameter
                        // would keep the previous draw's binding.
                        let bound = if srv {
                            root_srv_at(&mut self.sent, list, None, param, compute)
                        } else {
                            root_cbv_at(&mut self.sent, list, None, param, compute)
                        };
                        if !bound {
                            return false;
                        }
                        took(crate::list::SITE_ROOT_UNSET, view_at);
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let view_timer = crate::drawcalls::start();
                        let gpu = self.root_srv(list, address, size, plan.biased(slot));
                        if !root_srv_at(&mut self.sent, list, gpu, param, compute) {
                            return false;
                        }
                        crate::drawcalls::piece(crate::drawcalls::Piece::Views, self.sent.same, view_timer);
                        took(crate::list::SITE_ROOT_SRV, view_at);
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let view_timer = crate::drawcalls::start();
                    let block = self
                        .upload_view(list, address)
                        .map(|(_, _, gpu, _)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    // No host copy of its bytes: zeros, as an unset
                    // root view reads, never the previous draw's
                    // constants left at this parameter.
                    let gpu = block.or_else(|| root_view(list, &mut self.memo, address, size));
                    if !root_cbv_at(&mut self.sent, list, gpu, param, compute) {
                        return false;
                    }
                    crate::drawcalls::piece(crate::drawcalls::Piece::Views, self.sent.same, view_timer);
                    took(crate::list::SITE_ROOT_CBV, view_at);
                }
            }
            for &(slot, param) in &stage.root_uavs {
                let view_at = at();
                if slot == larp_shader::emit::SLOT_MESH_INDICES {
                    // Ours: the index list a mesh program run as records writes
                    // (`crate::meshrecords::indices`).
                    let Some(ix) = crate::meshrecords::indices() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, ix.gpu) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                if slot == larp_shader::emit::SLOT_MESH_PLACE {
                    // Outside a batch the place is always 0.
                    let Some(gpu) = crate::indirect::mesh_place(None) else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                if slot == larp_shader::emit::SLOT_MESH_RECORDS {
                    // Ours: the records a mesh program run as records writes and its draw
                    // reads (`crate::meshrecords`).
                    let Some(r) = crate::meshrecords::records() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, r.gpu) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                if slot == larp_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                if slot == larp_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    // Without it the shader would note them through
                    // whatever the previous draw bound at this
                    // parameter: dropped.
                    let Some(m) = &memory else {
                        once!("draw: dropped, its shader notes empty pages and the faults buffer is not there");
                        return false;
                    };
                    // SAFETY: an open list; the buffer lives as long as
                    // the process and the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    took(crate::list::SITE_ROOT_OURS, view_at);
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                took(crate::list::SITE_ROOT_UAV, view_at);
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
            took(crate::list::SITE_BIND_ROOTS, roots_at);
        }
        crate::ambient::binding(None);
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    /// Diagnostics: the table entries a stage reads with a buffer's descriptor (4 dwords) whose
    /// view in the title's table is a texture's (`crate::descriptor::host::is_texture_view`),
    /// said once per program, table and entry with the view. Such a read takes the texture
    /// descriptor's words for a buffer's base address and size: an address nothing maps (the
    /// user's removals in Jason's bathroom mirror, mesh 95a773fcf109943d, 2026-12-11).
    #[cfg(feature = "diagnostics")]
    fn texture_as_buffer(&self, stage: &crate::pipeline::host::Stage, plan: &crate::pipeline::host::Plan, compute: bool) {
        // Only for the program named by `LARP_TEXTURE_AS_BUFFER` (a prefix of its hash): every bind
        // of every program made the frame take seconds.
        static WATCHED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let Some(watched) = WATCHED.get_or_init(|| std::env::var("LARP_TEXTURE_AS_BUFFER").ok().filter(|v| !v.is_empty())) else {
            return;
        };
        if !stage.shader.hash.to_string().starts_with(watched.as_str()) {
            return;
        }
        static SAID: std::sync::Mutex<Vec<(String, u8, u32, bool)>> = std::sync::Mutex::new(Vec::new());
        for table_plan in &plan.tables {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(table_plan.slot)) else { continue };
            for u in table_plan.used.iter().filter(|u| u.dwords == 4) {
                let at = table + u64::from(u.table_offset_dwords) * 4;
                let Some(view) = crate::descriptor::view(at) else { continue };
                // (a view of no resource is null, not a texture)
                let texture = !matches!(view, View::Shader(0, _)) && crate::descriptor::host::is_texture_view(&view);
                let key = (stage.shader.hash.to_string(), table_plan.slot, u.table_offset_dwords, texture);
                let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                if said.contains(&key) {
                    continue;
                }
                said.push(key);
                if texture {
                    tracing::warn!(
                        program = %stage.shader.hash,
                        entry = format_args!("s{}+{}", table_plan.slot, u.table_offset_dwords),
                        kind = ?u.kind,
                        view = %format!("{view:?}").chars().take(200).collect::<String>(),
                        frame = crate::frame::current(),
                        "table entry: read as a buffer (4-dword descriptor), the title's view there is a texture's"
                    );
                }
            }
        }
    }

    /// The constants of the title's exposure program (`crate::exposure`),
    /// found as the constants view at its tables' [`crate::exposure::ENTRY`].
    fn exposure_constants(&self, plan: &crate::pipeline::host::Plan, compute: bool) {
        for table_plan in &plan.tables {
            if let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(table_plan.slot))
                && let Some(View::Constant(address, size)) = crate::descriptor::view(table + crate::exposure::ENTRY * 32)
            {
                crate::exposure::bound(address, size);
            }
        }
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`larp_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_srv_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`larp_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.named(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            refresh_root_srv(list, &s, address, size, s.left(address));
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            (s.gpu(address), s.gpu(address) - base)
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// `LARP_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`larp_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = larp_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        // An experiment (`LARP_HEAP_PASS_ALTERNATE=n`): every other 20 seconds the pass runs in
        // one frame of `n` only, to see in one run what the frame's time owes to it. What the
        // title writes into such buffers is then seen up to `n` frames late.
        if let Some(n) = heap_pass_alternate() {
            static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            static PHASE: AtomicU64 = AtomicU64::new(u64::MAX);
            let phase = SINCE.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20 % 2;
            if PHASE.swap(phase, Ordering::Relaxed) != phase {
                tracing::info!("heap pass experiment: from now {}", if phase == 1 { format!("one frame of {n}") } else { "every frame".to_owned() });
            }
            if phase == 1 && !frame.is_multiple_of(n) {
                return Some(gpu);
            }
        }
        if FRAME.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let pass_at = time_now();
        let find_at = time_now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        // Keep the original cross-heap pass order through the refresh claims.
        // The picks themselves die with this particular heap and any active pass.
        static PASS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let lock_at = std::time::Instant::now();
        let serial = PASS.lock().unwrap_or_else(|e| e.into_inner());
        let cache = host.owned_cache.passes();
        let mut kept = cache.lock().unwrap_or_else(|e| e.into_inner());
        HEAP_PASS_LOCK_WAIT_MAX_MICROS.fetch_max(lock_at.elapsed().as_micros() as u64, Ordering::Relaxed);
        let picks = &mut *kept;
        // The counts before anything is resolved: what this pass finds
        // shows every change and release up to them, and a later one names
        // its slots at the next pass.
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        // The named slots in runs by what named them, merged in order each
        // once below rather than sorted whole: the written slots, then the
        // rest (a release's, a change's, or every slot of the heap).
        let mut written_slots = host.buffer_changes();
        let mut why = [0u64; 5];
        let (slots, all) = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let written = written_slots.len();
                let mut extra = Vec::new();
                for entry in entries {
                    extra.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = written + extra.len();
                if !changes.is_empty() {
                    let changes = joined(changes);
                    // A short watch that meets a change begins less than its
                    // length before it ends; its slots, once per change met
                    // (made unique below).
                    for &(start, end) in &changes {
                        let first = (start.saturating_sub(SHORT_WATCH), 0);
                        for (watch, at) in picks.short_watch.range(first..(end, 0)) {
                            if watch.1 > start {
                                extra.extend(at.iter().copied());
                            }
                        }
                    }
                    for (watch, at) in &picks.long_watch {
                        if meets(&changes, *watch) {
                            extra.extend(at.iter().copied());
                        }
                    }
                }
                why[0] = written as u64;
                why[1] = (released - written) as u64;
                why[2] = (written + extra.len() - released) as u64;
                sort_dedup_slots(&mut written_slots);
                sort_dedup_slots(&mut extra);
                (merge_dedup_slots(written_slots, extra), false)
            }
            _ => {
                // Every buffer slot (in order already) and every slot kept
                // from before, with the written ones.
                let mut kept_slots: Vec<u32> = picks.slots.keys().copied().collect();
                sort_dedup_slots(&mut written_slots);
                sort_dedup_slots(&mut kept_slots);
                let slots = merge_dedup_slots(merge_dedup_slots(written_slots, host.buffer_slots()), kept_slots);
                (slots, true)
            }
        };
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let mut slots = slots;
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        took_at(crate::list::SITE_HEAP_PASS_FIND, find_at);
        let alive = std::sync::atomic::AtomicBool::new(
            !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none(),
        );
        let slots_at = time_now();
        // What each slot shows now. Without the sweep (a diagnostics build's),
        // the slots are looked at on helper threads too when there are many
        // ([`heap_pass_threads`]): a look makes the slot's host view under that
        // slot's lock and finds the copy it reads, as a title thread's write
        // of a slot does; the pass's own record of them is kept here, in order.
        #[cfg(not(feature = "diagnostics"))]
        for (&index, now) in slots.iter().zip(look_at_slots(heap, host, &slots, &alive, &GONE)) {
            // A slot whose view reads what it read (the title wrote the same
            // record again, most of them): the pass's record of it stands.
            if let (Some(now), Some(was)) = (&now, picks.slots.get(&index))
                && now.same_as(was)
            {
                continue;
            }
            picks.take(index);
            if let Some(now) = now {
                picks.put(index, now);
            }
        }
        #[cfg(feature = "diagnostics")]
        for (n, &index) in slots.iter().enumerate() {
            let _before = picks.take(index);
            // For a slot of the sweep's share: whether the title wrote it
            // since the pass began, and the counts now. Taken before the
            // look, which may make a copy itself.
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let (view, now) = look_at_slot(heap, host, &slots, n, &alive, &GONE);
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = &_before
                && let Some(what) = Picks::unheard(before.as_ref(), view.is_some(), now.as_ref())
                && !written
            {
                // Named since the pass began, for the next pass: by a
                // change of the copies of its memory, or by a release that
                // ended its view. (A log that lost some counts as naming.)
                let watches = [before.as_ref().map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = joined(told);
                    watches.iter().flatten().any(|watch| meets(&told, *watch))
                });
                let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                    before.as_ref().and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
                });
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.as_ref().map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.as_ref().and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            if let Some(now) = now {
                picks.put(index, now);
            }
        }
        took_n(crate::list::SITE_HEAP_PASS_SLOTS, slots_at, slots.len() as u64);
        // Per host copy, the span its picked views cover ([`Picks`]' own),
        // taken out and claimed under the lock; the asks themselves go into
        // the list after it is let go, so a later frame's pass (or another
        // heap's) is not held behind them. The claims are the pass's own, in
        // its order, so letting go neither skips nor repeats a refresh.
        let asks_at = time_now();
        let views = picks.views;
        #[cfg(not(feature = "diagnostics"))]
        let batched = crate::heappass::batched();
        #[cfg(feature = "diagnostics")]
        let batched = false;
        #[cfg(not(feature = "diagnostics"))]
        let room = picks.held;
        let spans_snapshot = heap_spans(picks);
        let spans = if batched { picks.spans.len() } else { spans_snapshot.len() };
        let asks = claim_heap_asks(spans_snapshot, frame, batched);
        drop(kept);
        drop(serial);
        #[cfg(not(feature = "diagnostics"))]
        if batched {
            let held = list.defer_heap(room, asks.iter().map(|(shadow, from, len)| (shadow, *from, *len)));
            // Only a capacity hint; the owning cache still exists even if the
            // title released its heap while this pass was unlocked.
            cache.lock().unwrap_or_else(|e| e.into_inner()).held = held;
        } else {
            ask_heap_refreshes(list, &asks);
        }
        #[cfg(feature = "diagnostics")]
        {
            ask_heap_refreshes(list, &asks);
        }
        took_n(crate::list::SITE_HEAP_PASS_ASKS, asks_at, spans as u64);
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(spans as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        let micros = started.elapsed().as_micros() as u64;
        HEAP_BUFFER_MICROS.fetch_add(micros, Ordering::Relaxed);
        heap_pass_timed(micros, slots.len());
        took_at(crate::list::SITE_HEAP_PASS, pass_at);
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = spans,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::NoHostPolicy, 1);
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The console's structure builder never runs (`crate::bvh`): reached only with its
        // calls not hooked.
        if crate::pipeline::is_builder(self.pipeline as This) {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::NoHostBuilder, 1);
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "dispatch: dropped, no host pipeline"
            );
            list.counts.dropped();
            list.diag.add(crate::pipeline::drop_reason(self.pipeline as This, false), 1);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        if !self.bind(list, p, true) {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::BindFail, 1);
            return;
        }
        // Replaced by our own clears (`crate::ambient::replaced`).
        if let Some(stage) = p.stages.first()
            && crate::ambient::replaced(&stage.shader.hash)
        {
            crate::ambient::dispatched(list, self, &stage.shader.hash);
            return;
        }
        // What our pass takes from the probes' activation (`crate::screenprobes`).
        if let Some(stage) = p.stages.first()
            && crate::screenprobes::watched(&stage.shader.hash)
        {
            crate::screenprobes::noted(&stage.shader.hash, &self.table_views(p, true));
        }
        // Written by our own pass (`crate::screenprobes`).
        if let Some(stage) = p.stages.first()
            && crate::screenprobes::replaced(&stage.shader.hash)
        {
            let views = self.table_views(p, true);
            if crate::screenprobes::dispatched(list, self, &stage.shader.hash, &views) {
                return;
            }
        }
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        let groups = [x, y, z];
        let ([x, y, z], cut) = clamp_direct_dispatch(groups, group_base(p).is_some());
        if cut {
            once!(
                asked = format_args!("{}x{}x{}", groups[0], groups[1], groups[2]),
                sent = format_args!("{x}x{y}x{z}"),
                pipeline = %p.name,
                "dispatch: more than 65,535 groups in a dimension, past D3D12's limit, cut to 65,535"
            );
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(list, None);
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        match group_base(p) {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list().SetComputeRoot32BitConstant(param, base, dword);
                        list.list().Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list().SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            // SAFETY: an open list with everything set.
            _ => unsafe { crate::drawcalls::timed(crate::drawcalls::Call::Dispatch, || list.list().Dispatch(x, y, z)) },
        }
        order_after_dispatch(list, p);
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        list.counts.dispatched();
        if let Some(stage) = p.stages.first() {
            crate::ambient::dispatched(list, self, &stage.shader.hash);
        }
        // The adaptive emitters' W from our light store (`crate::screenprobes`, LARP_PROBE_WORLD_CACHE), before the
        // light score reads them.
        if let Some(stage) = p.stages.first()
            && crate::screenprobes::cache_emitters_wanted(&stage.shader.hash)
            && crate::screenprobes::cache_emitters(list, &self.table_views(p, true))
        {
            self.after_foreign(list);
        }
        // Uncovered ground's light history, behind the screen probes' resolve (`LARP_PROBE_HISTORY_FILL`).
        if let Some(stage) = p.stages.first()
            && crate::screenprobes::history_fill_after(&stage.shader.hash)
            && crate::screenprobes::history_fill_dispatched(list, &self.table_views(p, true))
        {
            self.after_foreign(list);
        }
        // The light score's read of what the dispatch wrote (`LARP_LIGHT_SCORE`).
        if let Some(stage) = p.stages.first()
            && crate::screenprobes::score_after(&stage.shader.hash)
            && crate::screenprobes::score_dispatched(list, &stage.shader.hash, &self.table_views(p, true))
        {
            self.after_foreign(list);
        }
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        self.table_views(p, compute)
            .into_iter()
            .map(|(stage, slot, entry, view)| crate::passrec::Named { stage, slot, entry, view })
            .collect()
    }

    /// A draw of the title's openings (`crate::portals`): where its vertices are and its two constant views.
    fn portal_drawn(&self, list: &HostList, vertices: u32, first: u32) {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        if !p.stages.iter().any(|s| s.shader.hash == crate::portals::PROGRAM) {
            return;
        }
        let Some(e) = p.inputs.iter().find(|e| !e.per_instance) else { return };
        let v = self.vertex[e.slot as usize & 31];
        let views = self.table_views(p, false);
        let constant = |entry: u32, len: usize| {
            views
                .iter()
                .find(|(_, _, k, view)| *k == entry && matches!(view, View::Constant(..)))
                .and_then(|(_, _, _, view)| crate::portals::constant_bytes(view, 0, len))
                .unwrap_or_default()
        };
        crate::portals::drawn(
            list,
            crate::portals::Draw {
                frame: crate::queue::presented() + 1,
                topology: self.topology,
                count: vertices,
                first,
                address: v.address,
                size: v.size,
                stride: v.stride,
                offset: e.offset,
                format: e.format,
                cb0: constant(0, crate::portals::CB0_BYTES),
            },
        );
    }

    /// [`Self::record_views`]' views as (stage, table slot, entry, view).
    fn table_views(&self, p: &HostPipeline, compute: bool) -> Vec<(&'static str, u8, u32, View)> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = stage
                    .plan
                    .named(table_plan)
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push((stage.shader.stage, table_plan.slot, k, view));
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list(), texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list(), texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `LARP_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. A dispatch's views are read from the compute roots.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = self.bytes_of(stage, &follows, p.compute);
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
        compute: bool,
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu(address) - base, what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(compute, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(compute, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `LARP_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`larp_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= larp_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&larp_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        if self.masked_out() {
            return;
        }
        // Join the batch if we can (not inside an occlusion query).
        if !list.queries().open() && self.defer_direct_mesh(list, x) {
            list.counts.drew();
            return;
        }
        crate::meshsteps::reason(crate::meshsteps::Ctr::R_DIRECT);
        self.flush_mesh(list);
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        if crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.records.is_some()) {
            let ran = self.dispatch_mesh_records(list, x);
            self.queried(list, ran);
            if ran {
                list.counts.drew();
            } else {
                list.counts.dropped();
                list.diag.add(larp_core::diag::C::PrepareFail, 1);
                #[cfg(feature = "diagnostics")]
                dropped(self.pipeline);
            }
            return;
        }
        let ran = self.prepare_for(list, false, true)
            && {
                #[cfg(feature = "diagnostics")]
                list.note_op(|| self.op_text(format!("mesh {x}"), false));
                #[cfg(not(feature = "diagnostics"))]
                list.note_program(|| self.program_text("mesh"));
                #[cfg(feature = "diagnostics")]
                self.draw_bytes(list, None);
                #[cfg(feature = "diagnostics")]
                let cells = self.cells_before(list);
                #[cfg(feature = "diagnostics")]
                let recorded = self.record_before(list, false, || format!("mesh {x}"));
                // SAFETY: an open list with everything set.
                unsafe { list.list7().DispatchMesh(x, 1, 1) };
                #[cfg(feature = "diagnostics")]
                crate::passrec::after(list, recorded);
                #[cfg(feature = "diagnostics")]
                self.cells_after(list, cells);
                #[cfg(feature = "diagnostics")]
                self.note_views(list, false, None);
                list.counts.drew();
                true
            };
        self.queried(list, ran);
        if !ran {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::PrepareFail, 1);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A mesh dispatch of `x` groups with a pipeline run as records
    /// (`crate::pipeline::host::MeshRecords`, `crate::meshrecords`): its mesh program as a compute
    /// pass bound with the title's graphics roots, which writes each group's record, then our draw
    /// of them, one instance a group; in parts of as many groups as the records' buffer holds.
    /// False if it could not run.
    /// Adds a direct mesh dispatch to the batch as an indirect one that reads row `x` of
    /// [`crate::meshrecords::direct_args`]. Returns false if it can't be batched.
    fn defer_direct_mesh(&mut self, list: &HostList, x: u32) -> bool {
        if x == 0 || x >= crate::meshrecords::DIRECT_ROWS || crate::meshrecords::batch_size() == 0 {
            return false;
        }
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let p = self.quad_pipeline(p);
        let Some(r) = p.records.as_deref().filter(|r| !r.indexed) else {
            return false;
        };
        let (Some(table), Some(buffer)) = (crate::meshrecords::direct_args(), crate::meshrecords::records()) else {
            return false;
        };
        let per_part = (buffer.bytes / u64::from(r.record_bytes.max(1))).min(65_535) as u32;
        if x > per_part.min(crate::indirect::most_record_groups()) {
            return false;
        }
        let table = table.0.clone();
        self.defer_mesh(list, p, r, (&table, u64::from(x) * 12), None, 12)
    }

    fn dispatch_mesh_records(&mut self, list: &HostList, x: u32) -> bool {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let p = self.quad_pipeline(p);
        let Some(r) = p.records.as_deref() else {
            return false;
        };
        let Some(buffer) = crate::meshrecords::records() else {
            return false;
        };
        let mut per_part = (buffer.bytes / u64::from(r.record_bytes.max(1))).min(u64::from(u32::MAX)) as u32;
        // The index list, where the compute pass writes one: a part's groups fit it too.
        let ix = if r.writes_indices {
            let Some(ix) = crate::meshrecords::indices() else {
                return false;
            };
            per_part = per_part.min((ix.bytes / (u64::from(r.corners.max(1)) * 4)).min(u64::from(u32::MAX)) as u32);
            Some(ix)
        } else {
            None
        };
        if per_part == 0 {
            once!("mesh records: a group's record or index list is larger than its buffer (LARP_MESH_RECORDS_MB, LARP_MESH_INDICES_MB), dispatch dropped");
            return false;
        }
        if x == 0 {
            return true;
        }
        let mut laps = crate::census::Laps::start();
        if !self.bind_mesh_records(list, p, r, &mut laps) {
            return false;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("mesh {x} as records"), false));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("mesh"));
        let base = group_base(&r.cs);
        let l = &list.list();
        // SAFETY: an open list with both pipelines' roots set; the parameter and dword of the
        // group base are the compute pipeline's.
        let indexed = r.indexed && r.draw;
        // The index list's state: common between mesh dispatches, written as an unordered
        // access view by each part's compute pass, read as the index buffer by its draw.
        let mut ix_state = D3D12_RESOURCE_STATE_COMMON;
        unsafe {
            crate::drawcalls::timed(crate::drawcalls::Call::Topology, || l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4)));
            let mut first = 0;
            while first < x {
                if base.is_none() && first > 0 {
                    once!("mesh records: a dispatch in parts with no group base, its later parts dropped");
                    break;
                }
                let n = (x - first).min(per_part);
                let (at, wait) = self.records_place(list, buffer, u64::from(n) * u64::from(r.record_bytes));
                // (after the last use of the place: a draw of the list's, or one before it; the
                // list's draw before has read the index list)
                // (drawn plain, the list is only ever written: promoted to an unordered access
                // view by its first write, no transitions)
                let to_write = ix.filter(|_| indexed).and_then(|ix| {
                    let t = crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    ix_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                    t
                });
                crate::meshrecords::before_compute(list, buffer, wait, to_write);
                crate::meshrecords::part(false);
                self.records_at(list, p, r, buffer.gpu + at);
                // (with the card's time summed: the records' compute pass apart from their draw)
                crate::cardzones::mark(list, r.cs.pso.as_raw() as u64, || crate::cardzones::pipeline(&r.cs));
                crate::drawcalls::timed(crate::drawcalls::Call::SetPipeline, || l.SetPipelineState(&r.cs.pso));
                if let Some((param, dword)) = base {
                    crate::drawcalls::timed(crate::drawcalls::Call::RootConstants, || l.SetComputeRoot32BitConstant(param, first, dword));
                }
                crate::drawcalls::timed(crate::drawcalls::Call::Dispatch, || l.Dispatch(n, 1, 1));
                let to_read = ix.filter(|_| indexed).and_then(|ix| {
                    let t = crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_INDEX_BUFFER);
                    ix_state = D3D12_RESOURCE_STATE_INDEX_BUFFER;
                    t
                });
                crate::meshrecords::after_compute(list, buffer, to_read);
                crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
                crate::drawcalls::timed(crate::drawcalls::Call::SetPipeline, || l.SetPipelineState(&p.pso));
                if r.draw {
                    match ix.filter(|_| indexed) {
                        Some(ix) => {
                            let count = n * r.corners;
                            crate::drawcalls::timed(crate::drawcalls::Call::IndexBuffer, || {
                                l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                                    BufferLocation: ix.gpu,
                                    SizeInBytes: count * 4,
                                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                                }))
                            });
                            crate::drawcalls::timed(crate::drawcalls::Call::DrawIndexed, || l.DrawIndexedInstanced(count, 1, 0, 0, 0));
                        }
                        None => crate::drawcalls::timed(crate::drawcalls::Call::Draw, || l.DrawInstanced(r.corners, n, 0, 0)),
                    }
                }
                first += n;
            }
            if let Some(ix) = ix {
                crate::meshrecords::barriers(l, &[crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_COMMON)]);
            }
            if let Some((param, dword)) = base
                && x > per_part
            {
                l.SetComputeRoot32BitConstant(param, 0, dword);
            }
        }
        if indexed {
            // (the title's index buffer is set again at its next indexed draw)
            self.input_index = None;
        }
        laps.lap(crate::census::STEP_R_RECORD);
        self.mesh_records_done(list, p, r, base);
        true
    }

    /// Binds both pipelines of a mesh pipeline run as records `p` (`r`, its [`MeshRecords`]):
    /// the compute one with the title's graphics roots (the mesh stage's), which it reads
    /// (and their tables) in the compute ones' place, then the draw's (our vertex shader and
    /// the title's pixel stage), which leaves the draw's pipeline set. False if either cannot
    /// run.
    fn bind_mesh_records(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        r: &MeshRecords,
        laps: &mut crate::census::Laps,
    ) -> bool {
        std::mem::swap(&mut self.graphics, &mut self.compute);
        self.table_slots.swap(0, 1);
        let bound = self.bind(list, &r.cs, true);
        std::mem::swap(&mut self.graphics, &mut self.compute);
        self.table_slots.swap(0, 1);
        laps.lap(crate::census::STEP_R_BIND_CS);
        if !bound || !self.bind(list, p, false) || !self.input_buffers(list, p.slots, false) {
            return false;
        }
        self.targets_used(list);
        laps.lap(crate::census::STEP_R_BIND_DRAW);
        true
    }

    /// After the passes of a mesh pipeline run as records: what the host list has noted again
    /// (the compute group base's dword, the draw's pipeline, the title's topology).
    fn mesh_records_done(&mut self, list: &HostList, p: &HostPipeline, r: &MeshRecords, base: Option<(u32, u32)>) {
        if let Some((param, _)) = base {
            self.sent.forget(true, param);
        }
        list.keep(&r.cs.pso);
        list.keep(&r.cs.root);
        self.host_pipeline = p.pso.as_raw() as usize;
        self.title_topology_again(list);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, false, None);
    }

    /// After passes of ours that left a triangle list on the host list (a mesh pipeline run
    /// as records): the title's topology on the list again, where it maps to another one.
    /// [`Self::set_topology`] would skip it, its cache still holding the title's.
    fn title_topology_again(&mut self, list: &HostList) {
        if self.topology_set && host_topology(self.topology) != TRIANGLE_LIST {
            emit_topology(list, self.topology);
        }
    }

    /// Where in the records' buffer the next part of a mesh dispatch run as records writes its
    /// `bytes` of records, and whether a UAV barrier must come before its compute pass: at the
    /// list's first part (the list's last use of the buffer, or one before the list, may still
    /// read anywhere), and when the ring goes round to the start. Elsewhere the place is one no
    /// command of the list has used since the last barrier: the barrier between a part's
    /// compute pass and its draw orders it, and the draw before needs no wait. With the ring off
    /// (`LARP_MESH_RECORDS_RING=0`) every part writes at the start after a barrier, as before.
    fn records_place(&mut self, list: &HostList, buffer: &crate::meshrecords::Records, bytes: u64) -> (u64, bool) {
        if !crate::meshrecords::ring_on() {
            return (0, true);
        }
        let id = list.id();
        // Not a batch: the next batch has to wait.
        self.records_halves.2 = false;
        let (ring_list, next) = &mut self.records_ring;
        let mut wait = false;
        if *ring_list != id {
            *ring_list = id;
            *next = 0;
            wait = true;
        }
        if next.saturating_add(bytes) > buffer.bytes {
            *next = 0;
            wait = true;
        }
        let at = *next;
        // (root views of raw buffers want 4-byte addresses; a line apart keeps parts in caches
        // of their own)
        *next = at.saturating_add(bytes).next_multiple_of(256);
        crate::meshrecords::placed(wait, at, bytes, buffer.bytes);
        (at, wait)
    }

    /// The records' root views of both passes of a mesh pipeline run as records (`r`'s compute
    /// pass, `p`'s draw) at `gpu`, a part's place in the records' buffer.
    fn records_at(&mut self, list: &HostList, p: &HostPipeline, r: &MeshRecords, gpu: u64) {
        for (pipeline, compute) in [(&r.cs, true), (p, false)] {
            for stage in &pipeline.stages {
                for &(slot, param) in &stage.root_uavs {
                    if slot == larp_shader::emit::SLOT_MESH_RECORDS {
                        // SAFETY: an open list with both pipelines' root signatures set
                        // (`State::bind_mesh_records`); the buffer lives as long as the process.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    }
                }
            }
        }
    }

    /// An indirect execution of one mesh dispatch record with a pipeline run as records, gathered
    /// into the list's batch ([`State::flush_mesh`]): bound now (so its root arguments are what
    /// the title has set now), run with the batch. False if it could not be bound.
    fn defer_mesh(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        r: &MeshRecords,
        src: (&ID3D12Resource, u64),
        count: Option<(&ID3D12Resource, u64)>,
        stride: u32,
    ) -> bool {
        // A batch is drawn with one set of the title's heaps.
        if !self.deferred.is_empty() && self.deferred_heaps != self.heaps {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_HEAPS);
            self.flush_mesh(list);
        }
        let _steps = crate::meshsteps::enter(1);
        crate::meshsteps::add(crate::meshsteps::Ctr::DEFERS, 1);
        let Some(records_cs) = records_param(&r.cs) else {
            return false;
        };
        let Some(buffer) = crate::meshrecords::records() else {
            return false;
        };
        // A part's groups fit the records' buffer and the index list, where the compute pass
        // writes one.
        let mut per_part = (buffer.bytes / u64::from(r.record_bytes.max(1))).min(65_535) as u32;
        if r.writes_indices {
            let Some(ix) = crate::meshrecords::indices() else {
                return false;
            };
            per_part = per_part.min((ix.bytes / (u64::from(r.corners.max(1)) * 4)).min(65_535) as u32);
        }
        if per_part == 0 {
            once!("mesh records: a group's record or index list is larger than its buffer, dispatch dropped");
            return false;
        }
        crate::meshsteps::lap(crate::meshsteps::Step::D_CHECKS);
        // (an earlier pass of the layer's may have bound its own compute pipeline and root)
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let mut laps = crate::census::Laps::start();
        GATHERING.set(defer_pipeline());
        let bound = self.bind_mesh_records(list, p, r, &mut laps);
        GATHERING.set(false);
        if !bound {
            return false;
        }
        crate::meshsteps::lap(crate::meshsteps::Step::D_BIND);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text("indirect mesh max 1 as records, batched".to_owned(), false));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect mesh"));
        crate::meshsteps::lap(crate::meshsteps::Step::D_NOTE);
        let (mut compute_args, mut graphics_args) = ARGS.with_borrow_mut(Vec::pop).unwrap_or_default();
        compute_args.clone_from(&self.sent.had[1]);
        crate::meshsteps::lap(crate::meshsteps::Step::D_HAD_C);
        graphics_args.clone_from(&self.sent.had[0]);
        crate::meshsteps::lap(crate::meshsteps::Step::D_HAD_G);
        let item = DeferredMesh {
            cs: (r.cs.pso.clone(), r.cs.root.clone()),
            draw: r.draw.then(|| (p.pso.clone(), p.root.clone())),
            compute_args,
            graphics_args,
            records_cs,
            records_vs: records_param(p),
            place_cs: place_param(&r.cs),
            place_vs: place_param(p),
            base: group_base(&r.cs),
            src: (src.0.clone(), src.1),
            count: count.map(|(b, at)| (b.clone(), at)),
            stride,
            per_part,
            corners: r.corners,
            rb: r.record_bytes,
            stencil: self.stencil,
            // (diagnostics: with the state its bind read, each table's views and what the host heap
            // holds at their slots, `State::op_text`, for a removal in the batch)
            #[cfg(feature = "diagnostics")]
            note: crate::host::dred_on().then(|| format!("{} | state at its bind:{}", p.name, self.op_text(String::new(), false))),
            #[cfg(not(feature = "diagnostics"))]
            note: crate::host::dred_on().then(|| p.name.clone()),
        };
        crate::meshsteps::lap(crate::meshsteps::Step::D_COM);
        if crate::meshsteps::on() {
            mesh_defer_stats(&item, self.deferred.last());
            crate::meshsteps::skip();
        }
        crate::meshsteps::phase(1);
        list.keep(&r.cs.pso);
        list.keep(&r.cs.root);
        list.keep(&p.pso);
        list.keep(&p.root);
        list.keep(src.0);
        if let Some((b, _)) = count {
            list.keep(b);
        }
        crate::meshsteps::phase(0);
        crate::meshsteps::lap(crate::meshsteps::Step::D_KEEP);
        self.deferred.push(item);
        self.deferred_heaps = self.heaps;
        // What the binds sent stands on the host list; the title's topology is set again.
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        crate::meshsteps::lap(crate::meshsteps::Step::D_PUSH);
        drop(_steps);
        laps.lap(crate::census::STEP_R_DEFER);
        if self.deferred.len() >= crate::meshrecords::batch_size() {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_FULL);
            self.flush_mesh(list);
        }
        true
    }

    /// Runs the gathered mesh executions ([`State::defer_mesh`]) as one batch: the records'
    /// buffer is let go by what read it before, the batch's place in it back to 0, then every
    /// execution's clamp (which gives its record's groups a place in the buffer and writes the
    /// place's address beside its arguments), then every compute pass, then every draw, each
    /// with its own pipeline and the root arguments its bind gave. Four barriers a batch, where
    /// each execution alone took two or three. Called before anything else is recorded into
    /// the list (`crate::list`), and when a batch is full.
    pub(crate) fn flush_mesh(&mut self, list: &HostList) {
        let why = crate::meshsteps::take_reason();
        if self.deferred.is_empty() {
            return;
        }
        self.stencil_batched = None;
        self.flush_mesh_items(list, why);
        // Put the title's stencil reference back.
        if let Some(reference) = self.stencil
            && self.stencil_batched != Some(reference)
        {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn flush_mesh_items(&mut self, list: &HostList, why: crate::meshsteps::Ctr) {
        use crate::meshsteps::{Ctr, Step, add, lap, skip};
        let steps = crate::meshsteps::on();
        // Read once: the path cannot change in the middle of a flush.
        let shortcuts = crate::recordshortcuts::on();
        let coalesce = exec_coalesce();
        // ExecuteIndirect calls the coalescing below saves, both loops.
        let mut coalesced = 0usize;
        crate::meshsteps::flush_begin(why, self.deferred.len());
        let _ctx = crate::meshsteps::enter(2);
        let mut laps = crate::census::Laps::start();
        let mut items = std::mem::take(&mut self.deferred);
        let Some(buffer) = crate::meshrecords::records() else {
            return;
        };
        let timed = crate::list::timing().then(std::time::Instant::now);
        let l = &list.list();
        crate::cardzones::own(list, "layer: mesh records batch, clamps");
        lap(Step::F_PRE);
        // Batches alternate the two halves. The previous batch's wait already covers this
        // half, so a batch only waits every other time.
        let halves = crate::meshrecords::halves_on();
        let (half, wait) = if halves {
            let id = list.id();
            let (owner, last, clean) = &mut self.records_halves;
            if *owner != id {
                (*owner, *last, *clean) = (id, 1, false);
            }
            let half = 1 - *last;
            let wait = !*clean;
            *last = half;
            *clean = wait;
            (half, wait)
        } else {
            (0, true)
        };
        let half_bytes = if halves { buffer.bytes / 2 } else { buffer.bytes };
        let (start, limit) = if half == 1 { (half_bytes, buffer.bytes) } else { (0, half_bytes) };
        let places_from = usize::from(half) * crate::indirect::MOST_PLACES;
        // Wait for earlier users of the records, then reset the place to the half's start.
        crate::meshrecords::before_compute(list, buffer, wait, None);
        lap(Step::F_BARRIER0);
        if !crate::indirect::mesh_records_batch_start(list, start) {
            once!("mesh records: a batch could not start (no clamp), its executions dropped");
            return;
        }
        lap(Step::F_START);
        crate::meshrecords::compute_to_compute(list);
        lap(Step::F_BARRIER0);
        let fold: Vec<crate::indirect::FoldItem<'_>> = items
            .iter()
            .enumerate()
            .map(|(k, it)| {
                note_batched(list, it, "clamp");
                crate::indirect::FoldItem {
                    src: (&it.src.0, it.src.1),
                    count: it.count.as_ref().map(|(b, at)| (b, *at)),
                    stride: it.stride,
                    sizes: (it.per_part, it.corners, it.rb),
                    k: places_from + k,
                }
            })
            .collect();
        let args = crate::indirect::mesh_batch_clamps(list, &fold, (buffer.gpu, limit));
        drop(fold);
        lap(Step::F_A_TAIL);
        crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
        lap(Step::F_WAIT);
        crate::meshrecords::clamp_to_records(list);
        let plain = (crate::meshrecords::plain_signature(false), crate::meshrecords::plain_signature(true));
        let skip_binds = skip_binds();
        crate::cardzones::own(list, "layer: mesh records batch, compute");
        // SAFETY: an open list; the pipelines and root signatures are held by the items (and
        // the list keeps them), the arguments' places are the list's scratch; each item's root
        // arguments were sent under its own root signature, set again here.
        unsafe {
            let mut root = 0usize;
            let mut prev: Option<&DeferredMesh> = None;
            let mut prev_sig = 0usize;
            // The signature of the item before is the item's own when the key is the same
            // (`crate::recordshortcuts`); kept for this loop of this flush only.
            let mut sigs = crate::recordshortcuts::Reuse::new(shortcuts);
            // Records an earlier coalesced ExecuteIndirect already ran.
            // `prev` stays that call's head: its arguments, records
            // parameter, group base and pipeline are the last record's
            // too ([`same_exec`]), so the next replay compares alike.
            let mut covered = 0usize;
            skip();
            for (k, (it, a)) in items.iter().zip(&args).enumerate() {
                if k < covered {
                    continue;
                }
                let Some((res, at)) = a else { continue };
                // No root argument: the place comes through the place view.
                if let (Some(place), Some(signature), Some(gpu)) =
                    (it.place_cs, plain.0.as_ref(), crate::indirect::mesh_place(Some(places_from + k)))
                {
                    let same_root = it.cs.1.as_raw() as usize == root;
                    if !same_root {
                        l.SetComputeRootSignature(&it.cs.1);
                        root = it.cs.1.as_raw() as usize;
                    }
                    let prior = prev.filter(|_| skip_binds);
                    replay_args(l, true, &it.compute_args, Some(it.records_cs), prior.filter(|_| same_root).map(|p| before(p, true)));
                    l.SetComputeRootUnorderedAccessView(it.records_cs, buffer.gpu);
                    l.SetComputeRootUnorderedAccessView(place, gpu);
                    if let Some((param, dword)) = it.base {
                        l.SetComputeRoot32BitConstant(param, 0, dword);
                    }
                    if !prior.is_some_and(|p| p.cs.0.as_raw() == it.cs.0.as_raw()) {
                        l.SetPipelineState(&it.cs.0);
                    }
                    note_batched(list, it, "compute");
                    l.ExecuteIndirect(signature, 1, res, *at + crate::indirect::BATCH_DISPATCH_WORDS_AT, None, 0);
                    prev = Some(it);
                    continue;
                }
                let key = (it.cs.1.as_raw() as usize, it.records_cs, false);
                let Some(signature) = sigs.get(key, || crate::meshrecords::batch_signature(&it.cs.1, it.records_cs, false)) else {
                    continue;
                };
                lap(Step::C_SIG);
                let same_root = it.cs.1.as_raw() as usize == root;
                if !same_root {
                    l.SetComputeRootSignature(&it.cs.1);
                    root = it.cs.1.as_raw() as usize;
                }
                lap(Step::C_ROOT);
                if steps {
                    mesh_replay_compare(true, it, prev, same_root);
                    let sig = windows::core::Interface::as_raw(signature) as usize;
                    add(Ctr::SIG_SAME_C, u64::from(sig == prev_sig));
                    prev_sig = sig;
                    skip();
                }
                let prior = prev.filter(|_| skip_binds);
                replay_args(l, true, &it.compute_args, Some(it.records_cs), prior.filter(|_| same_root).map(|p| before(p, true)));
                if let Some((param, dword)) = it.base {
                    l.SetComputeRoot32BitConstant(param, 0, dword);
                }
                lap(Step::C_BASE);
                if !prior.is_some_and(|p| p.cs.0.as_raw() == it.cs.0.as_raw()) {
                    l.SetPipelineState(&it.cs.0);
                }
                lap(Step::C_PSO);
                note_batched(list, it, "compute");
                let run = exec_run(&items, &args, k, true, coalesce);
                covered = k + run;
                coalesced += run - 1;
                l.ExecuteIndirect(signature, run as u32, res, *at, None, 0);
                lap(Step::C_EXEC);
                prev = Some(it);
            }
        }
        crate::meshrecords::after_compute(list, buffer, None);
        lap(Step::F_AFTER);
        crate::cardzones::own(list, "layer: mesh records batch, draws");
        // SAFETY: as above.
        unsafe {
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
            lap(Step::G_TOPO);
            let mut root = 0usize;
            let mut prev: Option<&DeferredMesh> = None;
            let mut prev_sig = 0usize;
            let mut sigs = crate::recordshortcuts::Reuse::new(shortcuts);
            let mut covered = 0usize;
            for (k, (it, a)) in items.iter().zip(&args).enumerate() {
                if k < covered {
                    continue;
                }
                let (Some((res, at)), Some((pso, rs)), Some(param)) = (a, &it.draw, it.records_vs) else {
                    continue;
                };
                if let Some(reference) = it.stencil
                    && self.stencil_batched != Some(reference)
                {
                    crate::draw::stencil_ref(list, reference);
                    self.stencil_batched = Some(reference);
                }
                // Same for the draw.
                if let (Some(_), Some(place), Some(signature), Some(gpu)) = (
                    it.place_cs,
                    it.place_vs,
                    plain.1.as_ref(),
                    crate::indirect::mesh_place(Some(places_from + k)),
                ) {
                    let same_root = rs.as_raw() as usize == root;
                    if !same_root {
                        l.SetGraphicsRootSignature(rs);
                        root = rs.as_raw() as usize;
                    }
                    let prior = prev.filter(|_| skip_binds);
                    replay_args(l, false, &it.graphics_args, Some(param), prior.filter(|_| same_root).map(|p| before(p, false)));
                    l.SetGraphicsRootUnorderedAccessView(param, buffer.gpu);
                    l.SetGraphicsRootUnorderedAccessView(place, gpu);
                    if !prior.is_some_and(|p| p.draw.as_ref().is_some_and(|(old, _)| old.as_raw() == pso.as_raw())) {
                        l.SetPipelineState(pso);
                    }
                    note_batched(list, it, "draw");
                    l.ExecuteIndirect(signature, 1, res, *at + crate::indirect::BATCH_DRAW_WORDS_AT, None, 0);
                    prev = Some(it);
                    continue;
                }
                let key = (rs.as_raw() as usize, param, true);
                let Some(signature) = sigs.get(key, || crate::meshrecords::batch_signature(rs, param, true)) else {
                    continue;
                };
                lap(Step::G_SIG);
                let same_root = rs.as_raw() as usize == root;
                if !same_root {
                    l.SetGraphicsRootSignature(rs);
                    root = rs.as_raw() as usize;
                }
                lap(Step::G_ROOT);
                if steps {
                    mesh_replay_compare(false, it, prev, same_root);
                    let sig = windows::core::Interface::as_raw(signature) as usize;
                    add(Ctr::SIG_SAME_G, u64::from(sig == prev_sig));
                    prev_sig = sig;
                    skip();
                }
                let prior = prev.filter(|_| skip_binds);
                replay_args(l, false, &it.graphics_args, Some(param), prior.filter(|_| same_root).map(|p| before(p, false)));
                if !prior.is_some_and(|p| p.draw.as_ref().is_some_and(|(old, _)| old.as_raw() == pso.as_raw())) {
                    l.SetPipelineState(pso);
                }
                lap(Step::G_PSO);
                note_batched(list, it, "draw");
                let run = exec_run(&items, &args, k, false, coalesce);
                covered = k + run;
                coalesced += run - 1;
                if steps && run > 1 {
                    add(Ctr::GROUP_SAVED, (run - 1) as u64);
                }
                l.ExecuteIndirect(signature, run as u32, res, *at + crate::indirect::BATCH_DRAW_AT, None, 0);
                lap(Step::G_EXEC);
                prev = Some(it);
            }
        }
        let dropped = args.iter().filter(|a| a.is_none()).count();
        add(Ctr::NO_CLAMP, dropped as u64);
        skip();
        crate::meshrecords::batched(items.len(), dropped, coalesced);
        // The host list's pipeline, root signatures and arguments are the batch's now: the
        // next bind sets the title's again.
        self.host_pipeline = 0;
        self.host_roots = [0, 0];
        self.sent.begin(false);
        self.sent.begin(true);
        self.title_topology_again(list);
        // A direct mesh dispatch after the batch waits for its draws before writing the
        // records' buffer again (`State::records_place`: as a list's first part).
        self.records_ring = (0, 0);
        lap(Step::F_TAIL);
        ARGS.with_borrow_mut(|kept| {
            for it in &mut items {
                if kept.len() >= ARGS_KEPT {
                    break;
                }
                kept.push((std::mem::take(&mut it.compute_args), std::mem::take(&mut it.graphics_args)));
            }
        });
        drop(items);
        drop(args);
        lap(Step::F_DROP);
        laps.lap(crate::census::STEP_R_FLUSH);
        if let Some(started) = timed {
            crate::list::recorded(crate::list::SITE_FLUSH, started);
        }
    }

    /// An indirect execution of mesh dispatches (`max` records `stride` bytes apart at `src`,
    /// bounded by `count`) with a pipeline run as records: the clamp writes each record's
    /// parts as a dispatch and a draw (`crate::indirect::mesh_records_args`), executed part
    /// by part as [`State::dispatch_mesh_records`] runs a dispatch's. False if it could not
    /// run.
    fn mesh_records_indirect(
        &mut self,
        list: &HostList,
        src: (&ID3D12Resource, u64),
        count: Option<(&ID3D12Resource, u64)>,
        stride: u32,
        max: u32,
    ) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let p = self.quad_pipeline(p);
        let Some(r) = p.records.as_deref() else {
            return false;
        };
        let Some(buffer) = crate::meshrecords::records() else {
            return false;
        };
        if max == 1 && !r.indexed && crate::meshrecords::batch_size() > 0 {
            return self.defer_mesh(list, p, r, src, count, stride);
        }
        crate::meshsteps::reason(crate::meshsteps::Ctr::R_NONBATCH);
        self.flush_mesh(list);
        let mut per_part = (buffer.bytes / u64::from(r.record_bytes.max(1))).min(65_535) as u32;
        // The index list, where the compute pass writes one: a part's groups fit it too.
        let ix = if r.writes_indices {
            let Some(ix) = crate::meshrecords::indices() else {
                return false;
            };
            per_part = per_part.min((ix.bytes / (u64::from(r.corners.max(1)) * 4)).min(65_535) as u32);
            Some(ix)
        } else {
            None
        };
        if per_part == 0 {
            once!("mesh records: a group's record or index list is larger than its buffer (LARP_MESH_RECORDS_MB, LARP_MESH_INDICES_MB), dispatch dropped");
            return false;
        }
        let indexed = r.indexed && r.draw;
        let base = group_base(&r.cs);
        // Without a group base the program runs a part's groups as the first ones.
        let parts = if base.is_some() { crate::indirect::record_parts(per_part) } else { 1 };
        if u64::from(max) * u64::from(parts) > 4096 {
            once!(max, parts, "mesh records: an indirect execution of too many records and parts, dropped");
            return false;
        }
        if base.is_none() && per_part < 65_535 {
            once!("mesh records: an indirect mesh dispatch with no group base, its groups past one part dropped");
        }
        let mut laps = crate::census::Laps::start();
        let Some((args, at)) =
            crate::indirect::mesh_records_args(list, src, count, stride, max, per_part, r.corners, indexed)
        else {
            once!("mesh records: indirect mesh dispatches dropped (no clamp or a layout it does not take)");
            return false;
        };
        laps.lap(crate::census::STEP_R_CLAMP);
        let written = crate::indirect::record_parts(per_part);
        let (Some(dispatch), Some(draw)) = (
            host_signature(2, crate::indirect::RECORD_PART_BYTES as u32),
            // (an indexed draw's five words, else a draw's four, after the dispatch's three)
            host_signature(if indexed { 1 } else { 0 }, crate::indirect::RECORD_PART_BYTES as u32),
        ) else {
            return false;
        };
        // (The clamp bound its own compute pipeline and root.)
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        if !self.bind_mesh_records(list, p, r, &mut laps) {
            return false;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("indirect mesh max {max} as records"), false));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect mesh"));
        let l = &list.list();
        // SAFETY: an open list with both pipelines' roots set; the scratch buffer is the list's,
        // its parts written before the clamp's barrier; the signatures are cached.
        unsafe {
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
            // A part runs at most this many groups: its records' place.
            let part_groups = per_part.min(crate::indirect::most_record_groups());
            let part_bytes = u64::from(part_groups) * u64::from(r.record_bytes);
            if let Some(ix) = ix.filter(|_| indexed) {
                // (every part's list starts at the buffer's start; the clamp's index counts
                // stay within it)
                l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: ix.gpu,
                    SizeInBytes: part_groups * r.corners * 4,
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                }));
            }
            let mut ix_state = D3D12_RESOURCE_STATE_COMMON;
            crate::meshrecords::indirect_execution(max);
            for record in 0..max {
                for k in 0..parts {
                    let off = at + u64::from(record * written + k) * crate::indirect::RECORD_PART_BYTES;
                    let (place, wait) = self.records_place(list, buffer, part_bytes);
                    let to_write = ix.filter(|_| indexed).and_then(|ix| {
                        let t = crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        ix_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                        t
                    });
                    crate::meshrecords::before_compute(list, buffer, wait, to_write);
                    crate::meshrecords::part(true);
                    self.records_at(list, p, r, buffer.gpu + place);
                    crate::cardzones::mark(list, r.cs.pso.as_raw() as u64, || crate::cardzones::pipeline(&r.cs));
                    l.SetPipelineState(&r.cs.pso);
                    if let Some((param, dword)) = base {
                        l.SetComputeRoot32BitConstant(param, k * per_part, dword);
                    }
                    l.ExecuteIndirect(&dispatch, 1, &args, off, None, 0);
                    let to_read = ix.filter(|_| indexed).and_then(|ix| {
                        let t = crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_INDEX_BUFFER);
                        ix_state = D3D12_RESOURCE_STATE_INDEX_BUFFER;
                        t
                    });
                    crate::meshrecords::after_compute(list, buffer, to_read);
                    crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
                    l.SetPipelineState(&p.pso);
                    if r.draw {
                        l.ExecuteIndirect(&draw, 1, &args, off + 12, None, 0);
                    }
                }
            }
            if let Some(ix) = ix {
                crate::meshrecords::barriers(l, &[crate::meshrecords::transition(ix, ix_state, D3D12_RESOURCE_STATE_COMMON)]);
            }
            if let Some((param, dword)) = base {
                l.SetComputeRoot32BitConstant(param, 0, dword);
            }
        }
        if indexed {
            self.input_index = None;
        }
        list.keep(&args);
        laps.lap(crate::census::STEP_R_RECORD);
        self.mesh_records_done(list, p, r, base);
        true
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        self.entry_made(list, u, host, index, handle);
    }

    /// The host slot `index` of the title's slot at `handle`, which the
    /// table entry `u` names, made from the title's record, and the memory
    /// of its view made readable for the draw ([`State::table_entry`]'s
    /// work once the heap and slot are known).
    fn entry_made(&self, list: &HostList, u: &UsedResource, host: &crate::descriptor::host::HostHeap, index: u32, handle: u64) {
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// The entries `used` names, each made as [`State::table_entry`] makes
    /// it (with `samplers_only`, those in sampler tables alone, as
    /// [`State::sampler_tables`]), resolving each table's heap once for
    /// the run of its entries instead of three times an entry
    /// (`heap_of` for the sampler test, again in [`State::past_host`],
    /// again in `table_entry`, each a scan of the bound heaps with a
    /// division a heap). The bound heaps and roots do not change in the
    /// run, so a table's heap, its host heap and the ranges of the heaps
    /// bound before it stand for every entry of that table.
    ///
    /// An entry takes the fast path exactly where the three lookups would
    /// agree: its handle lies in its table's heap (at a slot the host
    /// heap has: not past it) and in no heap bound before that one, so
    /// `heap_of(handle)` is the table's heap. Every other entry (a handle
    /// past its table's heap, in an earlier heap, no heap for the table)
    /// goes the old way, lookup for lookup.
    fn table_entries(&self, list: &HostList, used: &[UsedResource], compute: bool, samplers_only: bool) {
        // The last table resolved: its address, its heap and host heap,
        // and the [start, end) ranges of the heaps bound before its heap.
        type Resolved = (u64, Option<&'static crate::descriptor::Heap>, Option<&'static crate::descriptor::host::HostHeap>, [(u64, u64); 2]);
        let mut resolved: Option<Resolved> = None;
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if resolved.as_ref().is_none_or(|r| r.0 != table) {
                let heap = self.heap_of(table);
                let mut earlier = [(0, 0); 2];
                if let Some(heap) = heap {
                    for (range, &h) in earlier.iter_mut().zip(&self.heaps) {
                        if h == 0 {
                            continue;
                        }
                        let bound = crate::descriptor::heap(h as This);
                        if std::ptr::eq(bound, heap) {
                            break;
                        }
                        *range = (bound.start, bound.end());
                    }
                }
                resolved = Some((table, heap, heap.and_then(|h| h.host()), earlier));
            }
            let (_, heap, host, earlier) = resolved.as_ref().unwrap();
            if samplers_only && !heap.is_some_and(|h| h.samplers()) {
                continue;
            }
            let handle = table + u64::from(u.table_offset_dwords) * 4;
            let fast = match (heap, host) {
                (Some(heap), Some(host)) if !earlier.iter().any(|&(start, end)| start <= handle && handle < end) => {
                    heap.index(handle).filter(|&index| index < host.count())
                }
                _ => None,
            };
            match fast {
                Some(index) => self.entry_made(list, u, host.unwrap(), index, handle),
                None => {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
            }
        }
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        self.table_entries(list, used, compute, true);
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out.
    fn table_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let whole_step = crate::tablesteps::begin();
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        words.clear();
        starts.clear();
        let lists = (&mut words, &mut starts, &mut selected);
        let handle = self.stage_lists(list, t, plan, compute, made, lists);
        crate::tablesteps::end(whole_step, crate::tablesteps::TOTAL);
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`),
    /// reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    fn stage_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        (words, starts, selected): (&mut Vec<u32>, &mut Vec<Placed>, &mut Vec<u32>),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let heap_step = crate::tablesteps::begin();
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        }) else {
            once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            return None;
        };
        let host = heap.host()?;
        let heap_key = std::ptr::from_ref(heap) as usize;
        let staged_here = crate::descriptor::stage::region_in(&host.heap);
        crate::tablesteps::end(heap_step, crate::tablesteps::HEAP);
        // Live from here, before any look at a staged view
        // (`crate::descriptor::stage::Live`): what the lists name and made
        // readable stands while the state stays live.
        let live_step = crate::tablesteps::begin();
        let live = self.live.begin();
        self.seen.begin(list, live);
        crate::tablesteps::end(live_step, crate::tablesteps::LIVE);
        // The counts the lists stand under, before any record's slot is
        // loaded: a count that moves after this is found moved at the next
        // bind.
        let counts_step = crate::tablesteps::begin();
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        crate::tablesteps::end(counts_step, crate::tablesteps::COUNTS);
        crate::tablesteps::note_under(heap_key, self.live.serial(), [now.moved, now.buffers, now.textures, now.objects]);
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        // The census of binds with no walk: the worst verdict of the stage's view tables.
        for table_plan in &plan.tables {
            let setup_step = crate::tablesteps::begin();
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                crate::tablesteps::end(setup_step, crate::tablesteps::SETUP);
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                crate::tablesteps::end(setup_step, crate::tablesteps::SETUP);
                self.table_entries(list, &table_plan.used, compute, false);
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let at = match described {
                Described::None => {
                    crate::tablesteps::end(setup_step, crate::tablesteps::SETUP);
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.fixed_picks {
                plan.halves(table_plan)
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(plan.halves(table_plan));
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: plan.named(table_plan), bits: plan.named_bits(table_plan), picks };
            // Read through its published list where it has one the bind can name
            // (`crate::tabledirect`): no list built, found or copied.
            if crate::tabledirect::on() && staged_here {
                let bound = self.direct_table(
                    list,
                    host,
                    heap,
                    heap_key,
                    (table, first, described),
                    (compute, slot),
                    (plan, table_plan),
                    &reads,
                    now,
                );
                match bound {
                    Ok((offset, len)) => {
                        let at = u64::from(offset) * 4;
                        // Only the words a copy into another chunk would
                        // carry are trimmed; the published list itself
                        // stands whole in its buffer.
                        let reach = plan.named(table_plan).len().max(picks.last().map_or(0, |&k| k as usize + 1));
                        let len = trim_len(len, reach, table_plan.every_slot, list_trim());
                        starts.push(Placed { slot, source: Source::Direct(offset), len, chunk: direct::ARENA, offset: at });
                        crate::tablesteps::end(setup_step, crate::tablesteps::SETUP);
                        continue;
                    }
                    Err(why) => crate::tabledirect::fell(why),
                }
            }
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            // A transient table's root slot lends its shelf too.
            let mut shelf = match at {
                At::Slot(slot) => std::mem::take(&mut self.table_slots[usize::from(compute)][usize::from(slot)].shelf),
                At::Persistent(_) => Vec::new(),
            };
            crate::tablesteps::end(setup_step, crate::tablesteps::SETUP);
            let stand_at = time_now();
            let stand_step = crate::tablesteps::begin();
            let stood =
                self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built, &mut shelf);
            if crate::tablesteps::on() {
                // (A list that stands has one of these outcomes: a build ends in the others.)
                let (class, stands) = match stood {
                    Some(Stood::Built) | None => (0, false),
                    Some(Stood::Carried | Stood::Adopted) => (1, false),
                    Some(Stood::Shelved) => (2, false),
                    Some(Stood::Worked) => (3, true),
                    Some(Stood::Found) => (4, true),
                    Some(Stood::Retaken) => (5, true),
                };
                crate::tablesteps::end_stand(stand_step, class, built.entries.len() as u64, u64::from(built.owed));
                let tag = match described {
                    Described::None => 0,
                    Described::Transient(l) => (l as u64) << 2 | 1,
                    Described::Persistent(i) => (i as u64) << 2 | 2,
                };
                let picks_hash = picks.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &k| (h ^ u64::from(k)).wrapping_mul(1_099_511_628_211));
                crate::tablesteps::note_table(table, tag, stands, picks_hash, matches!(stood, Some(Stood::Found)));
            }
            if crate::entrysteps::on() {
                crate::entrysteps::stand_done(match stood {
                    Some(Stood::Built) | None => 0,
                    Some(Stood::Carried | Stood::Adopted) => 1,
                    Some(Stood::Shelved) => 2,
                    Some(Stood::Worked) => 3,
                    Some(Stood::Found) => 4,
                    Some(Stood::Retaken) => 5,
                });
            }
            let post_step = crate::tablesteps::begin();
            if let Some(stood) = stood {
                took_at(stood.site(), stand_at);
            }
            if let At::Slot(slot) = at {
                self.table_slots[usize::from(compute)][usize::from(slot)].shelf = shelf;
            }
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (plan.named(table_plan).len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            // The entries at which the shader is shown the unsigned twin of
            // a 16-bit float or signed view (`crate::halves`).
            let twins = if plan.half_dwords(table_plan).is_empty() {
                Vec::new()
            } else {
                half_twins(heap, &self.live, table, plan.half_dwords(table_plan))
            };
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            // The entries named by their bytes' place that the stage reads
            // and whose word its program takes as a slot alone
            // (`slot_views`): each with the class the layout names it as.
            let none_alone = crate::ahead::on() && !table_plan.every_slot && !table_plan.slot_alone;
            let viewed: Vec<(u32, ResourceType)> = built
                .bytes
                .iter()
                .filter(|_| !none_alone)
                .filter(|&&k| {
                    let slot = plan.slot_bits(table_plan).get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                    (table_plan.every_slot || slot) && reads.has(u32::from(k))
                })
                .filter_map(|&k| Some((u32::from(k), entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?))))
                .collect();
            if twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                // `len` is what a copy into the bind's chunk carries
                // ([`trim_len`]); where the list stands it is read whole.
                let len = trim_len(len, reach as usize, table_plan.every_slot, list_trim());
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                if reach > built.count {
                    once!(
                        slot,
                        reach,
                        count = built.count,
                        "table entry: a stage names or selects one at or past the table's size, it reads the null \
                         slot"
                    );
                }
                let start = words.len();
                // The stage's own list: the table's words it can read
                // ([`trim_len`]), padded with the null slot to its reach
                // where that runs past the table, as before. Twins and
                // byte-place views replace entries the stage names or
                // selects, all below the reach.
                let kept = trim_len(len, reach as usize, table_plan.every_slot, list_trim());
                crate::tablefill::add(crate::tablefill::N::ListWordsTrimmed, (len - kept) as u64);
                words.extend_from_slice(&built.words[..kept]);
                words.resize(start + kept.max(reach as usize), host.title_null());
                // Each twin made readable as the kind the layout names its
                // entry as. A place the layout does not name has no twin:
                // the title wrote no record there, and it reads the null
                // slot as in the table's list.
                let kinds: Vec<Option<ResourceType>> = twins
                    .iter()
                    .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                    .collect();
                if !twins.is_empty() {
                    crate::halves::add(crate::halves::N::Fresh, 1);
                }
                for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                    let Some(kind) = kind else {
                        continue;
                    };
                    let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                    if let Some(w) = words.get_mut(start + *k as usize) {
                        *w = word;
                    }
                }
                if table_plan.every_slot {
                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                }
                for (k, kind) in viewed {
                    let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                    if let Some(w) = words.get_mut(start + k as usize) {
                        *w = word;
                    }
                }
                starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                        Source::Direct(offset) => crate::tabledirect::words_from(offset, placed.len).get(k).copied(),
                    };
                    if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
            crate::tablesteps::end(post_step, crate::tablesteps::POST);
        }
        // A stage that reads no view table here still reads its view.
        let put_at = time_now();
        let own_step = crate::tablesteps::begin();
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        crate::tablesteps::end(own_step, crate::tablesteps::POWN);
        let chunks_step = crate::tablesteps::begin();
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Own(start) => &words[start..start + p.len],
                        Source::Direct(offset) => crate::tabledirect::words_from(offset, p.len),
                    };
                    // SAFETY: room for `away` words at `to`, of the list's
                    // scratch memory, which nothing else writes; `at` and
                    // the list's length are within it.
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                crate::tablefill::add(crate::tablefill::N::ListWordsCopied, p.len as u64);
                if let Source::Table(table) = p.source {
                    let built = self.built_mut(compute, table);
                    crate::tablefill::add(crate::tablefill::N::ListWordsTrimmed, built.words.len().saturating_sub(p.len) as u64);
                    // A trimmed copy is this bind's alone: the list keeps
                    // standing where it stood whole, so a later stage
                    // reaching further still reads its words there (and
                    // copies again if its chunk is another).
                    if p.len >= built.words.len() {
                        (built.chunk, built.offset) = (p.chunk, p.offset);
                    }
                    crate::tablefill::add(crate::tablefill::N::Copied, 1);
                }
                at += p.len;
            }
            target = chunk;
        }
        crate::tablesteps::end(chunks_step, crate::tablesteps::CHUNKS);
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                    Source::Direct(offset) => crate::tabledirect::words_from(offset, p.len),
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t));
            }
        }
        let view_step = crate::tablesteps::begin();
        let target_view = if target == direct::ARENA {
            host.owned_cache.arena()
        } else {
            self.list_views.get(&(heap_key, target)).copied()
        };
        let view = match target_view {
            Some(view) if starts.iter().all(|p| p.chunk == target) => view,
            _ => {
                once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                return None;
            }
        };
        if !lone {
            made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
        }
        crate::tablesteps::end(view_step, crate::tablesteps::VIEW);
        took_at(crate::list::SITE_TABLES_PUT, put_at);
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
        shelf: &mut Vec<Box<Built>>,
    ) -> Option<Stood> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        // What a build was built from (a list that stands: no build).
        let mut how = Stood::Built;
        if !stands {
            let setup_step = crate::entrysteps::begin();
            // With [`bind_snapshot`]: a transient fill's entries and each one's record, read once
            // here. (A persistent table's build may take a published list's words without
            // reading its records: it reads them as before.)
            let direct = staged_here && matches!(described, Described::Transient(_))
                && published::enabled() && table_revision::mode() != 2
                && !crate::entrysteps::on() && !crate::census::on();
            let snapshot = !direct && bind_snapshot::on() && matches!(described, Described::Transient(_));
            let (mut fill, mut snap) = match snapshot {
                true => (std::mem::take(&mut self.scratch.fill_entries), std::mem::take(&mut self.scratch.fill_records)),
                false => (Vec::new(), Vec::new()),
            };
            fill.clear();
            snap.clear();
            let fill_count = match snapshot {
                true => match tablefill::entries(described, &mut fill) {
                    Some(count) => Some(count),
                    // (As a build that finds no layout: the list is not made.)
                    None => {
                        built.made = false;
                        return None;
                    }
                },
                false => None,
            };
            if snapshot {
                fill_records(&fill, in_heap, |k| crate::descriptor::whole_record(handle(k)), &mut snap);
            }
            // The record now at slot `k`, read when the snapshot does not hold it: whole with
            // the snapshot on, as before without it.
            let read_now = |k: u32| -> Option<[u64; 4]> {
                title(k).map(|_| match snapshot {
                    true => crate::descriptor::whole_record(handle(k)),
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    false => unsafe { (handle(k) as *const [u64; 4]).read_unaligned() },
                })
            };
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            // Or from a list of a fill further before, kept on the root
            // slot's shelf, that would stand now as that one would and names
            // more of this fill's records than it does: the list before
            // takes its place on the shelf. Where the list before is built
            // from and this fill is not all of its records, a copy of it is
            // kept there (the oldest list's room taken when the shelf is
            // full).
            // A published word belongs to the view, independent of the layout
            // or the last worker to build it. No shelf search or donor required.
            let most = if direct { 0 } else { shelf_most() };
            let mut shelved = false;
            // With the snapshot: the entries of the list before whose record this fill has at their
            // slot, a bit each, where its comparison above is the build's.
            let mut matched = match snapshot {
                true => std::mem::take(&mut self.scratch.fill_matched),
                false => Vec::new(),
            };
            matched.clear();
            let mut prior_marked = false;
            if layout != 0 && most > 0 {
                let (part, id, live, moved) = (self.part, list.id(), self.live.serial(), now.moved);
                let alive = |b: &Built| b.part == part && b.list == id && b.live == live && b.heap == heap_key && b.counts.moved == moved;
                // How many of a list's entries were found from the record
                // this fill has at their slot.
                let alike = |b: &Built| alike_with(&b.entries, &b.records, &fill, &snap, read_now);
                // The list before: None if it would not stand now; then
                // whether its layout is this fill's, and if so how many of
                // its entries this fill has the records of.
                let before = (built.prior && alive(built)).then(|| {
                    (built.layout == layout).then(|| match snapshot {
                        // (Which entries matched, kept for the build if it is from this list.)
                        true => alike_marked(&built.entries, &built.records, &fill, &snap, read_now, &mut matched),
                        false => alike(built),
                    })
                });
                let here = before.flatten();
                prior_marked = snapshot && here.is_some();
                // (The list before's records all found again: no shelved list names more.)
                let whole = snapshot && here == Some(built.entries.len());
                let best = shelf
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| !whole && b.made && b.layout == layout && alive(b))
                    .map(|(j, b)| (alike(b), j))
                    .max();
                match best {
                    Some((alike_there, j)) if here.is_none_or(|h| alike_there > h) => {
                        std::mem::swap(built, &mut *shelf[j]);
                        let mut was = shelf.remove(j);
                        if before.is_some() {
                            (was.made, was.prior) = (true, false);
                            shelf.push(was);
                        } else {
                            was.made = false;
                            shelf.insert(0, was);
                        }
                        built.prior = true;
                        shelved = true;
                        // (Another list's records: the list before's matches are not this one's.)
                        prior_marked = false;
                    }
                    _ if before.is_some() && here != Some(built.entries.len()) => {
                        let mut kept = if shelf.len() >= most { shelf.remove(0) } else { Box::default() };
                        kept.copy_from(built);
                        (kept.made, kept.prior) = (true, false);
                        shelf.push(kept);
                    }
                    _ => {}
                }
            }
            let from_before = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            std::mem::swap(&mut built.entries, &mut built.before);
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.entries.clear();
            built.bytes.clear();
            let count = match fill_count {
                Some(count) => {
                    std::mem::swap(&mut built.entries, &mut fill);
                    count
                }
                None => tablefill::entries(described, &mut built.entries)?,
            };
            const SHAPE: u32 = tablefill::INDEX | 3 << tablefill::CLASS_SHIFT;
            let from_before = from_before
                && count == built.count
                && built.entries.len() == built.before.len()
                && built.entries.iter().zip(&built.before).all(|(e, old)| (e ^ old) & SHAPE == 0);
            how = match (from_before, shelved) {
                (false, _) => Stood::Built,
                (true, false) => Stood::Carried,
                (true, true) => Stood::Shelved,
            };
            // A persistent table's list another recording published, if it stands for this one
            // ([`SharedList`]); else this one is published, once built.
            let sharing = table_shared::on() && matches!(described, Described::Persistent(_));
            let shared = match described {
                Described::Persistent(i) if sharing => {
                    SharedList::find(i, (table, heap_key, staged_here), writes, now.moved, count, &built.entries)
                }
                _ => None,
            };
            if shared.is_some() {
                how = Stood::Adopted;
            }
            // Where no published list stands for this one: a revision published under other
            // counts, whose words the build takes entry by entry ([`table_revision`]).
            let revision = if direct { 0 } else { table_revision::mode() };
            let revised = match described {
                _ if revision == 0 || shared.is_some() || !staged_here => None,
                Described::Persistent(i) if sharing => SharedList::find_stale(i, (table, heap_key, staged_here), count, &built.entries),
                Described::Transient(layout) if !from_before => SharedList::donor(layout, (heap_key, staged_here), count, &built.entries),
                _ => None,
            };
            // A transient list built anew is the revision for its layout's next first fills.
            let donating = revision != 0 && !from_before && staged_here && matches!(described, Described::Transient(_));
            let publishing = (sharing && shared.is_none()) || donating;
            let (mut revised_taken, mut revised_checked, mut revised_differ) = (0u64, 0u64, 0u64);
            let use_now = crate::descriptor::stage::use_frame();
            let mut ways: Vec<Adopt> = Vec::new();
            let mut uses = Vec::new();
            if publishing {
                ways.reserve(built.entries.len());
            }
            // The census: whether a list of these very records was built before (a count only).
            if crate::census::on() {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (layout, count, heap_key).hash(&mut h);
                for (i, &e) in built.entries.iter().enumerate() {
                    let k = e & tablefill::INDEX;
                    (e & SHAPE).hash(&mut h);
                    match snapshot {
                        true => snap[i],
                        // SAFETY: an entry of the table in the view heap, 32 bytes.
                        false => title(k).map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() }),
                    }
                    .hash(&mut h);
                }
                let scope = (list.id() as u64, self.part as u64, self.live.serial() as u64, now.moved as u64);
                crate::census::list_built(scope, h.finish(), usize::from(from_before) + usize::from(from_before && shelved), built.entries.len() as u64);
            }
            if !from_before {
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                built.at.clear();
                built.at.resize(built.words.len(), 0);
                built.records.clear();
                built.records.resize(built.entries.len(), None);
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let was = built.counts;
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let (mut carried, mut next_bytes) = (0u64, 0);
            built.found.clear();
            if from_before || shared.is_some() || revised.is_some() {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            crate::entrysteps::end(setup_step, crate::entrysteps::C_SETUP);
            // (A list built from a published one reads few records: none asked for ahead.)
            let ahead = !direct && crate::ahead::on() && shared.is_none();
            let mut coverage = published::Coverage::default();
            // The record of entry `i`, if a build looks it up (it is not the list before's).
            let coming = |built: &Built, i: usize| {
                let k = built.entries.get(i)? & tablefill::INDEX;
                title(k)?;
                let record = match snapshot {
                    true => snap.get(i).copied().flatten()?,
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    false => unsafe { (handle(k) as *const [u64; 4]).read_unaligned() },
                };
                if from_before && built.records[i] == Some(record) { None } else { crate::descriptor::staged_of(&record) }
            };
            if ahead {
                crate::ahead::lines(table as usize, (count as usize * 32).min(1024));
                for i in 0..4 {
                    if let Some(r) = coming(built, i) {
                        crate::descriptor::stage::ahead_entry(&r);
                    }
                }
            }
            for i in 0..built.entries.len() {
                if ahead {
                    if let Some(r) = coming(built, i + 4) {
                        crate::descriptor::stage::ahead_entry(&r);
                    }
                    if let Some(r) = coming(built, i + 2) {
                        crate::descriptor::stage::ahead_view(&r);
                    }
                }
                let e = built.entries[i];
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                // The word a revision gives the entry, where its record is the one the word was
                // found from ([`revisable`]); `check`: found anew all the same, and compared.
                let mut expect = None;
                if let Some(s) = &revised {
                    let now_record = match snapshot {
                        true => snap[i],
                        // SAFETY: an entry of the table in the view heap, 32 bytes.
                        false => title(k).map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() }),
                    };
                    let (way, word) = (s.ways[i], s.words[k as usize]);
                    let quick = |record: &[u64; 4]| {
                        crate::descriptor::staged_of(record).and_then(|r| crate::descriptor::stage::quick(&r)).map(|q| (q.index, q.carried))
                    };
                    if revisable(way, s.records[i], now_record, word, quick) {
                        if revision == 2 {
                            expect = Some(word);
                        } else {
                            let took = match way {
                                Adopt::Bytes(at, len) => match crate::heapfeed::copy_holding(at, u64::from(len)) {
                                    Some(copy) => {
                                        hold_fed(&mut self.fed_held, list, copy, at, u64::from(len), Who::TableSrv);
                                        built.bytes.push(slot);
                                        true
                                    }
                                    None => false,
                                },
                                Adopt::Staged => {
                                    // A use noted, as a take notes one: the view is not let go as
                                    // idle under the list that names it.
                                    let used = now_record
                                        .as_ref()
                                        .and_then(crate::descriptor::staged_of)
                                        .and_then(|r| crate::descriptor::stage::use_of(&r));
                                    if let Some(u) = used {
                                        u.touch(use_now);
                                        uses.push(u);
                                    }
                                    true
                                }
                                Adopt::Word | Adopt::Anew => true,
                            };
                            if took {
                                built.words[k as usize] = word;
                                built.at[k as usize] = i as u16 + 1;
                                built.entries[i] = s.entries[i];
                                built.records[i] = now_record;
                                if publishing {
                                    ways.push(way);
                                }
                                revised_taken += 1;
                                continue;
                            }
                        }
                    }
                }
                if let Some(s) = &shared {
                    let took = match s.ways[i] {
                        Adopt::Word | Adopt::Staged => true,
                        Adopt::Bytes(at, len) => match crate::heapfeed::copy_holding(at, u64::from(len)) {
                            Some(copy) => {
                                hold_fed(&mut self.fed_held, list, copy, at, u64::from(len), Who::TableSrv);
                                built.bytes.push(slot);
                                true
                            }
                            None => false,
                        },
                        Adopt::Anew => false,
                    };
                    if took {
                        built.words[k as usize] = s.words[k as usize];
                        built.at[k as usize] = i as u16 + 1;
                        built.entries[i] = s.entries[i];
                        carried += 1;
                        continue;
                    }
                }
                let record_step = crate::entrysteps::begin();
                let record = match snapshot {
                    true => snap[i],
                    false if direct => title(k).map(|_| crate::descriptor::whole_record(handle(k))),
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    false => title(k).map(|_| match ahead {
                        true => crate::descriptor::whole_record(handle(k)),
                        false => unsafe { (handle(k) as *const [u64; 4]).read_unaligned() },
                    }),
                };
                crate::entrysteps::end(record_step, crate::entrysteps::C_RECORD);
                if record.is_some() {
                    crate::entrysteps::ev_n(crate::entrysteps::EV_BYTES, 32);
                }
                let before_step = crate::entrysteps::begin();
                // The entry of the list before, if its word was found from
                // this very record; and whether its word names bytes by
                // their place (the slots of those are in the entries' order).
                let same = match prior_marked {
                    true => matched.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0),
                    false => built.records[i] == record,
                };
                let before = (from_before && record.is_some() && same).then(|| built.before[i]);
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                // Carried: a staged view's slot or the null slot, bytes'
                // place, the place of constants the card reads in place.
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        built.entries[i] = if owed_again(old, was, now) { old | OWED } else { old };
                        if was_bytes {
                            built.bytes.push(slot);
                        }
                        carried += 1;
                        crate::entrysteps::end(before_step, crate::entrysteps::C_BEFORE);
                        continue;
                    }
                    // A single slot of the list's own with a view of the
                    // record: taken again for the same record, as at a walk
                    // again. (A constant view's bytes are taken anew.)
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                if from_before || shared.is_some() || revised.is_some() {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                crate::entrysteps::end(before_step, crate::entrysteps::C_BEFORE);
                let known = if direct || ahead || snapshot { record.as_ref() } else { None };
                let bytes_step = crate::entrysteps::begin();
                let bytes = title(k).and_then(|_| match known {
                    Some(record) => bytes_of(list, host, &mut self.fed_held, &crate::descriptor::staged_of(record)?),
                    None => bytes_word(list, host, &mut self.fed_held, handle(k)),
                });
                crate::entrysteps::end(bytes_step, crate::entrysteps::C_BYTES);
                let entry = match bytes {
                    Some(word) => {
                        built.bytes.push(slot);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, shared: false }
                    }
                    None if direct => {
                        let kind = entry_kind(e);
                        let read = reads.has(k);
                        match self.published_entry(list, known, kind, read, use_now) {
                            Some(entry) => {
                                coverage.published += 1;
                                entry
                            }
                            None => {
                                coverage.resolved += 1;
                                self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), kind, read, kept, known)?
                            }
                        }
                    }
                    None => {
                        let entry_at = time_now();
                        let entry_step = crate::tablesteps::begin();
                        let entry =
                            self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(e), reads.has(k), kept, known);
                        crate::tablesteps::end(entry_step, crate::tablesteps::LENTRY);
                        let entry = entry?;
                        took_at(crate::list::SITE_LIST_ENTRY, entry_at);
                        entry
                    }
                };
                if publishing {
                    let staged = || record.as_ref().and_then(crate::descriptor::staged_of);
                    ways.push(match bytes {
                        Some(_) => staged()
                            .and_then(|r| crate::descriptor::stage::carried_bytes(&r))
                            .map_or(Adopt::Anew, |(at, len)| Adopt::Bytes(at, len)),
                        None if title(k).is_none() => Adopt::Word,
                        None if entry.shared => match staged().and_then(|r| crate::descriptor::stage::use_of(&r)) {
                            Some(u) => {
                                uses.push(u);
                                Adopt::Staged
                            }
                            None => Adopt::Anew,
                        },
                        None => Adopt::Anew,
                    });
                }
                if let Some(expect) = expect {
                    revised_checked += 1;
                    if entry.word != expect {
                        revised_differ += 1;
                        revision_differs(table, k, expect, entry.word, record);
                    }
                }
                let store_step = crate::entrysteps::begin();
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                built.records[i] = record;
                built.entries[i] = walked(e, &entry);
                crate::entrysteps::end(store_step, crate::entrysteps::C_STORE);
            }
            if direct {
                coverage.record(carried, built.entries.len() as u64);
            }
            // (The snapshot's vectors kept for the next build.)
            if snapshot {
                self.scratch.fill_entries = fill;
                self.scratch.fill_records = snap;
                self.scratch.fill_matched = matched;
            }
            let owe_step = crate::entrysteps::begin();
            built.owe();
            crate::entrysteps::end(owe_step, crate::entrysteps::C_OWE);
            if changed {
                let put_step = crate::tablesteps::begin();
                let cput_step = crate::entrysteps::begin();
                let put = self.put(list, heap_key, host, &built.words);
                crate::entrysteps::end(cput_step, crate::entrysteps::C_PUT);
                crate::tablesteps::end(put_step, crate::tablesteps::SPUT);
                (built.chunk, built.offset) = put?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            built.adopted = shared.is_some() || revised_taken > 0;
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            // Of those, the entries named by a sub-16-byte place
            // (`LARP_HEAP_BYTES_PLACE`): counted here, where the built
            // list's words stand, not at a place lookup a publish may
            // probe and discard. A slot-alone stage still makes a view
            // of such an entry (`N::ByteViews`).
            tablefill::add(
                N::BytesSubPlace,
                built.bytes.iter().filter(|&&k| built.words[k as usize] >> larp_shader::emit::PLACE_SUB_SHIFT & 3 != 0).count() as u64,
            );
            if let Some(s) = &shared {
                s.taken(crate::descriptor::stage::use_frame());
                tablefill::add(N::Adopted, 1);
                tablefill::add(N::AdoptedEntries, carried);
                tablefill::add(N::AdoptedAnew, built.entries.len() as u64 - carried);
            } else if !from_before {
                // A published list's entries: a staged view's slot is owed at its first read by
                // a stage of the list that takes it.
                let published = |entries: &[u32], ways: &[Adopt]| -> Vec<u32> {
                    entries
                        .iter()
                        .zip(ways)
                        .map(|(&e, way)| match way {
                            Adopt::Staged => e & !(3 << LASTS_SHIFT) | OWED,
                            _ => e,
                        })
                        .collect()
                };
                // Published as it is, unless the table was written while it was built.
                if publishing
                    && let Described::Persistent(i) = described
                    && ways.len() == built.entries.len()
                    && tablefill::writes(i) == writes
                {
                    let ways = std::mem::take(&mut ways);
                    let entries = published(&built.entries, &ways);
                    tablefill::add(N::Published, 1);
                    tablefill::add(N::PublishedTaken, ways.iter().filter(|w| !matches!(w, Adopt::Anew)).count() as u64);
                    let used = AtomicU64::new(crate::descriptor::stage::use_frame());
                    SharedList::publish(
                        i,
                        SharedList {
                            table,
                            heap: heap_key,
                            staged_here,
                            writes,
                            moved: now.moved,
                            count,
                            entries,
                            ways,
                            words: built.words.clone(),
                            records: built.records.clone(),
                            uses: std::mem::take(&mut uses),
                            used,
                        },
                    );
                }
                // A transient list built anew: the revision for its layout, unless it took every
                // word from the one there (which stands as it is).
                if donating
                    && let Described::Transient(layout) = described
                    && ways.len() == built.entries.len()
                    && (revised.is_none() || revised_taken < built.entries.len() as u64)
                {
                    let ways = std::mem::take(&mut ways);
                    let entries = published(&built.entries, &ways);
                    SharedList::donate(
                        layout,
                        SharedList {
                            table,
                            heap: heap_key,
                            staged_here,
                            writes: 0,
                            moved: now.moved,
                            count,
                            entries,
                            ways,
                            words: built.words.clone(),
                            records: built.records.clone(),
                            uses: Vec::new(),
                            used: AtomicU64::new(0),
                        },
                    );
                }
                if revised.is_some() {
                    tablefill::add(N::Revised, u64::from(revised_taken > 0));
                    tablefill::add(N::RevisedTaken, revised_taken);
                    tablefill::add(N::RevisedAnew, built.entries.len() as u64 - revised_taken);
                    tablefill::add(N::RevisedChecked, revised_checked);
                    tablefill::add(N::RevisedDiffer, revised_differ);
                }
                if revised_taken == 0 {
                    return Some(Stood::Built);
                }
                // (The work owed by the entries taken that this stage reads: below, as for a
                // list built from a published one.)
                how = Stood::Adopted;
            } else {
                tablefill::add(N::Carries, 1);
                tablefill::add(N::Carried, carried);
                tablefill::add(N::CarriesInPlace, u64::from(!changed));
            }
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                if built.bytes.contains(&(k as TableSlot)) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(*e), reads.has(k), kept, None);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                let put_step = crate::tablesteps::begin();
                let put = self.put(list, heap_key, host, &built.words);
                crate::tablesteps::end(put_step, crate::tablesteps::SPUT);
                let Some(place) = put else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(Stood::Retaken);
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            let was = built.counts;
            if crate::access::groups() {
                built.owe_moved(was, now);
            } else {
                for e in &mut built.entries {
                    if owed_again(*e, was, now) {
                        *e |= OWED;
                    }
                }
                built.owe();
            }
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(if stands { Stood::Found } else { how });
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            let read_at = time_now();
            let read_step = crate::tablesteps::begin();
            let read = state.read_entry(list, title(k), built.words[k as usize], handle(k), entry_kind(e), built.adopted, None);
            crate::tablesteps::end(read_step, crate::tablesteps::RENTRY);
            took_at(crate::list::SITE_READ_ENTRY, read_at);
            if let Some(lasts) = read {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
                if lasts != Lasts::List && crate::access::groups() {
                    built.lasts_bits.put(k, lasts.stands());
                }
            }
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if !stands {
            // (A list just built: not a bind of a standing list.)
            Some(how)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
            Some(Stood::Found)
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
            Some(Stood::Worked)
        }
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, &mut (0, 0), handle)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, entry_kind(old), false, None, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
        adopted: bool,
        known: Option<&[u64; 4]>,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        // (A published persistent list's entry: the record its word was found from, not the
        // table's bytes now, `crate::tabledirect`.)
        let record = match known {
            Some(known) => crate::descriptor::staged_of(known),
            None => crate::descriptor::staged_record(handle),
        };
        if let Some(r) = record
            && let Some(q) = stage::quick(&r)
            && q.index == word
            && let Some(n) = stage::numbered(word)
        {
            if self.seen.named.test(n)
                && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
            {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            if let Some(taken) = stage::find(&r, &self.live)
                && taken.index() == word
            {
                // A word taken from a published list, found now to be the record's view: the
                // list names the slot from here on, as a build's look does.
                if adopted {
                    self.seen.named.set(n);
                }
                return match readable(list, kind, taken.view(), Some(&taken)) {
                    Some(steady) if self.seen.named.test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
        }
        let view = match known {
            Some(known) => crate::descriptor::view_of(known),
            None => crate::descriptor::view(handle),
        };
        match view {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => readable(list, kind, &view, None).map(Steady::lasts),
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => &mut self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
            }
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[&i],
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // With `crate::tabledirect`: in the buffer of published lists, which the stage reads
        // its published lists through too (one view for all its tables, nothing copied into
        // a chunk); held by the list as its scratch memory is. Else, or with no room there, in
        // the scratch memory.
        if crate::tabledirect::on()
            && crate::tabledirect::view_in(host).is_some()
            && let Some((offset, to)) = self.direct_room(list, n)
        {
            return Some((direct::ARENA, u64::from(offset) * 4, to));
        }
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, to)) = list.scratch_words(n) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        if !self.list_views.contains_key(&(heap_key, chunk)) {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            host.raw_at(view, &buffer, 0, width);
            self.list_views.insert((heap_key, chunk), view);
        }
        Some((chunk, offset, to))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `known`: the record's 32 bytes, if the caller has read them.
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
        known: Option<&[u64; 4]>,
    ) -> Option<Entry> {
        if !crate::entrysteps::on() {
            return self.list_entry_inner(list, title, host, heap_key, staged_here, handle, kind, read, kept, known);
        }
        crate::entrysteps::entry_begin();
        crate::entrysteps::set_kind(crate::entrysteps::K_NULL);
        let whole = crate::entrysteps::begin();
        let entry = self.list_entry_inner(list, title, host, heap_key, staged_here, handle, kind, read, kept, known);
        crate::entrysteps::end(whole, crate::entrysteps::TOTAL);
        if let (Some(e), true) = (&entry, title.is_some()) {
            // SAFETY: an entry of the table in the view heap, 32 bytes (as the build reads it).
            let record = unsafe { (handle as *const [u64; 4]).read_unaligned() };
            let epochs = [
                crate::descriptor::stage::moved(),
                self.seen.buffers_emptied,
                self.seen.textures_emptied,
                self.seen.objects_emptied,
                list.refresh_key().1,
                list.texture_writes(),
            ];
            let class = match kind {
                ResourceType::Srv => 1,
                ResourceType::Uav => 2,
                ResourceType::Cbv => 3,
                _ => 0,
            };
            crate::entrysteps::repeat(list.id(), record, class, read, epochs, e.word, e.owed);
        }
        crate::entrysteps::entry_end(crate::entrysteps::kind());
        entry
    }

    #[allow(clippy::too_many_arguments)]
    fn list_entry_inner(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
        known: Option<&[u64; 4]>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, shared: false });
        }
        let record_step = crate::entrysteps::begin();
        let record = match known {
            Some(record) => crate::descriptor::staged_of(record),
            None => crate::descriptor::staged_record(handle),
        };
        crate::entrysteps::end(record_step, crate::entrysteps::RECORD);
        crate::entrysteps::ev_n(crate::entrysteps::EV_BYTES, 32);
        // Named by the list already, with nothing left to make readable (or
        // nothing to make readable now: the stage does not read it).
        let mut quick_step = Some(crate::entrysteps::begin());
        if staged_here
            && let Some(r) = &record
            && let Some(q) = stage::quick(r)
            && let Some(n) = stage::numbered(q.index)
            && self.seen.named.test(n)
        {
            let ready = self.seen.ready(list, n, kind, q.texture);
            if ready.is_some() || !read {
                if let Some(s) = quick_step.take() {
                    crate::entrysteps::end(s, crate::entrysteps::QUICK);
                }
                crate::entrysteps::set_kind(crate::entrysteps::K_QUICK);
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, r, read && !q.texture);
                count_view(if q.carried { Sight::Carried } else { Sight::Table });
                count_view(Sight::Repeat);
                count(staged_kind);
                as_constants();
                let lasts = ready.unwrap_or(Lasts::Counts);
                return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None, shared: !q.carried });
            }
        }
        if let Some(s) = quick_step.take() {
            crate::entrysteps::end(s, crate::entrysteps::QUICK);
        }
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read {
                let step = crate::entrysteps::begin();
                let steady = readable(list, kind, view, staged);
                crate::entrysteps::end(step, crate::entrysteps::READABLE);
                steady
            } else {
                None
            }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match record {
            Some(r) if staged_here => match {
                let take_step = crate::entrysteps::begin();
                let got = stage::take(&r, &self.live);
                crate::entrysteps::end(take_step, crate::entrysteps::TAKE);
                got
            } {
                Got::Staged(taken) => {
                    let seen_step = crate::entrysteps::begin();
                    crate::entrysteps::set_kind(if taken.made { crate::entrysteps::K_MADE } else { crate::entrysteps::K_FOUND });
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let named_step = crate::entrysteps::begin();
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    crate::entrysteps::end(named_step, crate::entrysteps::SEEN_NAMED);
                    let texture_step = crate::entrysteps::begin();
                    let texture = crate::descriptor::host::is_texture_view(taken.view());
                    crate::entrysteps::end(texture_step, crate::entrysteps::SEEN_TEXTURE);
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    let made_step = crate::entrysteps::begin();
                    if !n.is_some_and(|n| self.seen.ready(list, n, kind, texture).is_some())
                        && let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                    }
                    crate::entrysteps::end(made_step, crate::entrysteps::SEEN_MADE);
                    // Owed at its next read unless the list's bits say the
                    // slot is ready for the kind.
                    let ready_step = crate::entrysteps::begin();
                    let ready = n.and_then(|n| self.seen.ready(list, n, kind, texture));
                    crate::entrysteps::end(ready_step, crate::entrysteps::SEEN_READY);
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    crate::entrysteps::end(seen_step, crate::entrysteps::SEEN);
                    return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None, shared: taken.found == Found::Table });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    crate::entrysteps::set_kind(crate::entrysteps::K_REFUSED);
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let single_step = crate::entrysteps::begin();
                            let index = self.single(heap_key, host);
                            crate::entrysteps::end(single_step, crate::entrysteps::SINGLE);
                            let index = index?;
                            let make_step = crate::entrysteps::begin();
                            host.make_null_for(index, &view);
                            crate::entrysteps::end(make_step, crate::entrysteps::MAKE);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused, shared: false });
                }
                Got::Gone => None,
            },
            _ => {
                let view_step = crate::entrysteps::begin();
                // (The record the caller read, if it did: what the entry names is that one's.)
                let view = match known {
                    Some(known) => crate::descriptor::view_of(known),
                    None => crate::descriptor::view(handle),
                };
                crate::entrysteps::end(view_step, crate::entrysteps::VIEWFN);
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, shared: false });
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`larp_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => match {
                crate::entrysteps::set_kind(crate::entrysteps::K_CONST);
                let const_step = crate::entrysteps::begin();
                let made = table_constants(list, host, &mut self.memo, &mut self.fed_held, address, size);
                crate::entrysteps::end(const_step, crate::entrysteps::CONSTANTS);
                made
            } {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    // Diagnostics: the bytes kept for the compare once the
                    // list has run (`crate::constcheck`); and an entry the
                    // layout names as another kind of view, which reads the
                    // null slot for this dword.
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(larp_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::At(buffer, offset)) => {
                    let single_step = crate::entrysteps::begin();
                    let index = self.single(heap_key, host);
                    crate::entrysteps::end(single_step, crate::entrysteps::SINGLE);
                    let index = index?;
                    // (With the room a constant buffer view of them had:
                    // each source holds them on 256 bytes.)
                    let make_step = crate::entrysteps::begin();
                    host.raw_at(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                    crate::entrysteps::end(make_step, crate::entrysteps::MAKE);
                    count(constant_kind);
                    count(constant_made_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, shared: false })
                }
            },
            Some(view) => {
                crate::entrysteps::set_kind(crate::entrysteps::K_VIEW);
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let single_step = crate::entrysteps::begin();
                        let index = self.single(heap_key, host);
                        crate::entrysteps::end(single_step, crate::entrysteps::SINGLE);
                        let index = index?;
                        let make_step = crate::entrysteps::begin();
                        let made = host.make_held(index, &view);
                        crate::entrysteps::end(make_step, crate::entrysteps::MAKE);
                        if let Some(resource) = made {
                            crate::entrysteps::ev(crate::entrysteps::EV_HELD_PUSH);
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View, shared: false })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, shared: false })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(index)
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// Only copies and barriers are recorded; the target is moved back to
    /// a render target by the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::hudless::wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        if vertices == 3
            && let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This)
            && p.room_mark
        {
            crate::ambient::room_marked(self.stencil.unwrap_or(0) & 8 != 0);
        }
        // The room's openings (`crate::portals`, off by default).
        if ready && crate::portals::on() {
            self.portal_drawn(list, vertices, first);
        }
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if rects {
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            // SAFETY: an open list with everything set.
            unsafe {
                crate::drawcalls::timed(crate::drawcalls::Call::Draw, || {
                    list.list()
                        .DrawInstanced(count, instances, from, first_instance)
                })
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::PrepareFail, 1);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, (rects * 3 * stride) as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, (rects * 3 * stride) as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read
            // (`crate::pieces`).
            let address = from;
            let from = crate::pieces::readable(from, rects * 3 * stride, crate::pieces::Reader::Rects);
            // No live piece behind a piece's address: nothing to read.
            if crate::pieces::holds(from, 1) {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            // A piece's system copy lies in the streaming allocator's arena,
            // whose blocks' pages are decommitted at their release
            // (`crate::pager`), which nothing orders with the submission
            // that reads them.
            let system_copy = from != address;
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from as *const u8, n * 3 * stride, move || {
                // The vertices are read in place, at submission: no change
                // of mapping under the read (see
                // `crate::watch::title_memory_reading`).
                let _mapped = crate::watch::title_memory_reading(from, n * 3 * stride);
                // SAFETY: the scratch memory is the list's.
                let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride) };
                if system_copy {
                    // A piece's system copy may be gone by now: copied with
                    // a read that fails instead of faulting. Gone, the
                    // vertices are zeros: every vertex the same, triangles
                    // of no area, nothing drawn (but by a vertex shader
                    // that places vertices by `SV_VertexID`).
                    let mut src = vec![0u8; n * 3 * stride];
                    if crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), src.len()) {
                        crate::primitive::expand_rects(&src, dst, stride, &elements);
                    } else {
                        dst.fill(0);
                        crate::pieces::rects_gone();
                    }
                    return;
                }
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded).
                let src = unsafe { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list().IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("rectangles: indexed ones not drawn");
        }
        if crate::hudless::wanted() {
            self.before_shown_target(list, false);
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            // SAFETY: an open list with everything set.
            unsafe {
                crate::drawcalls::timed(crate::drawcalls::Call::DrawIndexed, || {
                    list.list()
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                })
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.counts.dropped();
            list.diag.add(larp_core::diag::C::PrepareFail, 1);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. The outcome says whether it ran, was dropped as
    /// policy left-out work (`crate::indirectfast`), or could not run
    /// on the host for another reason.
    /// The pipeline bound (the title's object, as a number), for the census (`crate::census`).
    pub(crate) fn pipeline_this(&self) -> usize {
        self.pipeline
    }

    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> crate::indirectfast::Outcome {
        use crate::indirectfast::{Outcome, Verdict};
        // Skip before the argument clamp can mutate the indirect buffer.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            list.diag.add(larp_core::diag::C::IndPolicy, 1);
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return Outcome::OtherDrop;
        }
        // Policy left-out bins (and the structure builder's pipelines)
        // have no host pipeline and never will in this run, so this
        // execution is already dropped below; with
        // LARP_INDIRECT_POLICY_FASTPATH=1 it is rejected here instead,
        // and the caller skips the dropped-signature check. The
        // masked-out check below cannot change this: it needs a host
        // pipeline, which these pipelines by construction do not have,
        // so it would answer false and the drop would happen anyway.
        // With the switch off (the default) only the would-have count
        // is taken and the old path runs unchanged. The diag drop-reason
        // counters are taken on every path, fast or old, exactly once.
        let verdict = if crate::pipeline::is_builder(self.pipeline as This) {
            Verdict::Builder
        } else if crate::pipeline::policy_left_out(self.pipeline as This) {
            Verdict::Policy
        } else {
            Verdict::Other
        };
        if verdict != Verdict::Other {
            if crate::indirectfast::fast_reject(crate::indirectfast::on(), verdict) {
                crate::indirectfast::note_fast(verdict);
                list.diag.add(crate::pipeline::drop_reason(self.pipeline as This, true), 1);
                list.diag.add(larp_core::diag::C::IndDroppedMaxRecords, u64::from(max));
                #[cfg(feature = "diagnostics")]
                crate::pipeline::note_drop(self.pipeline as This);
                return Outcome::PolicyDrop;
            }
            crate::indirectfast::note_would(verdict);
            if verdict == Verdict::Builder {
                list.diag.add(larp_core::diag::C::IndBuilder, 1);
                return Outcome::PolicyDrop;
            }
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            list.diag.add(larp_core::diag::C::IndMasked, 1);
            return Outcome::Ran;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            // The gate that carries the 532-974/fr: split by the
            // pipeline's cached reason (intentional policy by arm vs
            // lost), with the records at stake beside it.
            list.diag.add(crate::pipeline::drop_reason(self.pipeline as This, true), 1);
            list.diag.add(larp_core::diag::C::IndDroppedMaxRecords, u64::from(max));
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            // A policy verdict reaching here took the old path (switch
            // off); it is still a policy drop, which the caller treats
            // exactly as before unless the switch is on.
            return if verdict == Verdict::Policy {
                Outcome::PolicyDrop
            } else {
                Outcome::OtherDrop
            };
        };
        // The census's steps (`LARP_CENSUS`): the time up to here is no step's.
        let mut laps = crate::census::Laps::start();
        // Gathered mesh executions run before any other execution
        // (`State::flush_mesh`); a mesh one run as records may join them.
        if !(kind == MESH && p.records.is_some()) {
            crate::meshsteps::reason(crate::meshsteps::Ctr::R_OTHER_INDIRECT);
            self.flush_mesh(list);
            laps.lap(crate::census::STEP_FLUSH);
        }
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };

        if !matches_kind {
            list.diag.add(larp_core::diag::C::IndMismatch, 1);
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return Outcome::OtherDrop;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
            list.diag.add(larp_core::diag::C::IndArgsOutside, 1);
            why("arguments outside title buffers");
            return Outcome::OtherDrop;
        };
        let counter = match count {
            Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                Some(s) => Some((s, at)),
                None => {
                    list.diag.add(larp_core::diag::C::IndCountOutside, 1);
                    why("count outside title buffers");
                    return Outcome::OtherDrop;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            list.diag.add(larp_core::diag::C::IndNoSignature, 1);
            why("no host signature");
            return Outcome::OtherDrop;
        };
        let offset = args.offset(arguments);
        laps.lap(crate::census::STEP_FIND);
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that
        // (`crate::indirect::bounded` says no), else as the title made it.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let exempt = based
            .and(p.stages.first())
            .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
        let parts = based
            .filter(|_| exempt.is_none())
            .zip(host_signature(DISPATCH, crate::indirect::PART_BYTES as u32));
        let (bounded, at) = {
            args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            // The title's own record is executed where it is, in its host
            // copy: an indirect execution as the title made it. By the
            // title's ordering a record holds what its writer put there when
            // it is executed (its barrier to execute-indirect after the
            // write, passed through, or its wait for the writer's value: a
            // barrier at the start of the host list after it, `crate::list`
            // `cut`), and the title bounds nothing itself;
            // a clamp pass per such
            // record changed the counts of none. The list's budget does not
            // apply to it. Records executed in parts are clamped: a clamp
            // binds a compute pipeline of its own and copies clamped active
            // records into a place of a scratch buffer.
            let unclamped = parts.is_none();
            let bounded = if parts.is_some() {
                crate::indirect::bound_split(list, (&args.buffer, offset))
            } else {
                Some((args.buffer.clone(), offset))
            };
            let Some((bounded, at)) = bounded else {
                list.diag.add(larp_core::diag::C::IndNotBounded, 1);
                why("not bounded (no clamp, or arguments not 4-byte aligned)");
                return Outcome::OtherDrop;
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && unclamped && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                crate::indirect::record_check(list, (&bounded, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp or a check bound its own compute pipeline and root.)
            if !unclamped || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (bounded, at)
        };
        laps.lap(crate::census::STEP_BOUND);
        if kind == MESH && p.records.is_some() {
            // A mesh pipeline run as records (`crate::meshrecords`): its own passes.
            let count = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
            let ran = self.mesh_records_indirect(list, (&bounded, at), count, stride, max);
            laps.lap(crate::census::STEP_RECORDS);
            if ran {
                list.counts.drew();
            } else {
                list.diag.add(larp_core::diag::C::IndMeshRecords, 1);
                why("mesh records: not run");
            }
            return if ran { Outcome::Ran } else { Outcome::OtherDrop };
        }
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => self.bind(list, p, true),
            _ => false,
        };
        if !ran {
            list.diag.add(larp_core::diag::C::IndPrepareFailed, 1);
            why("prepare failed");
            return Outcome::OtherDrop;
        }
        // The probes' views from an indirect dispatch too: the ray misses and the final gather run
        // indirect (`crate::screenprobes`).
        if kind == DISPATCH
            && let Some(stage) = p.stages.first()
            && crate::screenprobes::watched(&stage.shader.hash)
        {
            crate::screenprobes::noted(&stage.shader.hash, &self.table_views(p, true));
        }
        laps.lap(crate::census::STEP_BIND);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() {
                    Err("clamped into the scratch buffer in parts: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        laps.skip();
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        unsafe {
            if let Some(((param, dword), signature)) = &parts {
                for part in 0..crate::indirect::SPLIT {
                    list.list().SetComputeRoot32BitConstant(*param, part * crate::indirect::PART, *dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list().ExecuteIndirect(signature, 1, &bounded, at, None, 0);
                }
                list.list().SetComputeRoot32BitConstant(*param, 0, *dword);
                self.sent.forget(true, *param);
            } else {
                crate::drawcalls::timed(crate::drawcalls::Call::ExecuteIndirect, || {
                    list.list().ExecuteIndirect(
                        &signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                })
            }
        };
        laps.lap(crate::census::STEP_CALL);
        if kind == DISPATCH {
            order_after_dispatch(list, p);
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            list.counts.dispatched();
            // Indirect dispatches too: the probe rays' miss pass is one.
            if let Some(stage) = p.stages.first() {
                crate::ambient::dispatched(list, self, &stage.shader.hash);
            }
            // The adaptive emitters' W from our light store (`crate::screenprobes`, LARP_PROBE_WORLD_CACHE).
            if let Some(stage) = p.stages.first()
                && crate::screenprobes::cache_emitters_wanted(&stage.shader.hash)
                && crate::screenprobes::cache_emitters(list, &self.table_views(p, true))
            {
                self.after_foreign(list);
            }
            // Uncovered ground's light history, behind the screen probes' resolve (`LARP_PROBE_HISTORY_FILL`).
            if let Some(stage) = p.stages.first()
                && crate::screenprobes::history_fill_after(&stage.shader.hash)
                && crate::screenprobes::history_fill_dispatched(list, &self.table_views(p, true))
            {
                self.after_foreign(list);
            }
            // The light score's read of what the dispatch wrote (`LARP_LIGHT_SCORE`): the final gather runs indirect.
            if let Some(stage) = p.stages.first()
                && crate::screenprobes::score_after(&stage.shader.hash)
                && crate::screenprobes::score_dispatched(list, &stage.shader.hash, &self.table_views(p, true))
            {
                self.after_foreign(list);
            }
        } else {
            list.counts.drew();
            // The light score's lit scene: the tiled light's first target (`LARP_LIGHT_SCORE`).
            if crate::screenprobes::score_on() && p.stages.iter().any(|s| s.shader.hash == crate::screenprobes::SCORE_LIT_PROGRAM) {
                crate::screenprobes::score_drawn(self.targets.first().copied());
            }
        }
        Outcome::Ran
    }
}

/// A direct dispatch's groups cut to D3D12's limit of 65,535 per dimension:
/// more is undefined on the host (the driver may drop the dispatch or stop
/// the device), as for mesh dispatches. With a group base `x` is left as
/// asked, for the caller runs it in parts; `y` and `z` are always cut. Says
/// whether anything was cut.
///
/// From larpcity/larp 441178b18 (#286), after larp-more-better e605cbd;
/// GPL-3.0-or-later.
fn clamp_direct_dispatch(groups: [u32; 3], has_group_base: bool) -> ([u32; 3], bool) {
    let max = crate::indirect::PART;
    let x = if has_group_base { groups[0] } else { groups[0].min(max) };
    let out = [x, groups[1].min(max), groups[2].min(max)];
    (out, out != groups)
}

#[cfg(test)]
mod dispatch_limit_tests {
    use super::clamp_direct_dispatch;

    #[test]
    fn direct_dispatches_are_cut_to_the_group_limit() {
        const MAX: u32 = 65_535;
        for base in [false, true] {
            assert_eq!(clamp_direct_dispatch([MAX, MAX, MAX], base), ([MAX, MAX, MAX], false));
            assert_eq!(clamp_direct_dispatch([1, 1, 1], base), ([1, 1, 1], false));
        }
        assert_eq!(clamp_direct_dispatch([MAX + 1, 1, 1], false), ([MAX, 1, 1], true));
        assert_eq!(clamp_direct_dispatch([u32::MAX, MAX + 1, 2], false), ([MAX, MAX, 2], true));
        assert_eq!(clamp_direct_dispatch([1, 1, MAX + 1], false), ([1, 1, MAX], true));
        assert_eq!(clamp_direct_dispatch([131_072, 1, 1], true), ([131_072, 1, 1], false));
        assert_eq!(clamp_direct_dispatch([131_072, MAX + 1, 2], true), ([131_072, MAX, 2], true));
        assert_eq!(crate::indirect::PART, MAX, "the limit is D3D12's");
    }
}

/// After a dispatch, direct or indirect, of `p`: the wait of ours its
/// program's writes need before later work reads them, if it needs one
/// (`crate::barriers::after_dispatch`).
fn order_after_dispatch(list: &HostList, p: &HostPipeline) {
    let Some(wait) = p.stages.first().and_then(|s| crate::barriers::after_dispatch(&s.shader.hash)) else {
        return;
    };
    crate::barriers::wait(list, wait);
    once!("distant windows: a global barrier after their culling dispatch, before the draws that read it");
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`larp_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(larp_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    type Made = Vec<((u32, u32), ID3D12CommandSignature)>;
    // Each thread keeps the ones it asked for: the lock is taken at a
    // thread's first ask of a kind only.
    thread_local! {
        static MINE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mine = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| s.clone()));
    if mine.is_some() {
        return mine;
    }
    let signature = host_signature_made(kind, stride)?;
    MINE.with_borrow_mut(|m| m.push(((kind, stride), signature.clone())));
    Some(signature)
}

/// [`host_signature`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

pub(crate) mod published;
mod direct;

/// The word of the table entry at `handle` if its record carries bytes of
/// the fed heap (`crate::descriptor::stage::carried_bytes`): their place in
/// the heap view (`larp_shader::emit::BYTES_IN_HEAP`), and the list's
/// read of them noted, as for a table's constants ([`table_constants`]):
/// they are complete before the list is closed, and its submission goes
/// behind their copies. No view is made and nothing is held; the word
/// stands while the list does. None for any other record, and for bytes the
/// heap view cannot name by place (or with no heap view): that entry
/// is a view like any other.
fn bytes_word(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    fed_held: &mut (u64, usize),
    handle: u64,
) -> Option<u32> {
    bytes_of(list, host, fed_held, &crate::descriptor::staged_record(handle)?)
}

/// [`bytes_word`] of a record read already.
fn bytes_of(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    fed_held: &mut (u64, usize),
    r: &crate::descriptor::Record,
) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(r)?;
    let units = host.heap_place(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    hold_fed(fed_held, list, copy, at, u64::from(len), Who::TableSrv);
    Some(larp_shader::emit::BYTES_IN_HEAP | units)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]) and how long
/// the work done stands ([`Lasts`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    /// Sets `owed` and `owing` by the entries that are [`OWED`].
    fn owe(&mut self) {
        self.owe_with(crate::access::groups());
    }

    /// [`Built::owe`], with the class masks made where `groups`.
    fn owe_with(&mut self, groups: bool) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
        if groups {
            self.lasts_bits.clear();
        }
        for &e in &self.entries {
            let k = (e & crate::tablefill::INDEX) as usize;
            if e & OWED != 0 {
                self.owing[k / 64] |= 1 << (k % 64);
                self.owed += 1;
            } else if groups && Lasts::of(e) != Lasts::List {
                self.lasts_bits.put(k as u32, Lasts::of(e).stands());
            }
        }
    }

    /// With `LARP_ACCESS_GROUPS`: the entries whose work stood until a
    /// count that moved from `was` to `now` owed again, by their class
    /// masks ([`Built::lasts_bits`]).
    fn owe_moved(&mut self, was: Counts, now: Counts) {
        use crate::access::Stands;
        let Built { entries, at, owing, owed, lasts_bits, .. } = self;
        let mut owe = |k: u32| {
            let Some(i) = at.get(k as usize).and_then(|&i| usize::from(i).checked_sub(1)) else { return };
            if entries[i] & OWED == 0 {
                entries[i] |= OWED;
                owing[k as usize / 64] |= 1 << (k % 64);
                *owed += 1;
            }
        };
        if was.buffers != now.buffers {
            lasts_bits.empty(Stands::Buffers, &mut owe);
        }
        if was.textures != now.textures {
            lasts_bits.empty(Stands::Textures, &mut owe);
        }
        if was.objects != now.objects {
            lasts_bits.empty(Stands::Opening, &mut owe);
        }
    }

    /// Whether the entry at slot `k` of the table is owed.
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            let step = crate::entrysteps::begin();
            fresh_placed = crate::descriptor::host::placed_texture(view);
            crate::entrysteps::end(step, crate::entrysteps::RD_PLACED);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy_step = crate::entrysteps::begin();
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    crate::entrysteps::end(copy_step, crate::entrysteps::RD_COPY);
    let use_step = crate::entrysteps::begin();
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() {
                shadow.gpu_writes(list, address, len);
                crate::ambient::seen_buffer(&shadow, address, len, crate::descriptor::host::buffer_view_format(view));
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    crate::entrysteps::end(use_step, crate::entrysteps::RD_USE);
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    let texture_step = crate::entrysteps::begin();
    match (view, kind) {
        (View::Shader(resource, title_view), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                crate::ambient::seen(copy, false);
                // A view of a depth texture's stencil plane: the interior
                // mask's source (by the view's format).
                if let Some(desc) = title_view {
                    crate::ambient::stencil_read(copy, desc[0]);
                    crate::ambient::depth_read(copy, desc[0]);
                }
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, uav), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                crate::ambient::seen(copy, true);
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => {
                        list.holds_twin(twin);
                        list.twin_wrote(copy, crate::resource::twin_view_planes(twin, uav.as_ref()));
                    }
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        _ => {}
    }
    crate::entrysteps::end(texture_step, crate::entrysteps::RD_TEXTURE);
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list().RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list().RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list().OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list().OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList1) on a device that supports depth bounds.
        unsafe { list.list7().OMSetDepthBounds(min, max) };
    }
}

/// D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST.
const TRIANGLE_LIST: u32 = 4;

/// The host topology title topology `topology` is drawn with: the console-only ones as a
/// triangle list (see [`crate::primitive`]).
fn host_topology(topology: u32) -> u32 {
    match topology {
        RECTANGLES | TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => TRIANGLE_LIST,
        t => t,
    }
}

#[cfg(test)]
mod topology_tests {
    use super::*;

    /// The console-only topologies are drawn as a triangle list, the others as they are: a
    /// title topology of another kind is set on the host list again after a mesh pipeline run
    /// as records ([`State::title_topology_again`]).
    #[test]
    fn console_topologies_are_triangle_lists() {
        for t in [RECTANGLES, TRIANGLE_FAN, LINE_LOOP, QUADS, QUAD_STRIP, TRIANGLE_LIST] {
            assert_eq!(host_topology(t), TRIANGLE_LIST, "{t}");
        }
        // point list, line list, line strip, triangle strip
        for t in [1, 2, 3, 5] {
            assert_eq!(host_topology(t), t);
        }
    }
}

fn emit_topology(list: &HostList, topology: u32) {
    if matches!(topology, TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP) {
        once!(topology, "topology: a console topology is drawn as a triangle list");
    }
    let host = host_topology(topology);
    // SAFETY: an open list.
    unsafe {
        list.list()
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    };
}

fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

#[cfg(test)]
mod fixed_state_tests {
    use super::*;

    #[test]
    fn f32_array_eq_is_bitwise_exact() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
    }

    #[test]
    fn viewports_eq_checks_length_and_all_fields() {
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        assert!(viewports_eq(&[vp], &[vp]));
        assert!(!viewports_eq(&[vp], &[vp, vp]));
        let mut neg_zero = vp;
        neg_zero.TopLeftX = -0.0;
        assert!(!viewports_eq(&[vp], &[neg_zero]));
        let mut diff_depth = vp;
        diff_depth.MaxDepth = 0.5;
        assert!(!viewports_eq(&[vp], &[diff_depth]));
    }

    #[test]
    fn empty_viewport_and_scissor_updates_are_never_suppressed() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        // Empty cache + empty update must always emit (not suppressed).
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));

        // Non-empty update emits once, then deduplicates.
        assert!(state.cache_viewports(&[vp]));
        assert!(!state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(!state.cache_scissors(&[rect]));

        // Bitwise difference (-0.0 vs +0.0) must emit.
        let mut neg_vp = vp;
        neg_vp.TopLeftX = -0.0;
        assert!(state.cache_viewports(&[neg_vp]));
        assert!(!state.cache_viewports(&[neg_vp]));

        // Explicit empty update after non-empty must emit, clear cache, and let next non-empty emit.
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[vp]));

        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[rect]));
    }

    #[test]
    fn pipeline_switch_and_clear_preserve_and_reset_cached_fixed_state() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let blend = [1.0, 0.5, 0.25, 1.0];

        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        // Pipeline switch keeps fixed-function cache intact for subsequent deduplication.
        state.set_pipeline(0xDEAD_BEEF as crate::object::This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[vp]));
        assert!(!state.cache_scissors(&[rect]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7F));
        assert!(!state.cache_depth_bounds(0.1, 0.9));

        // State::clear() (on list reset) invalidates every fixed-function cache entry.
        state.clear();
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));
    }

    #[test]
    fn identical_input_and_heap_sets_keep_the_standing_recording() {
        let mut state = State::default();
        let key = ((7, 8), 9, 10, 3);
        let vb = VertexView { address: 0x1000, size: 256, stride: 16 };
        let ib = IndexView { address: 0x2000, size: 128, format: 57 };
        state.set_vertex_buffers(0, &[vb]);
        state.set_index_buffer(Some(&ib));
        state.input_vertex = Some(key);
        state.input_index = Some(key);
        // The same views set again, and a clear of slots already empty:
        // the recordings stand.
        state.set_vertex_buffers(0, &[vb]);
        state.clear_vertex_buffers(4, 4);
        state.set_index_buffer(Some(&ib));
        assert_eq!(state.input_vertex, Some(key));
        assert_eq!(state.input_index, Some(key));
        // A view that differs, a clear of a bound slot, and no index
        // buffer each undo the recording they touch.
        state.set_vertex_buffers(0, &[VertexView { stride: 32, ..vb }]);
        assert_eq!(state.input_vertex, None);
        state.input_vertex = Some(key);
        state.clear_vertex_buffers(0, 1);
        assert_eq!(state.input_vertex, None);
        state.set_index_buffer(None);
        assert_eq!(state.input_index, None);
        // The same heaps set again keep what the list was asked about
        // them; other heaps undo it. (No heaps: no heap is looked up.)
        state.heap_tables = [(7, [0; 2], 0x3000), (7, [0; 2], 0x4000)];
        state.set_heaps(&[]);
        assert_eq!(state.heap_tables[0].2, 0x3000);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_fixed_state_cache_and_qi() {
        use std::hint::black_box;
        use std::time::Instant;

        const CALLS: usize = 12_000;
        let mut state = State::default();
        let vp_a = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vp_b = D3D12_VIEWPORT { Width: 1280.0, Height: 720.0, ..vp_a };
        let rect_a = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let rect_b = RECT { left: 0, top: 0, right: 1280, bottom: 720 };

        let t0 = Instant::now();
        let mut emitted = 0usize;
        for i in 0..CALLS {
            // ~22% unique changes (every ~9th call), ~78% duplicates matching observed frame traffic.
            let changed = i % 9 == 0;
            let vp = if changed && (i / 9) % 2 == 1 { vp_b } else { vp_a };
            let rect = if changed && (i / 9) % 2 == 1 { rect_b } else { rect_a };
            emitted += usize::from(state.cache_topology(if changed && (i / 9) % 2 == 1 { 3 } else { 4 }));
            emitted += usize::from(state.cache_viewports(black_box(&[vp])));
            emitted += usize::from(state.cache_scissors(black_box(&[rect])));
            emitted += usize::from(state.cache_stencil_ref(if changed && (i / 9) % 2 == 1 { 1 } else { 0 }));
            emitted += usize::from(state.cache_depth_bounds(0.0, if changed && (i / 9) % 2 == 1 { 0.5 } else { 1.0 }));
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "fixed_state_cache ({} setter checks across 5 states = {} total): {us:.1} us ({:.2} ns/check), emitted={emitted}",
            CALLS,
            CALLS * 5,
            (us * 1000.0) / (CALLS * 5) as f64
        );
    }
}

#[cfg(test)]
mod ends_tests {
    use super::Ends;

    #[test]
    fn the_outer_ends_are_those_of_the_ranges_left() {
        let mut ends = Ends::default();
        let mut left: Vec<(u64, u64)> = Vec::new();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..4000 {
            // Few places, so that ranges share their ends.
            if left.is_empty() || next(5) < 3 && left.len() < 40 {
                let from = next(12) * 16;
                let range = (from, from + (1 + next(8)) * 16);
                ends.add(range.0, range.1);
                left.push(range);
            } else {
                let range = left.swap_remove(next(left.len() as u64) as usize);
                ends.remove(range.0, range.1);
            }
            let outer = left.iter().map(|r| r.0).min().zip(left.iter().map(|r| r.1).max());
            assert_eq!(ends.outer, outer);
        }
    }
}

#[cfg(test)]
#[test]
fn heap_pass_slots_are_merged_in_order_each_once() {
    let mut written = vec![9, 3, 3, 1];
    sort_dedup_slots(&mut written);
    assert_eq!(written, [1, 3, 9]);
    assert_eq!(
        merge_dedup_slots(written, vec![2, 3, 4, 9, 12]),
        [1, 2, 3, 4, 9, 12]
    );
    assert_eq!(merge_dedup_slots(vec![], vec![5]), [5]);
    assert_eq!(merge_dedup_slots(vec![5], vec![]), [5]);
    // Against sorting the whole set, over runs with repeats within and across.
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for _ in 0..200 {
        let mut runs: Vec<Vec<u32>> = (0..3)
            .map(|_| {
                let mut run: Vec<u32> = (0..next(40)).map(|_| next(60) as u32).collect();
                sort_dedup_slots(&mut run);
                run
            })
            .collect();
        let mut expect: Vec<u32> = runs.iter().flatten().copied().collect();
        sort_dedup_slots(&mut expect);
        let merged = merge_dedup_slots(
            merge_dedup_slots(runs.remove(0), runs.remove(0)),
            runs.remove(0),
        );
        assert_eq!(merged, expect);
    }
}

#[cfg(test)]
#[test]
fn heap_pass_p99_is_the_bucket_the_99th_pass_fell_in() {
    assert_eq!(heap_pass_p99(&[0; 9], 0), 0);
    // 100 passes: 98 fast, the 99th in the 5-10 ms bucket, one slower.
    let mut hist = [0u64; 9];
    hist[0] = 98;
    hist[5] = 1;
    hist[8] = 1;
    assert_eq!(heap_pass_p99(&hist, 80_000), 10_000);
    // All in the last bucket: the max itself.
    assert_eq!(heap_pass_p99(&[0, 0, 0, 0, 0, 0, 0, 0, 3], 80_000), 80_000);
}

/// The two ways of `crate::heappass` leave a list with the same copies held
/// and the same refreshes in the same order; and what each takes.
#[cfg(all(test, not(feature = "diagnostics")))]
#[test]
#[ignore = "requires D3D12, no title; prints timings"]
fn the_batched_heap_pass_asks_what_the_old_one_asks() {
    use crate::shadow::Shadow;
    const COPIES: u64 = 6080;
    let host = crate::host::host().unwrap();
    let buffer = host.uav_buffer(crate::hostmem::Pool::Bind, 1 << 16).unwrap();
    let mut picks = Picks::default();
    for k in 0..COPIES {
        // Held only, not watched, and watched copies.
        let shadow = std::sync::Arc::new(Shadow::for_test(&buffer, k << 20, 1 << 16, k % 3 != 0, k % 2 == 0));
        let (from, to) = ((k << 20) + 64 * (k % 7), (k << 20) + 4096 + 64 * (k % 5));
        let mut ends = Ends::default();
        ends.add(from, to);
        ends.add(from + 16, to - 16);
        picks.spans.insert(std::sync::Arc::as_ptr(&shadow) as usize, Span { shadow, ends });
    }
    let lists = [host.new_list().unwrap(), host.new_list().unwrap()];
    let mut took = [Vec::new(), Vec::new()];
    for frame in 1..=200u64 {
        // The way that goes first changes, so that neither always finds the copies in the cache.
        for way in [frame as usize % 2, 1 - frame as usize % 2] {
            let start = std::time::Instant::now();
            let n = if way == 0 { heap_refreshes(&lists[0], &picks, frame) } else { heap_refreshes_batched(&lists[1], &mut picks, frame) };
            took[way].push(start.elapsed().as_micros());
            assert_eq!(n as u64, COPIES);
        }
        let [old, new] = [&lists[0], &lists[1]].map(|l| l.heap_asks_for_test());
        assert_eq!(old.0.len() as u64, COPIES - COPIES.div_ceil(3));
        assert_eq!(old.1.len() as u64, COPIES.div_ceil(3));
        assert!(old == new, "frame {frame}");
        // Asked again in the frame: nothing more, either way.
        if frame == 1 {
            heap_refreshes(&lists[0], &picks, frame);
            heap_refreshes_batched(&lists[1], &mut picks, frame);
            assert!([&lists[0], &lists[1]].iter().all(|l| l.heap_asks_for_test() == old));
        }
        for list in &lists {
            list.close();
            list.release();
            list.reset();
        }
    }
    for (name, took) in ["old", "new"].iter().zip(&mut took) {
        took.sort_unstable();
        println!("{name}: median {} us, p90 {} us", took[took.len() / 2], took[took.len() * 9 / 10]);
    }
}
