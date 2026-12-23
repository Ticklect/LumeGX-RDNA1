//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_NOTIMPL, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Who waits for the value to reach theirs. A signal stores the value and
    /// tells them under this lock.
    waiters: Mutex<Vec<(u64, Waiter)>>,
}

/// One that waits for a fence, told by the signal that gets there.
enum Waiter {
    /// An event of the title's to set (its handle as an integer).
    Event(usize),
    /// A [`FenceWait`]'s mark; one that is gone waits no more.
    Mark(Weak<AtomicBool>),
}

/// A reference of the layer's own on a fence that something of ours still
/// waits for or will signal: the title may let go of its last one meanwhile.
/// (Found by larp, 6e1c82a24.)
pub(crate) struct FenceRef(usize);

impl FenceRef {
    pub(crate) fn new(this: This) -> FenceRef {
        object::add_ref(this);
        FenceRef(this as usize)
    }

    pub(crate) fn this(&self) -> This {
        self.0 as This
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.this());
    }
}

/// A wait of the layer's own (a queue's, `crate::queue`): met once the fence
/// has reached its value since the wait was made, wherever the fence stands
/// when it is looked at. Several signals can come between two looks (those
/// behind one landing are set in a row), and one that lowers the fence does
/// not take back what an earlier one met. (Found by larp, 8644240da.)
pub(crate) struct FenceWait {
    pub(crate) fence: FenceRef,
    pub(crate) value: u64,
    reached: Arc<AtomicBool>,
}

impl FenceWait {
    /// A wait for `this` to reach `value`; none if it is there now, unless
    /// the wait has a place to take in a line (`always`).
    pub(crate) fn new(this: This, value: u64, always: bool) -> Option<FenceWait> {
        let fence = fence(this);
        let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if !always && fence.value.load(Ordering::Acquire) >= value {
            return None;
        }
        let reached = Arc::new(AtomicBool::new(false));
        // (Waits met by a list's write into the fence, or passed at a
        // present, leave their marks: they go here and at a signal.)
        waiters.retain(|(_, w)| !matches!(w, Waiter::Mark(m) if m.strong_count() == 0));
        waiters.push((value, Waiter::Mark(Arc::downgrade(&reached))));
        Some(FenceWait { fence: FenceRef::new(this), value, reached })
    }

    /// Whether a signal got there, or the fence is there now (a list's
    /// bottom-of-pipe write into it is no signal).
    pub(crate) fn met(&self) -> bool {
        self.reached.load(Ordering::Acquire) || value(self.fence.this()) >= self.value
    }
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
    });
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

type WakeAddress = unsafe extern "system" fn(*const c_void);
type WaitAddress = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

struct AddressWait {
    wake: Option<WakeAddress>,
    wait: Option<WaitAddress>,
}

fn address_wait() -> &'static AddressWait {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    static API: OnceLock<AddressWait> = OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        // SAFETY: NUL-terminated library and procedure names. A loaded
        // API set remains available for the life of the process.
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return AddressWait { wake: None, wait: None };
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            AddressWait {
                wake: GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WakeAddress>(proc)),
                wait: GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WaitAddress>(proc)),
            }
        }
    })
}

pub(crate) fn wake_address(addr: *const c_void) {
    if let Some(wake) = address_wait().wake {
        // SAFETY: the live address is a key for waking blocked threads.
        unsafe { wake(addr) };
    }
}

/// Wait for a value change, or the timeout if address waits are unavailable.
///
/// # Safety
///
/// `addr` and `cmp` must be valid, readable, and properly aligned for `size`
/// bytes for the full duration of the call, and `size` must be one of the
/// widths accepted by `WaitOnAddress` (1, 2, 4, or 8 bytes).
pub unsafe fn wait_on_address(addr: *const c_void, cmp: *const c_void, size: usize, timeout_ms: u32) -> bool {
    if let Some(wait) = address_wait().wait {
        // SAFETY: the caller passes live equally sized values.
        unsafe { wait(addr, cmp, size, timeout_ms) != 0 }
    } else {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(timeout_ms)));
        false
    }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}
/// The title's call: the value.
extern "system" fn completed(this: This) -> u64 {
    let _zone = larp_tracy::zone_fine!("fence: completed value");
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = larp_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        if !event.is_null() {
            set_event(event as usize);
        }
        return S_OK;
    }
    if event.is_null() {
        // With submissions sent to the card and not waited for
        // (`crate::host::late`) the signal may be behind them: they are
        // settled, which sets it.
        if crate::host::late() {
            drop(waiters);
            if reached_by(this, value, crate::host::settle_for_fence) {
                return S_OK;
            }
            tracing::warn!(value, "fence: a blocking wait (no event) is not implemented; refused");
            return E_NOTIMPL;
        }
        // shortcut: a null event means "block until reached"; nothing can
        // reach it while no GPU work runs, so fail instead of hanging.
        tracing::warn!(value, "fence: a blocking wait (no event) is not implemented; refused");
        return E_NOTIMPL;
    }
    waiters.push((value, Waiter::Event(event as usize)));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Whether the fence reaches `value` by what `settle` does, at its end or on
/// the way.
fn reached_by(this: This, value: u64, settle: impl FnOnce()) -> bool {
    let Some(wait) = FenceWait::new(this, value, false) else { return true };
    settle();
    wait.met()
}
/// Moves the fence to `value` and tells those that waited for it.
pub(crate) fn set(this: This, value: u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    fence.value.store(value, Ordering::Release);
    wake_address((&raw const fence.value).cast());
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|(wanted, waiter)| {
        let reached = *wanted <= value;
        match waiter {
            Waiter::Event(event) => {
                if reached {
                    set_event(*event);
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::fence_set(*event);
                }
                !reached
            }
            Waiter::Mark(mark) => match mark.upgrade() {
                Some(mark) if reached => {
                    mark.store(true, Ordering::Release);
                    false
                }
                mark => mark.is_some(),
            },
        }
    });
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn made() -> This {
        let mut out: This = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], &mut out), S_OK);
        out
    }

    /// The references on a fence that is still there.
    pub(crate) fn references(f: This) -> u32 {
        object::add_ref(f);
        release(f)
    }

    #[test]
    fn a_value_reached_for_a_moment_meets_a_wait() {
        let f = made();
        let wait = FenceWait::new(f, 10, false).expect("not there yet");
        let higher = FenceWait::new(f, 11, false).expect("not there yet");
        set(f, 10);
        set(f, 5);
        assert_eq!(value(f), 5);
        assert!(wait.met());
        assert!(!higher.met());
        // A wait made now waits for the next time.
        assert!(!FenceWait::new(f, 10, false).expect("lowered again").met());
        // A list writes the value itself: no signal.
        fence(f).value.store(11, Ordering::Release);
        assert!(higher.met());
        assert!(FenceWait::new(f, 11, false).is_none());
        // One with a place in a line is made all the same.
        assert!(FenceWait::new(f, 11, true).expect("asked for always").met());
        release(f);
    }

    #[test]
    fn a_blocking_wait_sees_a_value_reached_for_a_moment() {
        let f = made();
        assert!(reached_by(f, 10, || {
            set(f, 10);
            set(f, 5);
        }));
        assert!(!reached_by(f, 10, || set(f, 6)));
        release(f);
    }

    #[test]
    fn waits_that_are_gone_leave_no_marks() {
        let f = made();
        for _ in 0..4 {
            drop(FenceWait::new(f, 10, false));
        }
        assert_eq!(fence(f).waiters.lock().unwrap().len(), 1);
        set(f, 1);
        assert!(fence(f).waiters.lock().unwrap().is_empty());
        release(f);
    }
}
