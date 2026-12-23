//! Weak, bounded memo for the native pair inside an RDNA1 mesh-records pipeline.
//! Code identity is stricter than byte equality: a reloaded Vec is a safe miss.
//! No cache lock is held while a driver builds a pipeline or while application code runs.
use std::sync::{Arc, Mutex, Weak};

const MAX_ROOT: usize = 4096;

struct Entry<T> {
    device: usize,
    code: Weak<Vec<u8>>,
    root: Box<[u8]>,
    pair: Weak<T>,
}

pub(super) struct LiveCache<T, const N: usize> {
    slots: [Mutex<Option<Entry<T>>>; N],
}

impl<T, const N: usize> LiveCache<T, N> {
    pub(super) const fn new() -> Self {
        assert!(N != 0);
        Self { slots: [const { Mutex::new(None) }; N] }
    }

    pub(super) fn get_or_build<E>(
        &self,
        device: usize,
        code: &Arc<Vec<u8>>,
        root: &[u8],
        build: impl FnOnce() -> Result<T, E>,
    ) -> Result<(Arc<T>, bool), E> {
        // A legal but unusually large root must not inflate the capability cache.
        if root.len() > MAX_ROOT {
            return build().map(|v| (Arc::new(v), false));
        }
        let ptr = Arc::as_ptr(code);
        let addr = ptr as usize;
        // Collisions only replace a hint. Neither addresses nor hashes alone
        // constitute a hit. The stored Weak keeps the code allocation identity
        // from being recycled while this table entry is present.
        let slot = &self.slots[((addr >> 4) ^ (addr >> 11) ^ (addr >> 18)) % N];
        {
            let held = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = held.as_ref()
                && e.device == device && e.code.as_ptr() == ptr && e.root.as_ref() == root
                && let Some(live) = e.pair.upgrade()
            {
                return Ok((live, true));
            }
        }
        // No single-flight wait. A slow speculative driver call can never hold a
        // required draw hostage. Racing misses are legitimate independent makes.
        let made = Arc::new(build()?);
        let entry = Entry {
            device, code: Arc::downgrade(code), root: root.into(), pair: Arc::downgrade(&made),
        };
        let previous = slot.lock().unwrap_or_else(|e| e.into_inner()).replace(entry);
        drop(previous);
        Ok((made, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, atomic::{AtomicUsize, Ordering::SeqCst}};

    fn build<T>(v: T) -> Result<T, ()> { Ok(v) }

    #[test]
    fn cold_and_warm_same_native_different_pixels_and_quads_versus_no_eligible_reuse() {
        for disk_warmed in [false, true] {
            let cache = LiveCache::<usize, 1>::new();
            let code = Arc::new(vec![1, 7, 9]);
            let (mut saved, mut draws) = (Vec::new(), Vec::new());
            // Deterministic mock driver: first genuine compile populates the simulated
            // disk cache; later creates of this descriptor take its blob-load path.
            let (mut baseline, mut candidate) = ([0; 2], [0; 2]); // new, from blob
            let (mut disk_a, mut disk_b) = (disk_warmed, disk_warmed);
            for variant in 0..32 {
                baseline[usize::from(disk_a)] += 1; disk_a = true;
                let (native, hit) = cache.get_or_build(1, &code, b"exact-root", || {
                    candidate[usize::from(disk_b)] += 1; disk_b = true; build(17)
                }).unwrap();
                assert_eq!(hit, variant > 0);
                // The draw identity (different graphics state/PS/quad) remains separate.
                draws.push((variant, *native)); saved.push(native);
            }
            assert_eq!(baseline, if disk_warmed { [0, 32] } else { [1, 31] });
            assert_eq!(candidate, if disk_warmed { [0, 1] } else { [1, 0] });
            assert_eq!(draws, (0..32).map(|v| (v, 17)).collect::<Vec<_>>());
            println!("model disk_warm={disk_warmed}: compute creates [no blob, existing blob] {baseline:?} -> {candidate:?}; 32/32 draw variants");
            drop(saved);
            let mut calls2 = 0;
            for v in 0..32 {
                let (_, hit) = cache.get_or_build(1, &code, b"exact-root", || { calls2 += 1; build(v) }).unwrap();
                assert!(!hit);
            }
            assert_eq!(calls2, 32); // warmed then released, no retained owners
        }
    }

    #[test]
    fn collisions_and_reloads_do_not_merge_different_native_state() {
        let c = LiveCache::<usize, 1>::new();
        let a = Arc::new(vec![1]); let same_bytes_new_allocation = Arc::new(vec![1]);
        let mut keep = vec![];
        for (n, (device, code, root)) in [
            (1, &a, &b"root-A"[..]), (2, &a, &b"root-A"[..]),
            (2, &a, &b"root-B"[..]), (2, &same_bytes_new_allocation, &b"root-B"[..]),
            (1, &a, &b"root-A"[..]),
        ].into_iter().enumerate() {
            let (v,h) = c.get_or_build(device, code, root, || build(n)).unwrap();
            assert_eq!((*v,h), (n,false)); keep.push(v);
        }
        assert!(c.get_or_build(1,&a,b"root-A",||build(99)).unwrap().1);
    }

    #[test]
    fn misses_do_not_pin_pipelines_or_code_and_failure_is_retryable() {
        let c = LiveCache::<usize,4>::new();
        let code = Arc::new(vec![1,2,3]);
        assert!(c.get_or_build(4,&code,b"r",||Err("refused")).is_err());
        let (v,h) = c.get_or_build(4,&code,b"r",||build(77)).unwrap();
        assert!(!h); let weak = Arc::downgrade(&v); drop(v);
        assert!(weak.upgrade().is_none());
        let wcode=Arc::downgrade(&code); drop(code); assert!(wcode.upgrade().is_none());
    }

    #[test]
    fn oversize_root_bypasses_cache_and_preserves_result() {
        let c=LiveCache::<u8,4>::new(); let code=Arc::new(vec![1]);
        let root=vec![0;MAX_ROOT+1];
        let first=c.get_or_build(1,&code,&root,||build(1)).unwrap();
        let second=c.get_or_build(1,&code,&root,||build(2)).unwrap();
        assert_eq!((*first.0, first.1, *second.0, second.1), (1,false,2,false));
    }

    #[test]
    fn a_stalled_speculative_or_failed_make_never_blocks_required_same_key() {
        let c=Arc::new(LiveCache::<u8,1>::new()); let code=Arc::new(vec![0]);
        let (started, running)=std::sync::mpsc::channel(); let (go, wait)=std::sync::mpsc::channel();
        let (cc, cd)=(c.clone(),code.clone());
        let bg=std::thread::spawn(move||cc.get_or_build(1,&cd,b"r",|| {
            started.send(()).unwrap();
            if wait.recv_timeout(std::time::Duration::from_secs(3)).is_err() { panic!("driver held a shared lock") }
            Err("speculation failed")
        }));
        running.recv().unwrap();
        let foreground=c.get_or_build(1,&code,b"r",||build(12)).unwrap();
        assert!(!foreground.1);
        go.send(()).unwrap(); assert!(bg.join().unwrap().is_err());
        assert!(c.get_or_build(1,&code,b"r",||build(99)).unwrap().1);
    }

    #[test]
    fn simultaneous_cold_misses_preserve_liveness_at_one_four_and_thirty_two_workers() {
        for n in [1,4,32] {
            let c=LiveCache::<usize,1>::new(); let code=Arc::new(vec![0]);
            let barrier=Barrier::new(n); let calls=AtomicUsize::new(0);
            let keep=std::thread::scope(|s| (0..n).map(|_|s.spawn(|| {
                c.get_or_build(1,&code,b"r",|| {
                    calls.fetch_add(1,SeqCst);
                    barrier.wait(); // forces every worker into its own build on a cold miss
                    build(11)
                }).unwrap()
            })).collect::<Vec<_>>().into_iter().map(|t|t.join().unwrap()).collect::<Vec<_>>());
            assert_eq!(calls.load(SeqCst), n); assert!(keep.iter().all(|(v,h)| **v==11 && !h));
            assert!(c.get_or_build(1,&code,b"r",||build(10)).unwrap().1);
        }
    }
}
