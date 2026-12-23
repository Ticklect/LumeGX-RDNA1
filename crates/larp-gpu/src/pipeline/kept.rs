//! What the shader table keeps in memory, and what it lets go of once the pipelines queued are
//! made ([`idle`]): the translations' host code ([`Code`]) and the title's containers
//! ([`Container`]). Only the making of a host pipeline reads either; a draw reads the rest of a
//! translation, which stays.
//!
//! - Host code is let go only once the shader cache has given it back in this run: it was a hit,
//!   or [`let_go`] reads the entry a miss left and finds the same bytes. A pipeline made later
//!   reads it again from its entry ([`Shader::code`](super::Shader::code)); an entry missing or
//!   damaged by then is translated again by the cache itself.
//! - A container that `created-shaders.bin` holds (`super::created`) is read from that file's
//!   mapping in place of a copy of ours: pages of a file, which the system takes back when it
//!   wants the memory and reads again by itself. The file cannot be deleted or cut short while
//!   it is mapped, and each container was compared with its hash before its copy was let go.
//!
//! The idea of letting the code go after the start and translating again from the cache is
//! clancy-larp's (4240bdd); larp keeps a bounded cache of translations instead (7d39d4fb2).

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use larp_shader::emit::HostShader;

use crate::shader_cache::Form;

/// What is in memory: containers and the bytes of our copies of them, translations and the
/// bytes of their host code; and of the last, what may be let go.
static CONTAINERS: AtomicU64 = AtomicU64::new(0);
static CONTAINER_BYTES: AtomicU64 = AtomicU64::new(0);
static TRANSLATIONS: AtomicU64 = AtomicU64::new(0);
static CODE_BYTES: AtomicU64 = AtomicU64::new(0);
static LOOSE_BYTES: AtomicU64 = AtomicU64::new(0);

/// Host code read again after it was let go: how often, how often translated anew for want of
/// a whole entry, the time in all and the longest (us).
static BACK: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// For the memory lines: containers and their bytes in memory, translations and theirs.
pub(super) fn in_memory() -> [u64; 4] {
    [&CONTAINERS, &CONTAINER_BYTES, &TRANSLATIONS, &CODE_BYTES].map(|n| n.load(Relaxed))
}

fn less(n: &AtomicU64, by: u64) {
    let _ = n.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(by)));
}

/// A translation's host code (DXIL), in memory or let go.
pub(crate) struct Code {
    /// The entry of the shader cache it can be read again from; none for code that is not the
    /// cache's (a replacement's, a stage made here), which is never let go.
    form: Option<Form>,
    state: Mutex<State>,
}

struct State {
    bytes: Option<Arc<Vec<u8>>>,
    /// The cache gave these bytes in this run.
    proven: bool,
    /// Looks for its entry that found none ([`Code::prove`]).
    missed: u8,
}

/// Looks for an entry the writer did not write before the code is kept for good.
const MISSES: u8 = 2;

impl Code {
    /// Code that stays in memory.
    pub(crate) fn fixed(bytes: Vec<u8>) -> Code {
        Code::new(bytes, None, false)
    }

    /// The cache's `form` of a container; `hit`: read from its entry, not made now.
    pub(super) fn cached(bytes: Vec<u8>, form: Form, hit: bool) -> Code {
        Code::new(bytes, Some(form), hit)
    }

    fn new(bytes: Vec<u8>, form: Option<Form>, proven: bool) -> Code {
        Code { form, state: Mutex::new(State { bytes: Some(Arc::new(bytes)), proven, missed: 0 }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counted among the shader table's.
    pub(super) fn count(&self) {
        let len = self.held().map_or(0, |b| b.len() as u64);
        TRANSLATIONS.fetch_add(1, Relaxed);
        CODE_BYTES.fetch_add(len, Relaxed);
        if self.form.is_some() {
            LOOSE_BYTES.fetch_add(len, Relaxed);
        }
    }

    /// The bytes, if they are in memory.
    pub(super) fn held(&self) -> Option<Arc<Vec<u8>>> {
        self.state().bytes.clone()
    }

    /// The bytes, by `again` if they were let go: it is given the form and gives the
    /// translation and whether it came from its entry. `kept` is the rest of the translation,
    /// which draws bind by: code of another interface is refused.
    pub(super) fn get(
        &self,
        kept: &HostShader,
        again: impl Fn(Form) -> Result<(HostShader, bool), String>,
        afresh: impl Fn(Form) -> Result<HostShader, String>,
    ) -> Result<Arc<Vec<u8>>, String> {
        if let Some(bytes) = self.held() {
            return Ok(bytes);
        }
        let form = self.form.ok_or("code that is not the shader cache's was let go")?;
        let began = Instant::now();
        let whole = |mut host: HostShader| {
            let bytes = std::mem::take(&mut host.dxil);
            (host == *kept && !bytes.is_empty()).then_some(bytes)
        };
        let (bytes, hit) = match again(form).map(|(host, hit)| (whole(host), hit)) {
            Ok((Some(bytes), hit)) => (bytes, hit),
            // An entry that reads whole and is not this program's, or no answer at all.
            _ => (whole(afresh(form)?).ok_or("translated again it binds other resources")?, false),
        };
        let us = began.elapsed().as_micros() as u64;
        let nth = BACK[0].fetch_add(1, Relaxed) + 1;
        BACK[1].fetch_add(u64::from(!hit), Relaxed);
        BACK[2].fetch_add(us, Relaxed);
        BACK[3].fetch_max(us, Relaxed);
        if nth.is_power_of_two() {
            say_back();
        }
        let mut state = self.state();
        // (another thread may have read it meanwhile)
        if let Some(first) = &state.bytes {
            return Ok(first.clone());
        }
        let bytes = Arc::new(bytes);
        state.bytes = Some(bytes.clone());
        state.proven = hit;
        drop(state);
        CODE_BYTES.fetch_add(bytes.len() as u64, Relaxed);
        LOOSE_BYTES.fetch_add(bytes.len() as u64, Relaxed);
        Ok(bytes)
    }

    /// Finds out whether the cache gives the bytes back (`again`, as in [`Code::get`]), where
    /// that is not known. `None` if there is nothing to find out, else whether it did.
    fn prove(&self, again: impl Fn(Form) -> Result<(HostShader, bool), String>) -> Option<bool> {
        let form = self.form?;
        let bytes = {
            let state = self.state();
            if state.proven || state.missed >= MISSES {
                return None;
            }
            state.bytes.clone()?
        };
        let same = again(form).is_ok_and(|(host, hit)| hit && host.dxil == *bytes);
        let mut state = self.state();
        if same {
            state.proven = true;
        } else {
            state.missed += 1;
            if state.missed >= MISSES {
                less(&LOOSE_BYTES, bytes.len() as u64);
            }
        }
        Some(same)
    }

    /// Lets the bytes go if the cache is known to give them back: how many.
    fn release(&self) -> Option<usize> {
        self.form?;
        let bytes = {
            let mut state = self.state();
            if !state.proven {
                return None;
            }
            state.bytes.take()?
        };
        // (freed here, or by the pipeline being made that still holds them)
        less(&CODE_BYTES, bytes.len() as u64);
        less(&LOOSE_BYTES, bytes.len() as u64);
        Some(bytes.len())
    }
}

/// A shader container of the title's: our copy, or its place in the mapped file.
pub(crate) struct Container(Mutex<Bytes>);

#[derive(Clone)]
pub(crate) enum Bytes {
    Own(Arc<[u8]>),
    File(Arc<Mapping>, Range<usize>),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Own(bytes) => bytes,
            Bytes::File(map, range) => &map[range.clone()],
        }
    }
}

impl Container {
    pub(crate) fn new(bytes: &[u8]) -> Container {
        Container(Mutex::new(Bytes::Own(Arc::from(bytes))))
    }

    /// Counted among the shader table's.
    pub(super) fn count(&self) {
        CONTAINERS.fetch_add(1, Relaxed);
        CONTAINER_BYTES.fetch_add(self.bytes().len() as u64, Relaxed);
    }

    pub(crate) fn bytes(&self) -> Bytes {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reads it from `range` of `map` from now on, which holds the same bytes: what our copy
    /// took, if there was one.
    pub(super) fn move_to(&self, map: &Arc<Mapping>, range: Range<usize>) -> Option<usize> {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Bytes::Own(own) = &*held else { return None };
        let len = own.len();
        if range.len() != len {
            return None;
        }
        let own = std::mem::replace(&mut *held, Bytes::File(map.clone(), range));
        drop(held);
        drop(own);
        less(&CONTAINER_BYTES, len as u64);
        Some(len)
    }
}

/// A file read through its mapping. While it lives the file can be appended to, not cut short
/// or deleted.
pub(crate) struct Mapping {
    at: *const u8,
    len: usize,
}

// SAFETY: read-only memory for its whole life.
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl std::ops::Deref for Mapping {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: the view below, `len` bytes, mapped until the drop.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Mapping {
    pub(crate) fn of(file: &std::fs::File) -> std::io::Result<Mapping> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if len == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        // SAFETY: a live file handle; the section is the size of the file.
        let section = unsafe {
            CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null())
        };
        if section.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the section above, viewed whole.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ, 0, 0, len) };
        let failed = std::io::Error::last_os_error();
        // SAFETY: our own handle; the view keeps the section.
        unsafe { CloseHandle(section) };
        if view.Value.is_null() {
            return Err(failed);
        }
        Ok(Mapping { at: view.Value.cast(), len })
    }

    /// Takes its pages out of the process's working set; they are read again as asked for.
    fn rest(&self) {
        // SAFETY: the view's own range. Of pages that are not locked this only empties the
        // working set, and says so with a failure.
        unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(self.at.cast(), self.len) };
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: the view made in `of`, which nothing reads any more.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() }) };
    }
}

fn say_back() {
    let n = |i: usize| BACK[i].load(Relaxed);
    tracing::info!(
        times = n(0),
        translated_anew = n(1),
        total_ms = n(2) / 1000,
        longest_ms = format_args!("{:.1}", n(3) as f64 / 1000.0),
        "shaders: host code let go was read back from the shader cache"
    );
}

/// Less than this is not worth a pass.
const WORTH: u64 = 8 << 20;
/// Between two passes; and after one that found nothing to let go.
const APART: Duration = Duration::from_secs(30);
const APART_IDLE: Duration = Duration::from_secs(600);

/// Called while no pipeline is queued or being made, and every while when the rest is made beside
/// the title: lets go of what there is, on a thread of
/// its own at the lowest priority.
pub(super) fn idle() {
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    static UNDER_WAY: AtomicBool = AtomicBool::new(false);
    if LOOSE_BYTES.load(Relaxed) < WORTH && CONTAINER_BYTES.load(Relaxed) < WORTH {
        return;
    }
    {
        let next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        if next.is_some_and(|at| Instant::now() < at) || UNDER_WAY.swap(true, Relaxed) {
            return;
        }
    }
    // (here, not at the lowest priority: a creation of the title's waits for that table's lock)
    let shaders = super::all_shaders();
    let spawned = std::thread::Builder::new().name("larp-shaders-let-go".into()).stack_size(8 << 20).spawn(move || {
        larp_core::stack::commit();
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        // SAFETY: a plain call on our own thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
        let gone = let_go(&shaders);
        drop(shaders);
        let apart = if gone[0] + gone[2] == 0 { APART_IDLE } else { APART };
        *NEXT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + apart);
        UNDER_WAY.store(false, Relaxed);
    });
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "shaders: no thread to let their code go");
        UNDER_WAY.store(false, Relaxed);
    }
}

/// Entries looked for with none found, before the cache is taken as not there.
const NO_CACHE_AFTER: u64 = 16;

/// Lets go of the host code of `shaders` the shader cache gives back, and reads their
/// containers from the title's list on disk where it has them. The translations and the
/// containers let go, and the bytes of each.
pub(super) fn let_go(shaders: &[([u8; 32], Arc<super::Shader>)]) -> [u64; 4] {
    let began = Instant::now();
    let codes = || {
        let cells = shaders.iter().flat_map(|(_, s)| [(s, &s.translated), (s, &s.quad)]);
        cells.filter_map(|(s, cell)| Some((s, &cell.get()?.as_ref()?.code)))
    };
    let mut gone = [0u64; 4];
    for len in codes().filter_map(|(_, code)| code.release()) {
        gone[0] += 1;
        gone[1] += len as u64;
    }
    let [mut found, mut missing] = [0u64; 2];
    if LOOSE_BYTES.load(Relaxed) > 0 {
        // What was translated in this run. An entry still with the cache's writer proves nothing.
        crate::shader_cache::drain("shader code is let go", Duration::from_secs(30));
        for (shader, code) in codes() {
            match code.prove(|form| shader.read_back(form)) {
                Some(true) => {
                    found += 1;
                    if let Some(len) = code.release() {
                        gone[0] += 1;
                        gone[1] += len as u64;
                    }
                }
                Some(false) => missing += 1,
                None => {}
            }
            if found == 0 && missing >= NO_CACHE_AFTER {
                break;
            }
        }
    }
    if CONTAINER_BYTES.load(Relaxed) >= WORTH
        && let Some((map, places)) = super::created::mapped_containers()
    {
        for (hash, shader) in shaders {
            if let Some(len) = places.get(hash).and_then(|range| shader.container.move_to(&map, range.clone())) {
                gone[2] += 1;
                gone[3] += len as u64;
            }
        }
        map.rest();
    }
    let mb = |b: u64| format!("{:.0}", b as f64 / 1e6);
    tracing::info!(
        translations = gone[0],
        code_mb = %mb(gone[1]),
        containers = gone[2],
        container_mb = %mb(gone[3]),
        still_kept_mb = %mb(CODE_BYTES.load(Relaxed) + CONTAINER_BYTES.load(Relaxed)),
        entries_checked = found + missing,
        without_an_entry = missing,
        read_back_since_the_start = BACK[0].load(Relaxed),
        ms = began.elapsed().as_millis() as u64,
        "shaders: host code and containers let go from memory, a later pipeline reads them back"
    );
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(dxil: &[u8], srv: u8) -> HostShader {
        HostShader {
            stage: larp_shader::HwStage::Ps,
            dxil: dxil.to_vec(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![srv],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    type Again = Result<(HostShader, bool), String>;

    fn not_asked(_: Form) -> Again {
        panic!("the code is in memory")
    }

    fn not_made(_: Form) -> Result<HostShader, String> {
        panic!("not made anew")
    }

    #[test]
    fn code_from_an_entry_is_let_go_and_read_back() {
        let code = Code::cached(vec![7; 64], Form::Ordinary, true);
        let kept = host(&[], 3);
        let user = code.get(&kept, not_asked, not_made).unwrap();
        assert_eq!(code.release(), Some(64));
        assert!(code.held().is_none());
        assert_eq!(code.release(), None, "nothing left");
        assert_eq!(user[..], [7; 64], "a pipeline being made keeps its own");
        let back = code.get(&kept, |_| Ok((host(&[7; 64], 3), true)), not_made).unwrap();
        assert_eq!(back[..], [7; 64]);
        // In memory again, and let go again by the next pass.
        code.get(&kept, not_asked, not_made).unwrap();
        assert_eq!(code.release(), Some(64));
    }

    #[test]
    fn code_made_in_this_run_waits_for_its_entry() {
        let code = Code::cached(vec![7; 64], Form::Ordinary, false);
        assert_eq!(code.release(), None);
        // Its entry was not written: made again meanwhile, and the entry handed to the writer.
        assert_eq!(code.prove(|_| Ok((host(&[7; 64], 3), false))), Some(false));
        assert_eq!(code.release(), None);
        assert_eq!(code.prove(|_| Ok((host(&[7; 64], 3), true))), Some(true));
        assert_eq!(code.prove(not_asked), None);
        assert_eq!(code.release(), Some(64));
    }

    #[test]
    fn code_whose_entry_is_never_found_or_differs_stays() {
        let code = Code::cached(vec![7; 64], Form::Ordinary, false);
        assert_eq!(code.prove(|_| Err("no cache".into())), Some(false));
        assert_eq!(code.prove(|_| Ok((host(&[8; 64], 3), true))), Some(false));
        assert_eq!(code.prove(not_asked), None, "not looked for a third time");
        assert_eq!(code.release(), None);
        assert!(code.held().is_some());
        // A replacement's, or a stage made here.
        let fixed = Code::fixed(vec![1; 8]);
        assert_eq!(fixed.prove(not_asked), None);
        assert_eq!(fixed.release(), None);
    }

    #[test]
    fn a_damaged_entry_gives_the_code_all_the_same() {
        let kept = host(&[], 3);
        let gone = || {
            let code = Code::cached(vec![7; 64], Form::Ordinary, true);
            code.release().unwrap();
            code
        };
        // The cache found it damaged and translated again: right, and to be proven again.
        let code = gone();
        assert_eq!(code.get(&kept, |_| Ok((host(&[7; 64], 3), false)), not_made).unwrap()[..], [7; 64]);
        assert_eq!(code.release(), None);
        // It reads whole but is another program's, has no code, or does not read at all.
        let wrong: [fn(Form) -> Again; 3] =
            [|_| Ok((host(&[9; 9], 4), true)), |_| Ok((host(&[], 3), true)), |_| Err("no answer".into())];
        for again in wrong {
            let code = gone();
            assert_eq!(code.get(&kept, again, |_| Ok(host(&[7; 64], 3))).unwrap()[..], [7; 64]);
        }
        // Never code that does not fit what draws bind.
        assert!(gone().get(&kept, |_| Err(String::new()), |_| Ok(host(&[7; 64], 4))).is_err());
    }

    #[test]
    fn many_threads_read_the_same_code_back() {
        let code = Code::cached(vec![7; 64], Form::Ordinary, true);
        let kept = host(&[], 3);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..200 {
                        code.release();
                        assert_eq!(code.get(&kept, |_| Ok((host(&[7; 64], 3), true)), not_made).unwrap()[..], [7; 64]);
                    }
                });
            }
        });
    }
}
