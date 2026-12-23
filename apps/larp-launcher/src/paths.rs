//! Where things are (the launcher's folder, the layer, the game), and the small system services
//! the launcher uses: whether the game runs, opening a folder or a page, message boxes, the
//! folder picker, local times.

use std::path::{Path, PathBuf};

pub const REPO_URL: &str = "https://github.com/gabztoo/LumeGX-RDNA1";
pub const RELEASE_LATEST: &str = "https://github.com/gabztoo/LumeGX-RDNA1/releases/latest";
pub const RELEASE_API: &str = "https://api.github.com/repos/gabztoo/LumeGX-RDNA1/releases/latest";
pub const RELEASE_DOWNLOAD: &str = "https://github.com/gabztoo/LumeGX-RDNA1/releases/download";
pub const AGILITY_PAGE: &str = "https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2";
pub const FSR_PAGE: &str = "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/main/Kits/FidelityFX/signedbin";
pub const DLSS_PAGE: &str = "https://github.com/NVIDIA/DLSS";
pub const XESS_PAGE: &str = "https://github.com/intel/xess/releases/tag/v3.0.2";
pub const HELIXSR_PAGE: &str = "https://github.com/lonewolf0622/HelixSR/releases/tag/v3.4.1";
pub const GAME_EXE: &str = "game_scarlett_master.exe";
/// The launcher's own file name in a packaged folder (not `larp.exe`: a process of that name
/// is the game to [`game_running`]).
pub const LAUNCHER_EXE: &str = "LumeGX Launcher.exe";

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// The layer: `larp.exe`, the folder its DLLs go to (`bin`), the replacement shaders of a
/// build tree, and the folder of its data, cache and logs.
#[derive(Clone, Debug)]
pub struct Layer {
    pub exe: PathBuf,
    pub bin: PathBuf,
    pub replace: Option<PathBuf>,
    pub home: PathBuf,
}

/// The launcher's folder and what is found from it.
#[derive(Clone, Debug)]
pub struct Root {
    pub dir: PathBuf,
    pub layer: Option<Layer>,
    /// A release folder (`bin\larp.exe` beside the launcher): updates are offered.
    pub packaged: bool,
    pub version: String,
}

impl Root {
    pub fn find() -> Root {
        let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
        Root::at(&dir)
    }

    pub fn at(dir: &Path) -> Root {
        let packaged_exe = dir.join("bin").join("larp.exe");
        let (layer, packaged) = if packaged_exe.is_file() {
            (Some(Layer { exe: packaged_exe, bin: dir.join("bin"), replace: None, home: dir.to_path_buf() }), true)
        } else if dir.join("larp.exe").is_file() {
            // A build tree: the launcher beside larp.exe in target\release.
            let target = dir.parent().unwrap_or(dir);
            let replace = target.join("shader-replace");
            // Its data, cache and logs: the layer's own default folder (`%LOCALAPPDATA%\larp`), the
            // one `play-rx5700xt.cmd` runs with, so the settings and the made pipelines are kept.
            let home = std::env::var_os("LOCALAPPDATA").map_or_else(|| target.join("play"), |l| PathBuf::from(l).join("larp"));
            (
                Some(Layer {
                    exe: dir.join("larp.exe"),
                    bin: dir.to_path_buf(),
                    replace: replace.is_dir().then_some(replace),
                    home,
                }),
                false,
            )
        } else {
            // A release whose larp.exe is gone (an antivirus took it): an update puts it back.
            (None, dir.join("VERSION").is_file() && (dir.join("bin").join("shader-replace").is_dir() || dir.join(LAUNCHER_EXE).is_file()))
        };
        let version = [dir.join("VERSION"), dir.join("..").join("..").join("VERSION"), dir.join("..").join("VERSION")]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| t.lines().next().map(|l| l.trim().to_owned()))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "0.0.0".to_owned());
        Root { dir: dir.to_path_buf(), layer, packaged, version }
    }

    pub fn ini(&self) -> PathBuf {
        self.dir.join("launcher.ini")
    }
}

/// A folder's path with no `\` at its end, but for a drive's top: `D:\` stays, and `D:`, which is
/// the current folder of that drive, becomes it.
pub fn tidy_dir(dir: &str) -> String {
    let dir = dir.trim().trim_end_matches('\\');
    if dir.len() == 2 && dir.ends_with(':') { format!("{dir}\\") } else { dir.to_owned() }
}

/// What the game folder holds of the game's executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameExe {
    Ok,
    /// Under 1 MB: a placeholder.
    Empty(u64),
    /// Only in the cloud (OneDrive and the like): not on this PC.
    Cloud,
    Missing,
}

pub fn game_exe(dir: &str) -> GameExe {
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let dir = dir.trim();
    if dir.is_empty() {
        return GameExe::Missing;
    }
    let exe = Path::new(dir).join(GAME_EXE);
    let Ok(meta) = std::fs::metadata(&exe) else { return GameExe::Missing };
    if !meta.is_file() {
        return GameExe::Missing;
    }
    // SAFETY: a terminated path.
    let attributes = unsafe { GetFileAttributesW(wide_path(&exe).as_ptr()) };
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x40000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
    if attributes != INVALID_FILE_ATTRIBUTES && attributes & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0 {
        return GameExe::Cloud;
    }
    if meta.len() < 1 << 20 {
        return GameExe::Empty(meta.len());
    }
    GameExe::Ok
}

/// The game's textures for its own effects: some copies of the game lack the file, or hold a cut one,
/// and the game stops at its title screen (`+0x3e42541`).
pub const GRAPHICS_TEXTURES: &str = r"data\ttdb\graphics\ttdb_graphics.ttpf";
const GRAPHICS_TEXTURES_SIZE: u64 = 34_411_776;

/// Whether [`GRAPHICS_TEXTURES`] is missing or cut short in the game folder. A larger one is a mod's.
pub fn graphics_textures_bad(dir: &str) -> bool {
    std::fs::metadata(Path::new(dir.trim()).join(GRAPHICS_TEXTURES)).map_or(0, |m| m.len()) < GRAPHICS_TEXTURES_SIZE
}

/// The four parts of the version in `file`'s version resource; None where it has none.
pub fn file_version(file: &Path) -> Option<[u16; 4]> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW};
    let name = wide_path(file);
    // SAFETY: a terminated path; a buffer of the size asked for, aligned for the structure read
    // from it; the pointer returned lies in it.
    unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), std::ptr::null_mut());
        let mut data = vec![0u64; (size as usize).div_ceil(8)];
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
        if VerQueryValueW(data.as_ptr().cast(), wide("\\").as_ptr(), &mut at, &mut len) == 0 || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let v = at.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let part = |v: u32| [(v >> 16) as u16, v as u16];
        let ([a, b], [c, d]) = (part(v.dwFileVersionMS), part(v.dwFileVersionLS));
        Some([a, b, c, d])
    }
}

/// `"N bytes"` under 1 KB, else `"N KB"` with thousands separators.
pub fn format_bytes(n: u64) -> String {
    if n < 1024 { format!("{n} bytes") } else { format!("{} KB", thousands(n / 1024, ',')) }
}

pub fn thousands(n: u64, sep: char) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// The title id in the game folder's `MicrosoftGame.config` (8 hex digits, upper case).
pub fn title_id(game_dir: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(game_dir.trim()).join("MicrosoftGame.config")).ok()?;
    let at = text.find("<TitleId>")? + "<TitleId>".len();
    let end = text[at..].find("</TitleId>")? + at;
    let id = text[at..end].trim();
    (id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_ascii_uppercase())
}

/// `bytes` as the whole of `path`, never half of it: written to a file beside it, flushed to the
/// disk, then put in its place, so a crash or a power cut mid-write leaves the old file or the
/// new one, not an empty one (a choices file written in place could be lost so). Where it cannot
/// be put in place (another program holds the file without letting it be replaced), it is
/// written in place as before.
pub fn write_whole(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = bytes.as_ref();
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(name);
    let staged = (|| {
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if staged.is_ok() && std::fs::rename(&temp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&temp);
    std::fs::write(path, bytes)
}

/// Whether there is a file in `dir` or below it: looks no further than the first.
pub fn holds_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| match e.file_type() {
            Ok(t) if t.is_dir() => holds_files(&e.path()),
            Ok(_) => true,
            Err(_) => false,
        })
    })
}

/// The `larp.exe` processes the launcher runs for a question of its own (`adapter`, `zip-logs`,
/// `nv-profile`, the F10 settings' import and export) while they run: not the game.
static HELPERS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// `cmd` (a `larp.exe` helper command) run to its end, as `Command::output` runs it, without it
/// counting as the game meanwhile: `larp.exe adapter` at start was taken for a running game, and
/// "Close the game first" stood until the next look 15 s later.
pub fn helper_output(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    // From before the helper exists until its id is listed: the start-up look ran in that gap.
    STARTING.fetch_add(1, Ordering::SeqCst);
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let child = match child {
        Ok(child) => child,
        Err(e) => {
            STARTING.fetch_sub(1, Ordering::SeqCst);
            return Err(e);
        }
    };
    let id = child.id();
    if let Ok(mut h) = HELPERS.lock() {
        h.push(id);
    }
    STARTING.fetch_sub(1, Ordering::SeqCst);
    // A helper that hangs (a driver that does not answer) would hold whoever asked for good.
    let (done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if wait.recv_timeout(HELPER_TIME) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            end_processes(&[id]);
        }
    });
    let out = child.wait_with_output();
    drop(done);
    if let Ok(mut h) = HELPERS.lock() {
        h.retain(|&p| p != id);
    }
    out
}

/// `exe` (`larp.exe`) run with `args` as administrator, with no window, to its end: Windows asks
/// the player first. Nothing is said of how it went; the caller looks at what it was to do.
pub fn helper_elevated(exe: &Path, args: &str) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let (verb, file, args) = (wide("runas"), wide(&exe.display().to_string()), wide(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: terminated texts that outlive the call; the process's handle is closed after.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return;
        }
        let id = GetProcessId(info.hProcess);
        if let Ok(mut h) = HELPERS.lock() {
            h.push(id);
        }
        WaitForSingleObject(info.hProcess, HELPER_TIME.as_millis() as u32);
        if let Ok(mut h) = HELPERS.lock() {
            h.retain(|&p| p != id);
        }
        CloseHandle(info.hProcess);
    }
}

/// The longest a helper may take: zipping big logs on a slow disk stays well under it.
const HELPER_TIME: std::time::Duration = std::time::Duration::from_secs(180);

/// Helpers being started whose id is not listed yet.
static STARTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The game PLAY started ([`game_started`]): a child of the launcher's, yet never a helper.
static GAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Notes the game PLAY has just started, `id`.
pub fn game_started(id: u32) {
    GAME.store(id, std::sync::atomic::Ordering::SeqCst);
}

/// Whether a process named `larp.exe` (the game) runs; the launcher's own helpers
/// ([`helper_output`]) are not the game. While one is being started, a `larp.exe` of the
/// launcher's own that is not the game it started is that helper. Another window's helpers are told
/// by what they were asked ([`HELPER_COMMANDS`]).
pub fn game_running() -> bool {
    use std::sync::atomic::Ordering;
    // Asked before the processes are listed and after: a helper that starts or ends meanwhile is
    // known at one of the two. (Started first, then listed: the order [`helper_output`] goes by.)
    let known = || {
        let starting = STARTING.load(Ordering::SeqCst) > 0;
        (starting, HELPERS.lock().map(|h| h.clone()).unwrap_or_default())
    };
    let (starting, mut helpers) = known();
    let running = larp_processes();
    let (still_starting, more) = known();
    let starting = starting || still_starting;
    helpers.extend(more);
    let (me, game) = (std::process::id(), GAME.load(Ordering::SeqCst));
    running
        .iter()
        .any(|&(id, parent)| !helpers.contains(&id) && !(starting && parent == me && id != game) && !asks_a_question(id))
}

/// What `larp.exe` is asked by a launcher, any of them, that is not to run the game.
const HELPER_COMMANDS: &[&str] = &["adapter", "zip-logs", "nv-profile", "settings"];

/// Whether the process `id`, a `larp.exe`, was started for one of [`HELPER_COMMANDS`]. One whose
/// command line cannot be read is taken for the game.
fn asks_a_question(id: u32) -> bool {
    command_line(id).is_some_and(|line| first_argument(&line).is_some_and(|a| HELPER_COMMANDS.contains(&a.as_str())))
}

/// The first argument after the program's name, past the language ([`crate::play::share_args`]).
fn first_argument(line: &str) -> Option<String> {
    let line = line.trim_start();
    let rest = match line.strip_prefix('"') {
        Some(r) => r.split_once('"')?.1,
        None => line.split_once(char::is_whitespace)?.1,
    };
    let mut args = rest.split_whitespace();
    let first = args.next()?;
    let command = if first == "--lang" { args.nth(1)? } else { first };
    Some(command.trim_matches('"').to_owned())
}

/// The command line the process `id` was started with.
fn command_line(id: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, UNICODE_STRING};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(process: HANDLE, class: i32, out: *mut core::ffi::c_void, len: u32, needed: *mut u32) -> i32;
    }
    const COMMAND_LINE: i32 = 60;
    // Its header and the text after it: 32767 characters at most. In u64s, for the alignment.
    let mut buf = vec![0u64; (size_of::<UNICODE_STRING>() + 65536).div_ceil(8)];
    // SAFETY: opened for a query only and closed; the buffer holds what is said to be its size, and
    // the text the answer points to is in it.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let mut needed = 0;
        let status = NtQueryInformationProcess(process, COMMAND_LINE, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed);
        CloseHandle(process);
        if status < 0 {
            return None;
        }
        let text = &*buf.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(text.Buffer, usize::from(text.Length) / 2)))
    }
}

/// Every process named `larp.exe`: its id and its parent's, the launcher's helpers included.
fn larp_processes() -> Vec<(u32, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut ids = Vec::new();
    // SAFETY: a snapshot of our own, walked with a sized entry, closed at the end.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return ids;
        }
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case("larp.exe") {
                ids.push((entry.th32ProcessID, entry.th32ParentProcessID));
            }
            more = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    ids
}

/// The process ids of the running `larp.exe` processes whose program is `exe` (this folder's
/// game): a session that did not close keeps its files open, and a second game started over it
/// fails (the files in use).
pub fn game_processes_of(exe: &Path) -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let want = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    let mut found = Vec::new();
    // SAFETY: a snapshot of our own, walked with a sized entry; each process opened for a query
    // only and closed; all handles closed at the end.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case("larp.exe") {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if !h.is_null() {
                    let mut buf = [0u16; 1024];
                    let mut n = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0 {
                        let path = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
                        if path.canonicalize().unwrap_or(path) == want && !asks_a_question(entry.th32ProcessID) {
                            found.push(entry.th32ProcessID);
                        }
                    }
                    CloseHandle(h);
                }
            }
            more = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    found
}

/// Ends the processes `pids` and waits (up to 5 s each) until they are gone; the ones that could
/// not be ended.
pub fn end_processes(pids: &[u32]) -> Vec<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject};
    let mut left = Vec::new();
    for &pid in pids {
        // SAFETY: a process opened to end it and wait for it, closed after.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                left.push(pid);
                continue;
            }
            let ended = TerminateProcess(h, 1) != 0 && WaitForSingleObject(h, 5000) == 0;
            CloseHandle(h);
            if !ended {
                left.push(pid);
            }
        }
    }
    left
}

/// Opens `target` (a page's address, a folder) the way Explorer would.
pub fn open(target: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (verb, what) = (wide("open"), wide(target));
    // SAFETY: terminated strings.
    unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), what.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
}

/// An Explorer window with `file` selected.
pub fn show_in_folder(file: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(select_arg(file)).spawn();
}

/// `file` on the clipboard as a file (`CF_HDROP`, what Explorer's Copy puts there), so Ctrl+V
/// attaches it: in Discord, in a GitHub comment or issue, in a folder. False when the clipboard
/// could not be had (another program holding it open). Call from the window's thread: the
/// launcher's active window owns the clipboard, as `SetClipboardData` needs an owner.
pub fn copy_file(file: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows_sys::Win32::UI::Shell::DROPFILES;
    const CF_HDROP: u32 = 15;

    // DROPFILES, then the path in UTF-16, ended by two NULs (the end of the path and of the list).
    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0, 0]).collect();
    let head = std::mem::size_of::<DROPFILES>();
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, head + path.len() * 2);
        if mem.is_null() {
            return false;
        }
        let at = GlobalLock(mem).cast::<u8>();
        if at.is_null() {
            GlobalFree(mem);
            return false;
        }
        let drop = DROPFILES { pFiles: head as u32, pt: std::mem::zeroed(), fNC: 0, fWide: 1 };
        at.cast::<DROPFILES>().write_unaligned(drop);
        std::ptr::copy_nonoverlapping(path.as_ptr().cast::<u8>(), at.add(head), path.len() * 2);
        GlobalUnlock(mem);
        if OpenClipboard(GetActiveWindow()) == 0 {
            GlobalFree(mem);
            return false;
        }
        EmptyClipboard();
        // Once set, the memory is the clipboard's; freed here only if it was refused.
        let set = !SetClipboardData(CF_HDROP, mem).is_null();
        if !set {
            GlobalFree(mem);
        }
        CloseClipboard();
        set
    }
}

/// Explorer's `/select,"<file>"`, written as is. Passed as an ordinary argument, a path with a
/// space gets the whole of it quoted (`"/select,C:\a b\x.zip"`), which Explorer does not take: it
/// opens Documents with nothing selected. A Windows path holds no `"`.
fn select_arg(file: &Path) -> String {
    format!("/select,\"{}\"", file.display())
}

/// The buttons of a message box.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Ok,
    YesNo,
}

/// The mark of a dialog (shown in the launcher's window).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Info,
    Question,
    Warning,
    Error,
}

/// A settings `.ini` the user picks in Windows' file dialog: one to write (`save`: `name`
/// offered, a file already there asked about) or one to read (it must exist).
pub fn pick_ini(title: &str, name: &str, save: bool) -> Option<PathBuf> {
    pick_file(title,name,save,"ini","Settings (*.ini)\0*.ini\0All files (*.*)\0*.*\0\0")
}
fn pick_file(title:&str,name:&str,save:bool,extension:&str,pattern:&str)->Option<PathBuf>{
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };
    let title = wide(title);
    // Pairs of a name and its pattern, each ended by a zero, the list by one more.
    let filter: Vec<u16> = pattern.encode_utf16().collect();
    let ext = wide(extension);
    let mut file = vec![0u16; 1024];
    for (at, c) in name.encode_utf16().take(file.len() - 1).enumerate() {
        file[at] = c;
    }
    // SAFETY: a zeroed description is the dialog's "nothing set"; every pointer set in it lives
    // through the call, and `file` is as long as `nMaxFile` says.
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.lpstrDefExt = ext.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST };
        let ok = if save { GetSaveFileNameW(&mut ofn) } else { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file[..len])))
}

/// The folder the user picks (Windows' folder dialog), starting at `start` if it exists.
pub fn pick_folder(title: &str, start: &str) -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
    use windows_sys::Win32::UI::Shell::{
        BIF_NEWDIALOGSTYLE, BIF_NONEWFOLDERBUTTON, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW,
    };
    unsafe extern "system" fn callback(hwnd: windows_sys::Win32::Foundation::HWND, msg: u32, _l: isize, data: isize) -> i32 {
        const BFFM_INITIALIZED: u32 = 1;
        const BFFM_SETSELECTIONW: u32 = 0x0400 + 103;
        if msg == BFFM_INITIALIZED && data != 0 {
            // SAFETY: the dialog's window and the start path `pick_folder` keeps alive.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, data) };
        }
        0
    }
    let title = wide(title);
    let start_w = wide(start.trim());
    let has_start = !start.trim().is_empty() && Path::new(start.trim()).is_dir();
    // SAFETY: COM for this thread (already so where the window's library made it); a dialog
    // with terminated strings that live through it; the list it returns freed once.
    unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let info = BROWSEINFOW {
            // No owner: it runs on a thread of its own, the launcher's window going on.
            hwndOwner: std::ptr::null_mut(),
            pidlRoot: std::ptr::null_mut(),
            pszDisplayName: std::ptr::null_mut(),
            lpszTitle: title.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON,
            lpfn: Some(callback),
            lParam: if has_start { start_w.as_ptr() as isize } else { 0 },
            iImage: 0,
        };
        let list = SHBrowseForFolderW(&info);
        if list.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let ok = SHGetPathFromIDListW(list, buf.as_mut_ptr()) != 0;
        CoTaskMemFree(list as *const _);
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = String::from_utf16_lossy(&buf[..len]);
        Some(PathBuf::from(path.trim_end_matches('\\')))
    }
}

/// A Unix time as the user's short date and time (as .NET's `g` format gives it).
pub fn local_time(unix: i64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (unix.max(0) as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: sized structures; the user's locale by a null name.
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return unix.to_string();
        }
        let mut date = [0u16; 64];
        let mut time = [0u16; 64];
        let nd = GetDateFormatEx(std::ptr::null(), DATE_SHORTDATE, &local, std::ptr::null(), date.as_mut_ptr(), 64, std::ptr::null());
        let nt = GetTimeFormatEx(std::ptr::null(), TIME_NOSECONDS, &local, std::ptr::null(), time.as_mut_ptr(), 64);
        if nd <= 1 || nt <= 1 {
            return unix.to_string();
        }
        format!("{} {}", String::from_utf16_lossy(&date[..nd as usize - 1]), String::from_utf16_lossy(&time[..nt as usize - 1]))
    }
}

/// Seconds since 1970 now.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The local time now as `yyyyMMdd-HHmmss` (a metrics file's name).
pub fn stamp_now() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: a sized structure.
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_empty_folders_holds_no_files() {
        let dir = std::env::temp_dir().join(format!("larp-holds-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        assert!(!holds_files(&dir) && !holds_files(&dir.join("missing")));
        std::fs::write(dir.join("a").join("b").join("c"), "x").unwrap();
        assert!(holds_files(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The zip on the clipboard reads back as that one file, as Explorer's Copy puts it. Ignored:
    /// it replaces what the clipboard holds. `cargo test -- --ignored copy_file` runs it.
    #[test]
    #[ignore]
    fn copy_file_puts_the_file_on_the_clipboard() {
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
        use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};
        let file = std::env::temp_dir().join(format!("larp-logs clip {}.zip", std::process::id()));
        std::fs::write(&file, b"PK").expect("a file to copy");
        assert!(copy_file(&file), "the clipboard taken");
        let got = unsafe {
            assert_ne!(OpenClipboard(std::ptr::null_mut()), 0);
            let drop = GetClipboardData(15) as HDROP;
            let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
            let mut name = vec![0u16; 1024];
            let len = DragQueryFileW(drop, 0, name.as_mut_ptr(), name.len() as u32) as usize;
            CloseClipboard();
            (count, String::from_utf16_lossy(&name[..len]))
        };
        let _ = std::fs::remove_file(&file);
        assert_eq!(got, (1, file.display().to_string()));
    }

    #[test]
    fn bytes_and_thousands() {
        assert_eq!(format_bytes(512), "512 bytes");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5,120 KB");
        assert_eq!(thousands(1234567, '.'), "1.234.567");
    }

    #[test]
    fn the_game_folder_states() {
        let dir = std::env::temp_dir().join(format!("larp-launcher-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        assert_eq!(game_exe(""), GameExe::Missing);
        assert_eq!(game_exe(&d), GameExe::Missing);
        std::fs::write(dir.join(GAME_EXE), b"tiny").unwrap();
        assert_eq!(game_exe(&d), GameExe::Empty(4));
        std::fs::write(dir.join("MicrosoftGame.config"), "<Game><TitleId> 7952987a </TitleId></Game>").unwrap();
        assert_eq!(title_id(&d).as_deref(), Some("7952987A"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_whole_write_replaces_the_file_and_leaves_nothing_beside_it() {
        let dir = std::env::temp_dir().join(format!("larp-write-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ini = dir.join("launcher.ini");
        write_whole(&ini, "a = 1\r\n").unwrap();
        write_whole(&ini, "a = 2\r\n").unwrap();
        assert_eq!(std::fs::read_to_string(&ini).unwrap(), "a = 2\r\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Held open without leave to replace it (as an editor may): written in place.
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&ini).unwrap();
            write_whole(&ini, "a = 3\r\n").unwrap();
        }
        assert_eq!(std::fs::read_to_string(&ini).unwrap(), "a = 3\r\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_launchers_own_larp_helpers_are_not_the_game() {
        use std::sync::atomic::Ordering::SeqCst;
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
        const FIXTURE: &str = "LUMEGX_TEST_HELPER_BARRIER";
        const TEST: &str = "paths::tests::the_launchers_own_larp_helpers_are_not_the_game";
        if let Some(dir) = std::env::var_os(FIXTURE) {
            // Child mode: signal our exact PID, then remain alive until the parent releases us.
            // A failed/panicking parent cannot leave this fixture running indefinitely.
            let dir = Path::new(&dir);
            std::fs::write(dir.join("ready"), std::process::id().to_string()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !dir.join("release").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            return;
        }
        if game_running() {
            return; // This assertion is global; leave a real game untouched.
        }
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-helper-{}-{unique}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let exe = dir.join("larp.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let command = || {
            let mut c = std::process::Command::new(&exe);
            c.args(["--exact", TEST]).env(FIXTURE, &dir);
            c
        };
        let mut cmd = command();
        let helper = std::thread::spawn(move || helper_output(&mut cmd));
        // Do not guess that a two-second ping is still alive after a fixed sleep.
        // Require this exact PID in both the launcher's registry and the real ToolHelp snapshot.
        let deadline = Instant::now() + Duration::from_secs(15);
        let listed = loop {
            let id = std::fs::read_to_string(dir.join("ready")).ok().and_then(|s| s.parse::<u32>().ok());
            if let Some(id) = id
                && HELPERS.lock().unwrap().contains(&id)
                && larp_processes().contains(&(id, std::process::id()))
            {
                break Some(id);
            }
            if helper.is_finished() || Instant::now() >= deadline { break None; }
            std::thread::sleep(Duration::from_millis(20));
        };
        let counted_as_game = game_running();
        std::fs::write(dir.join("release"), b"").unwrap();
        let output = helper.join().unwrap().unwrap();
        assert!(output.status.success(), "helper failed: {}", String::from_utf8_lossy(&output.stderr));
        let id = listed.expect("live fixture PID not present in both HELPERS and ToolHelp");
        assert!(!counted_as_game, "a registered helper counted as the game");
        assert!(!HELPERS.lock().unwrap().contains(&id), "completed helper remained registered");

        // Check the startup gap while an independently spawned, unregistered fixture is live.
        std::fs::remove_file(dir.join("ready")).unwrap();
        std::fs::remove_file(dir.join("release")).unwrap();
        struct Starting;
        impl Drop for Starting {
            fn drop(&mut self) { STARTING.fetch_sub(1, SeqCst); }
        }
        STARTING.fetch_add(1, SeqCst);
        let guard = Starting;
        let mut early = command().spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let found = loop {
            if larp_processes().contains(&(early.id(), std::process::id())) { break true; }
            if early.try_wait().unwrap().is_some() || Instant::now() >= deadline { break false; }
            std::thread::sleep(Duration::from_millis(20));
        };
        let in_gap = game_running();
        std::fs::write(dir.join("release"), b"").unwrap();
        let status = early.wait().unwrap();
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found && status.success(), "startup-gap fixture not observed alive");
        assert!(!in_gap, "a helper not yet registered counted as the game");
    }

    #[test]
    fn another_windows_helper_is_told_by_its_command_line() {
        let first = |l: &str| first_argument(l);
        assert_eq!(first(r#""C:\Meus jogos\bin\larp.exe" adapter"#).as_deref(), Some("adapter"));
        assert_eq!(first(r#"larp.exe  nv-profile --mb 2048"#).as_deref(), Some("nv-profile"));
        assert_eq!(first(r#""C:\a\larp.exe" run "D:\adapter""#).as_deref(), Some("run"));
        assert_eq!(first("larp.exe"), None);
        assert_eq!(first("larp.exe --lang pt settings export").as_deref(), Some("settings"));
        assert_eq!(first("larp.exe --lang pt run D:\\x").as_deref(), Some("run"));
        // Read from a process that runs: under another name, so that no other test takes it for a game.
        let mut wait = std::process::Command::new("cmd").args(["/c", "ping -n 3 127.0.0.1 >nul"]).spawn().unwrap();
        let line = command_line(wait.id());
        let _ = wait.kill();
        let _ = wait.wait();
        assert_eq!(first(&line.unwrap()).as_deref(), Some("/c"));
    }

    #[test]
    fn a_missing_or_cut_texture_file_is_found() {
        let dir = std::env::temp_dir().join(format!("larp-launcher-ttdb-{}", std::process::id()));
        let file = dir.join(GRAPHICS_TEXTURES);
        let at = dir.to_str().unwrap();
        assert!(graphics_textures_bad(at));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(GRAPHICS_TEXTURES_SIZE - 1).unwrap();
        assert!(graphics_textures_bad(at));
        f.set_len(GRAPHICS_TEXTURES_SIZE).unwrap();
        assert!(!graphics_textures_bad(at));
        drop(f);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explorer_is_given_the_path_quoted_after_select() {
        assert_eq!(select_arg(Path::new("C:\\Games\\LumeGX 1.0.9\\logs\\larp-logs-5.zip")), "/select,\"C:\\Games\\LumeGX 1.0.9\\logs\\larp-logs-5.zip\"");
    }
}
