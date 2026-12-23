//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var_os(var)
            .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"));
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// A switch of the recording and submission set, read once by its caller: on unless the
/// variable is `0` or `off`.
pub(crate) fn speed_on(var: &str) -> bool {
    std::env::var(var).map_or(true, |v| !matches!(v.trim(), "0" | "off"))
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

/// The title's graphics heap fed straight into card memory the CPU maps
/// (`LARP_FED_MAPPED`, by the host unless `0` or `1`, chosen in `crate::caps`):
/// where the host has CPU-visible
/// card heaps (`GPUUploadHeapSupported`: Resizable BAR on, a recent driver),
/// the fed heap's card buffer lies in one, and an announcement's bytes go
/// from title memory into it at once (`crate::heapfeed`), with no copy on
/// the copy queue and no host queue waiting for one. Elsewhere the copies
/// stay. From ka1qux/clancy-larp 25f21397 (CLANCY_FED_MAPPED), measured there
/// on an RX 7800 XT: median frame the same, P95 37-39 to 36.6 ms, P99 46-54
/// to 43-44 ms, about 1 ms less CPU a frame, 0.4 GB less working set.
pub(crate) fn fed_mapped() -> crate::caps::Switch {
    crate::caps::Switch::from_env_or("LARP_FED_MAPPED", crate::caps::Switch::Auto)
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

/// Release-only retirement is destroyed in byte/count-budgeted chunks by
/// the reaper instead of in one inline batch when a cohort is large
/// (`crate::host::queue_release`). `LARP_REAP_BUDGET=0` restores the old
/// whole-batch behaviour for A/B; it has no effect while
/// `LARP_OPT_RELEASE_HELD=0` (that already drops inline).
#[inline]
pub(crate) fn reap_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_REAP_BUDGET",
        "byte/count-budgeted deferred destruction",
    )
}

/// Whether to install the title's native fence wait detour on supported builds.
pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_FENCE_WAIT", "title fence wait")
}

#[inline]
pub(crate) fn opt_skip_untouched_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_SKIP_UNTOUCHED_LISTS",
        "skip submitting untouched title command lists",
    )
}

/// The submission's one write-watch asking (`crate::watch::ask_once`)
/// batches its lone ranges: known views looked up under one guards lock,
/// overlapping ranges asked about once, coverage of the ranges asked
/// ahead checked by binary search instead of a scan per range. All
/// under the journal's write lock, whose hold across the kernel askings
/// is what serialises the refresh threads behind it, so the batching
/// shortens that hold; the askings themselves and the journal's answers
/// are the same. `LARP_OPT_WATCH_ASK_BATCH=0` asks range by range as
/// before, for A/B.
#[inline]
pub(crate) fn opt_watch_ask_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_WATCH_ASK_BATCH",
        "write-watch one-asking lone ranges batched",
    )
}

/// [`env_bool`] for a switch that is off unless `<FLAG>=1`.
#[inline]
pub(crate) fn env_opt_in(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var(var).is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// A readback object's upload reads title memory and publishes its hash as
/// one snapshot no landing ran through (`LARP_READBACK_SNAPSHOT=1`, off).
#[inline]
pub(crate) fn readback_snapshot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_opt_in(&ON, "LARP_READBACK_SNAPSHOT", "readback object upload snapshots")
}


/// Heap-bytes-by-place for a buffer view beginning 4, 8 or 12 bytes into a
/// 16-byte unit of the fed heap (`LARP_HEAP_BYTES_PLACE`, on unless `0` or
/// `off`): the view is named by its place in the heap view
/// (`larp_shader::emit::place_word`) instead of a view being made of it at
/// every bind. The idea is larpcity/larp #6847's (Sergey Aksenov and
/// gamingwithhomie), as carried by ka1qux/clancy-larp
/// (`CLANCY_HEAP_BYTES_PLACE`, on for AMD except RDNA2, RDNA1 included),
/// GPL-3.0-or-later; the encoding here is LumeGX's own. Off, only a view
/// on 16 bytes is named by place, as before.
#[inline]
pub(crate) fn heap_bytes_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_HEAP_BYTES_PLACE", "heap bytes by place (sub-16-byte views)")
}

/// Root constants sent as their changed span alone (`LARP_ROOT_SPAN`, on
/// unless `0` or `off`): a block of constants the list already holds but
/// for a run of dwords is set from the first changed dword to the last,
/// not whole. The constants the list ends with are the same either way.
/// Root-binding elision as an idea is EXTERNAL #9's (NoMesh/LowSpec/Vodka
/// lineage, GPL-3.0-or-later); this span form is an independent
/// implementation of that generic mechanism, no code taken.
#[inline]
pub(crate) fn root_span() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_ROOT_SPAN", "root constants by changed span")
}

/// Adjacent held submission parts run as one where nothing between them
/// is still waited for (`LARP_LIST_COALESCE`, on unless `0` or `off`):
/// parts of a queue's held line separated only by memory-value waits that
/// are already met go to the card in one submission, in their order.
/// Adjacent-list coalescing as an idea is EXTERNAL #9's
/// (NoMesh/LowSpec/Vodka lineage, GPL-3.0-or-later); this is an
/// independent implementation of that generic mechanism, no code taken.
/// It runs only on the synchronous submission path (timing mode,
/// `LARP_GPU_TIMING` set): normal runs submit late, as flights, and
/// merging flights is PR-15's to do with its settling rules.
#[inline]
pub(crate) fn list_coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_LIST_COALESCE", "adjacent held list coalescing")
}
