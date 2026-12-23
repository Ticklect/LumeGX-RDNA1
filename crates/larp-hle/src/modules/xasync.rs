//! XTaskQueue and XAsync: the runtime's callback queues and async-call
//! blocks, served as the task-queue provider's object from `QueryApiImpl`.
//!
//! As documented for the public API: a queue has a work port and a
//! completion port, each dispatched manually (the title calls dispatch),
//! on a thread pool, serialised on one thread, or immediately on the
//! submitting thread. A null queue handle means the process queue. An
//! async block's system area holds its status and result size, so both
//! stay readable after our state for the call is gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

use super::xgameruntime::{Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing};

/// The task-queue provider; it is also the interface id titles ask for.
pub const PROVIDER: Guid = Guid {
    data1: 0x073b_7dcb,
    data2: 0x1fcf,
    data3: 0x4030,
    data4: [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
};

pub const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
pub const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_NOT_SUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;
pub const E_ILLEGAL_METHOD_CALL: HRESULT = 0x8000_000E_u32 as i32;

const WORK: u32 = 0;
const COMPLETION: u32 = 1;
const INFINITE: u32 = u32::MAX;

type Callback = extern "system" fn(*mut c_void, bool);
type MonitorCallback = extern "system" fn(*mut c_void, *const Queue, u32);
type TerminatedCallback = extern "system" fn(*mut c_void);
type CompletionRoutine = extern "system" fn(*mut AsyncBlock);
type Provider = extern "system" fn(u32, *const ProviderData) -> HRESULT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Manual,
    ThreadPool,
    Serialized,
    Immediate,
}

impl Mode {
    fn from_raw(mode: u32) -> Option<Mode> {
        [
            Mode::Manual,
            Mode::ThreadPool,
            Mode::Serialized,
            Mode::Immediate,
        ]
        .get(mode as usize)
        .copied()
    }
}

/// What a port runs (addresses, so tasks can cross threads).
#[derive(Clone)]
enum Task {
    /// A title callback and its context.
    Callback { context: usize, callback: Callback },
    /// The completion routine of the call that was on a block, as it was
    /// before the title was told the call is over ([`complete_call`]).
    Completion { block: usize, routine: CompletionRoutine },
    /// The work of a call, for that call only: once it is over another may
    /// be on its block ([`XAsyncSchedule`]).
    Work { block: usize, call: Arc<Call> },
}

impl Task {
    fn new(context: *mut c_void, callback: Callback) -> Task {
        Task::Callback { context: context as usize, callback }
    }

    fn run(self, canceled: bool) {
        match self {
            Task::Callback { context, callback } => callback(context as *mut c_void, canceled),
            Task::Completion { block, routine } => routine(block as *mut AsyncBlock),
            Task::Work { block, call } => do_work(call, block as *mut AsyncBlock, canceled),
        }
    }
}

struct Port {
    mode: Mode,
    held: Mutex<Held>,
    ready: Condvar,
    /// A task of the port has run.
    ended: Condvar,
}

/// A port's tasks, each with the queue it was submitted to ([`Queue::id`]): several queues can
/// share a port, and one that is terminated ends its own tasks only.
#[derive(Default)]
struct Held {
    tasks: VecDeque<(u64, Task)>,
    /// Those that run now, with their thread.
    running: Vec<(u64, ThreadId)>,
}

impl Port {
    fn new(mode: Mode) -> Arc<Port> {
        let port = Arc::new(Port {
            mode,
            held: Mutex::default(),
            ready: Condvar::new(),
            ended: Condvar::new(),
        });
        if mode == Mode::Serialized {
            // The worker ends once it holds the last reference (every queue
            // using the port is closed) and nothing is left to run.
            let worker = port.clone();
            std::thread::spawn(move || {
                larp_gpu::threadpol::name("xasync: serialized port");
                super::placement::title_thread();
                loop {
                    match worker.take(1000, || false) {
                        Some((queue, task)) => worker.run(queue, task),
                        None if Arc::strong_count(&worker) == 1 => break,
                        None => {}
                    }
                }
            });
        }
        port
    }

    /// Puts a task on the port, or gives it back where `open` (asked under the port's lock)
    /// says its queue takes none. [`Port::start`] is what makes it run then: the task itself on
    /// an immediate port, which counts as running from here on.
    fn put(&self, queue: u64, task: Task, open: impl Fn() -> bool) -> Result<Option<Task>, Task> {
        let mut held = lock(&self.held);
        if !open() {
            return Err(task);
        }
        if self.mode == Mode::Immediate {
            held.running.push((queue, std::thread::current().id()));
            return Ok(Some(task));
        }
        held.tasks.push_back((queue, task));
        Ok(None)
    }

    fn start(self: &Arc<Self>, queue: u64, immediate: Option<Task>) {
        match (self.mode, immediate) {
            (_, Some(task)) => self.run(queue, task),
            (Mode::ThreadPool, None) => POOL.submit(self.clone()),
            (_, None) => self.ready.notify_one(),
        }
    }

    /// Runs a task that is counted as running (by [`Port::take`] or [`Port::put`]).
    fn run(&self, queue: u64, task: Task) {
        task.run(false);
        let me = (queue, std::thread::current().id());
        let mut held = lock(&self.held);
        if let Some(i) = held.running.iter().position(|r| *r == me) {
            held.running.swap_remove(i);
        }
        drop(held);
        self.ended.notify_all();
    }

    /// Waits until no task of `queue` runs on the port, those on thread `but` aside; false if
    /// one still does after `most`.
    fn idle(&self, queue: u64, but: Option<ThreadId>, most: Duration) -> bool {
        let busy = |held: &mut Held| held.running.iter().any(|&(q, thread)| q == queue && Some(thread) != but);
        let waited = self.ended.wait_timeout_while(lock(&self.held), most, busy);
        !waited.unwrap_or_else(|e| e.into_inner()).1.timed_out()
    }

    /// The next queued task, waiting up to `timeout_ms`, or until `ended`
    /// (checked whenever the port is woken) says no task will come. It
    /// counts as running from here on: [`Port::run`] is for it.
    fn take(&self, timeout_ms: u32, ended: impl Fn() -> bool) -> Option<(u64, Task)> {
        let waiting = |held: &mut Held| held.tasks.is_empty() && !ended();
        let held = lock(&self.held);
        let mut held = if timeout_ms == INFINITE {
            self.ready
                .wait_while(held, waiting)
                .unwrap_or_else(|e| e.into_inner())
        } else {
            let timeout = Duration::from_millis(timeout_ms.into());
            self.ready
                .wait_timeout_while(held, timeout, waiting)
                .unwrap_or_else(|e| e.into_inner())
                .0
        };
        let (queue, task) = held.tasks.pop_front()?;
        held.running.push((queue, std::thread::current().id()));
        Some((queue, task))
    }
}

/// The thread pool behind thread-pool ports: idle workers are reused, and a
/// new one starts whenever more tasks wait than workers idle, so a callback
/// that blocks on another never starves it. Workers stay for reuse.
struct Pool {
    /// A port for each task put on it (none is left there if it was
    /// cancelled meanwhile), and the number of idle workers.
    state: Mutex<(VecDeque<Arc<Port>>, usize)>,
    ready: Condvar,
}

static POOL: Pool = Pool {
    state: Mutex::new((VecDeque::new(), 0)),
    ready: Condvar::new(),
};

impl Pool {
    fn submit(&'static self, port: Arc<Port>) {
        let mut state = lock(&self.state);
        state.0.push_back(port);
        if state.0.len() > state.1 {
            std::thread::spawn(move || {
                larp_gpu::threadpol::name("xasync: worker");
                super::placement::title_thread();
                self.work()
            });
        } else {
            self.ready.notify_one();
        }
    }

    fn work(&self) {
        let mut state = lock(&self.state);
        loop {
            while state.0.is_empty() {
                state.1 += 1;
                state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
                state.1 -= 1;
            }
            let port = state.0.pop_front();
            drop(state);
            if let Some(port) = port
                && let Some((queue, task)) = port.take(0, || false)
            {
                port.run(queue, task);
            }
            state = lock(&self.state);
        }
    }
}

/// A queue handle is `Arc::into_raw` of this; duplicating and closing a
/// handle add and drop a reference.
pub struct Queue {
    /// Its own among all queues ([`Held`]).
    id: u64,
    ports: [Arc<Port>; 2],
    /// Tasks submitted with a delay that is not over, by a number each.
    delayed: Mutex<HashMap<u64, (u32, Task)>>,
    monitors: Mutex<Vec<(u64, usize, usize)>>,
    terminated: AtomicBool,
}

impl Queue {
    fn new(ports: [Arc<Port>; 2]) -> Arc<Queue> {
        Arc::new(Queue {
            id: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            ports,
            delayed: Mutex::default(),
            monitors: Mutex::default(),
            terminated: AtomicBool::new(false),
        })
    }

    fn submit(self: &Arc<Self>, port: u32, delay_ms: u32, task: Task) -> HRESULT {
        if port > COMPLETION {
            return E_INVALIDARG;
        }
        let open = || !self.terminated.load(Ordering::Acquire);
        if delay_ms == 0 {
            let Ok(immediate) = self.ports[port as usize].put(self.id, task, open) else {
                return E_ABORT;
            };
            self.deliver(port, immediate);
        } else {
            let number = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            {
                // (Under the lock [`XTaskQueueTerminate`] empties it with, after the flag.)
                let mut delayed = lock(&self.delayed);
                if !open() {
                    return E_ABORT;
                }
                delayed.insert(number, (port, task));
            }
            let queue = self.clone();
            std::thread::spawn(move || {
                larp_gpu::threadpol::name("xasync: delivery");
                // (It delivers: the title's monitor callbacks, and an immediate port's task.)
                super::placement::title_thread();
                std::thread::sleep(Duration::from_millis(delay_ms.into()));
                // From one lock into the other, so that a terminate finds it in one of them.
                let immediate = {
                    let mut delayed = lock(&queue.delayed);
                    let Some((_, task)) = delayed.remove(&number) else { return };
                    queue.ports[port as usize].put(queue.id, task, || true)
                };
                if let Ok(immediate) = immediate {
                    queue.deliver(port, immediate);
                }
            });
        }
        S_OK
    }

    /// Starts what was put on the port, and tells the monitors.
    fn deliver(self: &Arc<Self>, port: u32, immediate: Option<Task>) {
        self.ports[port as usize].start(self.id, immediate);
        // Copied out: a monitor may unregister itself.
        let monitors = lock(&self.monitors).clone();
        for (_, context, callback) in monitors {
            // SAFETY: stored from a `MonitorCallback` in `register_monitor`.
            let callback: MonitorCallback = unsafe { std::mem::transmute(callback) };
            callback(context as *mut c_void, Arc::as_ptr(self), port);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process queue: `None` until first used (then a thread-pool queue),
/// `Some(None)` once the title clears it.
static PROCESS_QUEUE: Mutex<Option<Option<Arc<Queue>>>> = Mutex::new(None);

fn process_queue() -> Option<Arc<Queue>> {
    lock(&PROCESS_QUEUE)
        .get_or_insert_with(|| {
            Some(Queue::new([
                Port::new(Mode::ThreadPool),
                Port::new(Mode::ThreadPool),
            ]))
        })
        .clone()
}

/// A new reference to the queue behind `handle` (null: the process queue).
fn queue(handle: *const Queue) -> Option<Arc<Queue>> {
    if handle.is_null() {
        return process_queue();
    }
    // SAFETY: a handle we returned, which the title has not closed.
    unsafe {
        Arc::increment_strong_count(handle);
        Some(Arc::from_raw(handle))
    }
}

pub fn XTaskQueueCreate(work: u32, completion: u32, out: *mut *const Queue) -> HRESULT {
    let (Some(work), Some(completion)) = (Mode::from_raw(work), Mode::from_raw(completion)) else {
        return E_INVALIDARG;
    };
    if out.is_null() {
        return E_INVALIDARG;
    }
    let queue = Queue::new([Port::new(work), Port::new(completion)]);
    // SAFETY: checked non-null; the title passes room for a handle.
    unsafe { out.write(Arc::into_raw(queue)) };
    S_OK
}

/// A port handle points at the port, which its queue keeps alive.
pub fn XTaskQueueGetPort(handle: *const Queue, port: u32, out: *mut *const c_void) -> HRESULT {
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    if port > COMPLETION || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(Arc::as_ptr(&queue.ports[port as usize]).cast()) };
    S_OK
}

pub fn XTaskQueueCreateComposite(
    work: *const c_void,
    completion: *const c_void,
    out: *mut *const Queue,
) -> HRESULT {
    if work.is_null() || completion.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let port = |p: *const c_void| {
        // SAFETY: a port handle from `XTaskQueueGetPort`, whose queue is open.
        unsafe {
            Arc::increment_strong_count(p.cast::<Port>());
            Arc::from_raw(p.cast::<Port>())
        }
    };
    let queue = Queue::new([port(work), port(completion)]);
    // SAFETY: checked non-null.
    unsafe { out.write(Arc::into_raw(queue)) };
    S_OK
}

pub fn XTaskQueueDuplicateHandle(handle: *const Queue, out: *mut *const Queue) -> HRESULT {
    match queue(handle) {
        Some(queue) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(Arc::into_raw(queue)) };
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

pub fn XTaskQueueCloseHandle(handle: *const Queue) {
    if !handle.is_null() {
        // SAFETY: a handle we returned; this drops its reference.
        unsafe { Arc::decrement_strong_count(handle) };
    }
}

/// Runs one queued callback of a manual port; false if none came in time,
/// or none can come: the queue was terminated (which ends a wait under way,
/// as a dispatcher thread's loop expects).
pub fn XTaskQueueDispatch(handle: *const Queue, port: u32, timeout_ms: u32) -> bool {
    let Some(queue) = queue(handle) else {
        return false;
    };
    let Some(port) = queue.ports.get(port as usize) else {
        return false;
    };
    if port.mode != Mode::Manual {
        return false;
    }
    match port.take(timeout_ms, || queue.terminated.load(Ordering::Acquire)) {
        Some((submitted_to, task)) => {
            port.run(submitted_to, task);
            true
        }
        None => false,
    }
}

pub fn XTaskQueueSubmitDelayedCallback(
    handle: *const Queue,
    port: u32,
    delay_ms: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    match (queue(handle), callback) {
        (Some(queue), Some(callback)) => queue.submit(port, delay_ms, Task::new(context, callback)),
        _ => E_INVALIDARG,
    }
}

/// How long a terminate waits for callbacks that run. Without an end it could stand for good
/// where one of them waits for something the caller holds.
const TERMINATE_WAIT: Duration = Duration::from_secs(5);

/// Cancels what is still queued (callbacks see `canceled`), refuses new
/// work, and with `wait` returns once no callback of the queue runs any
/// more: the title frees what they use after that. `callback` is called
/// when all have ended, from a thread of ours if one still runs now.
pub fn XTaskQueueTerminate(
    handle: *const Queue,
    wait: bool,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    queue.terminated.store(true, Ordering::Release);
    // (The delayed first: one that is due now goes from there to its port.)
    let delayed: Vec<Task> = lock(&queue.delayed).drain().map(|(_, (_, task))| task).collect();
    for port in &queue.ports {
        let pending: Vec<Task> = {
            let mut held = lock(&port.held);
            let (ours, others) = held.tasks.drain(..).partition(|(id, _)| *id == queue.id);
            held.tasks = others;
            let ours: VecDeque<(u64, Task)> = ours;
            ours.into_iter().map(|(_, task)| task).collect()
        };
        // Dispatches waiting on this queue end: nothing more will come.
        // (Those of other queues on the port see theirs is open and wait
        // on.) After the lock above, so none misses both flag and wake.
        port.ready.notify_all();
        for task in pending {
            task.run(true);
        }
    }
    for task in delayed {
        task.run(true);
    }
    let me = std::thread::current().id();
    if wait {
        let start = std::time::Instant::now();
        // (A callback that terminates its own queue does not wait for itself.)
        let idle = |port: &Arc<Port>| port.idle(queue.id, Some(me), TERMINATE_WAIT.saturating_sub(start.elapsed()));
        if !queue.ports.iter().all(idle) {
            tracing::warn!("xasync: a callback still runs {TERMINATE_WAIT:?} after its queue was terminated; the title goes on");
        }
    }
    if let Some(callback) = callback {
        if queue.ports.iter().all(|port| port.idle(queue.id, None, Duration::ZERO)) {
            callback(context);
        } else {
            let context = context as usize;
            std::thread::spawn(move || {
                larp_gpu::threadpol::name("xasync: queue's end");
                super::placement::title_thread();
                for port in &queue.ports {
                    while !port.idle(queue.id, None, Duration::from_secs(3600)) {}
                }
                callback(context as *mut c_void);
            });
        }
    }
    S_OK
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

pub fn XTaskQueueRegisterMonitor(
    handle: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    let (Some(queue), Some(callback)) = (queue(handle), callback) else {
        return E_INVALIDARG;
    };
    if token.is_null() {
        return E_INVALIDARG;
    }
    let id = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    lock(&queue.monitors).push((id, context as usize, callback as usize));
    // SAFETY: checked non-null.
    unsafe { token.write(id) };
    S_OK
}

pub fn XTaskQueueUnregisterMonitor(handle: *const Queue, token: u64) {
    if let Some(queue) = queue(handle) {
        lock(&queue.monitors).retain(|m| m.0 != token);
    }
}

/// A new handle to the process queue, if there is one.
pub fn XTaskQueueGetCurrentProcessTaskQueue(out: *mut *const Queue) -> bool {
    let found = process_queue();
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(found.clone().map_or(std::ptr::null(), Arc::into_raw)) };
    }
    found.is_some()
}

pub fn XTaskQueueSetCurrentProcessTaskQueue(handle: *const Queue) {
    let new = if handle.is_null() {
        None
    } else {
        queue(handle)
    };
    *lock(&PROCESS_QUEUE) = Some(new);
}

/// An async block: what the title fills in, then the system area.
#[repr(C)]
pub struct AsyncBlock {
    pub queue: *const Queue,
    pub context: *mut c_void,
    pub callback: Option<CompletionRoutine>,
    /// Ours: [unused, status, result size, unused].
    pub internal: [usize; 4],
}

#[repr(C)]
pub struct ProviderData {
    pub block: *mut AsyncBlock,
    pub buffer_size: usize,
    pub buffer: *mut c_void,
    pub context: *mut c_void,
}

const OP_BEGIN: u32 = 0;
const OP_DO_WORK: u32 = 1;
const OP_GET_RESULT: u32 = 2;
const OP_CANCEL: u32 = 3;
const OP_CLEANUP: u32 = 4;

/// Where a call's completion is: claimed by one completer (`completing`), then published
/// (`done`, with the result), which is what `XAsyncGetStatus(.., true)` waits for.
#[derive(Default)]
struct CallState {
    completing: bool,
    done: Option<HRESULT>,
}

/// One call in flight, until its result is taken or it fails.
struct Call {
    provider: Provider,
    context: usize,
    identity: usize,
    state: Mutex<CallState>,
    finished: Condvar,
}

impl Call {
    fn provider(
        &self,
        op: u32,
        block: *mut AsyncBlock,
        size: usize,
        buffer: *mut c_void,
    ) -> HRESULT {
        let data = ProviderData {
            block,
            buffer_size: size,
            buffer,
            context: self.context as *mut c_void,
        };
        (self.provider)(op, &data)
    }
}

/// Calls by block address.
static CALLS: LazyLock<Mutex<HashMap<usize, Arc<Call>>>> = LazyLock::new(Default::default);

fn call(block: *mut AsyncBlock) -> Option<Arc<Call>> {
    lock(&CALLS).get(&(block as usize)).cloned()
}

/// The block's status and result-size words.
fn words(block: *mut AsyncBlock) -> (&'static AtomicUsize, &'static AtomicUsize) {
    // SAFETY: the title's block outlives the call; its system area is ours.
    unsafe {
        let internal = std::ptr::addr_of_mut!((*block).internal).cast::<AtomicUsize>();
        (&*internal.add(1), &*internal.add(2))
    }
}

fn status(block: *mut AsyncBlock) -> HRESULT {
    words(block).0.load(Ordering::Acquire) as u32 as i32
}

pub fn XAsyncBegin(
    block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    _identity_name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    let Some(provider) = provider else {
        return E_INVALIDARG;
    };
    if block.is_null() || call(block).is_some() {
        return E_INVALIDARG;
    }
    let (status, size) = words(block);
    status.store(E_PENDING as u32 as usize, Ordering::Release);
    size.store(0, Ordering::Release);
    let call = Arc::new(Call {
        provider,
        context: context as usize,
        identity: identity as usize,
        state: Mutex::default(),
        finished: Condvar::new(),
    });
    lock(&CALLS).insert(block as usize, call.clone());
    // A failed begin fails the call, so the completion routine still runs.
    let hr = call.provider(OP_BEGIN, block, 0, std::ptr::null_mut());
    if hr < 0 {
        complete_call(call, block, hr, 0);
    }
    S_OK
}

/// Runs the provider's `DoWork` for `call`, unless the call is over (it was
/// canceled, or completed from elsewhere). `block` is only touched while the
/// call is not: the title may have begun another on it since. (Found by
/// larp, 9670f4c6e.)
fn do_work(call: Arc<Call>, block: *mut AsyncBlock, canceled: bool) {
    if lock(&call.state).completing {
        return;
    }
    let hr = if canceled {
        E_ABORT
    } else {
        call.provider(OP_DO_WORK, block, 0, std::ptr::null_mut())
    };
    complete_call(call, block, hr, 0);
}

/// Queues the provider's `DoWork` on the block's work port, for the call that
/// is on the block now.
pub fn XAsyncSchedule(block: *mut AsyncBlock, delay_ms: u32) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let Some(call) = call(block) else { return E_INVALIDARG };
    // SAFETY: a block in flight is valid.
    let handle = unsafe { (*block).queue };
    match queue(handle) {
        Some(queue) => queue.submit(WORK, delay_ms, Task::Work { block: block as usize, call }),
        None => E_INVALIDARG,
    }
}

/// Records the result (the first one wins), wakes waiters and queues the
/// completion routine on the block's completion port.
pub fn XAsyncComplete(block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    let Some(call) = call(block) else { return };
    complete_call(call, block, result, required_size);
}

/// [`XAsyncComplete`] of `call`, the call in flight on `block` (larpcity/larp 87e3ce90a, #2287).
/// The first completer claims the call (`completing`) and runs a failed or empty call's
/// cleanup with no lock held (the provider may call back into us) and `block` still valid;
/// then, under `CALLS` and the call's state together, it takes the call out of `CALLS` and
/// publishes the status. So `XAsyncGetStatus(block, true)` never finds the call gone while the
/// status is still `E_PENDING`, and a caller that sees the final status can reuse `block` at
/// once: from there on nothing here reads it. (That the routine was still read then was found
/// by larp, d4592b398.)
fn complete_call(call: Arc<Call>, block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    if result == E_PENDING {
        return;
    }
    {
        let mut state = lock(&call.state);
        if state.completing {
            return;
        }
        state.completing = true;
    }
    // Taken before the cleanup and the publishing: after either the title may
    // free the block or begin another call on it, and close the queue.
    // SAFETY: a block in flight is valid; its status stays `E_PENDING`
    // until published below.
    let completion = unsafe { (*block).callback.map(|routine| (routine, queue((*block).queue))) };
    let (status, size) = words(block);
    let release_now = result < 0 || required_size == 0;
    if release_now {
        call.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
    }
    {
        let mut calls = lock(&CALLS);
        let mut state = lock(&call.state);
        if release_now
            && calls
                .get(&(block as usize))
                .is_some_and(|cur| Arc::ptr_eq(cur, &call))
        {
            calls.remove(&(block as usize));
        }
        size.store(required_size, Ordering::Release);
        status.store(result as u32 as usize, Ordering::Release);
        state.done = Some(result);
        call.finished.notify_all();
    }
    if let Some((routine, queue)) = completion {
        let task = Task::Completion { block: block as usize, routine };
        match queue {
            Some(queue) if queue.submit(COMPLETION, 0, task.clone()) == S_OK => {}
            _ => task.run(true),
        }
    }
}

pub fn XAsyncGetStatus(block: *mut AsyncBlock, wait: bool) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    if wait && let Some(call) = call(block) {
        let state = lock(&call.state);
        let state = call.finished.wait_while(state, |s| s.done.is_none()).unwrap_or_else(|e| e.into_inner());
        // Not from the block: the completion routine may have freed it.
        if let Some(result) = state.done {
            return result;
        }
    }
    status(block)
}

pub fn XAsyncGetResultSize(block: *mut AsyncBlock, out: *mut usize) -> HRESULT {
    if block.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let hr = status(block);
    // Any nonnegative completion carries a result, not just S_OK: S_FALSE
    // is a success code too and a provider may return data with it.
    if hr >= 0 {
        // SAFETY: checked non-null.
        unsafe { out.write(words(block).1.load(Ordering::Acquire)) };
    }
    hr
}

/// Asks the provider to cancel; the call fails with `E_ABORT` unless the
/// provider completed it first.
pub fn XAsyncCancel(block: *mut AsyncBlock) {
    if let Some(call) = call(block) {
        if lock(&call.state).completing {
            return;
        }
        call.provider(OP_CANCEL, block, 0, std::ptr::null_mut());
        complete_call(call, block, E_ABORT, 0);
    }
}

/// Has the provider write the result into `buffer`, then ends the call.
pub fn XAsyncGetResult(
    block: *mut AsyncBlock,
    identity: *const c_void,
    buffer_size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let hr = status(block);
    let size = words(block).1.load(Ordering::Acquire);
    if hr < 0 || size == 0 {
        if hr >= 0 && !used.is_null() {
            // SAFETY: checked non-null.
            unsafe { used.write(0) };
        }
        return hr;
    }
    // Checked and taken out of `CALLS` in one step, so two callers cannot run
    // `OP_GET_RESULT` against `OP_CLEANUP`; a retriable error (`E_INVALIDARG`,
    // `E_NOT_SUFFICIENT_BUFFER`) leaves the call in place.
    let call = {
        let mut calls = lock(&CALLS);
        let Some(call) = calls.get(&(block as usize)) else {
            return E_ILLEGAL_METHOD_CALL;
        };
        if call.identity != identity as usize {
            return E_INVALIDARG;
        }
        if buffer_size < size || buffer.is_null() {
            return E_NOT_SUFFICIENT_BUFFER;
        }
        calls.remove(&(block as usize)).expect("checked present")
    };
    let hr = call.provider(OP_GET_RESULT, block, buffer_size, buffer);
    if !used.is_null() {
        // SAFETY: checked non-null.
        unsafe { used.write(size) };
    }
    call.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
    hr
}

/// Starts a call on `block` that is already over: it completes with `hr`
/// and no result data, through the block's completion port as usual.
pub fn finished(block: *mut AsyncBlock, identity: *const c_void, hr: HRESULT) -> HRESULT {
    finished_with(
        block,
        identity,
        if hr < 0 { Err(hr) } else { Ok(Vec::new()) },
    )
}

/// Like [`finished`], with the bytes `XAsyncGetResult` hands out for
/// `identity` (an error has none).
pub fn finished_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    result: Result<Vec<u8>, HRESULT>,
) -> HRESULT {
    type Data = Result<Vec<u8>, HRESULT>;
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data; the context is the
        // boxed result until cleanup frees it.
        let data = unsafe { &*data };
        let result = data.context.cast::<Data>();
        match op {
            // SAFETY: boxed in `finished_with`; nothing runs after cleanup.
            OP_CLEANUP => drop(unsafe { Box::from_raw(result) }),
            OP_BEGIN => {
                // SAFETY: as above. Copied out: completing may clean up.
                let (hr, len) = match unsafe { &*result } {
                    Ok(bytes) => (S_OK, bytes.len()),
                    Err(hr) => (*hr, 0),
                };
                XAsyncComplete(data.block, hr, len);
            }
            // SAFETY: as above; the runtime checked the buffer's size.
            OP_GET_RESULT => unsafe {
                if let Ok(bytes) = &*result {
                    data.buffer
                        .cast::<u8>()
                        .copy_from(bytes.as_ptr(), bytes.len());
                }
            },
            _ => {}
        }
        S_OK
    }
    let context = Box::into_raw(Box::new(result));
    let hr = XAsyncBegin(
        block,
        context.cast(),
        identity,
        std::ptr::null(),
        Some(provider),
    );
    if hr < 0 {
        // Refused before the call existed, so no cleanup will come.
        // SAFETY: still ours.
        drop(unsafe { Box::from_raw(context) });
    }
    hr
}

/// Like [`finished_with`], but the result comes from `work`, run on a
/// thread of ours; the call stays pending until it returns (a dialog, say).
/// If the title cancels the call first, the result is dropped: the thread
/// keeps the state it works with and its call, and leaves the block alone,
/// which another call may be on by then. (Found by larp, 0a9cc063e.)
pub fn pending_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    fn own_thread(job: Job) {
        std::thread::spawn(move || {
            larp_gpu::threadpol::name("xasync: asynchronous work");
            // (Its completion can run the title's callback on this thread.)
            super::placement::title_thread();
            job();
        });
    }
    pending_on(own_thread, block, identity, work)
}

/// The work of a call and its completion ([`pending_on`]).
pub type Job = Box<dyn FnOnce() + Send>;

/// [`pending_with`] on the thread `run` hands the work to, which must run it.
pub fn pending_on(
    run: fn(Job),
    block: *mut AsyncBlock,
    identity: *const c_void,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    type Work = Box<dyn FnOnce() -> Result<Vec<u8>, HRESULT> + Send>;
    type Data = Mutex<(Option<(fn(Job), Work)>, Vec<u8>)>;
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data; the context is the
        // call's reference on the state until cleanup drops it.
        let data = unsafe { &*data };
        let state = data.context.cast_const().cast::<Data>();
        match op {
            // SAFETY: from `Arc::into_raw` in `pending_on`; the call does
            // not use it after cleanup.
            OP_CLEANUP => drop(unsafe { Arc::from_raw(state) }),
            OP_BEGIN => {
                let Some(call) = call(data.block) else { return E_ABORT };
                // SAFETY: as above; a second reference, the thread's.
                let state = unsafe {
                    Arc::increment_strong_count(state);
                    Arc::from_raw(state)
                };
                let work = lock(&state).0.take();
                let block = data.block as usize;
                let Some((run, work)) = work else { return E_ABORT };
                run(Box::new(move || {
                    let result = work();
                    let (hr, len) = match &result {
                        Ok(bytes) => (S_OK, bytes.len()),
                        Err(hr) => (*hr, 0),
                    };
                    if let Ok(bytes) = result {
                        lock(&state).1 = bytes;
                    }
                    complete_call(call, block as *mut AsyncBlock, hr, len);
                }));
            }
            // SAFETY: as above; the runtime checked the buffer's size.
            OP_GET_RESULT => unsafe {
                let state = (*state).lock().unwrap_or_else(|e| e.into_inner());
                data.buffer
                    .cast::<u8>()
                    .copy_from(state.1.as_ptr(), state.1.len());
            },
            _ => {}
        }
        S_OK
    }
    let state: Arc<Data> = Arc::new(Mutex::new((Some((run, Box::new(work))), Vec::new())));
    let context = Arc::into_raw(state);
    let hr = XAsyncBegin(block, context.cast_mut().cast(), identity, std::ptr::null(), Some(provider));
    if hr < 0 {
        // SAFETY: refused before the call existed; still ours.
        drop(unsafe { Arc::from_raw(context) });
    }
    hr
}

/// The result of a call begun with [`finished_with`] for `identity`, as a
/// `T` written through `out`.
pub fn result<T>(block: *mut AsyncBlock, identity: *const c_void, out: *mut T) -> HRESULT {
    XAsyncGetResult(
        block,
        identity,
        size_of::<T>(),
        out.cast(),
        std::ptr::null_mut(),
    )
}

/// The bytes of a value, for [`finished_with`].
pub fn bytes<T: Copy>(value: T) -> Vec<u8> {
    // SAFETY: a `Copy` value is plain data; padding bytes are never read.
    unsafe { std::slice::from_raw_parts((&raw const value).cast::<u8>(), size_of::<T>()) }.to_vec()
}

type Work = extern "system" fn(*mut AsyncBlock) -> HRESULT;

/// Runs `work` on the block's work port as an async call of its own; its
/// return value is the call's result.
pub fn XAsyncRun(block: *mut AsyncBlock, work: Option<Work>) -> HRESULT {
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data.
        let data = unsafe { &*data };
        match op {
            OP_BEGIN => XAsyncSchedule(data.block, 0),
            OP_DO_WORK => {
                // SAFETY: the context is the `Work` given to `XAsyncRun`.
                let work = unsafe { std::mem::transmute::<*mut c_void, Work>(data.context) };
                work(data.block)
            }
            _ => S_OK,
        }
    }
    let Some(work) = work else {
        return E_INVALIDARG;
    };
    let identity = XAsyncRun as *const c_void;
    XAsyncBegin(
        block,
        work as *mut c_void,
        identity,
        std::ptr::null(),
        Some(provider),
    )
}

// The object `QueryApiImpl` returns. Each method takes the object first,
// then the API's arguments; slot offsets as titles call them.

pub static OBJECT: Object = Object::new("task queue", &VTABLE);

/// Its interface id is the provider's.
pub const INTERFACES: &[Interface] = &[(PROVIDER, PROVIDER, &OBJECT)];

type This = *const Object;
extern "system" fn m_get_status(_: This, b: *mut AsyncBlock, wait: u8) -> HRESULT {
    XAsyncGetStatus(b, wait != 0)
}
extern "system" fn m_get_result_size(_: This, b: *mut AsyncBlock, out: *mut usize) -> HRESULT {
    XAsyncGetResultSize(b, out)
}
extern "system" fn m_cancel(_: This, b: *mut AsyncBlock) {
    XAsyncCancel(b)
}
extern "system" fn m_run(_: This, b: *mut AsyncBlock, work: Option<Work>) -> HRESULT {
    XAsyncRun(b, work)
}
extern "system" fn m_begin(
    _: This,
    b: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    XAsyncBegin(b, context, identity, name, provider)
}
extern "system" fn m_schedule(_: This, b: *mut AsyncBlock, delay: u32) -> HRESULT {
    XAsyncSchedule(b, delay)
}
extern "system" fn m_complete(_: This, b: *mut AsyncBlock, hr: HRESULT, size: usize) {
    XAsyncComplete(b, hr, size)
}
extern "system" fn m_get_result(
    _: This,
    b: *mut AsyncBlock,
    identity: *const c_void,
    size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    XAsyncGetResult(b, identity, size, buffer, used)
}
extern "system" fn m_create(
    _: This,
    work: u32,
    completion: u32,
    out: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreate(work, completion, out)
}
extern "system" fn m_create_composite(
    _: This,
    work: *const c_void,
    completion: *const c_void,
    out: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreateComposite(work, completion, out)
}
extern "system" fn m_get_port(
    _: This,
    q: *const Queue,
    port: u32,
    out: *mut *const c_void,
) -> HRESULT {
    XTaskQueueGetPort(q, port, out)
}
extern "system" fn m_duplicate(_: This, q: *const Queue, out: *mut *const Queue) -> HRESULT {
    XTaskQueueDuplicateHandle(q, out)
}
extern "system" fn m_dispatch(_: This, q: *const Queue, port: u32, timeout: u32) -> bool {
    XTaskQueueDispatch(q, port, timeout)
}
extern "system" fn m_close(_: This, q: *const Queue) {
    XTaskQueueCloseHandle(q)
}
extern "system" fn m_submit(
    _: This,
    q: *const Queue,
    port: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(q, port, 0, context, callback)
}
extern "system" fn m_submit_delayed(
    _: This,
    q: *const Queue,
    port: u32,
    delay: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(q, port, delay, context, callback)
}
extern "system" fn m_terminate(
    _: This,
    q: *const Queue,
    wait: u8,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    XTaskQueueTerminate(q, wait != 0, context, callback)
}
extern "system" fn m_register_monitor(
    _: This,
    q: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    XTaskQueueRegisterMonitor(q, context, callback, token)
}
extern "system" fn m_unregister_monitor(_: This, q: *const Queue, token: u64) {
    XTaskQueueUnregisterMonitor(q, token)
}
extern "system" fn m_get_process_queue(_: This, out: *mut *const Queue) -> bool {
    XTaskQueueGetCurrentProcessTaskQueue(out)
}
extern "system" fn m_set_process_queue(_: This, q: *const Queue) {
    XTaskQueueSetCurrentProcessTaskQueue(q)
}
/// The runtime's debug check that the caller is not a time-critical thread,
/// which every runtime call in a title makes first.
extern "system" fn m_check_thread(_: This) {}

static VTABLE: Methods<31> = Methods([
    missing::<0> as *const (),         // 0x00 QueryInterface
    add_ref as *const (),              // 0x08 AddRef
    add_ref as *const (),              // 0x10 Release: the object is static
    m_get_status as *const (),         // 0x18
    m_get_result_size as *const (),    // 0x20
    m_cancel as *const (),             // 0x28
    m_run as *const (),                // 0x30
    m_begin as *const (),              // 0x38
    missing::<8> as *const (),         // 0x40
    m_schedule as *const (),           // 0x48
    m_complete as *const (),           // 0x50
    m_get_result as *const (),         // 0x58
    m_create as *const (),             // 0x60
    m_create_composite as *const (),   // 0x68
    m_get_port as *const (),           // 0x70
    m_duplicate as *const (),          // 0x78
    m_dispatch as *const (),           // 0x80
    m_close as *const (),              // 0x88
    m_submit as *const (),             // 0x90
    m_submit_delayed as *const (),     // 0x98
    missing::<20> as *const (),        // 0xa0 register a wait handle
    missing::<21> as *const (),        // 0xa8 unregister it
    m_terminate as *const (),          // 0xb0
    m_register_monitor as *const (),   // 0xb8
    m_unregister_monitor as *const (), // 0xc0
    m_get_process_queue as *const (),  // 0xc8
    m_set_process_queue as *const (),  // 0xd0
    missing::<27> as *const (),        // 0xd8 thread time-sensitivity
    missing::<28> as *const (),        // 0xe0
    m_check_thread as *const (),       // 0xe8
    missing::<30> as *const (),        // 0xf0
]);

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue whose ports are both of `mode`.
    fn queue_of(mode: u32) -> *const Queue {
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(mode, mode, &mut q), S_OK);
        q
    }

    fn block_on(queue: *const Queue, hits: &AtomicUsize, callback: Option<CompletionRoutine>) -> AsyncBlock {
        AsyncBlock { queue, context: (&raw const *hits).cast_mut().cast(), callback, internal: [0; 4] }
    }

    extern "system" fn count(block: *mut AsyncBlock) {
        // SAFETY: the context of `block_on`'s blocks.
        unsafe { &*(*block).context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
    }

    extern "system" fn nothing(_: u32, _: *const ProviderData) -> HRESULT {
        S_OK
    }

    fn begin(block: &mut AsyncBlock, provider: Provider) {
        assert_eq!(XAsyncBegin(block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(provider)), S_OK);
    }

    /// The title sees the call is over and changes its block before the
    /// completion port runs: the routine runs all the same.
    #[test]
    fn the_completion_routine_is_not_read_from_the_block_after_the_title_is_told() {
        let (q, hits) = (queue_of(0), AtomicUsize::new(0));
        let mut block = block_on(q, &hits, Some(count));
        begin(&mut block, nothing);
        XAsyncComplete(&mut block, S_OK, 0);
        assert_eq!(XAsyncGetStatus(&mut block, true), S_OK);
        block.callback = None;
        assert!(XTaskQueueDispatch(q, COMPLETION, 0));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        XTaskQueueCloseHandle(q);
    }

    /// The cleanup comes before the title is told, and may close the queue.
    #[test]
    fn the_queue_is_kept_for_the_completion_routine() {
        extern "system" fn closes(op: u32, data: *const ProviderData) -> HRESULT {
            if op == OP_CLEANUP {
                // SAFETY: valid provider data and its block.
                let block = unsafe { &mut *(*data).block };
                XTaskQueueCloseHandle(block.queue);
                (block.queue, block.callback) = (std::ptr::dangling(), None);
            }
            S_OK
        }
        // (Immediate ports.)
        let hits = AtomicUsize::new(0);
        let mut block = block_on(queue_of(3), &hits, Some(count));
        begin(&mut block, closes);
        XAsyncComplete(&mut block, S_OK, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    /// Work left queued by a canceled call does not run for, or complete,
    /// the next call on its block.
    #[test]
    fn work_of_a_call_that_is_over_leaves_the_next_on_its_block_alone() {
        static WORKED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn works(op: u32, _: *const ProviderData) -> HRESULT {
            WORKED.fetch_add(usize::from(op == OP_DO_WORK), Ordering::SeqCst);
            S_OK
        }
        let (q, hits) = (queue_of(0), AtomicUsize::new(0));
        let mut block = block_on(q, &hits, None);
        begin(&mut block, works);
        assert_eq!(XAsyncSchedule(&mut block, 0), S_OK);
        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, true), E_ABORT);

        begin(&mut block, works);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(WORKED.load(Ordering::SeqCst), 0);
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        // Its own work does run, once.
        assert_eq!(XAsyncSchedule(&mut block, 0), S_OK);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(WORKED.load(Ordering::SeqCst), 1);
        assert_eq!(XAsyncGetStatus(&mut block, true), S_OK);
        XTaskQueueCloseHandle(q);
    }

    /// A provider that completes its call inside `DoWork` and returns: the
    /// title may have begun the next call on the block by then.
    #[test]
    fn work_that_completed_its_call_does_not_complete_the_next() {
        extern "system" fn completes(op: u32, data: *const ProviderData) -> HRESULT {
            if op == OP_DO_WORK {
                // SAFETY: valid provider data and its block.
                let block = unsafe { &mut *(*data).block };
                XAsyncComplete(block, S_OK, 0);
                begin(block, nothing);
            }
            S_OK
        }
        let (q, hits) = (queue_of(0), AtomicUsize::new(0));
        let mut block = block_on(q, &hits, None);
        begin(&mut block, completes);
        assert_eq!(XAsyncSchedule(&mut block, 0), S_OK);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        XAsyncComplete(&mut block, S_OK, 0);
        XTaskQueueCloseHandle(q);
    }

    /// A dialog's answer after the title canceled the call goes nowhere, and
    /// not to the next call on the block.
    #[test]
    fn a_result_after_a_cancel_does_not_complete_the_next_call() {
        use std::sync::mpsc;
        let hits = AtomicUsize::new(0);
        let q = queue_of(0);
        let mut block = block_on(q, &hits, None);
        let (answer, asked) = mpsc::channel::<()>();
        let (kept, through) = mpsc::channel::<()>();
        let work = move || {
            let _ = asked.recv();
            ENDED.with(|e| *e.borrow_mut() = Some(kept));
            Ok(vec![1, 2, 3])
        };
        assert_eq!(pending_with(&mut block, std::ptr::null(), work), S_OK);
        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, true), E_ABORT);
        begin(&mut block, nothing);
        answer.send(()).unwrap();
        // The thread's end: its thread locals go after its last act here.
        assert!(through.recv_timeout(Duration::from_secs(20)).is_err_and(|e| e == mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        XAsyncComplete(&mut block, S_OK, 0);
        XTaskQueueCloseHandle(q);
    }

    thread_local! {
        static ENDED: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
    }

    /// What a test's callback on a queue does and what it saw.
    #[derive(Default)]
    struct Seen {
        begun: AtomicBool,
        go: AtomicBool,
        ran: AtomicUsize,
        canceled: AtomicUsize,
        ended: AtomicUsize,
        queue: AtomicUsize,
    }

    fn seen<'a>(context: *mut c_void) -> &'a Seen {
        // SAFETY: the tests' contexts, which outlive their callbacks.
        unsafe { &*context.cast_const().cast::<Seen>() }
    }

    fn context(seen: &Seen) -> *mut c_void {
        (&raw const *seen).cast_mut().cast()
    }

    extern "system" fn tell(context: *mut c_void, canceled: bool) {
        let seen = seen(context);
        if canceled { &seen.canceled } else { &seen.ran }.fetch_add(1, Ordering::SeqCst);
    }

    /// Runs until it is let go.
    extern "system" fn slow(context: *mut c_void, _: bool) {
        let seen = seen(context);
        seen.begun.store(true, Ordering::SeqCst);
        until(|| seen.go.load(Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(50));
        seen.ran.fetch_add(1, Ordering::SeqCst);
    }

    extern "system" fn over(context: *mut c_void) {
        let seen = seen(context);
        // (What ran by then, plus one: 0 is not called.)
        seen.ended.store(seen.ran.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
    }

    fn until(done: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(20), "it never came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn submit(q: *const Queue, delay_ms: u32, seen: &Seen, callback: Callback) -> HRESULT {
        XTaskQueueSubmitDelayedCallback(q, WORK, delay_ms, context(seen), Some(callback))
    }

    /// A terminate that waits returns after the callbacks that run, on the pool and on a
    /// serialised port; what they use may be freed then. (It returned at once.)
    #[test]
    fn a_terminate_waits_for_the_callbacks_that_run() {
        for mode in [1, 2] {
            let (q, seen) = (queue_of(mode), Seen::default());
            assert_eq!(submit(q, 0, &seen, slow), S_OK);
            until(|| seen.begun.load(Ordering::SeqCst));
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    seen.go.store(true, Ordering::SeqCst);
                });
                assert_eq!(XTaskQueueTerminate(q, true, context(&seen), Some(over)), S_OK);
                assert_eq!(seen.ran.load(Ordering::SeqCst), 1, "mode {mode}: it has ended");
                until(|| seen.ended.load(Ordering::SeqCst) == 2);
            });
            assert_eq!(submit(q, 0, &seen, tell), E_ABORT);
            assert_eq!(submit(q, 1, &seen, tell), E_ABORT);
            XTaskQueueCloseHandle(q);
        }
    }

    /// One that does not wait returns at once; its callback comes when the last has ended.
    #[test]
    fn the_terminated_callback_comes_after_the_last_callback() {
        let (q, seen) = (queue_of(1), Seen::default());
        assert_eq!(submit(q, 0, &seen, slow), S_OK);
        until(|| seen.begun.load(Ordering::SeqCst));
        assert_eq!(XTaskQueueTerminate(q, false, context(&seen), Some(over)), S_OK);
        assert_eq!((seen.ran.load(Ordering::SeqCst), seen.ended.load(Ordering::SeqCst)), (0, 0));
        seen.go.store(true, Ordering::SeqCst);
        until(|| seen.ended.load(Ordering::SeqCst) != 0);
        assert_eq!(seen.ended.load(Ordering::SeqCst), 2, "after the callback");
        XTaskQueueCloseHandle(q);
    }

    /// Tasks not begun come back cancelled, delayed ones too, and once; those of another queue
    /// on the same port stay.
    #[test]
    fn a_terminate_cancels_its_own_tasks_only() {
        let (q, mine, other) = (queue_of(0), Seen::default(), Seen::default());
        let (mut port, mut second) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueGetPort(q, WORK, &mut port), S_OK);
        assert_eq!(XTaskQueueCreateComposite(port, port, &mut second), S_OK);
        assert_eq!(submit(q, 0, &mine, tell), S_OK);
        assert_eq!(submit(second, 0, &other, tell), S_OK);
        assert_eq!(submit(q, 100, &mine, tell), S_OK);
        assert_eq!(XTaskQueueTerminate(q, true, std::ptr::null_mut(), None), S_OK);
        assert_eq!(mine.canceled.load(Ordering::SeqCst), 2);
        assert_eq!(other.canceled.load(Ordering::SeqCst), 0);
        assert!(XTaskQueueDispatch(second, WORK, 0));
        assert_eq!(other.ran.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!XTaskQueueDispatch(second, WORK, 0), "the delayed one does not come after");
        assert_eq!((mine.ran.load(Ordering::SeqCst), mine.canceled.load(Ordering::SeqCst)), (0, 2));
        XTaskQueueCloseHandle(second);
        XTaskQueueCloseHandle(q);

        // Every task of a pool port runs or is cancelled, one or the other.
        let (q, all) = (queue_of(1), Seen::default());
        for i in 0..200 {
            assert_eq!(submit(q, i % 3, &all, tell), S_OK);
        }
        assert_eq!(XTaskQueueTerminate(q, true, std::ptr::null_mut(), None), S_OK);
        let count = || all.ran.load(Ordering::SeqCst) + all.canceled.load(Ordering::SeqCst);
        assert_eq!(count(), 200, "none is left when it returns");
        XTaskQueueCloseHandle(q);
    }

    /// A callback may terminate its own queue and wait.
    #[test]
    fn a_callback_that_terminates_its_queue_does_not_wait_for_itself() {
        extern "system" fn ends(context: *mut c_void, _: bool) {
            let q = seen(context).queue.load(Ordering::SeqCst) as *const Queue;
            let start = std::time::Instant::now();
            assert_eq!(XTaskQueueTerminate(q, true, context, Some(over)), S_OK);
            assert!(start.elapsed() < TERMINATE_WAIT);
            seen(context).ran.fetch_add(1, Ordering::SeqCst);
        }
        for mode in [1, 2, 3] {
            let (q, seen) = (queue_of(mode), Seen::default());
            seen.queue.store(q as usize, Ordering::SeqCst);
            assert_eq!(submit(q, 0, &seen, ends), S_OK);
            until(|| seen.ended.load(Ordering::SeqCst) != 0);
            assert_eq!(seen.ended.load(Ordering::SeqCst), 2, "mode {mode}: after the callback");
            XTaskQueueCloseHandle(q);
        }
    }
}
