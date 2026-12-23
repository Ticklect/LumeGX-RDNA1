//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).
//!
//! The translator part of the key ([`build`]) is its epoch and revisions
//! where the check tool verified them for this build and this host's
//! settings (`larp_shader::emit::key`, `shader_manifest`), else its
//! sources ([`keyed_by`]); with the revisions some kept translations are
//! made again and compared ([`spot_check`]).
//!
//! Every form of a translation the layer asks for is one [`Form`]: the
//! runtime, the check tool and the spot check make each by [`Form::make`].
//! An entry ([`Entry`]) keeps with the translation the facts of the
//! console program the layer reads ([`Facts`]: a hit decodes nothing) and the digest of its rules by hash. A miss
//! gives its translation at once; the entry is written by the cache's
//! writer thread, and a write that is dropped or fails costs only the entry
//! (`larp_pipeline::Cache::get_or_insert_with`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::key::Manifest;
use larp_shader::emit::{HostShader, MeshRecordLayout, StaticSampler, UserData};
use larp_shader::native::StageIo;
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, NativeProgram, ResourceType, RootType, ShaderError, UsedResource};

static CACHE: OnceLock<Cache> = OnceLock::new();
/// The cache's folder: where the stale mark goes ([`stale_mark`]).
static DIR: OnceLock<PathBuf> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
/// Where the pixel programs device removals were seen at are kept, beside the translations
/// (`larp_shader::emit::set_learned_no_live_quads`): one 16-digit hash a line.
const LEARNED_FILE: &str = "no-live-quads-learned.txt";
static LEARNED_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn use_shader_cache(dir: PathBuf) {
    let learned_path = dir.join(LEARNED_FILE);
    let learned: Vec<u64> = std::fs::read_to_string(&learned_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| u64::from_str_radix(l.trim(), 16).ok().filter(|_| l.trim().len() == 16))
        .collect();
    if !learned.is_empty() {
        tracing::info!(
            programs = %learned.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","),
            "shader translation: pixel programs an earlier run removed the device at leave at the kill (AMD, {LEARNED_FILE})"
        );
    }
    larp_shader::emit::set_learned_no_live_quads(learned);
    let _ = LEARNED_PATH.set(learned_path);
    match Cache::open(dir.clone()) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
            let _ = DIR.set(dir);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// The translation settings this host runs with, as both keys take them
/// ([`build`]): the package version, the loop limit, the view heap's null
/// slot and the end of the title's slots there (the caller probes them
/// first), the wave forms, the BVH fences, the heap index forms, the
/// programs marked non-uniform, every `LARP_` switch a translation reads
/// (`larp_shader::SWITCHES`) and the clean-up passes.
fn host_values(hash: &mut blake3::Hasher) {
    hash.update(env!("CARGO_PKG_VERSION").as_bytes());
    hash.update(&larp_shader::emit::loop_limit().to_le_bytes());
    // So are the view heap's null slot (it differs by host GPU) and the
    // null slot that ends the title's slots there (it follows from the
    // host's own regions, `descriptor/host.rs`): a translation cached
    // with another clamp must not be served.
    hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
    // And whether the host runs waves of 32 (wave64 programs are made
    // for them then), and whether AMD BVH atomic fences are active.
    hash.update(&[
        u8::from(larp_shader::emit::host_uses_wave32()),
        u8::from(larp_shader::emit::bvh_fences_enabled()),
        u8::from(larp_shader::emit::heap_first_lane()),
        // (pixel programs read inputs of ours where the host has no barycentrics)
        u8::from(larp_shader::emit::host_barycentrics()),
        // (structure walks stay walks where the host has no ray queries)
        u8::from(larp_shader::emit::host_ray_queries()),
    ]);
    // And the widest waves the host runs: a host of 64-lane waves retries
    // with the 32-lane forms what does not translate for 64.
    hash.update(&larp_shader::emit::host_max_wave().to_le_bytes());
    // And the programs whose heap indices are marked non-uniform: their default list
    // depends on the host (RDNA 2), not only on LARP_HEAP_NONUNIFORM.
    for program in larp_shader::emit::heap_nonuniform_programs() {
        hash.update(&program.to_le_bytes());
    }
    // So are the switches a translation reads: without them here a
    // run with a translator switch set is served the translations an
    // earlier run of the same executable cached with the switch unset.
    hash_switches(hash, |name| std::env::var_os(name));
    // And which clean-up passes ran over the translated code.
    // And `LARP_NO_LIVE_QUADS` as it comes out on this host, an AMD card's default included
    // (the host device is made by now): nothing when it takes no program, so the keys of
    // other hosts stay as they were. The learned list is keyed per program (`key_of`).
    if let Some(value) = larp_shader::emit::no_live_quads_key() {
        hash.update(b"LARP_NO_LIVE_QUADS=");
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
    if larp_shader::emit::host_native_float() {
        hash.update(b"LARP_AMD_NATIVE_FLOAT=1");
    }
    if larp_shader::emit::host_native_half() {
        hash.update(b"LARP_NATIVE_HALF=1");
    }
    for rtz in [false, true] {
        let how = larp_shader::emit::host_half_convert(rtz);
        if how != larp_shader::emit::half_check::CardHalf::Off {
            hash.update(format!("LARP_HALF_CONVERT {rtz} {how:?}").as_bytes());
        }
    }
    hash.update(&[
        u8::from(larp_shader::emit::shift_sign_test()),
        u8::from(larp_shader::emit::raw_unclamped()),
        u8::from(larp_shader::emit::load_x4()),
    ]);
    if larp_shader::emit::legacy_mul_plain() {
        hash.update(b"LARP_LEGACY_MUL_PLAIN=1");
    }
    if larp_shader::emit::packed_record_exports() {
        hash.update(b"LARP_RDNA1_PACKED_EXPORT=1");
    }
    if larp_shader::emit::trim_guards() {
        hash.update(b"LARP_TRIM_GUARDS=1");
    }
    if larp_shader::emit::same_loads() {
        hash.update(b"LARP_SAME_LOADS=1");
    }
    // Branches on a negation made branches on the condition: nothing where it is off (the
    // switch at 0, or a host other than AMD), so those keys stay as they were.
    if larp_shader::emit::amd_branches() {
        hash.update(b"LARP_AMD_BRANCHES=1");
    }
    if let Some(value) = larp_shader::emit::structured_exits_key() {
        hash.update(b"LARP_STRUCTURED_EXITS=");
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    // And what the host's generation decides beside the switches: descriptors joined per lane
    // (AMD after RDNA 1) and pixel programs' non-uniform indices read as one value (RDNA 1), and
    // whether mesh programs run as records (no mesh shaders): the forms a host asks for
    // ([`Form::asked`]), which the check tool's profiles verify.
    hash.update(&[
        u8::from(larp_shader::emit::amd_split_joins()),
        u8::from(larp_shader::emit::ps_nonuniform_first_lane()),
        u8::from(crate::pipeline::mesh_records_on()),
    ]);
}

/// Every switch in [`larp_shader::SWITCHES`] with the value `get` gives
/// it, into `hash`: toggling any one of them (unset against set, or one
/// value against another) changes the digest, so a run with a switch the
/// other way never reuses the translations cached without it. Adding a
/// name to the list changes every digest once, which is the one-time
/// retranslation that completes the key.
fn hash_switches(hash: &mut blake3::Hasher, get: impl Fn(&str) -> Option<std::ffi::OsString>) {
    for name in larp_shader::SWITCHES {
        hash.update(name.as_bytes());
        hash.update(b"=");
        if let Some(value) = get(name) {
            hash.update(value.as_encoded_bytes());
        }
        hash.update(&[0]);
    }
}

/// The digest (hex) of this host's translation settings ([`host_values`]):
/// a profile of the check tool with the same verified the translator's
/// epoch and revisions for them (`larp_shader::emit::key`).
pub(crate) fn host_signature() -> String {
    let mut hash = blake3::Hasher::new();
    host_values(&mut hash);
    hash.finalize().to_hex().to_string()
}

/// What the key stands for the translator's code by ([`build`]).
#[derive(Debug, PartialEq, Eq)]
enum Keyed {
    /// The epoch and the revisions in effect (`larp_shader::emit::key`),
    /// verified by the check tool for the profile named.
    Revisions { profile: String },
    /// The translator's sources and this file's code, and why not by the
    /// revisions.
    Sources { why: &'static str },
}

/// Whether the key may stand for the translator's code by its epoch and
/// revisions: only where the manifest `m` is for these very sources
/// (`sources`, `cache_source`), names this host's settings (`signature`)
/// among its profiles with this build's `revisions` there, and no kept
/// translation was found to differ from this translator's (`stale`).
/// Anywhere else by the sources, as before the manifest: a change the check
/// tool did not verify translates everything again, never serves an old
/// translation.
fn keyed_by(m: &Manifest, sources: &str, cache_source: &str, signature: &str, revisions: &str, stale: bool) -> Keyed {
    if m.sources != sources {
        return Keyed::Sources { why: "the manifest is for other sources (the check tool did not verify this build)" };
    }
    if m.cache_source != cache_source {
        return Keyed::Sources { why: "the manifest is for another shader_cache.rs (the entries' encoding)" };
    }
    let Some(profile) = m.profiles.iter().find(|p| p.signature == signature) else {
        return Keyed::Sources { why: "this host's translation settings are none of the manifest's profiles" };
    };
    if profile.revisions != revisions {
        return Keyed::Sources { why: "the manifest's revisions for these settings are not this build's" };
    }
    if stale {
        return Keyed::Sources { why: "a kept translation differed from this translator's (the stale mark in the cache)" };
    }
    Keyed::Revisions { profile: profile.name.clone() }
}

/// Whether the key stands for the translator's code by its revisions
/// ([`build`]): kept translations are then checked now and then
/// ([`spot_check`]).
static BY_REVISIONS: AtomicBool = AtomicBool::new(false);

/// The mark a kept translation that differed from this translator's
/// leaves for the key by revisions `key` ([`spot_check`]): with it the next
/// start keys on the sources ([`keyed_by`]).
fn stale_mark(key: &[u8; 32]) -> Option<PathBuf> {
    let hex = blake3::Hash::from_bytes(*key).to_hex();
    Some(DIR.get()?.join(format!("stale-translations-{}.txt", &hex[..16])))
}

/// The key by revisions ([`build`]), for the stale mark.
static REVISIONS_KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// What identifies this translator: the translation settings it runs with
/// ([`host_values`]) and either its epoch and revisions, verified by the
/// check tool for these settings, or its sources (`larp_shader::SOURCES`,
/// their code without comments, doc comments and tests: the rules by hash
/// are not among them, each program's key takes its own, [`key_of`]) with
/// this file's code likewise (the entries' encoding,
/// `LARP_SHADER_CACHE_SOURCE` from `build.rs`): [`keyed_by`].
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        crate::descriptor::host::probe_view_limit();
        let revisions = larp_shader::emit::key::revisions_digest();
        let by_revisions = {
            let mut hash = blake3::Hasher::new();
            hash.update(b"translator by revisions\0");
            hash.update(revisions.as_bytes());
            host_values(&mut hash);
            *hash.finalize().as_bytes()
        };
        let by_sources = {
            let mut hash = blake3::Hasher::new();
            hash.update(b"translator by sources\0");
            for source in [larp_shader::SOURCES, env!("LARP_SHADER_CACHE_SOURCE")] {
                hash.update(&(source.len() as u64).to_le_bytes());
                hash.update(source.as_bytes());
            }
            host_values(&mut hash);
            *hash.finalize().as_bytes()
        };
        let _ = REVISIONS_KEY.set(by_revisions);
        let signature = host_signature();
        tracing::info!(
            signature = &signature[..16],
            amd = larp_shader::emit::host_is_amd_now(),
            max_wave = larp_shader::emit::host_max_wave(),
            native_half = larp_shader::emit::host_native_half(),
            half_convert = ?[false, true].map(larp_shader::emit::host_half_convert),
            barycentrics = larp_shader::emit::host_barycentrics(),
            ray_queries = larp_shader::emit::host_ray_queries(),
            heap_first_lane = larp_shader::emit::heap_first_lane(),
            split_joins = larp_shader::emit::amd_split_joins(),
            ps_nonuniform_first_lane = larp_shader::emit::ps_nonuniform_first_lane(),
            mesh_records = crate::pipeline::mesh_records_on(),
            amd_branches = larp_shader::emit::amd_branches(),
            "shader cache: this host's translation settings (a profile of the check tool with this signature verifies \
             them)"
        );
        let stale = stale_mark(&by_revisions).is_some_and(|p| p.exists());
        let keyed = keyed_by(
            larp_shader::emit::key::manifest(),
            larp_shader::SOURCES,
            env!("LARP_SHADER_CACHE_SOURCE"),
            &signature,
            &revisions,
            stale,
        );
        match keyed {
            Keyed::Revisions { profile } => {
                BY_REVISIONS.store(true, Ordering::Relaxed);
                tracing::info!(
                    profile,
                    epoch = larp_shader::emit::key::EPOCH,
                    revisions = ?larp_shader::emit::key::active(),
                    "shader cache: keyed by the translator's epoch and revisions, which the check tool verified for \
                     these settings: a change to its code translates again only where it changes what is made"
                );
                by_revisions
            }
            Keyed::Sources { why } => {
                tracing::info!(
                    why,
                    "shader cache: keyed by the translator's sources: a change to its code translates every shader again"
                );
                by_sources
            }
        }
    })
}

/// Adds the pixel programs of the commands lists stopped at in a device removal
/// (`host::in_flight`) to the learned list, for the next start; says which are new. Only
/// on AMD, where the safer form is what helps (0x887A0006 on entering the world).
pub(crate) fn learn_from_removal(programs: &[u64]) {
    if programs.is_empty() || !larp_shader::emit::host_is_amd_now() {
        return;
    }
    let Some(path) = LEARNED_PATH.get() else { return };
    let known: Vec<u64> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| u64::from_str_radix(l.trim(), 16).ok())
        .collect();
    // (each list stopped at the same draw names its program: once each)
    let mut new: Vec<u64> = Vec::new();
    for &h in programs {
        if !known.contains(&h) && !new.contains(&h) {
            new.push(h);
        }
    }
    if new.is_empty() {
        return;
    }
    let text: String = new.iter().map(|h| format!("{h:016x}
")).collect();
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
    let names = new.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(",");
    match written {
        Ok(()) => tracing::error!(
            programs = %names,
            "device removal: the pixel programs of the stopped commands are noted; the next start translates them in the safer form ({LEARNED_FILE})"
        ),
        Err(e) => tracing::warn!(programs = %names, "device removal: the pixel programs could not be noted: {e}"),
    }
}



/// The forms of a container's translation the layer asks for: the three the cache keeps, each
/// an entry of its own beside the others, and the vertex shaders of mesh records, which are
/// made from a kept form's layout and the pixel stage's code and are not kept. The runtime
/// ([`translation`], `pipeline::host`), the check tool (`shader_manifest`) and the spot check
/// ([`spot_check`]) make each by [`Form::make`] alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Form {
    /// `larp_shader::emit::translate`: a program as the console runs it.
    Ordinary,
    /// `larp_shader::emit::translate_quad_masked`: a pixel program's variant for draws with a
    /// quad sample mask.
    QuadMasked,
    /// `larp_shader::emit::translate_mesh_records`: a mesh program as the compute program that
    /// writes its records, on a host without mesh shaders.
    MeshRecords,
    /// `larp_shader::emit::mesh_records_vs`: the vertex shader that draws the records.
    RecordsVs,
    /// `larp_shader::emit::mesh_records_vs_indexed`: the same, drawn by the records' index list.
    RecordsVsIndexed,
}

impl Form {
    #[cfg(test)]
    pub(crate) const ALL: [Form; 5] =
        [Form::Ordinary, Form::QuadMasked, Form::MeshRecords, Form::RecordsVs, Form::RecordsVsIndexed];

    /// The entry's name (the converter's id, part of its key), or the form's for one not kept.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Form::Ordinary => "shader.dxil",
            Form::QuadMasked => "shader-quad-mask.dxil",
            Form::MeshRecords => "shader-mesh-records.dxil",
            Form::RecordsVs => "records-vs",
            Form::RecordsVsIndexed => "records-vs-indexed",
        }
    }

    /// Whether the cache keeps it.
    pub(crate) fn kept(self) -> bool {
        matches!(self, Form::Ordinary | Form::QuadMasked | Form::MeshRecords)
    }

    /// The kept form the layer asks for: a quad mask variant (`quad`), the records of a mesh
    /// program on a host that runs them (`records_mesh`), else the program as it is.
    pub(crate) fn kept_for(quad: bool, records_mesh: bool) -> Form {
        if quad {
            Form::QuadMasked
        } else if records_mesh {
            Form::MeshRecords
        } else {
            Form::Ordinary
        }
    }

    /// Every form a host asks for of a program whose translated program is of `stage`, with
    /// mesh programs run as records there or not (`records`): a pixel program's and its
    /// variant, a mesh program's records and their vertex shaders, any other's as it is.
    #[cfg(test)]
    pub(crate) fn asked(stage: Option<HwStage>, records: bool) -> &'static [Form] {
        match stage {
            Some(HwStage::Ps) => &[Form::Ordinary, Form::QuadMasked],
            Some(HwStage::Ms) if records => &[Form::MeshRecords, Form::RecordsVs, Form::RecordsVsIndexed],
            _ => &[Form::Ordinary],
        }
    }

    /// This form of `container`. The records' vertex shaders are made here without a pixel
    /// stage (the check tool's fixture); a pipeline makes them with its own ([`records_vs`]).
    pub(crate) fn make(self, container: &[u8]) -> Result<HostShader, ShaderError> {
        match self {
            Form::Ordinary => larp_shader::emit::translate(container),
            Form::QuadMasked => larp_shader::emit::translate_quad_masked(container),
            Form::MeshRecords => larp_shader::emit::translate_mesh_records(container),
            Form::RecordsVs | Form::RecordsVsIndexed => {
                let layout = larp_shader::emit::mesh_record_layout(container)?;
                records_vs(&layout, None, self)
            }
        }
    }
}

/// The vertex shader `form` ([`Form::RecordsVs`] or [`Form::RecordsVsIndexed`]) that draws a
/// mesh program's records of `layout` for the pixel stage whose translation is `ps` (none: a
/// pipeline without one).
pub(crate) fn records_vs(layout: &MeshRecordLayout, ps: Option<&[u8]>, form: Form) -> Result<HostShader, ShaderError> {
    match form {
        Form::RecordsVsIndexed => larp_shader::emit::mesh_records_vs_indexed(layout, ps),
        Form::RecordsVs => larp_shader::emit::mesh_records_vs(layout, ps),
        _ => Err(ShaderError::Unsupported { offset: 0, what: "a records vertex shader of a form that is none" }),
    }
}

/// What the layer reads of a container's console programs beside its translation, kept with
/// it so that a hit decodes nothing. An entry that is missing, damaged or of another encoding is
/// made again, facts and all ([`usable`]); the spot check compares kept facts too ([`spot_check`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// The stage of the program the translation is made from (its vertex, pixel, compute or
    /// mesh program); none without one.
    pub(crate) stage: Option<HwStage>,
    /// Whether the container has a mesh program: run as records where the host has no mesh
    /// shaders.
    pub(crate) mesh: bool,
    /// The console resources that program's code reads.
    pub(crate) used: Vec<UsedResource>,
    /// Whether the code can store to buffer memory ([`stores`]); true when it is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access ([`stores_images`]).
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console.
    pub(crate) threads: Option<[u32; 3]>,
    /// The length and key of the translated program's code (`larp_shader::emit::code_identity`),
    /// which its rules by hash of code are found by.
    pub(crate) code: Option<(usize, u64)>,
}

impl Facts {
    /// The facts of a container whose console programs are `programs`.
    pub(crate) fn of(programs: &[NativeProgram]) -> Facts {
        let translated =
            programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs));
        Facts {
            stage: translated.map(|p| p.stage),
            mesh: programs.iter().any(|p| p.stage == HwStage::Ms),
            used: translated.map(|p| p.used.clone()).unwrap_or_default(),
            stores: programs.is_empty() || programs.iter().any(stores),
            stores_by_address: programs.is_empty() || programs.iter().any(stores_by_address),
            stores_images: programs.is_empty() || programs.iter().any(stores_images),
            threads: programs.iter().find_map(|p| match &p.io {
                StageIo::Cs(cs) => Some(cs.threads),
                _ => None,
            }),
            code: translated.map(|p| (p.code.len(), larp_shader::emit::code_key(&p.code))),
        }
    }
}

/// The console programs of a container (none for the PC layout or without a `DXIL` part).
pub(crate) fn native_programs(container: &[u8]) -> Result<Vec<NativeProgram>, String> {
    use larp_shader::{Container, FourCC};
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string()),
        None => Ok(Vec::new()),
    }
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
fn stores(program: &NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to a texture through unordered
/// access: an image store or atomic, or code that does not decode. With
/// [`stores`] these are all of a program's unordered-access writes.
fn stores_images(program: &NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Mimg) && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
    })
}

/// Whether a console program can store through a raw address (title
/// memory by address, `memory.rs`): a flat, global or scalar-memory store
/// or atomic, or code that is not all known. A program that reads by
/// address and stores only through its views writes no copy of title
/// memory by address.
fn stores_by_address(program: &NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
            }
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Why a form was not made, as [`ShaderError`] says it: its kind ([`Refusal::class`]) and its
/// words. Every kind is the translator's verdict on the container, the same at every attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) class: u32,
    pub(crate) message: String,
}

impl Refusal {
    fn of(e: &ShaderError) -> Refusal {
        let class = match e {
            ShaderError::NotDxbc => 0,
            ShaderError::Malformed(_) => 1,
            ShaderError::Isa { .. } => 2,
            ShaderError::Unsupported { .. } => 3,
        };
        Refusal { class, message: e.to_string() }
    }
}

/// One kept form: the facts of its container's programs, the digest of the rules by hash that
/// apply to it (`larp_shader::emit::rules_for`), and the translation or why there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) facts: Facts,
    pub(crate) rules: [u8; 32],
    pub(crate) made: Result<HostShader, Refusal>,
}

/// The entry of `form` of `container`, made now: what a miss keeps, what the check tool
/// hashes and what the spot check compares. `known`: the container's facts, when the caller
/// has them already.
pub(crate) fn make_entry(form: Form, container: &[u8], known: Option<Facts>) -> Result<Entry, String> {
    let facts = match known {
        Some(facts) => facts,
        None => Facts::of(&native_programs(container)?),
    };
    let rules = larp_shader::emit::rules_for_code(container, facts.code);
    let made = form.make(container).map_err(|e| Refusal::of(&e));
    Ok(Entry { facts, rules, made })
}

/// Kept translations checked against this translator in a run ([`spot_check`]).
const SPOT_CHECKS: u64 = 16;

/// Whether the cache's `hit`-th hit (from 1) is one to check: the 10th,
/// then every 1,000th, up to [`SPOT_CHECKS`].
fn spot_check_due(hit: u64) -> bool {
    hit >= 10 && (hit - 10) % 1000 == 0 && (hit - 10) / 1000 < SPOT_CHECKS
}

/// A kept entry to check: its form, its container, and the entry as it was read.
struct SpotCheck {
    form: Form,
    container: Vec<u8>,
    kept: Entry,
}

/// Whether the kept entry of `form` of `container` is what `make` makes of it now: the
/// entry's facts, rules and translation, compared as the cache keeps them.
fn kept_holds(form: Form, container: &[u8], kept: &Entry, make: impl Fn(Form, &[u8]) -> Result<Entry, String>) -> bool {
    make(form, container).is_ok_and(|made| encode_entry(&made) == encode_entry(kept))
}

/// With the key by revisions ([`build`]), now and then a kept entry
/// ([`spot_check_due`]) is made again on a thread of its own at the lowest
/// priority, by its own form, and compared with what was read. One that
/// differs means the check tool's verification missed what this host makes:
/// a warning, and the stale mark ([`stale_mark`]), with which the next start
/// keys on the sources and translates every shader again. The run goes on
/// with what it has (an old translation was served already).
fn spot_check(form: Form, container: &[u8], kept: &Entry) {
    static QUEUE: Mutex<Option<std::sync::mpsc::Sender<SpotCheck>>> = Mutex::new(None);
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if queue.is_none() {
        let (send, receive) = std::sync::mpsc::channel::<SpotCheck>();
        let spawned = std::thread::Builder::new().name("larp-shader-check".into()).spawn(move || {
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            }
            let [mut checked, mut differing] = [0u64; 2];
            for job in receive {
                checked += 1;
                if !kept_holds(job.form, &job.container, &job.kept, |form, c| make_entry(form, c, None)) {
                    differing += 1;
                    let program = blake3::hash(&job.container).to_hex();
                    tracing::warn!(
                        program = &program[..16],
                        entry = job.form.id(),
                        "shader cache: a kept translation differs from this translator's; the next start keys on the \
                         sources and translates every shader again"
                    );
                    if let Some(mark) = REVISIONS_KEY.get().and_then(stale_mark) {
                        let _ = std::fs::write(&mark, format!("program {} entry {}\n", &program[..16], job.form.id()));
                    }
                }
                if checked == SPOT_CHECKS {
                    tracing::info!(checked, differing, "shader cache: kept translations checked against this translator");
                }
            }
        });
        match spawned {
            Ok(_) => *queue = Some(send),
            Err(e) => {
                tracing::warn!(error = %e, "shader cache: no thread to check kept translations");
                return;
            }
        }
    }
    if let Some(send) = queue.as_ref() {
        let _ = send.send(SpotCheck { form, container: container.to_vec(), kept: kept.clone() });
    }
}

/// Waits up to `timeout` for the entries handed to the cache's writer to be written, and says
/// so (`why`: what came to an end). At the end of the pipeline hold (on a thread of its own,
/// [`drain_soon`]) and when the process ends by its normal path (`pipeline::save_pipeline_cache`):
/// a start ended by force after either has lost only what was made later.
pub(crate) fn drain(why: &'static str, timeout: std::time::Duration) {
    let Some(cache) = CACHE.get() else { return };
    let began = std::time::Instant::now();
    let done = cache.flush(timeout);
    let s = cache.stats();
    tracing::info!(
        why,
        done,
        waited_ms = began.elapsed().as_millis() as u64,
        written = s.written,
        still_waiting = cache.waiting(),
        not_written_queue_full = s.dropped,
        not_written_failed = s.failed,
        "shader cache: the writer drained"
    );
}

/// [`drain`] on a thread of its own, with 10 s at most: the caller goes on at once.
pub(crate) fn drain_soon(why: &'static str) {
    if CACHE.get().is_none() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("larp-shader-cache-drain".into())
        .spawn(move || drain(why, std::time::Duration::from_secs(10)));
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "shader cache: no thread to drain the writer");
    }
}

/// The cache's summary since the start, in the log (at each "host pipelines: all made").
pub(crate) fn say_summary() {
    let Some(cache) = CACHE.get() else { return };
    let s = cache.stats();
    tracing::info!(
        hits = HITS.load(Ordering::Relaxed),
        translated = MISSES.load(Ordering::Relaxed),
        written = s.written,
        not_written_queue_full = s.dropped,
        not_written_failed = s.failed,
        torn_entries_replaced = s.corrupt,
        "shader cache: since the start"
    );
}

/// The entry in `bytes` if a hit on `container` may be served from it: whole and of this
/// encoding ([`decode_entry`]), with a translation (a refusal is made again at every start),
/// and with the rules that apply now (a rule of the program's code added, edited or removed
/// makes it again). Its facts are the hit's.
fn usable(bytes: &[u8], container: &[u8]) -> Option<Entry> {
    decode_entry(bytes)
        .filter(|e| e.made.is_ok() && e.rules == larp_shader::emit::rules_for_code(container, e.facts.code))
}

/// The kept form `form` of a console shader container, from the cache when there is one, and
/// the facts of its console programs (the entry's on a hit, decoded on a miss). A miss gives what it made
/// at once and leaves the entry to the cache's writer: a write that fails loses the entry,
/// not the translation.
pub(crate) fn translation(form: Form, container: &[u8]) -> Result<(HostShader, Facts), String> {
    debug_assert!(form.kept(), "{form:?} is not kept");
    let Some(cache) = CACHE.get() else {
        MISSES.fetch_add(1, Ordering::Relaxed);
        let entry = make_entry(form, container, None)?;
        return entry.made.map(|shader| (shader, entry.facts)).map_err(|r| r.message);
    };
    let key = key_of(
        form,
        build(),
        larp_shader::emit::host_uses_wave32(),
        larp_shader::emit::differs_by_diagnostics(container),
        &larp_shader::emit::rules_for_code(container, None),
        larp_shader::emit::learned_takes(container),
        container,
    );
    let got = cache.get_or_insert_with(
        &key,
        |bytes| usable(bytes, container),
        || {
            let entry = make_entry(form, container, None).map_err(anyhow::Error::msg)?;
            if let Err(refusal) = &entry.made {
                anyhow::bail!("{}", refusal.message);
            }
            let bytes = {
                let _zone = larp_tracy::zone!("shader cache: encode");
                encode_entry(&entry)
            };
            Ok((entry, bytes))
        },
    );
    let (entry, hit) = match got {
        Ok(got) => got,
        Err(e) => {
            MISSES.fetch_add(1, Ordering::Relaxed);
            return Err(format!("{e:#}"));
        }
    };
    let count = if hit { &HITS } else { &MISSES }.fetch_add(1, Ordering::Relaxed) + 1;
    if hit && BY_REVISIONS.load(Ordering::Relaxed) && spot_check_due(count) {
        spot_check(form, container, &entry);
    }
    entry.made.map(|shader| (shader, entry.facts)).map_err(|r| r.message)
}

/// The entries' converter: only its name and version, part of each key ([`key_of`]).
struct EntryKey {
    id: &'static str,
}

impl Converter for EntryKey {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        // Version 2 kept the translation alone (VSH1); 3 keeps the entry (VSH2).
        3
    }
    fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
        unreachable!("the shader cache makes its entries itself (`translation`)")
    }
}

/// The key of a kept form: its name, the build ([`build`]), the host's wave mode, the
/// diagnostics mark, the digest of the rules by hash found by the container's hashes alone
/// (`rules_for_code` without the code: those of the code are checked against the entry's on a
/// hit), whether the learned list takes the program, and the container. `diagnostics`:
/// whether this build's translation of the container is one a build without the diagnostics
/// feature does not make (`larp_shader::emit::differs_by_diagnostics`); only those entries are
/// kept apart.
fn key_of(
    form: Form,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    learned: bool,
    container: &[u8],
) -> CacheKey {
    CacheKey::from_parts(
        &EntryKey { id: form.id() },
        &[build, &[u8::from(wave32)], &[u8::from(diagnostics)], rules, &[u8::from(learned)], container],
    )
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];
const NO_STAGE: u32 = u32::MAX;

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

fn resource_code(k: ResourceType) -> u32 {
    match k {
        ResourceType::Srv => 0,
        ResourceType::Sampler => 1,
        ResourceType::Cbv => 2,
        ResourceType::Uav => 3,
        ResourceType::Other(x) => 4 + u32::from(x),
    }
}

fn resource_type(code: u32) -> Option<ResourceType> {
    Some(match code {
        0 => ResourceType::Srv,
        1 => ResourceType::Sampler,
        2 => ResourceType::Cbv,
        3 => ResourceType::Uav,
        x => ResourceType::Other(u8::try_from(x - 4).ok()?),
    })
}

fn word(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_le_bytes());
}

/// An entry as the cache keeps it: [`MAGIC`], the facts, the rules' digest, then the
/// translation (0) or the refusal (1). Little-endian words and length-prefixed lists.
pub(crate) fn encode_entry(e: &Entry) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let f = &e.facts;
    word(&mut out, f.stage.and_then(|s| STAGES.iter().position(|&x| x == s)).map_or(NO_STAGE, |i| i as u32));
    let flags = [f.mesh, f.stores, f.stores_by_address, f.stores_images, f.threads.is_some(), f.code.is_some()]
        .iter()
        .enumerate()
        .fold(0u32, |acc, (i, &on)| acc | u32::from(on) << i);
    word(&mut out, flags);
    for v in f.threads.unwrap_or_default() {
        word(&mut out, v);
    }
    let (len, key) = f.code.unwrap_or_default();
    out.extend((len as u64).to_le_bytes());
    out.extend(key.to_le_bytes());
    word(&mut out, f.used.len() as u32);
    for u in &f.used {
        for v in [
            resource_code(u.kind),
            root_code(u.root),
            u.table_offset_dwords,
            u.lower_bound,
            u.stride,
            u32::from(u.dwords),
            u32::from(u.user_data),
            u32::from(u.slot),
        ] {
            word(&mut out, v);
        }
    }
    out.extend(e.rules);
    match &e.made {
        Ok(s) => {
            word(&mut out, 0);
            encode_shader(&mut out, s);
        }
        Err(r) => {
            word(&mut out, 1);
            word(&mut out, r.class);
            word(&mut out, r.message.len() as u32);
            out.extend(r.message.as_bytes());
        }
    }
    out
}

/// The translation alone, for the check tool's fixtures of the forms not kept.
#[cfg(test)]
pub(crate) fn encode_translation(s: &HostShader) -> Vec<u8> {
    let mut out = Vec::new();
    encode_shader(&mut out, s);
    out
}

fn encode_shader(out: &mut Vec<u8>, s: &HostShader) {
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(out, stage);
    word(out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(out, v);
        }
    }
    word(out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(out, v);
        }
    }
    word(out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(out, slots.len() as u32);
        out.extend(slots);
    }
    word(out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(out, value);
        }
    }
    word(out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(out, u32::from(slot));
        word(out, dword);
    }
    word(out, s.half_accesses);
    for n in s.lds_meetings {
        word(out, n);
    }
    word(out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(out, value);
        }
    }
    word(out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(out, u32::from(slot));
        word(out, entry);
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn list(&mut self) -> Option<Vec<u8>> {
        let n = self.word()? as usize;
        Some(self.take(n)?.to_vec())
    }
    fn byte(&mut self) -> Option<u8> {
        u8::try_from(self.word()?).ok()
    }
}

/// [`encode_entry`] read back; none for bytes that are not a whole entry of this encoding.
pub(crate) fn decode_entry(bytes: &[u8]) -> Option<Entry> {
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = match r.word()? {
        NO_STAGE => None,
        i => Some(*STAGES.get(i as usize)?),
    };
    let flags = r.word()?;
    if flags >> 6 != 0 {
        return None;
    }
    let on = |bit: u32| flags & 1 << bit != 0;
    let threads = [r.word()?, r.word()?, r.word()?];
    let len = usize::try_from(r.u64()?).ok()?;
    let key = r.u64()?;
    let n = r.word()? as usize;
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        used.push(UsedResource {
            kind: resource_type(r.word()?)?,
            root: root_type(r.word()?),
            table_offset_dwords: r.word()?,
            lower_bound: r.word()?,
            stride: r.word()?,
            dwords: r.byte()?,
            user_data: r.byte()?,
            slot: r.byte()?,
        });
    }
    let facts = Facts {
        stage,
        mesh: on(0),
        used,
        stores: on(1),
        stores_by_address: on(2),
        stores_images: on(3),
        threads: on(4).then_some(threads),
        code: on(5).then_some((len, key)),
    };
    let rules: [u8; 32] = r.take(32)?.try_into().ok()?;
    let made = match r.word()? {
        0 => Ok(decode_shader(&mut r)?),
        1 => {
            let class = r.word()?;
            let message = String::from_utf8(r.list()?).ok()?;
            Err(Refusal { class, message })
        }
        _ => return None,
    };
    r.0.is_empty().then_some(Entry { facts, rules, made })
}

fn decode_shader(r: &mut Reader) -> Option<HostShader> {
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    Some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_shader::emit::key::Profile;

    fn manifest() -> Manifest {
        Manifest {
            sources: "src".into(),
            cache_source: "cache".into(),
            corpus: "corpus 1".into(),
            profiles: vec![Profile {
                name: "amd-wave64".into(),
                signature: "sig".into(),
                revisions: "rev".into(),
                outputs: "out".into(),
            }],
        }
    }

    #[test]
    fn keyed_by_revisions_only_where_the_manifest_verified_these_sources_and_settings() {
        let m = manifest();
        assert_eq!(keyed_by(&m, "src", "cache", "sig", "rev", false), Keyed::Revisions { profile: "amd-wave64".into() });
        // Anything else keys on the sources.
        for (sources, cache, sig, rev, stale) in [
            ("other", "cache", "sig", "rev", false),
            ("src", "other", "sig", "rev", false),
            ("src", "cache", "other", "rev", false),
            ("src", "cache", "sig", "other", false),
            ("src", "cache", "sig", "rev", true),
        ] {
            assert!(matches!(keyed_by(&m, sources, cache, sig, rev, stale), Keyed::Sources { .. }), "{sources} {cache} {sig} {rev} {stale}");
        }
        // An empty manifest verifies nothing.
        assert!(matches!(keyed_by(&Manifest::default(), "", "", "sig", "rev", false), Keyed::Sources { .. }));
    }

    #[test]
    fn spot_checks_are_the_10th_hit_then_every_1000th_up_to_16() {
        let due: Vec<u64> = (1..40_000).filter(|&n| spot_check_due(n)).collect();
        assert_eq!(due.len() as u64, SPOT_CHECKS);
        assert_eq!(due[..3], [10, 1010, 2010]);
        assert_eq!(*due.last().unwrap(), 15_010);
    }

    fn shader(dxil: &[u8]) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: dxil.to_vec(),
            user_data: vec![UserData { index: 3, slot: 1, root: RootType::Table, dword: 2 }],
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: Vec::new(),
            root_cbvs: vec![2],
            root_srvs: Vec::new(),
            root_uavs: vec![larp_shader::emit::SLOT_MESH_RECORDS as u8],
            root_indexed_views: Vec::new(),
            half_views: vec![(1, 5)],
            half_accesses: 2,
            lds_meetings: [0; 2],
            constant_reads: vec![(1, 0, 16, 0)],
            slot_views: Vec::new(),
        }
    }

    fn facts(stage: HwStage) -> Facts {
        Facts {
            stage: Some(stage),
            mesh: stage == HwStage::Ms,
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 1,
                stride: 8,
                dwords: 8,
                user_data: 4,
                slot: 2,
            }],
            stores: true,
            stores_by_address: false,
            stores_images: true,
            threads: Some([64, 1, 1]),
            code: Some((4096, 0x1234_5678_9abc_def0)),
        }
    }

    /// What a translator makes of each form, as a test's stand-in: each form something of
    /// its own, the records `records` (an edit to their path alone).
    fn maker(records: &'static [u8]) -> impl Fn(Form, &[u8]) -> Result<Entry, String> {
        move |form, _| {
            let dxil: &[u8] = match form {
                Form::Ordinary => b"mesh program",
                Form::QuadMasked => b"quad",
                Form::MeshRecords => records,
                Form::RecordsVs | Form::RecordsVsIndexed => b"vs",
            };
            Ok(Entry { facts: facts(HwStage::Ms), rules: [7; 32], made: Ok(shader(dxil)) })
        }
    }

    #[test]
    fn entries_read_back_whole_and_nothing_else() {
        let made = Entry { facts: facts(HwStage::Ms), rules: [9; 32], made: Ok(shader(b"dxil bytes")) };
        let refused = Entry {
            facts: Facts { stage: None, code: None, threads: None, used: Vec::new(), ..facts(HwStage::Ps) },
            rules: [0; 32],
            made: Err(Refusal { class: 3, message: "GFX10 code at 0x40: x is not supported".into() }),
        };
        for e in [made, refused] {
            let bytes = encode_entry(&e);
            assert_eq!(decode_entry(&bytes).as_ref(), Some(&e));
            // A torn or longer entry, another encoding's: none.
            for cut in [0, 4, bytes.len() / 2, bytes.len() - 1] {
                assert_eq!(decode_entry(&bytes[..cut]), None, "cut at {cut}");
            }
            assert_eq!(decode_entry(&[&bytes[..], &[0]].concat()), None);
            assert_eq!(decode_entry(&[&b"VSH1"[..], &bytes[4..]].concat()), None);
            assert_eq!(decode_entry(&vec![0; bytes.len()]), None);
        }
    }

    /// A hit's facts are its entry's, with nothing decoded (the container here holds no
    /// program); an entry that is missing, damaged, of an older encoding, a refusal or made
    /// under other rules is made again with its facts, and served from the next start on.
    #[test]
    fn facts_come_from_the_entry_and_a_missing_damaged_or_old_one_is_made_again() {
        let root = std::env::temp_dir().join(format!("larp-shader-facts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let container = b"no program in it";
        let facts = facts(HwStage::Cs);
        let rules = larp_shader::emit::rules_for_code(container, facts.code);
        let whole = Entry { facts, rules, made: Ok(shader(b"dxil bytes")) };
        let key = key_of(Form::Ordinary, &[1; 32], false, false, &[2; 32], false, container);
        // One start: whether it was a hit, and what it was served.
        let start = || {
            let cache = Cache::open(&root).unwrap();
            let (entry, hit) = cache
                .get_or_insert_with(&key, |b| usable(b, container), || Ok((whole.clone(), encode_entry(&whole))))
                .unwrap();
            assert!(cache.flush(std::time::Duration::from_secs(10)));
            assert_eq!(entry, whole);
            hit
        };
        // Missing, then kept.
        assert!(!start());
        assert!(start());
        let path = Cache::open(&root).unwrap().path_for(&key);
        let kept = std::fs::read(&path).unwrap();
        // One bit of the facts turned (byte 8: the flags), the end cut off, and nothing left.
        let mut turned = kept.clone();
        turned[8] ^= 2;
        for damaged in [&turned[..], &kept[..kept.len() - 5], &[]] {
            std::fs::write(&path, damaged).unwrap();
            assert!(!start(), "{} bytes", damaged.len());
            assert!(start());
        }
        // Whole on disk but not to be served: an older encoding, a refusal, other rules.
        let old = [&b"VSH1"[..], &encode_entry(&whole)[4..]].concat();
        let refused = Entry { made: Err(Refusal { class: 3, message: "no".into() }), ..whole.clone() };
        let other_rules = Entry { rules: rules.map(|b| !b), ..whole.clone() };
        for bytes in [old, encode_entry(&refused), encode_entry(&other_rules)] {
            std::fs::remove_file(&path).unwrap();
            let cache = Cache::open(&root).unwrap();
            cache.get_or_insert_with(&key, |_| None::<()>, || Ok(((), bytes.clone()))).unwrap();
            assert!(cache.flush(std::time::Duration::from_secs(10)));
            assert!(!start());
            assert!(start());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_kept_form_has_an_entry_of_its_own() {
        let kept: Vec<Form> = Form::ALL.into_iter().filter(|f| f.kept()).collect();
        assert_eq!(kept, [Form::Ordinary, Form::QuadMasked, Form::MeshRecords]);
        let ids: std::collections::HashSet<_> = Form::ALL.iter().map(|f| f.id()).collect();
        assert_eq!(ids.len(), Form::ALL.len());
        // The ids of the entries the cache kept before stay theirs.
        assert_eq!(Form::MeshRecords.id(), "shader-mesh-records.dxil");
        assert_eq!(Form::kept_for(false, true), Form::MeshRecords);
        assert_eq!(Form::kept_for(true, false), Form::QuadMasked);
        assert_eq!(Form::kept_for(false, false), Form::Ordinary);
        // A host without mesh shaders asks for the records and their vertex shaders; one with
        // them, the mesh program as it is; every host, a pixel program and its variant.
        assert_eq!(Form::asked(Some(HwStage::Ms), true), [Form::MeshRecords, Form::RecordsVs, Form::RecordsVsIndexed]);
        assert_eq!(Form::asked(Some(HwStage::Ms), false), [Form::Ordinary]);
        assert_eq!(Form::asked(Some(HwStage::Ps), true), [Form::Ordinary, Form::QuadMasked]);
        assert_eq!(Form::asked(None, true), [Form::Ordinary]);
        // Each form the cache asks the translator for reaches it: a records form is no
        // program's ordinary translation.
        let junk = b"not a container";
        for form in Form::ALL {
            assert!(form.make(junk).is_err(), "{form:?}");
        }
    }

    #[test]
    fn an_unchanged_records_entry_passes_its_spot_check() {
        let kept = maker(b"records")(Form::MeshRecords, b"c").unwrap();
        assert!(kept_holds(Form::MeshRecords, b"c", &kept, maker(b"records")));
        // Checked by the ordinary form, as before, it would have been found stale.
        assert!(!kept_holds(Form::Ordinary, b"c", &kept, maker(b"records")));
    }

    #[test]
    fn a_changed_records_output_fails_its_spot_check() {
        let kept = maker(b"records")(Form::MeshRecords, b"c").unwrap();
        assert!(!kept_holds(Form::MeshRecords, b"c", &kept, maker(b"records, changed")));
        // So do changed facts or rules alone.
        let make = maker(b"records");
        let facts_changed = |f: Form, c: &[u8]| make(f, c).map(|mut e| { e.facts.stores = false; e });
        assert!(!kept_holds(Form::MeshRecords, b"c", &kept, facts_changed));
        let rules_changed = |f: Form, c: &[u8]| make(f, c).map(|mut e| { e.rules = [8; 32]; e });
        assert!(!kept_holds(Form::MeshRecords, b"c", &kept, rules_changed));
        // A form the translator now refuses fails too.
        let refused = |_: Form, _: &[u8]| -> Result<Entry, String> { Err("no".into()) };
        assert!(!kept_holds(Form::MeshRecords, b"c", &kept, refused));
    }

    #[test]
    fn toggling_any_switch_changes_the_key() {
        let digest = |set: Option<&str>| {
            let mut hash = blake3::Hasher::new();
            hash_switches(&mut hash, |name| (Some(name) == set).then(|| std::ffi::OsString::from("0")));
            *hash.finalize().as_bytes()
        };
        let unset = digest(None);
        // Every switch, the three that were missing from the key among
        // them: set against unset keys apart.
        for name in larp_shader::SWITCHES {
            assert_ne!(digest(Some(name)), unset, "{name} toggled, key unchanged");
        }
        for name in ["LARP_CASCADE_POINT", "LARP_RECORDS_CORNER_WEIGHTS", "LARP_RECORDS_VS_BY_USE"] {
            assert!(larp_shader::SWITCHES.contains(&name), "{name} not keyed");
        }
    }

    #[test]
    fn keys_differ_by_every_part() {
        let base = || (Form::Ordinary, [1u8; 32], false, false, [2u8; 32], false, &b"container"[..]);
        let key = |(f, b, w, d, r, l, c): (Form, [u8; 32], bool, bool, [u8; 32], bool, &[u8])| key_of(f, &b, w, d, &r, l, c);
        let k = key(base());
        let (f, b, w, d, r, l, c) = base();
        let mut others = vec![key((Form::QuadMasked, b, w, d, r, l, c)), key((Form::MeshRecords, b, w, d, r, l, c))];
        others.extend([
            key((f, [3; 32], w, d, r, l, c)),
            key((f, b, true, d, r, l, c)),
            key((f, b, w, true, r, l, c)),
            key((f, b, w, d, [4; 32], l, c)),
            key((f, b, w, d, r, true, c)),
            key((f, b, w, d, r, l, b"other container")),
        ]);
        for (i, o) in others.iter().enumerate() {
            assert_ne!(*o, k, "part {i}");
        }
        assert_eq!(key(base()), k);
    }
}
