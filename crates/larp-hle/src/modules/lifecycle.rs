//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first suspends it (its suspend
//! routines run, and it has a second to save) and then ends the process.
//! Closing the title's window does the same here; a new launch then starts
//! `larp` again, which waits for this process to be gone.
//!
//! Before it suspends a title the console constrains it (another program has
//! the screen), and tells it so by a notification of its own
//! ([`RegisterAppConstrainedChangeNotification`]). The title's suspend routine
//! waits for that with no limit (title+0x2217DE0, for the state 8 that only its
//! constrained routine, +0x2217C90, starts the way to), so both are called here,
//! in that order.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

type Routine = extern "system" fn(quiesced: u8, context: *mut c_void);

/// Registration id, routine and context of each routine for one notification.
type Routines = Mutex<Vec<(usize, Routine, usize)>>;

/// The suspend routines.
static ROUTINES: Routines = Mutex::new(Vec::new());
/// The routines told that the title is constrained.
static CONSTRAINED: Routines = Mutex::new(Vec::new());

fn locked(routines: &Routines) -> MutexGuard<'_, Vec<(usize, Routine, usize)>> {
    routines.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the title may take to be constrained: it is by a frame of its main
/// loop, so where that stands still (a blocking load) nothing would come.
const CONSTRAIN_DEADLINE: Duration = Duration::from_secs(1);
/// How long its suspend routines may run once it is. The console gives a second;
/// a PC's disk and card may take longer over what the title writes there.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(4);
/// How long the end waits for a save being written.
const SAVE_DEADLINE: Duration = Duration::from_secs(3);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(&ROUTINES, routine, context, registration)
}

/// The routine is called with 1 as the title is constrained, 0 as it no longer is.
pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(&CONSTRAINED, routine, context, registration)
}

fn register(routines: &Routines, routine: Option<Routine>, context: *mut c_void, registration: *mut usize) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    locked(routines).push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    locked(&ROUTINES).retain(|&(id, ..)| id != registration);
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    locked(&CONSTRAINED).retain(|&(id, ..)| id != registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("larp.wndproc");

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    rename(hwnd, parent);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    rename(hwnd, parent);
    hwnd
}

/// The name `larp_gpu::name_window` gave for the title's window, over the title's own, before
/// anything outside reads it.
fn rename(hwnd: HWND, parent: HWND) {
    if hwnd.is_null() || !parent.is_null() {
        return;
    }
    if let Some(name) = larp_gpu::window_name() {
        let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a window this thread just created, and a NUL-terminated text.
        unsafe { wm::SetWindowTextW(hwnd, name.as_ptr()) };
    }
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches).
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let fitted = fit_into(&area, width, height);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::debug!(width, height, to = ?fitted, "title window: fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
    }
    super::theme::apply(hwnd);
    super::gameinput::mnk::register_raw_mouse(hwnd);
}

/// Mouse and keyboard's share of the window's messages
/// (`super::gameinput::mnk`): `Some` answers the message, the title does not see it.
fn mouse_and_keyboard(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    use super::gameinput::mnk;
    if !mnk::enabled() {
        return None;
    }
    match message {
        wm::WM_INPUT if mnk::mouse_captured() => {
            mnk::on_raw_input(lparam);
            return Some(0);
        }
        wm::WM_SETCURSOR if mnk::native_mouse_enabled() && (lparam & 0xffff) == wm::HTCLIENT as isize => {
            // SAFETY: plain cursor calls on the window's thread.
            unsafe {
                wm::SetCursor(if mnk::mouse_captured() {
                    std::ptr::null_mut()
                } else {
                    wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)
                });
            }
            return Some(1);
        }
        wm::WM_LBUTTONDOWN | wm::WM_LBUTTONUP | wm::WM_RBUTTONDOWN | wm::WM_RBUTTONUP | wm::WM_MBUTTONDOWN
        | wm::WM_MBUTTONUP => {
            if mnk::on_button(message) {
                return Some(0);
            }
        }
        wm::WM_KILLFOCUS | wm::WM_NCDESTROY => mnk::on_focus_lost(),
        wm::WM_MOVE | wm::WM_SIZE => mnk::refresh_cursor_clip(hwnd),
        wm::WM_KEYDOWN if (lparam & (1 << 30)) == 0 => match wparam as u32 {
            mnk::VK_TOGGLE => {
                mnk::toggle_capture();
                return Some(0);
            }
            mnk::VK_SENS_DOWN if mnk::native_mouse_enabled() => {
                mnk::adjust_mouse_sensitivity(1.0 / 1.15);
            }
            mnk::VK_SENS_UP if mnk::native_mouse_enabled() => {
                mnk::adjust_mouse_sensitivity(1.15);
            }
            _ => {}
        },
        _ => {}
    }
    None
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // A user close (close button, Alt+F4, window or taskbar menu); a
    // console title never sees one, nor a WM_CLOSE from it.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // Alt+Enter is the layer's (a console title has no such key): the
    // window the picture is shown in becomes a borderless one over its
    // monitor, or goes back.
    if message == wm::WM_SETTINGCHANGE {
        super::theme::apply_for_setting(hwnd, lparam);
    }
    if larp_gpu::alt_enter(hwnd, message, wparam, lparam) {
        return 0;
    }
    // The name the layer gives the window, kept from the title's procedure: an ANSI one, which
    // makes a `?` of a character its code page lacks.
    if message == wm::WM_SETTEXT && larp_gpu::window_name().is_some() {
        // SAFETY: the window's own message, answered as the system does.
        return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // The settings menu's own, while it is open. The built-in mouse and keyboard first lets the
    // mouse go for it, which it does at any message.
    if crate::settings::is_open() {
        if !super::gameinput::mnk::enabled() {
            super::gameinput::mouse::handle_window_message(hwnd, wm::WM_NULL, 0, 0);
        }
        if let Some(answer) = crate::settings::menu_mouse(hwnd, message, wparam, lparam) {
            return answer;
        }
    }
    // Darner's mouse and keyboard (`LARP_MNK=1`) take the window's mouse and key messages
    // in place of the built-in mouse and keyboard, which then sees none of them.
    if let Some(answer) = mouse_and_keyboard(hwnd, message, wparam, lparam) {
        return answer;
    }
    if !super::gameinput::mnk::enabled() && super::gameinput::mouse::handle_window_message(hwnd, message, wparam, lparam) {
        return 0;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    }
}

/// The layer's own window (shown where the title's is not visible) closed: ends the title as
/// closing the title's window does. A WM_CLOSE from elsewhere (the task manager) counts too: the
/// default handling would destroy the window and leave the title running unseen. True for a
/// close, which goes no further: the window stays until the process ends.
pub(crate) fn own_window_closed(message: u32, wparam: usize) -> bool {
    let close = message == wm::WM_CLOSE || (message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize);
    if close {
        end_title("window closed", Box::new(|| {}));
    }
    close
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let constrain = locked(&CONSTRAINED).clone();
    let suspend = locked(&ROUTINES).clone();
    tracing::info!(routines = suspend.len(), constrained = constrain.len(), "title: suspending ({why})");
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("title: ending ({how})");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    let (constrained, is_constrained) = std::sync::mpsc::channel::<()>();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        larp_gpu::threadpol::name("larp: title suspend routines");
        super::placement::title_thread();
        let start = Instant::now();
        call(constrain);
        let _ = constrained.send(());
        let took = start.elapsed().as_millis() as u64;
        call(suspend);
        tracing::info!(constrain_ms = took, suspend_ms = start.elapsed().as_millis() as u64 - took, "title: suspended");
        finish("suspended");
    });
    std::thread::spawn(move || {
        larp_gpu::threadpol::name("larp: suspend deadline");
        if is_constrained.recv_timeout(CONSTRAIN_DEADLINE).is_err() {
            return late("did not get ready to suspend in time");
        }
        std::thread::sleep(SUSPEND_DEADLINE);
        late("did not finish suspending in time");
    });
}

fn call(routines: Vec<(usize, Routine, usize)>) {
    for (_, routine, context) in routines {
        routine(1, context as *mut c_void);
    }
}

/// Set in the environment of a relaunched `larp`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "LARP_RELAUNCHED_FROM";

/// Starts `larp` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunch: started"),
        Err(e) => tracing::warn!(%e, "relaunch: failed, the title just ends"),
    }
}

/// In a relaunched `larp`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // The title ends with its last save whole on the disk, not only the one before.
    if !super::xgamesave::settle(SAVE_DEADLINE) {
        tracing::warn!("title: a save was still being written as the game ended: the one before it is kept");
    }
    // Compiled host pipelines kept for the next run.
    larp_gpu::pipeline::save_pipeline_cache();
    larp_core::runlog::ended();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A title as this one: its suspend waits, with no limit, for what only its
    /// constrained routine does.
    #[test]
    fn a_title_is_constrained_before_it_is_suspended() {
        static STATE: AtomicUsize = AtomicUsize::new(2);
        extern "system" fn constrained(on: u8, _: *mut c_void) {
            assert_eq!((on, STATE.swap(8, Ordering::SeqCst)), (1, 2));
        }
        extern "system" fn suspend(on: u8, _: *mut c_void) {
            assert_eq!((on, STATE.swap(0x20, Ordering::SeqCst)), (1, 8), "it would wait here");
        }
        let (mut a, mut b) = (0usize, 0usize);
        let null = std::ptr::null_mut();
        assert_eq!(RegisterAppStateChangeNotification(Some(suspend), null, &mut a), 0);
        assert_eq!(RegisterAppConstrainedChangeNotification(Some(constrained), null, &mut b), 0);
        assert_eq!(RegisterAppConstrainedChangeNotification(None, null, &mut b), ERROR_INVALID_PARAMETER);
        assert_ne!(a, b);
        call(locked(&CONSTRAINED).clone());
        call(locked(&ROUTINES).clone());
        assert_eq!(STATE.load(Ordering::SeqCst), 0x20);
        // Each registration takes away its own only.
        UnregisterAppConstrainedChangeNotification(a);
        assert_eq!((locked(&CONSTRAINED).len(), locked(&ROUTINES).len()), (1, 1));
        UnregisterAppConstrainedChangeNotification(b);
        UnregisterAppStateChangeNotification(a);
        assert!(locked(&CONSTRAINED).is_empty() && locked(&ROUTINES).is_empty());
    }
}
