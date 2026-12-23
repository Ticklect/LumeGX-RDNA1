// D3D12 Memory Allocator (D3D12MemAlloc.cpp, as released, unchanged) with access to the local
// allocation counters and per-heap occupancy for logging. The allocator's public
// statistics sum a pool's heaps; a heap left mostly empty by textures let go is not told apart
// from a full one there.
//
// The pool's inner object and a block list's count of heaps made are private: they are reached by
// the rule that an explicit instantiation does not check access (C++17 [temp.explicit]/14). Only
// reads, under the block list's own read lock, as the allocator's own statistics take it.
#include "D3D12MemAlloc.cpp"

#include <cstdint>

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

// Every heap of a pool with its bytes taken and its size, by heap pointer:
// what a kept texture's eviction is scored by (`crate::mips`, G4-01: a
// texture in a nearly empty heap pins the whole heap). Writes at most
// `cap` entries into each of `heaps`, `taken`, `sizes`; returns how many
// heaps the pool has (more than `cap`: the caller asks again larger).
extern "C" UINT64 larp_d3d12ma_heap_occupancy(D3D12MA::Pool* pool, UINT64* heaps, UINT64* taken,
                                              UINT64* sizes, UINT64 cap) {
    D3D12MA::BlockVector* blocks = (pool->*get(PoolInner{}))->GetBlockVector();
    D3D12MA::MutexLockRead lock(blocks->GetMutex(), true);
    const UINT64 count = blocks->GetBlockCount();
    for (UINT64 i = 0; i < count && i < cap; ++i) {
        const D3D12MA::NormalBlock* block = blocks->GetBlock((size_t)i);
        const D3D12MA::BlockMetadata* m = block->m_pMetadata;
        heaps[i] = (UINT64)(uintptr_t)block->GetHeap();
        sizes[i] = m->GetSize();
        taken[i] = sizes[i] - m->GetSumFreeSize();
    }
    return count;
}
