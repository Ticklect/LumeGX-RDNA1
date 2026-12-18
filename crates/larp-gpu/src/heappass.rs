//! How the once-a-frame pass over the view heap's buffer views
//! (`crate::draw`'s `heap_buffers`) hands its refreshes to the list.
//!
//! `old`: a list of the copies, a list of the asks, a map of the copies that
//! are not write-watched, and a lock of the list for every copy only held.
//! `new`: each copy's range as the pass keeps it, straight into the list under
//! one lock (`HostList::defer_heap`). The same copies and ranges either way,
//! every frame.
//!
//! `LARP_HEAP_PASS_BATCH=old|new` (default `new`). A diagnostics build always
//! takes `old`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

fn now() -> &'static AtomicBool {
    static NEW: OnceLock<AtomicBool> = OnceLock::new();
    NEW.get_or_init(|| {
        AtomicBool::new(match std::env::var("LARP_HEAP_PASS_BATCH").unwrap_or_default().trim() {
            "" | "new" => true,
            "old" => false,
            other => {
                tracing::warn!("LARP_HEAP_PASS_BATCH={other} is neither old nor new; new is used");
                true
            }
        })
    })
}

#[cfg(not(feature = "diagnostics"))]
pub(crate) fn batched() -> bool {
    now().load(Relaxed)
}
