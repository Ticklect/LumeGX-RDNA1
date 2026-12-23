//! A test's switch: work for the graphics kernel's page tables while the title plays (`LARP_STRESS_MAP`).
//!
//! Players' cards are lost with a page fault at an address that holds living memory of the runtime's or the driver's own
//! (a command pool, the breadcrumbs' buffer), between two lists. No call of the layer takes such memory away. What the
//! layer does do at such places is to change the card's address space: a heap or a committed buffer made or let go,
//! tiles of a reserved buffer mapped or unmapped. With the switch a thread does one of these over and over, with
//! memory nothing else names, so every one of them is allowed at any time. A card lost far sooner with one of them than
//! without shows which of them to leave out in play; one that stays for as long clears it.
//!
//! `LARP_STRESS_MAP=tiles|buffers|heaps[:times a second]` (100 if not given); unset: nothing.

use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum What {
    /// 64 KiB tiles of a reserved buffer, to a heap's and to none in turn, on the graphics queue.
    Tiles,
    /// A committed buffer of 1 MB in the PC's memory and one on the card, made and let go.
    Buffers,
    /// A heap of 32 MB on the card, made and let go.
    Heaps,
}

/// What `text` asks and how often a second.
fn asked(text: &str) -> Option<(What, u32)> {
    let (what, rate) = text.trim().split_once(':').unwrap_or((text.trim(), "100"));
    let what = match what {
        "tiles" => What::Tiles,
        "buffers" => What::Buffers,
        "heaps" => What::Heaps,
        _ => return None,
    };
    Some((what, rate.parse().ok().filter(|r| (1..=10_000).contains(r))?))
}

/// Starts the thread, if asked.
pub(crate) fn start(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    let Ok(text) = std::env::var("LARP_STRESS_MAP") else { return };
    let Some((what, rate)) = asked(&text) else {
        tracing::warn!(text, "LARP_STRESS_MAP: tiles, buffers or heaps, with :times a second");
        return;
    };
    tracing::warn!(?what, rate, "LARP_STRESS_MAP: a test's switch, the card's address space is changed over and over");
    let (device, queue) = (device.clone(), queue.clone());
    let made = std::thread::Builder::new().name("larp-stress-map".into()).spawn(move || {
        let mut done = 0u64;
        while let Ok(n) = turn(&device, &queue, what, rate) {
            done += n;
            tracing::info!(done, ?what, "LARP_STRESS_MAP");
        }
        tracing::error!(done, ?what, "LARP_STRESS_MAP: ended, a call failed (the card is lost, or memory was refused)");
    });
    if let Err(e) = made {
        tracing::error!("LARP_STRESS_MAP: no thread ({e})");
    }
}

/// Ten seconds of it: how many changes were made.
fn turn(device: &ID3D12Device, queue: &ID3D12CommandQueue, what: What, rate: u32) -> windows::core::Result<u64> {
    const TILES: u32 = 256;
    let pause = Duration::from_secs(1) / rate;
    let times = u64::from(rate) * 10;
    let desc = |width| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap_of = |size| {
        let mut heap: Option<ID3D12Heap> = None;
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            ..Default::default()
        };
        // SAFETY: a plain creation; the out pointer is ours.
        unsafe { device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
    };
    let tiled = if what == What::Tiles {
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation; the out pointer is ours.
        unsafe { device.CreateReservedResource(&desc(u64::from(TILES) << 16), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)? };
        buffer.zip(heap_of(u64::from(TILES) << 16)?)
    } else {
        None
    };
    for i in 0..times {
        match what {
            What::Tiles => {
                let Some((buffer, heap)) = &tiled else { break };
                // A run of 8 tiles somewhere in the buffer, mapped at even turns and to none at odd ones.
                let at = D3D12_TILED_RESOURCE_COORDINATE { X: (i / 2 * 40 % u64::from(TILES)) as u32, ..Default::default() };
                let size = D3D12_TILE_REGION_SIZE { NumTiles: 8, ..Default::default() };
                let (flag, from, count) = (if i % 2 == 0 { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL }, at.X, 8);
                // SAFETY: our own buffer and heap, used by nothing else; tiles in both; the queue is free-threaded.
                unsafe {
                    queue.UpdateTileMappings(buffer, 1, Some(&at), Some(&size), (i % 2 == 0).then_some(heap), 1, Some(&flag), Some(&from), Some(&count), D3D12_TILE_MAPPING_FLAG_NONE);
                }
            }
            What::Buffers => {
                for (kind, state) in [(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ), (D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON)] {
                    let mut buffer: Option<ID3D12Resource> = None;
                    // SAFETY: a plain creation; let go here, named by no list.
                    unsafe {
                        device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc(1 << 20), state, None, &mut buffer)?;
                    }
                }
            }
            What::Heaps => drop(heap_of(32 << 20)?),
        }
        std::thread::sleep(pause);
    }
    // The buffer goes only once the queue has run its last mapping.
    if tiled.is_some() {
        // SAFETY: a fence of our own, waited for.
        unsafe {
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            queue.Signal(&fence, 1)?;
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    // SAFETY: a plain query.
    unsafe { device.GetDeviceRemovedReason() }.map(|()| times)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::core::Interface;

    #[test]
    fn what_is_asked() {
        assert_eq!(asked("tiles"), Some((What::Tiles, 100)));
        assert_eq!(asked(" buffers:1000 "), Some((What::Buffers, 1000)));
        assert_eq!(asked("heaps:20"), Some((What::Heaps, 20)));
        assert_eq!((asked("heaps:0"), asked("heaps:x"), asked("1"), asked("")), (None, None, None, None));
    }

    /// The card works on lists that read the PC's memory, each from a pool of its own, while its address space changes:
    /// without the title, for the card that is lost in play. `LARP_STRESS_SECONDS` (10) for each of the three and for none.
    #[test]
    #[ignore = "a test of the card and its driver: some seconds of full work"]
    fn the_card_stays_while_its_address_space_changes() {
        let seconds = std::env::var("LARP_STRESS_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(10u64);
        // SAFETY: plain creations; every list is waited for before its pool is used again.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            let device = device.expect("a device");
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
            let buffer = |kind, state| {
                let mut b: Option<ID3D12Resource> = None;
                let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 64 << 20, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
                device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut b).expect("a buffer");
                b.expect("a buffer")
            };
            let up = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let to = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            const AHEAD: u64 = 11;
            let lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> = (0..AHEAD)
                .map(|_| {
                    let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("a pool");
                    let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("a list");
                    list.Close().expect("closed");
                    (alloc, list)
                })
                .collect();
            let mut value = 0u64;
            for what in [None, Some(What::Tiles), Some(What::Buffers), Some(What::Heaps)] {
                let stop = std::sync::atomic::AtomicBool::new(false);
                let (sent, changes) = std::thread::scope(|s| {
                    let churn = s.spawn(|| {
                        let mut n = 0;
                        while let (Some(what), false) = (what, stop.load(std::sync::atomic::Ordering::Relaxed)) {
                            n += turn(&device, &queue, what, if what == What::Heaps { 100 } else { 1000 }).expect("the card stays");
                        }
                        n
                    });
                    let (started, first) = (std::time::Instant::now(), value);
                    while started.elapsed() < Duration::from_secs(seconds) {
                        value += 1;
                        while fence.GetCompletedValue() + AHEAD < value {
                            device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("lost with {what:?} after {:?}: {e}", started.elapsed()));
                            std::thread::yield_now();
                        }
                        let (alloc, list) = &lists[(value % AHEAD) as usize];
                        alloc.Reset().expect("reset");
                        list.Reset(alloc, None).expect("reset");
                        for k in 0..200u64 {
                            list.CopyBufferRegion(&to, (k * 7919 % 1000) << 16, &up, ((k + value) * 104_729 % 1000) << 16, 65536);
                        }
                        list.Close().expect("closed");
                        queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
                        queue.Signal(&fence, value).expect("signalled");
                    }
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    (value - first, churn.join().expect("the changes"))
                });
                println!("{what:?}: {sent} lists, {changes} changes of the address space, the card stays");
            }
            while fence.GetCompletedValue() < value {
                std::thread::yield_now();
            }
        }
    }

    /// One round of a depth or colour target that shares its memory with a buffer another pass filled.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Shares {
        /// As the title does: from no contents to the target's layout with no discard flag, then a full clear.
        Cleared,
        /// A depth texture with the discard flag to the common layout, its twin copied into it, to depth writes, to no
        /// contents: what the layer does with a depth texture that shaders write.
        Copied,
        /// The same without the copy: nothing writes the texture between the two (`LARP_TWIN_LATE=1`).
        NotCopied,
    }

    /// Whether the card stays with each of [`Shares`], over and over, `LARP_STRESS_SECONDS` (10) each, without the title.
    /// `LARP_STRESS_SHARES=cleared|copied|notcopied`: that one alone. A card lost with one of them shows what may not be
    /// left as it is.
    #[test]
    #[ignore = "a test of the card and its driver: some seconds of full work"]
    fn the_card_stays_with_targets_that_share_their_memory() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let seconds = std::env::var("LARP_STRESS_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(10u64);
        let only = std::env::var("LARP_STRESS_SHARES").ok().map(|v| v.trim().to_ascii_lowercase());
        const W: u32 = 1920;
        const H: u32 = 1080;
        const NONE: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_NO_ACCESS;
        const COMMON: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_COMMON;
        let textures = |list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sync: [D3D12_BARRIER_SYNC; 2], access: [D3D12_BARRIER_ACCESS; 2], layout: [D3D12_BARRIER_LAYOUT; 2], discard: bool| {
            let entry = D3D12_TEXTURE_BARRIER {
                SyncBefore: sync[0],
                SyncAfter: sync[1],
                AccessBefore: access[0],
                AccessAfter: access[1],
                LayoutBefore: layout[0],
                LayoutAfter: layout[1],
                // SAFETY: borrowed for the call below.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: if discard { D3D12_TEXTURE_BARRIER_FLAG_DISCARD } else { D3D12_TEXTURE_BARRIER_FLAG_NONE },
            };
            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &entry } };
            // SAFETY: an open list, a live texture.
            unsafe { list.Barrier(&[group]) };
        };
        // SAFETY: plain creations; every list is waited for before its pool is used again and before anything goes.
        unsafe {
            let mut device: Option<ID3D12Device10> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            let device = device.expect("a device");
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
            const SIZE: u64 = 32 << 20;
            let one = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
            let bytes = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: SIZE, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: one, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let picture = |format, flags| D3D12_RESOURCE_DESC1 { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(W), Height: H, DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: one, Flags: flags, ..Default::default() };
            let mut heap: Option<ID3D12Heap> = None;
            device
                .CreateHeap(&D3D12_HEAP_DESC { SizeInBytes: SIZE, Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, Flags: D3D12_HEAP_FLAG_ALLOW_ALL_BUFFERS_AND_TEXTURES, ..Default::default() }, &mut heap)
                .expect("a heap");
            let heap = heap.expect("a heap");
            let placed = |desc: &D3D12_RESOURCE_DESC1| {
                let mut t: Option<ID3D12Resource> = None;
                device.CreatePlacedResource2(&heap, 0, desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, &mut t).expect("a texture");
                t.expect("a texture")
            };
            let depth = placed(&picture(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL));
            let colour = placed(&picture(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET));
            let mut shared: Option<ID3D12Resource> = None;
            device.CreatePlacedResource(&heap, 0, &bytes, D3D12_RESOURCE_STATE_COMMON, None, &mut shared).expect("a buffer");
            let shared = shared.expect("a buffer");
            let committed = |kind, desc: &D3D12_RESOURCE_DESC1, layout| {
                let mut r: Option<ID3D12Resource> = None;
                device.CreateCommittedResource3(&D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, D3D12_HEAP_FLAG_NONE, desc, layout, None, None, None, &mut r).expect("a resource");
                r.expect("a resource")
            };
            let twin = committed(D3D12_HEAP_TYPE_DEFAULT, &picture(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_NONE), D3D12_BARRIER_LAYOUT_COPY_SOURCE);
            let mut up: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &bytes, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut up).expect("a buffer");
            let up = up.expect("a buffer");
            let mut at = std::ptr::null_mut();
            up.Map(0, None, Some(&mut at)).expect("mapped");
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            for i in 0..SIZE as usize / 8 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                at.cast::<u64>().add(i).write(x);
            }
            up.Unmap(0, None);
            let views = |kind| {
                let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 1, ..Default::default() }).expect("a view heap");
                heap
            };
            let (dsvs, rtvs) = (views(D3D12_DESCRIPTOR_HEAP_TYPE_DSV), views(D3D12_DESCRIPTOR_HEAP_TYPE_RTV));
            let (dsv, rtv) = (dsvs.GetCPUDescriptorHandleForHeapStart(), rtvs.GetCPUDescriptorHandleForHeapStart());
            device.CreateDepthStencilView(&depth, Some(&D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() }), dsv);
            device.CreateRenderTargetView(&colour, None, rtv);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            const AHEAD: u64 = 11;
            let lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7)> = (0..AHEAD)
                .map(|_| {
                    let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("a pool");
                    let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("a list");
                    list.Close().expect("closed");
                    (alloc, list)
                })
                .collect();
            let all = D3D12_BARRIER_SYNC_ALL;
            let (undefined, common) = (D3D12_BARRIER_LAYOUT_UNDEFINED, D3D12_BARRIER_LAYOUT_COMMON);
            let (deep, deep_layout) = (D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE);
            let (target, target_layout) = (D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
            let (dest, dest_layout) = (D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST);
            let mut value = 0u64;
            for how in [Shares::Cleared, Shares::Copied, Shares::NotCopied] {
                if only.as_deref().is_some_and(|o| o != format!("{how:?}").to_ascii_lowercase()) {
                    continue;
                }
                let (started, first) = (std::time::Instant::now(), value);
                while started.elapsed() < Duration::from_secs(seconds) {
                    value += 1;
                    while fence.GetCompletedValue() + AHEAD < value {
                        device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("lost with {how:?} after {:?}: {e}", started.elapsed()));
                        std::thread::yield_now();
                    }
                    let (alloc, list) = &lists[(value % AHEAD) as usize];
                    alloc.Reset().expect("reset");
                    list.Reset(alloc, None).expect("reset");
                    for round in 0..8u64 {
                        // The other pass: other bytes over all of the shared memory each time.
                        let from = (value + round) % 64 * 65536;
                        list.CopyBufferRegion(&shared, 0, &up, from, SIZE - from);
                        let every = D3D12_GLOBAL_BARRIER { SyncBefore: all, SyncAfter: all, AccessBefore: COMMON, AccessAfter: COMMON };
                        list.Barrier(&[D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &every } }]);
                        if how == Shares::Cleared {
                            textures(list, &depth, [all, all], [NONE, deep], [undefined, deep_layout], false);
                            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.0, 0, None);
                            textures(list, &depth, [all, all], [deep, NONE], [deep_layout, undefined], false);
                            textures(list, &colour, [all, all], [NONE, target], [undefined, target_layout], false);
                            list.ClearRenderTargetView(rtv, &[0.5, 0.5, 0.5, 1.0], None);
                            textures(list, &colour, [all, all], [target, NONE], [target_layout, undefined], false);
                        } else {
                            textures(list, &depth, [all, all], [NONE, COMMON], [undefined, common], true);
                            if how == Shares::Copied {
                                textures(list, &depth, [all, all], [COMMON, dest], [common, dest_layout], false);
                                list.CopyResource(&depth, &twin);
                                textures(list, &depth, [all, all], [dest, COMMON], [dest_layout, common], false);
                            }
                            textures(list, &depth, [all, all], [COMMON, deep], [common, deep_layout], false);
                            textures(list, &depth, [all, all], [deep, NONE], [deep_layout, undefined], false);
                        }
                    }
                    list.Close().expect("closed");
                    queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
                    queue.Signal(&fence, value).expect("signalled");
                }
                while fence.GetCompletedValue() < value {
                    std::thread::yield_now();
                }
                device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("lost with {how:?} at its end: {e}"));
                println!("{how:?}: {} rounds, the card stays", (value - first) * 8);
            }
        }
    }
}
