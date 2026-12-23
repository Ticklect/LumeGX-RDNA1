// D3D12 Memory Allocator (D3D12MemAlloc.cpp, as released, unchanged) with access to the local
// allocation counters and per-heap occupancy for logging. The allocator's public
// statistics sum a pool's heaps; a heap left mostly empty by textures let go is not told apart
// from a full one there.
//
// The pool's inner object and a block list's count of heaps made are private: they are reached by
// the rule that an explicit instantiation does not check access (C++17 [temp.explicit]/14). The
// statistics only read, under the block list's own read lock, as the allocator's own take it. The
// textures' compaction (`crate::mips::compact`) also places a piece in a heap it names, with the
// allocator's own function for one heap and under its write lock, as `BlockVector::Allocate` does.
#include "D3D12MemAlloc.cpp"

namespace {

template <typename Tag, typename Tag::type Member> struct Reach {
    friend typename Tag::type get(Tag) { return Member; }
};

struct PoolInner {
    using type = D3D12MA::PoolPimpl* D3D12MA::Pool::*;
    friend type get(PoolInner);
};
template struct Reach<PoolInner, &D3D12MA::Pool::m_Pimpl>;

struct AllocatorInner {
    using type = D3D12MA::AllocatorPimpl* D3D12MA::Allocator::*;
    friend type get(AllocatorInner);
};
template struct Reach<AllocatorInner, &D3D12MA::Allocator::m_Pimpl>;

struct HeapsMade {
    using type = UINT D3D12MA::BlockVector::*;
    friend type get(HeapsMade);
};
template struct Reach<HeapsMade, &D3D12MA::BlockVector::m_NextBlockId>;

struct HeapOf {
    using type = D3D12MA::NormalBlock* (D3D12MA::Allocation::*)();
    friend type get(HeapOf);
};
template struct Reach<HeapOf, &D3D12MA::Allocation::GetBlock>;

struct PlaceIn {
    using type = HRESULT (D3D12MA::BlockVector::*)(D3D12MA::NormalBlock*, UINT64, UINT64, D3D12MA::ALLOCATION_FLAGS, void*,
                                                   UINT32, D3D12MA::Allocation**);
    friend type get(PlaceIn);
};
template struct Reach<PlaceIn, &D3D12MA::BlockVector::AllocateFromBlock>;

struct FullestFirst {
    using type = void (D3D12MA::BlockVector::*)();
    friend type get(FullestFirst);
};
template struct Reach<FullestFirst, &D3D12MA::BlockVector::SortByFreeSize>;

D3D12MA::BlockVector* blocks_of(D3D12MA::Pool* pool) {
    return (pool->*get(PoolInner{}))->GetBlockVector();
}

}  // namespace

// Same local statistics as AllocatorPimpl::GetBudget. Only the atomic counters
// are needed for placement. GetBudget may also refresh DXGI usage and limits
// while the caller holds the admission lock.
extern "C" void larp_d3d12ma_local_bytes(D3D12MA::Allocator* allocator, UINT64* all, UINT64* taken) {
    D3D12MA::Statistics stats = {};
    (allocator->*get(AllocatorInner{}))->m_Budget.GetStatistics(stats, D3D12MA::DXGI_MEMORY_SEGMENT_GROUP_LOCAL_COPY);
    *all = stats.BlockBytes;
    *taken = stats.AllocationBytes;
}

// A pool's heaps by how much of each is taken. `taken` 0: empty; up to a quarter; up to a half;
// more. `low_bytes` and `low_free`: the heaps up to a quarter taken (not the empty ones), their
// bytes and free bytes. `hole`: the largest free range in a heap that is not empty. `made`: heaps
// the pool has made since its start (those not counted in `heaps` were released).
struct LarpPoolFill {
    UINT64 heaps;
    UINT64 bytes;
    UINT64 free;
    UINT64 empty;
    UINT64 quarter;
    UINT64 half;
    UINT64 fuller;
    UINT64 low_bytes;
    UINT64 low_free;
    UINT64 hole;
    UINT64 made;
};

extern "C" void larp_d3d12ma_pool_fill(D3D12MA::Pool* pool, LarpPoolFill* out) {
    *out = {};
    D3D12MA::BlockVector* blocks = (pool->*get(PoolInner{}))->GetBlockVector();
    // The allocator is made without its single-thread flag: the lock is used.
    D3D12MA::MutexLockRead lock(blocks->GetMutex(), true);
    out->made = blocks->*get(HeapsMade{});
    for (size_t i = 0; i < blocks->GetBlockCount(); ++i) {
        const D3D12MA::BlockMetadata* m = blocks->GetBlock(i)->m_pMetadata;
        const UINT64 size = m->GetSize(), free = m->GetSumFreeSize(), taken = size - free;
        out->heaps += 1;
        out->bytes += size;
        out->free += free;
        if (m->IsEmpty()) {
            out->empty += 1;
            continue;
        }
        if (taken * 4 <= size) {
            out->quarter += 1;
            out->low_bytes += size;
            out->low_free += free;
        } else if (taken * 2 <= size) {
            out->half += 1;
        } else {
            out->fuller += 1;
        }
        D3D12MA::DetailedStatistics s;
        D3D12MA::ClearDetailedStatistics(s);
        m->AddDetailedStatistics(s);
        if (s.UnusedRangeSizeMax > out->hole) out->hole = s.UnusedRangeSizeMax;
    }
}

// One heap of a pool: its number (never given again, unlike its address; 0 is none), its size, its
// free bytes and the pieces taken in it.
struct LarpHeapFill {
    UINT64 id, size, free, pieces;
};

static UINT64 number(const D3D12MA::NormalBlock* block) { return UINT64(block->GetId()) + 1; }

// The pool's heaps, at most `most` of them into `out`; how many. A few loads a heap, not a pass over
// its pieces.
extern "C" UINT64 larp_d3d12ma_pool_heaps(D3D12MA::Pool* pool, LarpHeapFill* out, UINT64 most) {
    D3D12MA::BlockVector* blocks = blocks_of(pool);
    D3D12MA::MutexLockRead lock(blocks->GetMutex(), true);
    UINT64 n = 0;
    for (size_t i = 0; i < blocks->GetBlockCount() && n < most; ++i) {
        D3D12MA::NormalBlock* block = blocks->GetBlock(i);
        const D3D12MA::BlockMetadata* m = block->m_pMetadata;
        out[n++] = { number(block), m->GetSize(), m->GetSumFreeSize(), m->GetAllocationCount() };
    }
    return n;
}

// The pool's heaps themselves, at most `most` of them into `out`, each with a reference the caller
// gives back; how many.
extern "C" UINT64 larp_d3d12ma_pool_held(D3D12MA::Pool* pool, ID3D12Heap** out, UINT64 most) {
    D3D12MA::BlockVector* blocks = blocks_of(pool);
    D3D12MA::MutexLockRead lock(blocks->GetMutex(), true);
    UINT64 n = 0;
    for (size_t i = 0; i < blocks->GetBlockCount() && n < most; ++i) {
        out[n] = blocks->GetBlock(i)->GetHeap();
        out[n++]->AddRef();
    }
    return n;
}

// The number of the pool's heap `piece` lies in; 0: in none of this pool's.
extern "C" UINT64 larp_d3d12ma_piece_heap(D3D12MA::Pool* pool, D3D12MA::Allocation* piece) {
    D3D12MA::NormalBlock* block = (piece->*get(HeapOf{}))();
    return block && block->GetBlockVector() == blocks_of(pool) ? number(block) : 0;
}

// The pool's heaps in the order it looks for room in them, those with least free space first. The
// allocator keeps that order only roughly (one swap at each piece given back), so new textures could
// go to a heap that is being emptied while a fuller one has room.
extern "C" void larp_d3d12ma_pool_sort(D3D12MA::Pool* pool) {
    D3D12MA::BlockVector* blocks = blocks_of(pool);
    D3D12MA::MutexLockWrite lock(blocks->GetMutex(), true);
    (blocks->*get(FullestFirst{}))();
}

// A piece as large as `from` (of this pool) in the free space of another heap of the pool: the
// fullest that has room for it, holds more than `from`'s heap does, and is not one of the `avoided`
// heaps numbered in `avoid`. No heap is made. E_OUTOFMEMORY where there is none.
extern "C" HRESULT larp_d3d12ma_piece_fuller(D3D12MA::Pool* pool, D3D12MA::Allocation* from, const UINT64* avoid,
                                             UINT64 avoided, D3D12MA::Allocation** out) {
    *out = nullptr;
    D3D12MA::BlockVector* blocks = blocks_of(pool);
    D3D12MA::NormalBlock* const source = (from->*get(HeapOf{}))();
    if (!source || source->GetBlockVector() != blocks) return E_INVALIDARG;
    const UINT64 size = from->GetSize();
    D3D12MA::MutexLockWrite lock(blocks->GetMutex(), true);
    const UINT64 most_free = source->m_pMetadata->GetSumFreeSize();
    // Those tried so far had this much free, and lay before this place in the list.
    UINT64 tried_free = 0;
    size_t tried_at = 0;
    bool tried = false;
    for (;;) {
        // The next fullest (a heap refuses where its free space is in pieces too small).
        D3D12MA::NormalBlock* next = nullptr;
        UINT64 next_free = 0;
        size_t next_at = 0;
        for (size_t i = 0; i < blocks->GetBlockCount(); ++i) {
            D3D12MA::NormalBlock* block = blocks->GetBlock(i);
            const UINT64 free = block->m_pMetadata->GetSumFreeSize();
            if (block == source || free < size || free >= most_free) continue;
            if (tried && (free < tried_free || (free == tried_free && i <= tried_at))) continue;
            if (next && free >= next_free) continue;
            bool avoid_it = false;
            for (UINT64 a = 0; a < avoided && !avoid_it; ++a) avoid_it = avoid[a] == number(block);
            if (avoid_it) continue;
            next = block;
            next_free = free;
            next_at = i;
        }
        if (!next) return E_OUTOFMEMORY;
        if (SUCCEEDED((blocks->*get(PlaceIn{}))(next, size, from->GetAlignment(), D3D12MA::ALLOCATION_FLAG_NONE, nullptr, 0, out)))
            return S_OK;
        tried = true;
        tried_free = next_free;
        tried_at = next_at;
    }
}
