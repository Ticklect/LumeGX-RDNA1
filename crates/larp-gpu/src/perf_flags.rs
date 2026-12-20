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

/// The depth planes' pass gives each view's slot to the list that names it
/// until that list has run or is reset, in more heaps when every slot of
/// one is taken (`LARP_PLANE_VIEWS_HELD=1`, off: the ring of 256).
#[inline]
pub(crate) fn plane_views_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_opt_in(&ON, "LARP_PLANE_VIEWS_HELD", "depth planes' pass view slots held by their lists")
}
