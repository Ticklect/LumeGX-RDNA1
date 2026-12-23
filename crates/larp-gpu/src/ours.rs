//! Our own passes' compiled code kept across runs, and our heavy passes made
//! at the host's start rather than in the first frame that draws with them.
//!
//! The title's pipelines, and our replacements of its programs, are kept by
//! the pipeline cache (`crate::pipeline`). Our own passes (the screen probes,
//! the ambient fill, the sky term, sharpening, the overlays) compile their HLSL
//! with the system's compiler (`crate::host::compile`) at their first use. The
//! screen probes' entries alone take over five seconds of the compiler, which
//! was one stall of three to four seconds in the frame that first lit the scene,
//! on the thread recording it, in every run.
//!
//! - [`code`]: a compiled program is kept in `ours/` beside the pipeline cache's
//!   blobs, named by a hash of the compiler (the loaded `d3dcompiler_47.dll`'s
//!   path, size and time), the target, the entry and the whole text as compiled.
//!   A change to any of them is another name, so an entry is never stale; an
//!   entry is a header of ours (a tag, the length and a hash of the code) and the
//!   code, written to a temporary name and renamed when whole. A short, foreign
//!   or damaged entry is compiled again and written over. `LARP_OURS_CACHE=0`
//!   compiles every time.
//! - [`compute`] (in `crate::pipeline`): our compute pipelines go through the
//!   pipeline cache's blobs, as the title's do, so the driver's compile of them
//!   is kept too.
//! - [`warm`]: once the host exists, one thread below normal priority makes the
//!   passes this run will use (each pass's own switches decide), while the title
//!   is at its menu. A frame that asks for a pass meanwhile waits for that one
//!   pass (`OnceLock`), no longer than it would have compiled it.
//!   `LARP_OURS_WARM=0` leaves each pass to its first use.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// An entry's header: [`TAG`], the code's length (u64, little-endian) and the
/// first 16 bytes of its blake3 hash; the code follows.
const TAG: &[u8; 8] = b"LGXOURS1";
const HEADER: usize = 8 + 8 + 16;

/// Programs read from the cache, compiled (and the microseconds that took),
/// and entries not written.
static FROM_DISK: AtomicU64 = AtomicU64::new(0);
static COMPILED: AtomicU64 = AtomicU64::new(0);
static COMPILE_US: AtomicU64 = AtomicU64::new(0);
static WRITE_FAILED: AtomicU64 = AtomicU64::new(0);

fn cache_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_OURS_CACHE").is_ok_and(|v| v.trim() == "0"))
}

fn warm_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_OURS_WARM").is_ok_and(|v| v.trim() == "0"))
}

/// The folder the entries are kept in: `ours` beside the pipeline cache's.
fn folder() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| cache_on().then(|| crate::pipeline::cache_dir().map(|d| d.join("ours"))).flatten()).clone()
}

/// The compiler as part of a name: the loaded `d3dcompiler_47.dll`'s path,
/// size and time of change (under Wine its own build of it).
fn compiler() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
        // SAFETY: plain queries of a module of this process.
        let path = unsafe {
            GetModuleHandleW(windows::core::w!("d3dcompiler_47.dll")).ok().and_then(|module| {
                let mut wide = [0u16; 1024];
                let n = GetModuleFileNameW(Some(module), &mut wide) as usize;
                (n > 0).then(|| String::from_utf16_lossy(&wide[..n]))
            })
        };
        let Some(path) = path else { return "d3dcompiler_47 (not found)".to_owned() };
        let meta = std::fs::metadata(&path).ok();
        let len = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let changed = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        format!("{path}|{len}|{changed}")
    })
}

/// The entry's name for `source`'s `entry` compiled for `target` by `compiler`.
fn name(compiler: &str, source: &str, entry: &str, target: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [TAG.as_slice(), compiler.as_bytes(), target.as_bytes(), entry.as_bytes(), source.as_bytes()] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

fn path_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(&name[..2]).join(&name[2..])
}

/// The code an entry holds, if it is whole.
fn whole(bytes: &[u8]) -> Option<&[u8]> {
    let ok = bytes.len() > HEADER
        && &bytes[..8] == TAG
        && u64::from_le_bytes(bytes[8..16].try_into().ok()?) == (bytes.len() - HEADER) as u64
        && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
    ok.then(|| &bytes[HEADER..])
}

/// Writes the entry: to a temporary name beside it, renamed over it when whole.
fn write(path: &Path, code: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(TAG)?;
        file.write_all(&(code.len() as u64).to_le_bytes())?;
        file.write_all(&blake3::hash(code).as_bytes()[..16])?;
        file.write_all(code)?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// `source`'s `entry` for `target`: from `dir`'s entry when it holds one,
/// else by `compile`, then kept in `dir`. Without `dir`, `compile` alone.
fn code_in(
    dir: Option<&Path>,
    compiler: &str,
    source: &str,
    entry: &str,
    target: &str,
    compile: impl FnOnce() -> windows::core::Result<Vec<u8>>,
) -> windows::core::Result<Vec<u8>> {
    let path = dir.map(|dir| path_of(dir, &name(compiler, source, entry, target)));
    if let Some(code) = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| whole(&b).map(<[u8]>::to_vec)) {
        FROM_DISK.fetch_add(1, Relaxed);
        return Ok(code);
    }
    let began = Instant::now();
    let code = compile()?;
    COMPILED.fetch_add(1, Relaxed);
    COMPILE_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    if let Some(path) = path {
        if let Err(e) = write(&path, &code) {
            if WRITE_FAILED.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "our passes: a compiled program was not kept");
            }
        }
    }
    Ok(code)
}

/// `source`'s `entry` compiled for `target` by `compile` (the system's
/// compiler, `crate::host::compile`), or kept from an earlier run.
pub(crate) fn code(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
    compile: impl FnOnce() -> windows::core::Result<Vec<u8>>,
) -> windows::core::Result<Vec<u8>> {
    // SAFETY: the callers' names are static strings.
    let (entry, target) = unsafe { (entry.to_string().unwrap_or_default(), target.to_string().unwrap_or_default()) };
    code_in(folder().as_deref(), compiler(), source, &entry, &target, compile)
}

/// Each of `entries` of `source` for `target`, side by side ([`many`]).
pub(crate) fn codes(
    source: &str,
    entries: &[windows::core::PCSTR],
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<Vec<u8>>> {
    let jobs: Vec<_> = entries.iter().map(|&e| (source, e)).collect();
    many(&jobs, target)
}

/// Each `(source, entry)` of `jobs` for `target`, side by side on threads of
/// their own, in order (a pass's programs compile apart; the longest sets the
/// time).
pub(crate) fn many(
    jobs: &[(&str, windows::core::PCSTR)],
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<Vec<u8>>> {
    #[derive(Clone, Copy)]
    struct Name(windows::core::PCSTR);
    // SAFETY: static strings, read only.
    unsafe impl Send for Name {}
    let target = Name(target);
    std::thread::scope(|s| {
        let running: Vec<_> = jobs
            .iter()
            .map(|&(source, entry)| {
                let entry = Name(entry);
                s.spawn(move || {
                    let (entry, target) = (entry, target);
                    crate::host::compile(source, entry.0, target.0)
                })
            })
            .collect();
        running.into_iter().map(|j| j.join().unwrap_or_else(|_| Err(windows::core::Error::empty()))).collect()
    })
}

/// Makes the passes this run will use, once, on a thread of its own
/// (`crate::host::host`, once the host exists).
pub(crate) fn warm() {
    let spawned = std::thread::Builder::new().name("larp-our-passes".into()).spawn(|| {
        // Below the title's threads: the menu's own pipelines come first.
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::*;
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let Some(host) = crate::host::host() else { return };
        // What a root view with no bytes reads: there before a full card could refuse it.
        crate::shadow::zeros();
        if !warm_on() {
            return;
        }
        let began = Instant::now();
        let made = [("screen probes", crate::screenprobes::warm(&host.device)), ("ambient fill", crate::ambient::warm(&host.device))];
        // Last: the light not drawn, for a choice of it in the `F10` menu.
        crate::lighting::prepare();
        let made: Vec<&str> = made.iter().filter(|(_, m)| *m).map(|(w, _)| *w).collect();
        tracing::info!(
            ms = began.elapsed().as_millis() as u64,
            made = ?made,
            from_cache = FROM_DISK.load(Relaxed),
            compiled = COMPILED.load(Relaxed),
            compile_ms = COMPILE_US.load(Relaxed) / 1000,
            "our passes: made at the start (LARP_OURS_WARM=0 leaves them to their first use)"
        );
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "our passes: no thread to make them at the start; each is made at its first use");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-ours-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    const SOURCE: &str = "RWByteAddressBuffer o : register(u0);\n[numthreads(64, 1, 1)] void main(uint i : SV_DispatchThreadID) { o.Store(i * 4, i * 3); }\n";

    /// A kept program is the very code the compiler gave, and the compiler is
    /// not asked again.
    #[test]
    fn a_kept_program_is_the_compilers_code() {
        let dir = temp("kept");
        let direct = crate::host::compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1")).expect("compiles");
        let first = code_in(Some(&dir), "c", SOURCE, "main", "cs_5_1", || Ok(direct.clone())).unwrap();
        let again = code_in(Some(&dir), "c", SOURCE, "main", "cs_5_1", || panic!("compiled again")).unwrap();
        assert_eq!(first, direct);
        assert_eq!(again, direct);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another text, entry, target or compiler is another entry.
    #[test]
    fn every_input_names_the_entry() {
        let base = name("c", SOURCE, "main", "cs_5_1");
        assert_ne!(base, name("d", SOURCE, "main", "cs_5_1"));
        assert_ne!(base, name("c", &format!("#define A 1\n{SOURCE}"), "main", "cs_5_1"));
        assert_ne!(base, name("c", SOURCE, "other", "cs_5_1"));
        assert_ne!(base, name("c", SOURCE, "main", "cs_6_0"));
        // The parts are told apart by their lengths, not run together.
        assert_ne!(name("ab", "c", "main", "cs_5_1"), name("a", "bc", "main", "cs_5_1"));
    }

    /// A damaged or short entry is compiled again and written over.
    #[test]
    fn a_damaged_entry_is_compiled_again() {
        let dir = temp("damaged");
        let code = vec![1u8, 2, 3, 4, 5];
        code_in(Some(&dir), "c", SOURCE, "main", "cs_5_1", || Ok(code.clone())).unwrap();
        let path = path_of(&dir, &name("c", SOURCE, "main", "cs_5_1"));
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        let mut asked = false;
        let got = code_in(Some(&dir), "c", SOURCE, "main", "cs_5_1", || {
            asked = true;
            Ok(code.clone())
        })
        .unwrap();
        assert!(asked && got == code);
        assert_eq!(whole(&std::fs::read(&path).unwrap()), Some(code.as_slice()));
        std::fs::write(&path, &bytes[..HEADER - 1]).unwrap();
        assert!(code_in(Some(&dir), "c", SOURCE, "main", "cs_5_1", || Ok(code.clone())).is_ok());
        assert_eq!(whole(&std::fs::read(&path).unwrap()), Some(code.as_slice()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a folder the compiler is asked every time.
    #[test]
    fn without_a_folder_every_call_compiles() {
        let mut n = 0;
        for _ in 0..2 {
            code_in(None, "c", SOURCE, "main", "cs_5_1", || {
                n += 1;
                Ok(vec![1])
            })
            .unwrap();
        }
        assert_eq!(n, 2);
    }

    /// Entries compiled side by side are each the code compiled alone, in order.
    #[test]
    fn side_by_side_is_each_alone() {
        let two = format!("{SOURCE}[numthreads(32, 1, 1)] void other(uint i : SV_DispatchThreadID) {{ o.Store(i * 4, i); }}\n");
        let both = codes(&two, &[windows::core::s!("main"), windows::core::s!("other")], windows::core::s!("cs_5_1")).unwrap();
        for (entry, got) in [windows::core::s!("main"), windows::core::s!("other")].into_iter().zip(&both) {
            assert_eq!(got, &crate::host::compile(&two, entry, windows::core::s!("cs_5_1")).unwrap());
        }
    }
}
