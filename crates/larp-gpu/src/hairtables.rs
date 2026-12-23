//! The hair's colour tables, whose rows are read when the title records their copy.
//!
//! Each frame the title writes the hair colours of the characters in view into
//! a buffer and copies them into two small textures, which the hair's resolve
//! reads by row. An upload from a buffer is filled when its list is submitted
//! (`HostList::defer_fill`); by then the title may have written the next
//! frame's rows over these, with other characters at other rows: hair flashes
//! grey, at 30 fps most of all. So a copy into one of the two textures takes
//! its rows at the title's call; a list whose calls are written down
//! (`crate::thin`) records what it holds first, and then that call at once.
//!
//! The textures are told by the resolve's own table ([`noted`]), so the copies
//! before its first run are filled as before.
//!
//! Found by vodka (31c12b6f, its #1881 and #4932: sanleesam, pedrovl97-netizen,
//! fromthemoonx, 1tsethan).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::descriptor::View;

/// `CS_ResolveToGBufferTiled_0` to `_7`.
const RESOLVES: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// Where the resolve's table at root slot 0 has the two textures' views, in bytes (the programs
/// read T4+0x3e0 and T4+0x400).
const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];

/// The title's two textures, as the last resolve bound them; 0: none yet.
struct Tables([AtomicUsize; 2]);

static TABLES: Tables = Tables([const { AtomicUsize::new(0) }; 2]);

impl Tables {
    /// The resolve binds `views`; one that is no texture's leaves what is known.
    fn bound(&self, views: [Option<View>; 2]) {
        for (known, view) in self.0.iter().zip(views) {
            if let Some(View::Shader(resource, _)) = view
                && known.load(Relaxed) != resource
            {
                known.store(resource, Relaxed);
            }
        }
    }

    fn has(&self, resource: usize) -> bool {
        resource != 0 && self.0.iter().any(|t| t.load(Relaxed) == resource)
    }

    fn released(&self, resource: usize) {
        for known in &self.0 {
            // (Unless a resolve on another thread names a new one just now.)
            let _ = known.compare_exchange(resource, 0, Relaxed, Relaxed);
        }
    }
}

/// Whether program `hash` is the hair's resolve.
pub(crate) fn resolves(hash: &str) -> bool {
    RESOLVES.contains(&hash)
}

/// The hair's resolve runs with the table at `table` in its root slot 0.
pub(crate) fn noted(table: u64) {
    TABLES.bound(VIEWS_AT.map(|at| crate::descriptor::view(table + at)));
}

/// The title's object `resource` is released: another may be made at its address.
pub(crate) fn forget(resource: usize) {
    TABLES.released(resource);
}

/// Whether a copy from a buffer into the texture `resource` reads the buffer at the title's call.
pub(crate) fn reads_now(resource: usize) -> bool {
    let now = TABLES.has(resource);
    if now {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("hair colours: their tables' copies are read when the title records them"));
    }
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_those_the_last_resolve_bound() {
        let t = Tables([const { AtomicUsize::new(0) }; 2]);
        assert!(!t.has(0) && !t.has(0x100));
        t.bound([Some(View::Shader(0x100, None)), Some(View::Shader(0x200, None))]);
        assert_eq!([0x100, 0x200, 0x300].map(|r| t.has(r)), [true, true, false]);
        // No view, or no texture's: what is known stays.
        t.bound([Some(View::Constant(0x300, 256)), None]);
        assert_eq!([0x100, 0x200, 0x300].map(|r| t.has(r)), [true, true, false]);
        // The title made one anew.
        t.bound([None, Some(View::Shader(0x300, None))]);
        assert_eq!([0x100, 0x200, 0x300].map(|r| t.has(r)), [true, false, true]);
        t.released(0x100);
        t.released(0x400);
        assert_eq!([0, 0x100, 0x300].map(|r| t.has(r)), [false, false, true]);
    }

    #[test]
    fn rows_taken_at_the_call_are_not_the_next_frames() {
        let mut rows = vec![0x11u8; 64 * 4 * 150];
        let mut upload = vec![0u8; rows.len()];
        crate::host::fill_at_call(upload.as_mut_ptr(), rows.as_ptr(), rows.len());
        rows.fill(0x22);
        assert!(upload.iter().all(|&b| b == 0x11));
    }

    #[test]
    fn the_resolves_are_told_by_their_whole_hash() {
        assert!(RESOLVES.iter().all(|h| resolves(h)));
        assert!(!resolves("1c81") && !resolves(""));
    }
}
