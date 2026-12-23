//! CPU time charged by Windows, not wall time inside a call. Only sample
//! already-open handles, once per report, without stopping any thread.
use super::{Mutex, OnceLock, Role, THREADS};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetThreadTimes};

#[derive(Clone, Copy)]
struct Reading {
    id: u32,
    role: Option<Role>,
    created: u64,
    ticks: u64,
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn read(thread: Option<&super::Entry>) -> Option<Reading> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    // SAFETY: the thread registry keeps its query handles open. The
    // process pseudo-handle is our own. All four outputs are distinct.
    let ok = unsafe {
        match thread {
            Some(t) if t.handle != 0 => GetThreadTimes(
                t.handle as _,
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            ),
            Some(_) => return None,
            None => GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            ),
        }
    };
    if ok == 0 || ticks(exit) != 0 {
        return None;
    }
    Some(Reading {
        id: thread.map_or(0, |t| t.id),
        role: thread.map(|t| t.role),
        created: ticks(created),
        ticks: ticks(kernel) + ticks(user),
    })
}

impl Reading {
    fn ms_per_frame(&self, previous: &[Self], frames: u64) -> Option<f64> {
        let old = previous
            .iter()
            .find(|r| r.id == self.id && r.created == self.created && r.role == self.role)?;
        Some(self.ticks.checked_sub(old.ticks)? as f64 / 10_000.0 / frames as f64)
    }
}

pub(super) fn window(frames: u64) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static PREVIOUS: Mutex<Vec<Reading>> = Mutex::new(Vec::new());
    if !*ENABLED.get_or_init(|| std::env::var("LARP_THREAD_CPU").as_deref() == Ok("1")) {
        return;
    }
    let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
    let mut readings: Vec<_> = read(None).into_iter().collect();
    {
        let threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
        readings.extend(threads.iter().filter_map(|t| read(Some(t))));
    }
    let mut samples = Vec::new();
    for r in &readings {
        let Some(ms) = r.ms_per_frame(&previous, frames) else {
            continue;
        };
        let name = match r.role {
            Some(Role::TitleAudio) => "mixer",
            Some(Role::Xma) => "xma",
            Some(Role::Opus) => "opus",
            Some(role) => role.name().strip_prefix("title ").unwrap_or(role.name()),
            None => "process",
        };
        samples.push(format!("{name}:{ms:.4}"));
    }
    *previous = readings;
    drop(previous);
    if !samples.is_empty() {
        tracing::info!(
            "thread cpu window: frames={frames} ms/frame {}",
            samples.join(",")
        );
    }
    // The scheduling report drains these counters whenever a policy is
    // in force; draining here too would split one window's counts across
    // two lines, the second near zero. Only with no policy (this report
    // alone) are they drained here.
    if !super::policy().any()
        && let Some(health) = super::HEALTH.get()
    {
        tracing::info!("thread cpu audio: {}", health());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_two_readings_of_the_same_thread_and_role() {
        let r = Reading {
            id: 1,
            role: Some(Role::Submit),
            created: 5,
            ticks: 300_000,
        };
        let before = [Reading {
            ticks: 100_000,
            ..r
        }];
        assert_eq!(r.ms_per_frame(&before, 10), Some(2.0));
        assert_eq!(r.ms_per_frame(&[], 10), None);
        for changed in [
            Reading { id: 2, ..r },
            Reading {
                role: Some(Role::Record),
                ..r
            },
            Reading { created: 6, ..r },
            Reading { ticks: 0, ..r },
        ] {
            assert_eq!(changed.ms_per_frame(&before, 10), None);
        }
    }

    #[test]
    fn windows_counters_available() {
        use windows_sys::Win32::System::Threading::GetCurrentThread;
        // SAFETY: pseudo-handle used only on this thread.
        let entry = super::super::Entry {
            id: 1,
            created: 0,
            handle: unsafe { GetCurrentThread() } as usize,
            base: 0,
            role: Role::Record,
            recorder: Some(0),
            room: true,
        };
        assert!(read(Some(&entry)).is_some());
        assert!(read(None).is_some());
    }
}
