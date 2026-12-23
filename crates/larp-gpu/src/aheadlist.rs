//! The list of the sends ahead of a submission (`Host::ahead_list`), with
//! what was recorded into it kept beside it.
//!
//! It brings what stays: bytes for the title's constants and view tables,
//! uploads into textures and the layouts they are read in. A list the driver
//! had no memory for is lost whole, and those bytes with it, so its commands
//! are kept until it is sent and recorded again into another.
//!
//! The commands name their resources by pointer: the callers keep each until
//! the submission has finished, and the list is sent before that.

use windows::Win32::Graphics::Direct3D12::*;

/// The fed heap's scatter (`crate::feedscatter`), its table made already.
pub(crate) type Scatter = Box<dyn Fn(&ID3D12GraphicsCommandList)>;

enum Op {
    Barriers(Vec<D3D12_RESOURCE_BARRIER>),
    Textures(Vec<crate::barriers::Texture>),
    Texture(D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION),
    Buffer { to: ID3D12Resource, at: u64, from: ID3D12Resource, offset: u64, len: u64 },
    Scatter(Scatter),
}

impl Op {
    fn record(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: an open list; live resources (module notes).
        unsafe {
            match self {
                Op::Barriers(b) => list.ResourceBarrier(b),
                Op::Textures(b) => crate::barriers::record_textures(list, b),
                Op::Texture(to, from) => list.CopyTextureRegion(to, 0, 0, 0, from, None),
                Op::Buffer { to, at, from, offset, len } => list.CopyBufferRegion(to, *at, from, *offset, *len),
                Op::Scatter(record) => record(list),
            }
        }
    }
}

/// Records each command and keeps it.
#[derive(Default)]
pub(crate) struct Recorder {
    ops: std::cell::RefCell<Vec<Op>>,
}

/// An open list and its [`Recorder`].
#[derive(Clone)]
pub(crate) struct AheadList {
    list: ID3D12GraphicsCommandList,
    kept: std::rc::Rc<Recorder>,
}

impl AheadList {
    pub(crate) fn new(list: ID3D12GraphicsCommandList) -> AheadList {
        AheadList { list, kept: Default::default() }
    }

    pub(crate) fn list(&self) -> &ID3D12GraphicsCommandList {
        &self.list
    }

    fn op(&self, op: Op) {
        op.record(&self.list);
        self.kept.ops.borrow_mut().push(op);
    }

    /// # Safety
    /// As the D3D12 call's; what they name lives until the submission has
    /// finished.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: copied as plain data: an entry's resource pointer is its
        // maker's, never released through the entry (`ManuallyDrop`).
        self.op(Op::Barriers(barriers.iter().map(|b| unsafe { std::ptr::read(b) }).collect()));
    }

    /// # Safety
    /// As [`AheadList::barriers`].
    pub(crate) unsafe fn textures(&self, barriers: &[crate::barriers::Texture]) {
        self.op(Op::Textures(barriers.to_vec()));
    }

    /// # Safety
    /// As [`AheadList::barriers`].
    pub(crate) unsafe fn copy_texture(&self, to: &D3D12_TEXTURE_COPY_LOCATION, from: &D3D12_TEXTURE_COPY_LOCATION) {
        // SAFETY: as in [`AheadList::barriers`].
        self.op(unsafe { Op::Texture(std::ptr::read(to), std::ptr::read(from)) });
    }

    /// # Safety
    /// As the D3D12 call's.
    pub(crate) unsafe fn copy_buffer(&self, to: &ID3D12Resource, at: u64, from: &ID3D12Resource, offset: u64, len: u64) {
        self.op(Op::Buffer { to: to.clone(), at, from: from.clone(), offset, len });
    }

    pub(crate) fn scatter(&self, record: Scatter) {
        self.op(Op::Scatter(record));
    }

    /// Everything recorded so far, into `list`.
    pub(crate) fn again(&self, list: &ID3D12GraphicsCommandList) {
        self.kept.ops.borrow().iter().for_each(|op| op.record(list));
    }
}
