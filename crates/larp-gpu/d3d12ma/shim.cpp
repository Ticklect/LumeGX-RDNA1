// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released; LICENSE.txt, NOTICES.txt), as C functions for `larp_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of five pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// the textures that are no targets by size class (`pool_index`: textures of a size together leave
// holes of that size for the next of the size, and their smaller heaps are pinned less by one
// survivor of a scene change), and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size (the caller's table: `larp_gpu::texheap::pool_heaps`), but
// that alone does not keep the allocator's own budget rule out: in v3.3.0
// `CalcAllocationParams` prefers a committed heap of the texture's own whenever the texture is
// over half a heap, and whenever the process is over the system's budget
// (`PrefersCommittedAllocationOverBudget`) -- on a small card, most of the session -- and
// `AllocateMemory` then makes that heap before the pools' free space is looked at, so holes in
// heaps there are are bypassed and every such texture is a kernel heap (zeroed, too: the
// committed path takes no `CREATE_NOT_ZEROED` from the pool's flags as the pool heaps do).
// So `place` asks first for free space of the heaps there are (`NEVER_ALLOCATE`, which has no
// committed path), and only where none has room lets the allocator make a heap, dedicated or
// pooled; `LARP_TEXHEAP_HOLE_FIRST=0` restores the allocator's own order. Heaps of one texture
// made either way are counted (`larp_d3d12ma_dedicated`) and said with the budget's line, so how
// much of the card they are is a log's answer. Whether a pool may make a heap is the caller's
// word (`grow`).
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"

#include <atomic>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <map>
#include <mutex>
#include <tuple>
#include <vector>

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

static const int POOLS = 5;

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0..2] textures that are no targets, by size class (at most `class_max[0]`, at most
    // `class_max[1]`, larger; with both 0 the classes are off and all are [2]), [3] targets,
    // [4] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[POOLS];
    UINT64 pool_heap[POOLS];
    UINT64 class_max[2];
    UINT64 block;
    // Heaps of one texture made since the start, and their bytes in all; textures that took free
    // space of a heap there was. For the budget's line (`larp_d3d12ma_dedicated`).
    std::atomic<UINT64> dedicated{0}, dedicated_bytes{0}, holes{0};
};

// Whether free space of the heaps there are is asked for first (`place`): on unless
// `LARP_TEXHEAP_HOLE_FIRST=0`.
static bool hole_first() {
    static const bool on = [] {
        const char* v = std::getenv("LARP_TEXHEAP_HOLE_FIRST");
        return !(v && std::strcmp(v, "0") == 0);
    }();
    return on;
}

// Whether `piece` is a heap of its own rather than a piece of a pool heap: a pool heap is one
// of the pools' heap sizes (`pool_heap`, by size class), a dedicated heap is the texture's own
// size. (A dedicated heap of exactly a pool's heap size is counted as pooled; that wants a
// texture of exactly a heap, which the caller's own-heap path in `place` takes instead.)
static bool dedicated_piece(Heaps* heaps, D3D12MA::Allocation* piece) {
    ID3D12Heap* heap = piece->GetHeap();
    if (!heap) return false;
    const UINT64 size = heap->GetDesc().SizeInBytes;
    for (UINT64 pool : heaps->pool_heap)
        if (size == pool) return false;
    return true;
}

// The pool a texture of `size` bytes is cut from (`larp_gpu::texheap::pool_of`).
static int pool_index(const Heaps* heaps, UINT64 size, bool target, bool on_small) {
    if (on_small) return 4;
    if (target) return 3;
    if (heaps->class_max[1] == 0 || size > heaps->class_max[1]) return 2;
    return size > heaps->class_max[0] ? 1 : 0;
}

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools, of heaps of `pool_heap` bytes each (`block` the large class's);
// `class_max` the size classes' bounds, both 0 with the classes off.
extern "C" HRESULT larp_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block,
                                       const UINT64* pool_heap, const UINT64* class_max, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    // (In place: the counters are atomics, which do not copy.)
    Heaps* made = new Heaps();
    made->block = block;
    for (int i = 0; i < POOLS; ++i) made->pool_heap[i] = pool_heap[i];
    made->class_max[0] = class_max[0];
    made->class_max[1] = class_max[1];
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made->allocator);
    for (int i = 0; SUCCEEDED(hr) && i < POOLS; ++i) {
        D3D12MA::POOL_DESC pool = {};
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 3) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = pool_heap[i];
        hr = made->allocator->CreatePool(&pool, &made->pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made->pools)
            if (pool) pool->Release();
        if (made->allocator) made->allocator->Release();
        delete made;
        return hr;
    }
    *heaps = made;
    return S_OK;
}

// The most a texture takes at the default alignment for the small alignment to be asked for it.
// The host allows 4 KiB for a texture whose most detailed level is 64 KiB at most, and such a
// texture with all its levels takes under 128 KiB; the device says whether one asked is allowed.
static const UINT64 SMALL_MOST = 128 << 10;

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (whole->SizeInBytes > SMALL_MOST || desc->Alignment != 0 || desc->SampleDesc.Count != 1 ||
        desc->Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = device->GetResourceAllocationInfo(0, 1, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// What the device answered for a description: `whole` at the default alignment and, where `takes_4k`,
// `on` placed on 4 KiB (`on_4k`).
struct Sizes {
    D3D12_RESOURCE_ALLOCATION_INFO whole, on;
    bool takes_4k;
};

// The sizes of `asked`: the device is asked once for a description and the answer kept, as it is the
// same for the device's life. The title makes textures of the same few descriptions by the hundred in
// a frame, and each question takes the driver about 2 us. An answer of no size is not kept.
static Sizes sizes_of(ID3D12Device* device, const D3D12_RESOURCE_DESC& asked) {
    // (By member: the description has padding.)
    using Key = std::tuple<int, UINT64, UINT64, UINT, UINT16, UINT16, int, UINT, UINT, int, int>;
    static std::mutex lock;
    static std::map<Key, Sizes> known;
    const Key key(asked.Dimension, asked.Alignment, asked.Width, asked.Height, asked.DepthOrArraySize, asked.MipLevels,
                  asked.Format, asked.SampleDesc.Count, asked.SampleDesc.Quality, asked.Layout, asked.Flags);
    {
        std::lock_guard<std::mutex> held(lock);
        const auto at = known.find(key);
        if (at != known.end()) return at->second;
    }
    Sizes sizes = {};
    sizes.whole = device->GetResourceAllocationInfo(0, 1, &asked);
    if (sizes.whole.SizeInBytes == UINT64_MAX) return sizes;
    sizes.on = sizes.whole;
    D3D12_RESOURCE_DESC desc = asked;
    sizes.takes_4k = on_4k(device, &desc, &sizes.on);
    std::lock_guard<std::mutex> held(lock);
    known.emplace(key, sizes);
    return sizes;
}

// The heap a texture of `desc` would have made for it were its pool to grow: its size class's
// heap, or its own size where it is larger than that heap (a heap of its own, below). The caller
// asks the card's budget for this many bytes before `larp_d3d12ma_texture`. A texture placed on
// 4 KiB that then cannot be is placed at the default alignment in a larger class's heap, past
// what was asked: counted there, as a heap made past the target.
extern "C" UINT64 larp_d3d12ma_heap_for(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc) {
    const Sizes sizes = sizes_of(device, *desc);
    if (sizes.whole.SizeInBytes == UINT64_MAX) return heaps->block;
    const bool target =
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    const UINT64 size = sizes.takes_4k ? sizes.on.SizeInBytes : sizes.whole.SizeInBytes;
    const int pool = pool_index(heaps, size, target, sizes.takes_4k);
    return size > heaps->pool_heap[pool] ? size : heaps->pool_heap[pool];
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `larp_d3d12ma_texture`'s, without the 4.
static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    const int pool = pool_index(heaps, info->SizeInBytes, target != 0, on_small);
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    if (info->SizeInBytes > heaps->pool_heap[pool]) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        // Preserve the dedicated path's upstream flag contract. In particular
        // do not opt render targets or depth/stencil resources into undefined
        // initial contents without first-use initialization evidence.
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        *how = 2;
    } else {
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[pool];
        // Free space first, whatever `grow` says: the allocator's own order would give a
        // texture over half a heap, or any texture while over budget, a heap of its own before
        // looking at the heaps there are (the header comment). `NEVER_ALLOCATE` has no
        // committed path, so this ask can only take a hole. Where none has room, the allocator
        // makes a heap as before -- pooled or dedicated, counted below -- and `how` still says
        // whether that was past the caller's word.
        in.Flags = (grow && !hole_first()) ? D3D12MA::ALLOCATION_FLAG_NONE
                                           : D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (SUCCEEDED(hr) && in.Flags == D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE) {
            heaps->holes.fetch_add(1, std::memory_order_relaxed);
        } else if (in.Flags == D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE) {
            in.Flags = D3D12MA::ALLOCATION_FLAG_NONE;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            if (!grow) *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    if (dedicated_piece(heaps, piece)) {
        heaps->dedicated.fetch_add(1, std::memory_order_relaxed);
        heaps->dedicated_bytes.fetch_add(piece->GetHeap()->GetDesc().SizeInBytes,
                                         std::memory_order_relaxed);
    }
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size. With
// `grow` its pool may make a heap for it; without, it is placed in the heaps there are, and only
// where none has room is a heap made all the same (`how` 1: the texture is needed). A texture
// larger than a heap gets a heap of its own (`how` 2). `how` has 4 added for a texture placed on
// 4 KiB, and `saved` is what that took less than the default alignment would have. A texture the
// device said it places on 4 KiB and then does not is placed at the default alignment.
extern "C" HRESULT larp_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    const Sizes sizes = sizes_of(device, desc);
    const D3D12_RESOURCE_ALLOCATION_INFO &whole = sizes.whole, &info = sizes.on;
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    if (sizes.takes_4k) {
        desc.Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, true, state, grow, texture, how))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            return S_OK;
        }
        desc.Alignment = 0;
    }
    *bytes = whole.SizeInBytes;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
extern "C" void larp_d3d12ma_local_bytes(D3D12MA::Allocator* allocator, UINT64* all, UINT64* taken);
extern "C" void larp_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    larp_d3d12ma_local_bytes(heaps->allocator, all, taken);
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then). What
// `larp_d3d12ma_bytes` counts beyond these bytes is in heaps of one texture.
extern "C" void larp_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes) {
    *count = 0;
    *bytes = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
    }
}

// Heaps of one texture made since the start and their bytes in all, and textures that took free
// space of a heap there was (`place`): counts only, for the budget's line. The bytes of such
// heaps there now are `larp_d3d12ma_bytes` less `larp_d3d12ma_blocks`' pooled bytes.
extern "C" void larp_d3d12ma_dedicated(Heaps* heaps, UINT64 out[3]) {
    out[0] = heaps->dedicated.load(std::memory_order_relaxed);
    out[1] = heaps->dedicated_bytes.load(std::memory_order_relaxed);
    out[2] = heaps->holes.load(std::memory_order_relaxed);
}

// How full each heap of the pools is (`inside.cpp`): a pass over every heap and its pieces,
// for a line said now and then.
struct LarpPoolFill {
    UINT64 heaps, bytes, free, empty, quarter, half, fuller, low_bytes, low_free, hole, made;
};
extern "C" void larp_d3d12ma_pool_fill(D3D12MA::Pool* pool, LarpPoolFill* out);

extern "C" void larp_d3d12ma_fill(Heaps* heaps, LarpPoolFill out[POOLS]) {
    for (int i = 0; i < POOLS; ++i) larp_d3d12ma_pool_fill(heaps->pools[i], &out[i]);
}

// The heap each of `count` textures lies in, with that heap's bytes taken
// and its size: three UINT64 a texture in `out` (heap pointer as a key,
// taken, size), zeroes where the texture is in no pool heap (a heap of
// its own, or not placed by this allocator). One pass over the pools'
// heaps, then each texture's piece (`PIECE`) names its heap. For the
// kept textures' heap-aware eviction (`crate::mips`, G4-01); called once
// a trim, not a frame's placements.
extern "C" UINT64 larp_d3d12ma_heap_occupancy(D3D12MA::Pool* pool, UINT64* heaps, UINT64* taken,
                                              UINT64* sizes, UINT64 cap);
extern "C" void larp_d3d12ma_occupancy(Heaps* heaps, ID3D12Resource** textures, UINT64 count, UINT64* out) {
    std::map<UINT64, std::pair<UINT64, UINT64>> by_heap;
    std::vector<UINT64> keys(256), taken(256), sizes(256);
    for (D3D12MA::Pool* pool : heaps->pools) {
        UINT64 n = larp_d3d12ma_heap_occupancy(pool, keys.data(), taken.data(), sizes.data(), keys.size());
        // Retry until the list fits whole: a truncated list would make
        // a pool texture look own-heap to the eviction planner.
        for (int tries = 0; n > keys.size() && tries < 8; ++tries) {
            keys.resize((size_t)n);
            taken.resize((size_t)n);
            sizes.resize((size_t)n);
            n = larp_d3d12ma_heap_occupancy(pool, keys.data(), taken.data(), sizes.data(), keys.size());
        }
        for (UINT64 i = 0; i < n && i < keys.size(); ++i) by_heap[keys[(size_t)i]] = {taken[(size_t)i], sizes[(size_t)i]};
    }
    for (UINT64 i = 0; i < count; ++i) {
        out[3 * i] = out[3 * i + 1] = out[3 * i + 2] = 0;
        if (!textures[i]) continue;
        IUnknown* piece = nullptr;
        UINT size = sizeof(piece);
        if (FAILED(textures[i]->GetPrivateData(PIECE, &size, &piece)) || !piece) continue;
        // The piece is the allocator's Allocation (single inheritance
        // through IUnknownImpl): its heap, or none for a committed one.
        ID3D12Heap* heap = static_cast<D3D12MA::Allocation*>(piece)->GetHeap();
        piece->Release();
        if (!heap) continue;
        const auto at = by_heap.find((UINT64)(uintptr_t)heap);
        if (at == by_heap.end()) continue;
        out[3 * i] = at->first;
        out[3 * i + 1] = at->second.first;
        out[3 * i + 2] = at->second.second;
    }
}
