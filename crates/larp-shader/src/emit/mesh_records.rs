//! Mesh programs on a host without mesh shaders (D3D12 mesh shader tier 0: AMD RDNA 1, NVIDIA
//! before Turing). The console's mesh program is translated a second way
//! ([`super::translate_mesh_records`], `lower::with_mesh_records`): as a compute program with
//! the console's thread group whose outputs go into memory instead of to the rasterizer. Each
//! group writes one record of [`MeshRecordLayout::record_bytes`] at `group * record_bytes` of
//! the root UAV `u<`[`SLOT_MESH_RECORDS`]`>`:
//!
//! - dwords 0 and 1: the vertex and primitive counts the program declared
//!   (`SetMeshOutputCounts`), 2 and 3 unused;
//! - one dword per primitive: its three vertex indices, 10 bits each (a culled
//!   primitive has all three 0, no area);
//! - per primitive, one plane of `max_primitives` dwords per component its per-primitive
//!   outputs (`PSG1`) actually declare;
//! - per vertex, one plane of `max_vertices` dwords per component its outputs (`OSG1`)
//!   actually declare.
//!
//! Outputs are stored component-major ([`MeshRecordLayout::plane`]) so that neighbouring threads
//! write neighbouring dwords. Only declared components get a plane: a signature row of two
//! columns used to reserve four planes (and a gap between rows four more a row), so the record
//! spanned memory no store or load ever touched. That span is what the ring, a part's group
//! count and the caches see, so packing the planes dense shrinks all three without changing a
//! value written or read. The compute program and this vertex shader must agree on the packing:
//! both layouts are built from the same container signatures (`OSG1`, and `PSG1` through
//! `mesh_prims`), and a component's plane is its rank among the declared components in
//! `row * 4 + col` order, a function of that set alone.
//!
//! The host then draws `DrawInstanced(max_primitives * 3, groups, 0, 0)` with a vertex shader
//! of ours ([`mesh_records_vs`]) that reads the records through the same root UAV
//! `u<`[`SLOT_MESH_RECORDS`]`>` (the buffer stays in one state: a UAV barrier between the two
//! is all they need): the instance is the group, the vertex number names the
//! primitive and its corner. A corner of a primitive past the declared count, of a culled one,
//! or of one that names a vertex past the count, gets a NaN position before any of its values
//! are read, and the rasterizer drops the triangle. Its
//! outputs are the pixel shader's inputs, register for register, so the two link; per-primitive
//! values go out as flat (constant) ones. The triangles come in the order a mesh shader emits
//! them: group by group, primitive by primitive.

use super::HostShader;
use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::container::SigElement;
use super::shader::Shader;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, StageIo};

/// The records' root UAV of the compute program and of the vertex shader: `u` of this number
/// in [`super::ROOT_CBV_SPACE`] (the title's root parameters are 0 to 63, and
/// 248 on are the translator's own).
pub const SLOT_MESH_RECORDS: u8 = 247;

/// The index list's root UAV of the compute program ([`MeshRecordLayout::indexable`]): three
/// 32-bit indices a primitive, group by group, each naming a vertex of the whole dispatch
/// (`group * max_vertices + vertex`), for an indexed draw ([`mesh_records_vs_indexed`]) that
/// shades each vertex once. A culled primitive (or one that names a vertex past the maxima) has
/// all three at the group's vertex 0: no area.
pub const SLOT_MESH_INDICES: u8 = 246;

/// Root UAV whose first dword is the byte offset of the dispatch's records in the records buffer.
/// Lets batched executions run without a root argument.
pub const SLOT_MESH_PLACE: u8 = 245;

/// `at` plus the records' place.
pub(crate) fn place_added(s: &mut Shader, block: usize, at: V) -> V {
    let handle = s.root_uav_handle(SLOT_MESH_PLACE);
    let (byte, undef, mask, align) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
    let loaded = s.op(block, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[handle, byte, undef, mask, align]);
    let f = s.m.extract(block, loaded, 0);
    let place = s.m.cast(block, Cast::Bitcast, f, s.t.i32);
    s.m.bin(block, Bin::Add, at, place)
}

/// Dwords of a record before the primitives' indices: the two counts and two unused.
const HEADER_DWORDS: u32 = 4;

/// Bits of a vertex index in a primitive's dword.
const INDEX_BITS: u32 = 10;

/// A quiet NaN: the position of a corner whose triangle is dropped.
const QNAN: u32 = 0x7FC0_0000;

/// Where a mesh program's group writes what it outputs ([`super::mesh_records`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshRecordLayout {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// Declared components (`row * 4 + col`) of the per-vertex and per-primitive outputs, in
    /// order, each once: a component's plane is its place here. At least one vertex plane, so
    /// a program with no outputs still has the record its counts and indices need.
    vertex_components: Vec<u32>,
    prim_components: Vec<u32>,
    /// The dwords in the record where the primitives' indices, their per-primitive outputs
    /// and the vertices start.
    indices_at: u32,
    prims_at: u32,
    vertices_at: u32,
    /// The whole record, a multiple of four.
    record_dwords: u32,
    /// The console's per-vertex and per-primitive output signatures.
    pub(crate) outputs: Vec<SigElement>,
    pub(crate) prims: Vec<SigElement>,
}

impl MeshRecordLayout {
    /// The layout for these output signatures (rows as the console's container has them) and
    /// declared maxima.
    pub(crate) fn new(
        outputs: &[SigElement],
        prims: &[SigElement],
        max_vertices: u32,
        max_primitives: u32,
    ) -> Result<Self, &'static str> {
        if outputs.iter().chain(prims).any(|e| e.row.is_none()) {
            return Err("mesh records: an output without a register");
        }
        if !(1..=256).contains(&max_vertices) || !(1..=256).contains(&max_primitives) {
            return Err("mesh records: vertex or primitive maxima past 256");
        }
        let rows = |els: &[SigElement]| els.iter().filter_map(|e| e.row).map(|r| r + 1).max().unwrap_or(0);
        let (vertex_rows, prim_rows) = (rows(outputs), rows(prims));
        if vertex_rows > 32 || prim_rows > 32 {
            return Err("mesh records: outputs past row 32");
        }
        let components = |els: &[SigElement]| {
            let mut cs: Vec<u32> = els
                .iter()
                .flat_map(|e| {
                    let row = e.row.expect("rows checked");
                    (0..e.cols).map(move |k| Self::component(row, e.col + k))
                })
                .collect();
            cs.sort_unstable();
            cs.dedup();
            cs
        };
        let mut vertex_components = components(outputs);
        if vertex_components.is_empty() {
            vertex_components.push(0);
        }
        let prim_components = components(prims);
        let indices_at = HEADER_DWORDS;
        let prims_at = indices_at + max_primitives;
        let vertices_at = prims_at + max_primitives * prim_components.len() as u32;
        let record_dwords =
            (vertices_at + max_vertices * vertex_components.len() as u32).next_multiple_of(4);
        Ok(Self {
            max_vertices,
            max_primitives,
            vertex_components,
            prim_components,
            indices_at,
            prims_at,
            vertices_at,
            record_dwords,
            outputs: outputs.to_vec(),
            prims: prims.to_vec(),
        })
    }

    /// Bytes of one group's record (a multiple of 16).
    pub fn record_bytes(&self) -> u32 {
        self.record_dwords * 4
    }

    /// Vertices the vertex shader runs for one group (one instance): three per primitive.
    pub fn corners(&self) -> u32 {
        self.max_primitives * 3
    }

    /// The dword of the header that holds the vertex count (the primitive count follows).
    pub(crate) fn counts_at(&self) -> u32 {
        0
    }

    /// The dword of primitive 0's indices.
    pub(crate) fn indices_at(&self) -> u32 {
        self.indices_at
    }

    /// The plane of a declared component (`row * 4 + col`) of a per-vertex (`primitive`
    /// false) or per-primitive output: its rank among the declared components. The columns of
    /// one element are consecutive components and all declared, so their planes are
    /// consecutive too. `None` for a component the signature does not declare.
    pub(crate) fn plane_of(&self, primitive: bool, component: u32) -> Option<u32> {
        let cs = if primitive { &self.prim_components } else { &self.vertex_components };
        cs.binary_search(&component).ok().map(|at| at as u32)
    }

    /// Components with a plane, per vertex and per primitive, and the record's dwords before
    /// the dense packing (four a row): what a pipeline's log line weighs the packing by.
    pub fn components(&self) -> (u32, u32) {
        (self.vertex_components.len() as u32, self.prim_components.len() as u32)
    }

    /// Start and plane size of the per-vertex or per-primitive outputs: component `c` of item
    /// `i` is at `first + c * count + i`.
    pub(crate) fn plane(&self, primitive: bool) -> (u32, u32) {
        if primitive { (self.prims_at, self.max_primitives) } else { (self.vertices_at, self.max_vertices) }
    }

    pub(crate) fn component(row: u32, col: u8) -> u32 {
        row * 4 + u32::from(col)
    }

    /// Bits of a vertex index in a primitive's dword (three of them, from bit 0).
    pub(crate) fn index_bits() -> u32 {
        INDEX_BITS
    }

    /// Whether the compute program also writes an index list ([`SLOT_MESH_INDICES`]) for an
    /// indexed draw that shades each vertex once: with no per-primitive outputs (a vertex
    /// shared by two primitives cannot carry two of their values).
    pub fn indexable(&self) -> bool {
        self.prims.is_empty()
    }
}

/// The layout of the records the compute form of `container`'s mesh program writes
/// ([`super::translate_mesh_records`]): from its console signatures and declared maxima.
pub fn mesh_record_layout(container: &[u8]) -> Result<MeshRecordLayout, ShaderError> {
    mesh_record_layout_of(&Container::parse(container)?)
}

/// [`mesh_record_layout`] of a parsed container.
pub fn mesh_record_layout_of(c: &Container) -> Result<MeshRecordLayout, ShaderError> {
    let native = super::translated_program(c)?;
    let StageIo::Ms(ms) = &native.io else {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records of a program that is no mesh program" });
    };
    let sig = |fourcc| -> Result<Vec<SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => super::signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let outputs = sig(FourCC::OSG1)?;
    let prims = super::mesh_prims(sig(FourCC::PSG1)?);
    MeshRecordLayout::new(&outputs, &prims, ms.max_vertices, ms.max_primitives)
        .map_err(|what| ShaderError::Unsupported { offset: 0, what })
}

/// Where an output of the vertex shader takes its value from.
#[derive(Clone, Copy)]
enum Source {
    /// A per-vertex output of the mesh program: its first component's plane, its components.
    Vertex(u32, u8),
    /// A per-primitive output: likewise in a primitive.
    Prim(u32, u8),
    Zero,
}

/// Whether the pixel input `want` reads the mesh output `have`.
fn same(want: &SigElement, have: &SigElement) -> bool {
    want.kind == have.kind && want.index == have.index && (want.kind != 0 || want.name.eq_ignore_ascii_case(&have.name))
}

/// The interpolation a vertex shader output of this kind and component type gets when no
/// pixel input names it (as `emit_program` declares a vertex shader's).
fn default_interp(kind: u8, comp: u8) -> u8 {
    match (kind, comp) {
        (3, _) => 4,
        (0 | 6 | 7, 9) => 2,
        (0, _) => 1,
        _ => 0,
    }
}

/// The vertex shader's outputs and their sources: the pixel shader's inputs that a vertex
/// shader writes (attributes, the position, clip and cull distances) at their registers,
/// then the position and the distances the pixel shader does not read (the rasterizer
/// does) at rows after them.
fn outputs(layout: &MeshRecordLayout, ps_inputs: &[SigElement]) -> Result<Vec<(SigElement, Source)>, ShaderError> {
    let source = |e: &SigElement| {
        let place = |els: &[SigElement], e: &SigElement, primitive: bool| {
            els.iter().find(|h| same(e, h)).and_then(|h| {
                let component = MeshRecordLayout::component(h.row.expect("rows checked"), h.col);
                layout.plane_of(primitive, component).map(|plane| (plane, h.cols))
            })
        };
        if let Some((at, cols)) = place(&layout.outputs, e, false) {
            Source::Vertex(at, cols)
        } else if let Some((at, cols)) = place(&layout.prims, e, true) {
            Source::Prim(at, cols)
        } else {
            Source::Zero
        }
    };
    let mut out: Vec<(SigElement, Source)> = Vec::new();
    for e in ps_inputs.iter().filter(|e| matches!(e.kind, 0 | 3 | 6 | 7)) {
        let src = source(e);
        let mut o = e.clone();
        o.usage = (1u8 << o.cols) - 1;
        o.half = false;
        if matches!(src, Source::Prim(..)) {
            o.interp = 1;
        }
        out.push((o, src));
    }
    let next_row = |out: &[(SigElement, Source)]| out.iter().filter_map(|(e, _)| e.row).map(|r| r + 1).max().unwrap_or(0);
    let wanted: Vec<&SigElement> = layout
        .outputs
        .iter()
        .filter(|h| matches!(h.kind, 3 | 6 | 7))
        .filter(|h| !out.iter().any(|(e, _)| e.kind == h.kind && e.index == h.index))
        .collect();
    for h in wanted {
        let row = next_row(&out);
        let mut o = h.clone();
        o.row = Some(row);
        o.col = 0;
        o.interp = default_interp(o.kind, o.comp);
        o.usage = (1u8 << o.cols) - 1;
        o.half = false;
        let component = MeshRecordLayout::component(h.row.expect("rows checked"), h.col);
        let plane = layout.plane_of(false, component).expect("a declared output has a plane");
        out.push((o, Source::Vertex(plane, h.cols)));
    }
    if !out.iter().any(|(e, _)| e.kind == 3) {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records: a mesh program without a position" });
    }
    if out.iter().any(|(e, _)| e.row.is_some_and(|r| r >= 32)) {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records: vertex shader outputs past row 32" });
    }
    // A row holds one interpolation mode (DXIL); a flat value makes its row flat.
    let flat: Vec<u32> = out.iter().filter(|(e, _)| e.interp == 1).filter_map(|(e, _)| e.row).collect();
    for (e, _) in &mut out {
        if e.row.is_some_and(|r| flat.contains(&r)) {
            e.interp = 1;
        }
    }
    Ok(out)
}

/// Of an `ISG1` part: each element's name, index and read mask (absolute columns).
fn read_masks(part: &[u8]) -> Vec<(String, u32, u8)> {
    let u32_at = |at: usize| part.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let (Some(count), Some(base)) = (u32_at(0), u32_at(4)) else { return Vec::new() };
    (0..count as usize)
        .filter_map(|i| {
            let at = base as usize + 32 * i;
            let name_at = u32_at(at + 4)? as usize;
            let name = part.get(name_at..)?.split(|&b| b == 0).next()?;
            Some((String::from_utf8_lossy(name).into_owned(), u32_at(at + 8)?, *part.get(at + 25)?))
        })
        .collect()
}

/// The records vertex shader loads only the attribute components the pixel program reads.
/// On by default; `LARP_RECORDS_VS_BY_USE=0` loads every component.
fn vs_by_use() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_RECORDS_VS_BY_USE").map_or(true, |v| v.trim() != "0"))
}

/// For non-indexed triangle-list records only (`LARP_RECORDS_CORNER_WEIGHTS=0`: none). A plain record vertex
/// knows its corner. The rasterizer applies the pixel input's interpolation.
pub fn records_corner_weights(ps: &[u8]) -> bool {
    static ENABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLE.get_or_init(|| std::env::var("LARP_RECORDS_CORNER_WEIGHTS").map_or(true, |v| v.trim() != "0")) {
        return false;
    }
    let Ok(c) = Container::parse(ps) else { return false };
    let Some(part) = c.part(FourCC::ISG1) else { return false };
    let Ok(inputs) = super::signature(part.data) else { return false };
    inputs.iter().any(|e| e.name == super::bary::BARY_NAME)
        && inputs.iter().all(|e| {
            !matches!(e.kind, 4 | 5 | 10)
                && !e.name.starts_with(super::bary::VERTEX_PREFIX)
                && (e.name != super::bary::BARY_NAME
                    || (e.kind == 0 && e.comp == 9 && e.cols == 3 && e.col == 0 && e.row.is_some()))
        })
}

/// The vertex shader (`vs_6_6`) that draws the records of a mesh program with this layout,
/// linked to the translated pixel shader `ps` (its DXIL container), or to none.
pub fn mesh_records_vs(layout: &MeshRecordLayout, ps: Option<&[u8]>) -> Result<HostShader, ShaderError> {
    let ps_inputs = match ps {
        Some(bytes) => {
            let c = Container::parse(bytes)?;
            match c.part(FourCC::ISG1) {
                Some(part) => super::signature(part.data)?,
                None => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    let outputs = outputs(layout, &ps_inputs)?;
    let weights = ps.is_some_and(records_corner_weights);
    // An attribute component the pixel program never reads is written as zero, not loaded.
    let read = match ps {
        Some(bytes) if vs_by_use() => match Container::parse(bytes)?.part(FourCC::ISG1) {
            Some(part) => read_masks(part.data),
            None => Vec::new(),
        },
        _ => Vec::new(),
    };
    let read_of = |e: &SigElement| {
        read.iter()
            .find(|(n, i, _)| e.kind == 0 && n.eq_ignore_ascii_case(&e.name) && *i == e.index)
            .map_or(0xF, |&(_, _, m)| m >> e.col)
    };
    let mut s = Shader::new(false);
    let input = |name: &str, kind: u8, row: u32| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 5,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    };
    s.inputs = vec![input("SV_VertexID", 1, 0), input("SV_InstanceID", 2, 1)];
    s.outputs = outputs.iter().map(|(e, _)| e.clone()).collect();
    let (i32t, f32t, void) = (s.t.i32, s.t.f32, s.t.void);
    let (entry, check, live, culled) = (s.entry, s.m.new_block(), s.m.new_block(), s.m.new_block());
    let records = s.root_uav_handle(SLOT_MESH_RECORDS);
    s.flags |= super::shader::flags::UAVS_EVERY_STAGE;
    let (undef, align) = (s.m.undef(i32t), s.m.i32(4));
    // Loads `mask`'s dwords at byte `at`, as floats.
    let load = |s: &mut Shader, b: usize, at: V, mask: u8| {
        let m = s.m.i8(mask);
        s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[records, at, undef, m, align])
    };
    let word = |s: &mut Shader, b: usize, loaded: V, k: u32| {
        let f = s.m.extract(b, loaded, k);
        s.m.cast(b, Cast::Bitcast, f, i32t)
    };
    let id = |s: &mut Shader, row: u32| {
        let args = [s.m.i32(row), s.m.i32(0), s.m.i8(0), undef];
        s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &args)
    };
    let (vertex, group) = (id(&mut s, 0), id(&mut s, 1));
    let bytes = s.m.i32(layout.record_bytes());
    let record = s.m.bin(entry, Bin::Mul, group, bytes);
    let record = place_added(&mut s, entry, record);
    let at_dword = |s: &mut Shader, b: usize, dword: V| {
        let four = s.m.i32(4);
        let off = s.m.bin(b, Bin::Mul, dword, four);
        s.m.bin(b, Bin::Add, record, off)
    };
    let counts_at = s.m.i32(layout.counts_at());
    let counts_at = at_dword(&mut s, entry, counts_at);
    let counts = load(&mut s, entry, counts_at, 0b11);
    let within = |s: &mut Shader, v: V, most: u32| {
        let most = s.m.i32(most);
        let below = s.m.cmp(entry, pred::IULT, v, most);
        s.m.select(entry, below, v, most)
    };
    let nv = word(&mut s, entry, counts, 0);
    let nv = within(&mut s, nv, layout.max_vertices);
    let np = word(&mut s, entry, counts, 1);
    let np = within(&mut s, np, layout.max_primitives);
    let three = s.m.i32(3);
    let prim = s.m.bin(entry, Bin::UDiv, vertex, three);
    let corner = s.m.bin(entry, Bin::URem, vertex, three);
    let counted = s.m.cmp(entry, pred::IULT, prim, np);
    s.m.terminate(entry, Term::CondBr(counted, check, culled));

    // The primitive's indices: each must name a vertex the program counts.
    let indices_at = s.m.i32(layout.indices_at());
    let at = s.m.bin(check, Bin::Add, indices_at, prim);
    let at = at_dword(&mut s, check, at);
    let loaded = load(&mut s, check, at, 0b1);
    let packed = word(&mut s, check, loaded, 0);
    let mask = s.m.i32((1 << MeshRecordLayout::index_bits()) - 1);
    let mut corners = [packed; 3];
    // A culled primitive (all three 0) has no area: dropped here, before its values are read.
    let none = s.m.i32(0);
    let mut ok = s.m.cmp(check, pred::NE, packed, none);
    for (k, c) in corners.iter_mut().enumerate() {
        let shifted = if k == 0 {
            packed
        } else {
            let by = s.m.i32(MeshRecordLayout::index_bits() * k as u32);
            s.m.bin(check, Bin::LShr, packed, by)
        };
        *c = s.m.bin(check, Bin::And, shifted, mask);
        let inside = s.m.cmp(check, pred::IULT, *c, nv);
        ok = s.m.bin(check, Bin::And, ok, inside);
    }
    s.m.terminate(check, Term::CondBr(ok, live, culled));

    // This corner's vertex, and the primitive's own values.
    let (one, two) = (s.m.i32(1), s.m.i32(2));
    let is1 = s.m.cmp(live, pred::EQ, corner, one);
    let is2 = s.m.cmp(live, pred::EQ, corner, two);
    let v01 = s.m.select(live, is1, corners[1], corners[0]);
    let v = s.m.select(live, is2, corners[2], v01);
    let base = |s: &mut Shader, index: V, primitive: bool| {
        let (first, count) = layout.plane(primitive);
        let first = s.m.i32(first);
        (s.m.bin(live, Bin::Add, first, index), count)
    };
    let vertex_base = base(&mut s, v, false);
    let prim_base = base(&mut s, prim, true);
    let fzero = s.m.f32(0);
    let izero = s.m.i32(0);
    let store = |s: &mut Shader, b: usize, id: usize, col: u8, comp: u8, value: V| {
        let (name, value) = if comp == 9 {
            ("storeOutput.f32", value)
        } else {
            let i = s.m.cast(b, Cast::Bitcast, value, i32t);
            ("storeOutput.i32", i)
        };
        let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), value];
        s.op(b, name, Attr::NoUnwind, void, 5, &args);
    };
    for (id, (e, src)) in outputs.iter().enumerate() {
        if weights && e.name == super::bary::BARY_NAME {
            let fone = s.m.f32(1.0f32.to_bits());
            for col in 0..3u8 {
                let k = s.m.i32(u32::from(col));
                let hit = s.m.cmp(live, pred::EQ, corner, k);
                let weight = s.m.select(live, hit, fone, fzero);
                store(&mut s, live, id, col, e.comp, weight);
            }
            continue;
        }
        let (from, first, cols) = match *src {
            Source::Vertex(first, cols) => (Some(vertex_base), first, cols),
            Source::Prim(first, cols) => (Some(prim_base), first, cols),
            Source::Zero => (None, 0, 0),
        };
        let n = e.cols.min(cols);
        let wanted = read_of(e);
        let loaded: Option<Vec<Option<V>>> = match from {
            Some((item, count)) if n > 0 => Some(
                (0..u32::from(n))
                    .map(|k| {
                        if wanted & (1 << k) == 0 {
                            return None;
                        }
                        let off = s.m.i32((first + k) * count);
                        let dword = s.m.bin(live, Bin::Add, item, off);
                        let at = at_dword(&mut s, live, dword);
                        let l = load(&mut s, live, at, 0b1);
                        Some(s.m.extract(live, l, 0))
                    })
                    .collect(),
            ),
            _ => None,
        };
        for col in 0..e.cols {
            match &loaded {
                Some(l) if col < n && l[usize::from(col)].is_some() => {
                    let f = l[usize::from(col)].expect("loaded");
                    store(&mut s, live, id, col, e.comp, f);
                }
                _ if e.comp == 9 => store(&mut s, live, id, col, 9, fzero),
                _ => {
                    let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), izero];
                    s.op(live, "storeOutput.i32", Attr::NoUnwind, void, 5, &args);
                }
            }
        }
    }
    s.m.terminate(live, Term::Ret);

    // A dropped triangle: NaN at every corner's position, zeros elsewhere.
    let nan = s.m.f32(QNAN);
    for (id, (e, _)) in outputs.iter().enumerate() {
        for col in 0..e.cols {
            if e.comp == 9 {
                let value = if e.kind == 3 { nan } else { fzero };
                store(&mut s, culled, id, col, 9, value);
            } else {
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), izero];
                s.op(culled, "storeOutput.i32", Attr::NoUnwind, void, 5, &args);
            }
        }
    }
    s.m.terminate(culled, Term::Ret);
    let _ = f32t;
    Ok(HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: vec![SLOT_MESH_RECORDS, SLOT_MESH_PLACE],
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
    })
}

/// The vertex shader (`vs_6_6`) of an indexed draw of the records of a mesh program with this
/// layout ([`MeshRecordLayout::indexable`]), linked to the translated pixel shader `ps`: the
/// vertex id is `group * max_vertices + vertex` (the index list the compute program writes,
/// [`SLOT_MESH_INDICES`]), so the card shades each vertex of a group once and reuses it for
/// every primitive that names it, where [`mesh_records_vs`] shades three corners of every
/// primitive the program may declare. A vertex past the group's count gets a NaN position.
/// Refused for a layout with per-primitive outputs, and where the pixel shader reads the
/// primitive's id (here it counts primitives through the whole draw).
pub fn mesh_records_vs_indexed(layout: &MeshRecordLayout, ps: Option<&[u8]>) -> Result<HostShader, ShaderError> {
    if !layout.indexable() {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records: per-primitive outputs, no indexed draw" });
    }
    let ps_inputs = match ps {
        Some(bytes) => {
            let c = Container::parse(bytes)?;
            match c.part(FourCC::ISG1) {
                Some(part) => super::signature(part.data)?,
                None => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    if ps_inputs.iter().any(|e| e.kind == 10) {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records: the pixel shader reads the primitive id, no indexed draw" });
    }
    let outputs = outputs(layout, &ps_inputs)?;
    if outputs.iter().any(|(_, src)| matches!(src, Source::Prim(..))) {
        return Err(ShaderError::Unsupported { offset: 0, what: "mesh records: a per-primitive value, no indexed draw" });
    }
    let mut s = Shader::new(false);
    s.inputs = vec![SigElement {
        name: "SV_VertexID".into(),
        index: 0,
        kind: 1,
        comp: 5,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    }];
    s.outputs = outputs.iter().map(|(e, _)| e.clone()).collect();
    let (i32t, void) = (s.t.i32, s.t.void);
    let (entry, live, culled) = (s.entry, s.m.new_block(), s.m.new_block());
    let records = s.root_uav_handle(SLOT_MESH_RECORDS);
    s.flags |= super::shader::flags::UAVS_EVERY_STAGE;
    let (undef, align) = (s.m.undef(i32t), s.m.i32(4));
    let load = |s: &mut Shader, b: usize, at: V, mask: u8| {
        let m = s.m.i8(mask);
        s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[records, at, undef, m, align])
    };
    let args = [s.m.i32(0), s.m.i32(0), s.m.i8(0), undef];
    let id = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
    let per_group = s.m.i32(layout.max_vertices);
    let group = s.m.bin(entry, Bin::UDiv, id, per_group);
    let first = s.m.bin(entry, Bin::Mul, group, per_group);
    let v = s.m.bin(entry, Bin::Sub, id, first);
    let bytes = s.m.i32(layout.record_bytes());
    let record = s.m.bin(entry, Bin::Mul, group, bytes);
    let record = place_added(&mut s, entry, record);
    let four = s.m.i32(4);
    let counts_at = s.m.i32(layout.counts_at() * 4);
    let counts_at = s.m.bin(entry, Bin::Add, record, counts_at);
    let counts = load(&mut s, entry, counts_at, 0b1);
    let nv = s.m.extract(entry, counts, 0);
    let nv = s.m.cast(entry, Cast::Bitcast, nv, i32t);
    let counted = s.m.cmp(entry, pred::IULT, v, nv);
    let inside = s.m.cmp(entry, pred::IULT, v, per_group);
    let ok = s.m.bin(entry, Bin::And, counted, inside);
    s.m.terminate(entry, Term::CondBr(ok, live, culled));

    // The vertex's values.
    let (first_dword, count) = layout.plane(false);
    let first_dword = s.m.i32(first_dword);
    let vertex_dword = s.m.bin(live, Bin::Add, first_dword, v);
    let fzero = s.m.f32(0);
    let izero = s.m.i32(0);
    let store = |s: &mut Shader, b: usize, id: usize, col: u8, comp: u8, value: V| {
        let (name, value) = if comp == 9 {
            ("storeOutput.f32", value)
        } else {
            let i = s.m.cast(b, Cast::Bitcast, value, i32t);
            ("storeOutput.i32", i)
        };
        let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), value];
        s.op(b, name, Attr::NoUnwind, void, 5, &args);
    };
    for (id, (e, src)) in outputs.iter().enumerate() {
        let (first, cols) = match *src {
            Source::Vertex(first, cols) => (Some(first), cols),
            _ => (None, 0),
        };
        let n = e.cols.min(cols);
        let loaded: Option<Vec<V>> = match first {
            Some(first) if n > 0 => Some(
                (0..u32::from(n))
                    .map(|k| {
                        let plane = s.m.i32((first + k) * count);
                        let dword = s.m.bin(live, Bin::Add, vertex_dword, plane);
                        let off = s.m.bin(live, Bin::Mul, dword, four);
                        let at = s.m.bin(live, Bin::Add, record, off);
                        let l = load(&mut s, live, at, 0b1);
                        s.m.extract(live, l, 0)
                    })
                    .collect(),
            ),
            _ => None,
        };
        for col in 0..e.cols {
            match &loaded {
                Some(l) if col < n => {
                    let f = l[usize::from(col)];
                    store(&mut s, live, id, col, e.comp, f);
                }
                _ if e.comp == 9 => store(&mut s, live, id, col, 9, fzero),
                _ => {
                    let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), izero];
                    s.op(live, "storeOutput.i32", Attr::NoUnwind, void, 5, &args);
                }
            }
        }
    }
    s.m.terminate(live, Term::Ret);

    // A vertex past the group's count: NaN position (no primitive names it but culled ones).
    let nan = s.m.f32(QNAN);
    for (id, (e, _)) in outputs.iter().enumerate() {
        for col in 0..e.cols {
            if e.comp == 9 {
                let value = if e.kind == 3 { nan } else { fzero };
                store(&mut s, culled, id, col, 9, value);
            } else {
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), izero];
                s.op(culled, "storeOutput.i32", Attr::NoUnwind, void, 5, &args);
            }
        }
    }
    s.m.terminate(culled, Term::Ret);
    Ok(HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: vec![SLOT_MESH_RECORDS, SLOT_MESH_PLACE],
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(name: &str, index: u32, kind: u8, comp: u8, row: u32, col: u8, cols: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index,
            kind,
            comp,
            interp: default_interp(kind, comp),
            row: Some(row),
            col,
            cols,
            usage: (1u8 << cols) - 1,
            half: false,
        }
    }

    #[test]
    fn layout_places_counts_indices_primitives_and_vertices() {
        let out = vec![el("SV_Position", 0, 3, 9, 0, 0, 4), el("TEXCOORD", 0, 0, 9, 1, 0, 2)];
        let prims = vec![el("TEXCOORD", 1, 0, 5, 0, 0, 1)];
        let l = MeshRecordLayout::new(&out, &prims, 64, 32).unwrap();
        assert_eq!(l.indices_at(), 4);
        // Six declared vertex components (rows of four and two), one primitive component:
        // no planes for the two undeclared columns of the second row.
        assert_eq!(l.components(), (6, 1));
        assert_eq!(l.plane(true), (4 + 32, 32));
        assert_eq!(l.plane(false), (4 + 32 + 32, 64));
        assert_eq!(l.plane_of(false, 5), Some(5));
        assert_eq!(l.plane_of(false, 6), None);
        assert_eq!(l.record_bytes() % 16, 0);
        assert_eq!(l.record_bytes(), (4 + 32 + 32 * 1 + 64 * 6) * 4);
        assert_eq!(l.corners(), 96);
    }

    #[test]
    fn sparse_and_aliased_components_pack_dense() {
        // A gap row, a two-column row, and a second name for component 0: planes only for
        // the components declared, in component order, the alias sharing component 0's.
        let out = vec![
            el("SV_Position", 0, 3, 9, 0, 0, 4),
            el("TEXCOORD", 0, 0, 9, 2, 1, 2),
            el("TEXCOORD", 1, 0, 9, 0, 0, 1),
        ];
        let l = MeshRecordLayout::new(&out, &[], 128, 128).unwrap();
        assert_eq!(l.components(), (6, 0));
        assert_eq!(l.plane_of(false, 0), Some(0));
        assert_eq!(l.plane_of(false, 9), Some(4));
        assert_eq!(l.plane_of(false, 10), Some(5));
        assert_eq!(l.plane_of(false, 4), None);
        // Header, indices, six vertex planes; four a row would have been twelve planes.
        assert_eq!(l.record_bytes(), (4 + 128 + 128 * 6) * 4);
        // No outputs at all still leaves one vertex plane, as four a row left four dwords.
        let bare = MeshRecordLayout::new(&[], &[], 64, 64).unwrap();
        assert_eq!(bare.components(), (1, 0));
        assert_eq!(bare.record_bytes(), (4 + 64 + 64) * 4);
    }

    #[test]
    fn vertex_shader_takes_the_pixel_shaders_registers() {
        let out = vec![
            el("SV_Position", 0, 3, 9, 0, 0, 4),
            el("TEXCOORD", 0, 0, 9, 1, 0, 4),
            el("SV_ClipDistance", 0, 6, 9, 2, 0, 2),
        ];
        let prims = vec![el("TEXCOORD", 1, 0, 5, 0, 0, 1)];
        let l = MeshRecordLayout::new(&out, &prims, 64, 64).unwrap();
        let ps_in = vec![
            el("TEXCOORD", 0, 0, 9, 0, 0, 4),
            SigElement { interp: 1, ..el("TEXCOORD", 1, 0, 5, 1, 0, 1) },
            SigElement { interp: 1, ..el("TEXCOORD", 2, 0, 9, 1, 1, 2) },
            SigElement { interp: 1, ..el("SV_IsFrontFace", 0, 13, 5, 2, 0, 1) },
        ];
        let o = outputs(&l, &ps_in).unwrap();
        let names: Vec<(&str, u32, Option<u32>, u8)> =
            o.iter().map(|(e, _)| (e.name.as_str(), e.index, e.row, e.col)).collect();
        assert_eq!(
            names,
            [
                ("TEXCOORD", 0, Some(0), 0),
                ("TEXCOORD", 1, Some(1), 0),
                ("TEXCOORD", 2, Some(1), 1),
                ("SV_Position", 0, Some(2), 0),
                ("SV_ClipDistance", 0, Some(3), 0),
            ]
        );
        assert!(matches!(o[1].1, Source::Prim(0, 1)));
        assert!(matches!(o[2].1, Source::Zero));
        assert!(matches!(o[3].1, Source::Vertex(0, 4)));
        assert!(matches!(o[4].1, Source::Vertex(8, 2)));
    }

    #[test]
    fn indexed_vertex_shader_validates_and_refuses_per_primitive_values() {
        let out = vec![el("SV_Position", 0, 3, 9, 0, 0, 4), el("TEXCOORD", 0, 0, 9, 1, 0, 3)];
        let l = MeshRecordLayout::new(&out, &[], 64, 126).unwrap();
        assert!(l.indexable());
        let vs = mesh_records_vs_indexed(&l, None).unwrap();
        assert_eq!(vs.root_uavs, [SLOT_MESH_RECORDS, SLOT_MESH_PLACE]);
        #[cfg(windows)]
        if let Ok(mut v) = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()) {
            let mut copy = vs.dxil.clone();
            v.validate(&mut copy).unwrap();
        }
        let prims = vec![el("TEXCOORD", 1, 0, 5, 0, 0, 1)];
        let with_prims = MeshRecordLayout::new(&out, &prims, 64, 126).unwrap();
        assert!(!with_prims.indexable());
        assert!(mesh_records_vs_indexed(&with_prims, None).is_err());
    }

    #[test]
    fn vertex_shader_validates() {
        let out = vec![el("SV_Position", 0, 3, 9, 0, 0, 4), el("TEXCOORD", 0, 0, 9, 1, 0, 3)];
        let l = MeshRecordLayout::new(&out, &[], 128, 128).unwrap();
        let vs = mesh_records_vs(&l, None).unwrap();
        assert_eq!(vs.root_uavs, [SLOT_MESH_RECORDS, SLOT_MESH_PLACE]);
        #[cfg(windows)]
        if let Ok(mut v) = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()) {
            let mut copy = vs.dxil.clone();
            v.validate(&mut copy).unwrap();
        }
    }
}
