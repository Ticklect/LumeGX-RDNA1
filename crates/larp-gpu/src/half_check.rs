//! Checks the card's f32 to f16 conversions at startup (`larp_shader::emit::half_check`):
//! where they give the console's bits, translated programs use them instead of the long
//! integer sequence. Runs once, before any program is translated or read from the cache.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{Error, Interface, Result};

use larp_shader::emit::half_check::CardHalf;

use crate::host::{root_param_descriptor, root_signature_from_params, transition};

/// `WAIT_TIMEOUT` as an HRESULT: the check did not answer in its cap.
const WAIT_TIMEOUT_HRESULT: i32 = 0x8007_05B4u32 as i32;

/// What the check found: whether native half math gives the console's bits (subnormal
/// results kept), and how to use the card's conversions (to nearest even, toward zero). Each
/// conversion is tried for every result first, then (to nearest) as the conversion toward
/// zero rounded by its remainder, then for normal halves only (a card that flushes
/// subnormal halves); `Off` where neither gives the console's bits, the card has no
/// native halves or the check could not run.
pub(crate) fn run(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> (bool, CardHalf, CardHalf) {
    if !larp_shader::emit::host_native_half() {
        return (false, CardHalf::Off, CardHalf::Off);
    }
    let mut out = [CardHalf::Off; 2];
    let mut math = false;
    for how in [CardHalf::All, CardHalf::Remainder, CardHalf::Normals] {
        match check(device, queue, how) {
            Ok((nearest, toward_zero, half_math)) => {
                math |= half_math;
                // (the remainder form is for rounding to nearest only)
                let toward_zero = toward_zero && how != CardHalf::Remainder;
                for (slot, ok) in out.iter_mut().zip([nearest, toward_zero]) {
                    if ok && *slot == CardHalf::Off {
                        *slot = how;
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "half conversion check did not run");
                if e.code().0 == WAIT_TIMEOUT_HRESULT {
                    // The card did not answer: the next forms queue
                    // behind the same dispatch and would only stand
                    // their own caps out at startup. `Off` it is.
                    break;
                }
            }
        }
        if math && out.iter().all(|how| *how != CardHalf::Off) {
            // Nothing a later form could improve: both conversions and
            // the math already give the console's bits in a form at
            // least as wide. (Each form used to run regardless, three
            // blocking waits at every startup.)
            break;
        }
    }
    (math, out[0], out[1])
}

/// Hold a submitted probe until its fence completes or its device is removed,
/// without hanging startup on a driver that never answers. The reaper owns the
/// fence, the still-armed event, and all objects referenced by the dispatch.
fn retire_probe<T: Send + Sync + 'static>(device: &ID3D12Device, fence: ID3D12Fence, objects: T) {
    let flight = Arc::new((device.clone(), fence, objects));
    let pending = Arc::clone(&flight);
    let worker = std::thread::Builder::new().name("half-probe-retire".into()).spawn(move || {
        // SAFETY: both COM objects remain alive in pending throughout polling.
        while unsafe { pending.1.GetCompletedValue() == 0 && pending.0.GetDeviceRemovedReason().is_ok() } {
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    if let Err(error) = worker {
        // No reaper could be created. Keep at most this one timed-out probe
        // alive until process exit rather than releasing live GPU resources.
        tracing::warn!(%error, "cannot start half-probe retirement; retaining its resources");
        std::mem::forget(flight);
    }
}

fn check(device: &ID3D12Device, queue: &ID3D12CommandQueue, how: CardHalf) -> Result<(bool, bool, bool)> {
    let (program, expected) = larp_shader::emit::half_check::program(how);
    let size = 16 * expected.len() as u64;
    // SAFETY: every object lives until the fence below has passed; the readback is mapped
    // only after that.
    unsafe {
        let mut uav = root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0);
        uav.Anonymous.Descriptor.RegisterSpace = larp_shader::emit::ROOT_CBV_SPACE;
        let root = root_signature_from_params(device, &[uav])?;
        let pso: ID3D12PipelineState = (device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: program.as_ptr().cast(), BytecodeLength: program.len() },
            ..Default::default()
        }))?;
        let buffer = |kind, state, flags| -> Result<ID3D12Resource> {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let mut desc = crate::poolheap::buffer_desc(size);
            desc.Flags = flags;
            let mut out = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)?;
            out.ok_or_else(Error::empty)
        };
        let output = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )?;
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE)?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso)?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        list.SetComputeRootSignature(&root);
        list.SetComputeRootUnorderedAccessView(0, output.GetGPUVirtualAddress());
        list.Dispatch(expected.len() as u32, 1, 1);
        list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyBufferRegion(&readback, 0, &output, 0, size);
        crate::host::close_list(&list)?;
        // Everything that can fail before submission happens before the GPU
        // gets any references. OwnedHandle closes the event on every normal
        // return, including an unsuccessful registration or map.
        let command: ID3D12CommandList = list.cast()?;
        let event = OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0);
        let handle = HANDLE(event.as_raw_handle());
        fence.SetEventOnCompletion(1, handle)?;
        queue.ExecuteCommandLists(&[Some(command)]);
        let signal = queue.Signal(&fence, 1);
        let removed = || device.GetDeviceRemovedReason().is_err();
        let outcome = signal.as_ref().ok().map(|_| {
            crate::cardwait::wait(handle, "the half-conversion check", crate::cardwait::Mode::Probe(10_000), &removed, &|| {})
        });

        // A signalled event alone is not proof of GPU completion. In
        // particular, device removal sets fences to UINT64_MAX, not to a
        // readable result. Never map until the requested value is real.
        let completed = fence.GetCompletedValue();
        device.GetDeviceRemovedReason()?;
        if completed == u64::MAX {
            return Err(Error::new(windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED, "half probe device removed"));
        }
        if completed == 0 {
            tracing::warn!(?signal, ?outcome, "half probe still in flight; retaining resources and using exact fallback");
            retire_probe(device, fence, (event, queue.clone(), root, pso, output, readback, allocator, list));
            return Err(Error::new(
                windows::core::HRESULT(WAIT_TIMEOUT_HRESULT),
                "half probe did not confirm completion; using the exact integer conversion",
            ));
        }
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: size as usize }), Some(&mut mapped))?;
        let got: Vec<[u32; 3]> =
            std::slice::from_raw_parts(mapped.cast::<[u32; 4]>(), expected.len()).iter().map(|w| [w[0], w[1], w[2]]).collect();
        readback.Unmap(0, Some(&D3D12_RANGE::default()));
        let mode_ok = |mask: u32| got.iter().zip(&expected).all(|(g, e)| g[0] & mask == e[0] & mask && g[1] & mask == e[1] & mask);
        let (nearest, toward_zero) = (mode_ok(0xFFFF_0000), mode_ok(0xFFFF));
        let half_math = got.iter().zip(&expected).all(|(g, e)| g[2] == e[2]);
        if !(nearest && toward_zero && half_math)
            && let Some((i, (g, e))) = got.iter().zip(&expected).enumerate().find(|(_, (g, e))| g != e)
        {
            tracing::info!(?how, input = i, got = ?g, expected = ?e, "half conversion check: first difference");
        }
        Ok((nearest, toward_zero, half_math))
    }
}

/// The Agility runtime of the release folder for tests that make the layer's
/// own device: exported by the test program, as `apps/larp` does by its own.
#[cfg(test)]
#[allow(non_upper_case_globals)]
mod agility {
    #[repr(transparent)]
    struct Path(*const u8);
    // SAFETY: points at constant text.
    unsafe impl Sync for Path {}

    #[used]
    #[unsafe(no_mangle)]
    static D3D12SDKVersion: u32 = 620;
    #[used]
    #[unsafe(no_mangle)]
    static D3D12SDKPath: Path = Path(c"..\\D3D12\\".as_ptr().cast());
    #[used]
    #[unsafe(link_section = ".drectve")]
    static EXPORTS: [u8; 56] = *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA ";
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;

    /// Runs the check on the first adapter, with the Agility runtime of the release folder
    /// (the programs are SM 6.6), and prints what it found.
    #[test]
    #[ignore = "needs a card and a release build's D3D12 folder"]
    fn the_card_converts_as_the_console() {
        // SAFETY: the queue belongs to the device; both outlive the check.
        unsafe {
            let mut sdk: Option<ID3D12SDKConfiguration1> = None;
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
            let dir = concat!(env!("CARGO_MANIFEST_DIR"), "\\..\\..\\target\\release\\D3D12\\\0");
            let factory: ID3D12DeviceFactory =
                sdk.unwrap().CreateDeviceFactory(620, windows::core::PCSTR(dir.as_ptr())).unwrap();
            let mut device: Option<ID3D12Device> = None;
            factory.CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let mut options = [0i32; 3];
            let native = device
                .CheckFeatureSupport(D3D12_FEATURE(23), options.as_mut_ptr().cast(), size_of_val(&options) as u32)
                .is_ok()
                && options[2] != 0;
            larp_shader::emit::set_host_native_half(native);
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            for how in [super::CardHalf::All, super::CardHalf::Remainder, super::CardHalf::Normals] {
                let r = super::check(&device, &queue, how).unwrap();
                println!("native halves {native}; {how:?}: nearest, toward zero, half math: {r:?}");
            }
        }
    }
}
