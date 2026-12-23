//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

mod access;
mod uploadheaps;
mod submitzones;
mod half_check;
mod submitgap;
mod submitwork;
mod feedscatter;
mod thin;
mod objectqueue;
mod bindhead;
mod heappass;
mod recordshortcuts;
mod argcopy;
mod ahead;
mod fedonce;
mod tablesteps;
mod entrysteps;
mod meshsteps;
pub mod framewaits;
pub mod storageworkers;
pub mod threadpol;
pub mod timeline;
#[cfg(feature = "aftermath")]
mod aftermath;
mod allocators;
mod amdgen;
mod askwhy;
mod texheap;
mod barriers;
mod byteviews;
mod caps;
pub use caps::{card_memory_mb, card_vendor, on_card};
mod pix;
mod made;
mod heaps;
mod sparse;
pub mod cardmem;
mod commitmem;
mod shortmem;
mod budgets;
mod hostmem;
mod poolheap;
mod seat;
mod ownedslab;
mod uppack;
mod upscalerinput;
pub mod awake;
pub mod heapfeed;
/// What ends the host's render passes, counted.
#[cfg(feature = "diagnostics")]
mod passes;
pub mod pager;
pub mod pieces;
/// Streamed mip levels on the card, under handles (in the title's memory's place).
pub mod mips;
mod bufobj;
/// The title's freed view slots, held back from its pool while lists in flight can name them.
pub mod slotfree;
/// The title's graphics records given back, held until no list in flight
/// can read them.
pub mod recfree;
/// Diagnostics: the title's choice of the local lights given a shadow slot, and its cap.
pub mod shadowslots;
/// Diagnostics: what each host descriptor shows, and those that show a destroyed object.
mod shows;
/// Diagnostics: the slots a material's texture-index table names, by what each names.
#[cfg(feature = "diagnostics")]
pub mod tableslots;
pub mod bvh;
pub mod scenepass;
pub mod dlss;
pub mod dlssfg;
pub mod ffx;
mod thrown;
pub mod fsr;
mod fsrfg;
mod fgcar;
mod fgclock;
mod fgcommit;
mod fgdrain;
mod fgpace;
mod hairtables;
#[cfg(test)]
#[path = "../build/patch.rs"]
mod ffx_patch;
mod mvfg;
mod xefg;
pub mod xess;
pub mod capture;
pub mod console;
pub mod antilag;
pub mod copyback;
#[cfg(feature = "diagnostics")]
mod constcheck;
#[cfg(feature = "diagnostics")]
pub mod passrec;
pub mod portals;
mod copyorder;
#[cfg(feature = "diagnostics")]
mod copystat;
/// The diagnostics build's counting allocator, for the binary to wrap its
/// own in.
#[cfg(feature = "diagnostics")]
pub use copystat::Counting;
mod heaptally;
pub mod ownheap;
pub use heaptally::{Tallied, tally};
mod insist;
mod madeonce;
mod aheadlist;
mod lostlist;
pub use insist::Insisting;
pub mod descriptor;
pub mod device;
mod draw;
mod perf_flags;
pub use perf_flags::opt_fence_wait;
pub mod dxgi;
pub mod fence;
pub mod frame;
mod finals;
pub mod cardzones;
pub mod phases;
mod fillclose;
mod fillorder;
mod formatviews;
mod freedtex;
mod halves;
pub mod hdr;
pub(crate) mod hudless;
mod host;
mod indirect;
mod meshrecords;
pub mod lighting;
pub mod list;
mod listguard;
#[cfg(feature = "diagnostics")]
mod loopreport;
pub mod object;
pub mod overlay;
pub mod pipeline;
mod presentqueue;
mod primitive;
pub mod query;
pub mod queue;
mod queues;
pub mod reflex;
pub mod records_learned;
pub mod regions;
pub mod resource;
pub mod root;
pub mod rootsize;
mod rt;
mod sampler;
mod scopes;
pub mod shader_cache;
#[cfg(test)]
mod shader_manifest;
pub mod shader_replace;
pub mod sharpen;
mod ambient;
mod screenprobes;
mod ours;
mod exposure;
mod postsweep;
mod census;
mod drawcalls;
mod localsums;
mod argpages;
mod drawcount;
mod memory;
mod shadow;
mod safecopy;
mod staging;
#[cfg(feature = "diagnostics")]
mod nullviews;
#[cfg(feature = "diagnostics")]
mod skinstat;
pub mod signature;
pub mod texevents;
#[cfg(feature = "diagnostics")]
mod pickwatch;
#[cfg(feature = "diagnostics")]
mod texlevels;
mod texture;
mod titleviews;
pub mod planes;
mod stall;
mod stressmap;
mod stutter;
pub mod streamed;
pub mod tablefill;
#[allow(dead_code)] // (Storage first: its users follow in the same change.)
mod tablespans;
mod tabledirect;
mod nodevice;
mod vmcalls;
mod watch;
pub mod wcheap;
pub mod wcdemand;
#[cfg(feature = "diagnostics")]
mod writers;

pub use host::{
    HostAdapter, host_adapter,
    WindowMessageHandler, alt_enter, ask_borderless, borderless_status, dispatch_presenter_message, dred_after_crash, name_window,
    on_every_report, on_failure, on_frame_thread, on_presenter_message, on_report, window_name,
};
pub use hostmem::title_wc_heap;
pub use uploadheaps::proxy as other_dxgi;
pub use nodevice::no_device;

/// Whether our own pass lights the title's screen probes, none of whose rays are traced then. Known once the host device is
/// ([`no_device`]).
pub fn probes_lit_here() -> bool {
    screenprobes::lights()
}
pub use titleviews::title_memory_view;
/// For the runtime's changes of mapping (`larp-hle` xmem): `f`, a call
/// that maps (`unmap` false) or takes away (true) a view of title memory,
/// timed with our own memory-map calls in diagnostics builds.
pub fn mapping_call<T>(unmap: bool, f: impl FnOnce() -> T) -> T {
    let _zone = if unmap {
        larp_tracy::zone!("title memory: unmap a view")
    } else {
        larp_tracy::zone!("title memory: map a view")
    };
    vmcalls::timed(f, |_| if unmap { vmcalls::Vm::Unmap } else { vmcalls::Vm::Map })
}
/// The runtime's memory-map calls other than mapping a view into a
/// placeholder and taking one away ([`mapping_call`]).
#[derive(Clone, Copy)]
pub enum MappingCall {
    /// Splitting a placeholder around a range before mapping a view there,
    /// or joining the placeholders a range lies over.
    Split,
}
/// For the runtime's other memory-map calls: `f`, a call of kind `kind`,
/// timed with our own memory-map calls in diagnostics builds; `ok` says
/// whether it did what it was asked (a split that failed is counted apart).
pub fn mapping_call_of<T>(kind: MappingCall, f: impl FnOnce() -> T, ok: impl FnOnce(&T) -> bool) -> T {
    let _zone = match kind {
        MappingCall::Split => larp_tracy::zone!("title memory: split a placeholder"),
    };
    vmcalls::timed(f, |r| match kind {
        MappingCall::Split if ok(r) => vmcalls::Vm::Split,
        MappingCall::Split => vmcalls::Vm::SplitFailed,
    })
}
/// Diagnostics, for the runtime's changes of mapping: counts `n` under
/// `what` (0 scattered mappings, 1 their pages, 2 their runs of addresses
/// that follow one another, 3 pages mapped where they are shown already,
/// 4 placeholder splits not made as the range was known to be one
/// placeholder, 5 of those mappings failing all the same).
pub fn mapping_note(what: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_note(what, n);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (what, n);
}
/// Where a change of title memory's mapping comes from ([`mapping_change`]).
#[derive(Clone, Copy)]
pub enum MappingOrigin {
    /// `XMemMapPhysicalPages` called by `XMemMapPhysicalPagesScatter`, page
    /// by page.
    Scatter,
    /// `XMemMapPhysicalPages` called by the title, returning to `at`; the
    /// title's image is at `image` (0 unknown).
    Title { at: usize, image: usize },
}
/// Diagnostics: one change of title memory's mapping from `origin`, mapping
/// (`map`) or clearing `pages` pages.
pub fn mapping_change(origin: MappingOrigin, map: bool, pages: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_change(origin, map, pages);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (origin, map, pages);
}
pub use stall::title_file_read;
pub use watch::{
    ViewShort, kernel_write_begins, kernel_wrote, title_memory_reading, title_memory_remapped,
    title_memory_remapping,
    title_memory_view_again, title_memory_view_call, title_memory_view_cut, title_memory_view_short,
};

/// The system refused the title `size` bytes for its commit limit, and it is
/// asked again: the layer's reserve goes and the page file is grown for it
/// (`crate::shortmem`).
pub fn commit_refused(size: usize) {
    shortmem::title_refused(size as u64);
}
