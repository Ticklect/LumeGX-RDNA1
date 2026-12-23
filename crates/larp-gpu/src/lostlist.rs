//! What a command list lost for want of memory takes with it.
//!
//! A list whose close failed is sent as its barriers alone
//! (`HostList::closed_without_memory`). The lists of the frame behind it read
//! what it did not write: the memory holds another pass's bytes. A picture
//! read so is a wrong picture. The arguments of an indirect dispatch, a
//! counter or the links of a list a shader walks read so are work without an
//! end, and the card is lost. The title's own arguments are run as they are,
//! so nothing of ours bounds them.
//!
//! So from the lost list's submission to the frame's present, the title's
//! lists that draw or dispatch are not run either: each is sent as what
//! [`record`] makes of it. Lists that only copy or clear run, as they bring
//! what stays (uploads). The next frame starts from its own clears and
//! uploads, and the upscaler starts its history again.
//!
//! **Ray tracing structures** outlive the frame that builds them, and a ray
//! into one never built hangs the card too. A list notes what it builds
//! ([`Structures`]); the list in its place builds the bottom levels again and
//! makes each top level the empty one (its instances are written by the lists
//! lost): not one of no instances, which hung a card (`crate::rt`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// How long lists are left out at most, should no present come.
const MOST: Duration = Duration::from_secs(1);

/// The frame whose lists are left out and until when (`crate::host::now_ms`);
/// a frame of `u64::MAX`: none.
struct Window {
    frame: AtomicU64,
    until: AtomicU64,
}

impl Window {
    const fn new() -> Window {
        Window { frame: AtomicU64::new(u64::MAX), until: AtomicU64::new(0) }
    }

    fn open(&self, frame: u64, now: u64) {
        // (A second lost list of the frame does not make it longer.)
        if self.frame.swap(frame, Relaxed) != frame {
            self.until.store(now + MOST.as_millis() as u64, Relaxed);
        }
    }

    /// Asked in the submissions' order, under their lock.
    fn holds(&self, frame: u64, now: impl FnOnce() -> u64) -> bool {
        self.frame.load(Relaxed) == frame && now() < self.until.load(Relaxed)
    }
}

#[cfg(not(test))]
static WINDOW: Window = Window::new();
// (Tests that lose lists run beside others that send some.)
#[cfg(test)]
thread_local! {
    static WINDOW: Window = const { Window::new() };
}

#[cfg(not(test))]
fn window<R>(f: impl FnOnce(&Window) -> R) -> R {
    f(&WINDOW)
}
#[cfg(test)]
fn window<R>(f: impl FnOnce(&Window) -> R) -> R {
    WINDOW.with(f)
}

/// The upscaler is to start its history again.
static RESET: AtomicBool = AtomicBool::new(false);
/// Lists left out since the start.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// A lost list is submitted: the rest of the frame is left out.
#[cold]
pub(crate) fn submitted() {
    window(|w| w.open(crate::queue::presented(), crate::host::now_ms()));
    RESET.store(true, Relaxed);
}

/// Whether a list submitted now is behind a lost one of its frame.
#[inline]
pub(crate) fn behind() -> bool {
    window(|w| w.holds(crate::queue::presented(), crate::host::now_ms))
}

/// A list was left out: how many so far.
#[cold]
pub(crate) fn left_out() -> u64 {
    LEFT_OUT.fetch_add(1, Relaxed) + 1
}

/// Whether the upscaler is to start its history again, once.
#[inline]
pub(crate) fn take_reset() -> bool {
    RESET.load(Relaxed) && RESET.swap(false, Relaxed)
}

/// Ray tracing structure work of one list.
enum Work {
    /// A build, its geometry descriptions beside it.
    Build(Box<D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC>, Vec<D3D12_RAYTRACING_GEOMETRY_DESC>),
    Copy { to: u64, from: u64, how: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE },
}

/// What a list builds of ray tracing structures, in order, until its reset.
#[derive(Default)]
pub(crate) struct Structures(Mutex<Vec<Work>>);

// SAFETY: descriptions by address on the card; the one pointer in them is
// set from the list beside it when it is used.
unsafe impl Send for Structures {}
// SAFETY: as above, behind a lock.
unsafe impl Sync for Structures {}

impl Structures {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Work>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// # Safety
    /// `desc` is complete: a bottom level's geometry descriptions are an
    /// array of its count.
    pub(crate) unsafe fn built(&self, desc: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC) {
        let bottom = desc.Inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
        let array = desc.Inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY;
        let geometries = if bottom && array && desc.Inputs.NumDescs != 0 {
            // SAFETY: the caller's word.
            unsafe { std::slice::from_raw_parts(desc.Inputs.Anonymous.pGeometryDescs, desc.Inputs.NumDescs as usize) }.to_vec()
        } else {
            Vec::new()
        };
        self.lock().push(Work::Build(Box::new(*desc), geometries));
    }

    pub(crate) fn copied(&self, to: u64, from: u64, how: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE) {
        self.lock().push(Work::Copy { to, from, how });
    }

    pub(crate) fn clear(&self) {
        self.lock().clear();
    }

    /// Records it again into `list` (module notes), each top level as a copy
    /// of `empty`.
    fn record(&self, list: &ID3D12GraphicsCommandList, empty: Option<u64>) {
        let mut works = self.lock();
        if works.is_empty() {
            return;
        }
        let Ok(l4) = list.cast::<ID3D12GraphicsCommandList4>() else { return };
        let order = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
        for work in works.iter_mut() {
            // SAFETY: an open list; what the work names is kept by the list
            // it was recorded into until that list's reset.
            unsafe {
                // (A structure may be read by the next, and scratch is shared.)
                l4.ResourceBarrier(&[order.clone()]);
                match work {
                    Work::Build(desc, geometries) => {
                        let mut desc = **desc;
                        if desc.Inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
                            // (One the title gives no instances reads none.)
                            if desc.Inputs.NumDescs != 0 {
                                if let Some(empty) = empty {
                                    let clone = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE;
                                    l4.CopyRaytracingAccelerationStructure(desc.DestAccelerationStructureData, empty, clone);
                                }
                                continue;
                            }
                        } else {
                            // An update leaves a structure that is whole.
                            let update = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
                            if desc.Inputs.Flags.0 & update.0 != 0 || geometries.is_empty() {
                                continue;
                            }
                            desc.Inputs.Anonymous.pGeometryDescs = geometries.as_ptr();
                        }
                        l4.BuildRaytracingAccelerationStructure(&desc, None);
                    }
                    Work::Copy { to, from, how } => l4.CopyRaytracingAccelerationStructure(*to, *from, *how),
                }
            }
        }
        // SAFETY: an open list.
        unsafe { l4.ResourceBarrier(&[order]) };
    }
}

/// Records into `list` what stands for a list that is not run: its
/// textures' way through the layouts its barriers say (`entries`, as
/// `crate::barriers::record_layouts` takes them), which the lists behind it
/// start from, and its ray tracing structures.
pub(crate) fn record<'a>(
    list: &ID3D12GraphicsCommandList,
    entries: impl Iterator<Item = (&'a ID3D12Resource, [u32; 6], [u32; 2])>,
    structures: &Structures,
) -> windows::core::Result<()> {
    crate::barriers::record_layouts(&list.cast()?, entries);
    structures.record(list, crate::rt::empty_top());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_left_out_to_the_frames_present_and_not_past_the_time() {
        let w = Window::new();
        assert!(!w.holds(7, || 0));
        w.open(7, 100);
        assert!(w.holds(7, || 100));
        assert!(!w.holds(8, || 100), "the next frame runs");
        w.open(7, 900);
        assert!(w.holds(7, || 1099));
        assert!(!w.holds(7, || 1100), "without a present the lists run again");
        w.open(9, 2000);
        assert!(w.holds(9, || 2500));
    }
}

/// What a lost list built is there for the lists behind it: the bottom level
/// built again, the top level the empty one, whatever its instances held.
#[test]
fn a_lost_lists_structures_are_built_in_its_place() {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN};
    let Some(host) = crate::host::host() else {
        eprintln!("no host GPU; skipped");
        return;
    };
    let Some((device, empty)) = crate::rt::empty_for_test(host) else {
        eprintln!("no ray tracing on the host GPU; skipped");
        return;
    };
    let pool = crate::hostmem::Pool::RayTracing;
    let (vertices, data) = host.shared_buffer(pool, 256).unwrap();
    let corners: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    // SAFETY: the mapping of a buffer of 256 bytes. The instance (at 64) is
    // of bytes no structure is at.
    unsafe {
        std::ptr::copy_nonoverlapping(corners.as_ptr().cast::<u8>(), data, 36);
        std::ptr::write_bytes(data.add(64), 0xA5, 64);
    }
    // SAFETY: plain descriptions of live buffers; a list of ours, run and waited for.
    unsafe {
        let at = vertices.GetGPUVirtualAddress();
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    IndexFormat: DXGI_FORMAT_UNKNOWN,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexCount: 3,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: at, StrideInBytes: 12 },
                    ..Default::default()
                },
            },
        };
        let bottom = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: &geometry },
            ..Default::default()
        };
        let top = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: at + 64 },
            ..Default::default()
        };
        let structures = Structures::default();
        let mut kept = Vec::new();
        for inputs in [bottom, top] {
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info);
            let make = |size, state| crate::rt::buffer(size, state, "ray tracing test").unwrap();
            let to = make(info.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE);
            let scratch = make(info.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            structures.built(&D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: to.GetGPUVirtualAddress(),
                Inputs: inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
            });
            kept.push((to, scratch));
        }
        let sizes = host.uav_buffer(pool, 64).unwrap();
        let back = host.read_back_buffer(pool, 64).unwrap();
        let list = host.new_list().unwrap();
        structures.record(list.list(), Some(empty.GetGPUVirtualAddress()));
        let l4 = list.list().cast::<ID3D12GraphicsCommandList4>().unwrap();
        let move_to = |from, to| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(&sizes),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
            ..Default::default()
        };
        l4.ResourceBarrier(&[move_to(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        // SERIALIZATION: bytes, then how many bottom levels the structure names.
        let what = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: sizes.GetGPUVirtualAddress(),
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_SERIALIZATION,
        };
        l4.EmitRaytracingAccelerationStructurePostbuildInfo(
            &what,
            &[kept[0].0.GetGPUVirtualAddress(), kept[1].0.GetGPUVirtualAddress()],
        );
        l4.ResourceBarrier(&[move_to(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l4.CopyBufferRegion(&back, 0, &sizes, 0, 64);
        list.close();
        host.execute(&[&list]);
        host.device.GetDeviceRemovedReason().expect("the card is still there");
        let mut ptr = std::ptr::null_mut();
        back.Map(0, None, Some(&mut ptr)).unwrap();
        let [bottom_bytes, bottom_names, top_bytes, top_names] = ptr.cast::<[u64; 4]>().read();
        assert!(bottom_bytes > 0 && bottom_names == 0, "{bottom_bytes} bytes, {bottom_names} names");
        assert!(top_bytes > 0 && top_names == 1, "the empty top level names its one bottom level: {top_bytes} bytes, {top_names} names");
        list.release();
    }
}
