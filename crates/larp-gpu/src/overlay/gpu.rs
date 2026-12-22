//! How busy the graphics card is, for the performance panel and the
//! compact meter ([`super::perf`]): the figure Windows' Task Manager draws
//! as the card's 3D graph. It is the whole PC's use, not the title's alone.
//!
//! The system counts how long each of the card's engines ran, over all
//! processes (`D3DKMTQueryStatistics`; Task Manager and the `GPU Engine`
//! performance counters are made from the same count), for every maker's
//! card alike. The thread of [`super::reader`] reads it.

use std::sync::OnceLock;
use std::time::Instant;

use windows_sys::Wdk::Graphics::Direct3D::*;
use windows_sys::Win32::Foundation::LUID;

use super::cpu::label;
use super::{Band, Row};

/// The host adapter's LUID, once the host's device is made ([`adapter`]).
static ADAPTER: OnceLock<LUID> = OnceLock::new();

/// The host's device is made, on the adapter of this LUID.
pub(crate) fn adapter(low: u32, high: i32) {
    let _ = ADAPTER.set(LUID { LowPart: low, HighPart: high });
}

/// The adapter given to [`adapter`].
pub(super) fn of_host() -> Option<LUID> {
    ADAPTER.get().copied()
}

/// The compact meter's row: the card's use (a dash before there is a
/// figure) and a bar of it. A card at its full is as it should be, so its
/// colour is the same at any use.
pub(super) fn row(busy: Option<u8>) -> Row {
    Row { band: Band::Gauge(busy.unwrap_or(0)), spans: label("GPU", busy) }
}

/// Asks the system for `kind` of the adapter `luid`'s node `node`.
fn ask(luid: LUID, kind: D3DKMT_QUERYSTATISTICS_TYPE, node: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut q = D3DKMT_QUERYSTATISTICS { Type: kind, AdapterLuid: luid, ..Default::default() };
    q.Anonymous.QueryNode = D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: node };
    // SAFETY: the structure the call reads and fills in; it is ours alone.
    let status = unsafe { D3DKMTQueryStatistics(&raw mut q) };
    (status >= 0).then_some(q.QueryResult)
}

/// The adapter's nodes that are 3D engines; `None` if the system does not say.
fn engines(luid: LUID) -> Option<Vec<u32>> {
    // SAFETY: the kind asked for fills in this part of the result.
    let count = unsafe { ask(luid, D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?.AdapterInformation.NodeCount };
    let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
    // SAFETY: the structure the call reads and fills in.
    if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) } < 0 {
        return None;
    }
    let is_3d = |&node: &u32| {
        let mut data = D3DKMT_NODEMETADATA { NodeOrdinalAndAdapterIndex: node, ..Default::default() };
        let mut q = D3DKMT_QUERYADAPTERINFO {
            hAdapter: open.hAdapter,
            Type: KMTQAITYPE_NODEMETADATA,
            pPrivateDriverData: (&raw mut data).cast(),
            PrivateDriverDataSize: size_of::<D3DKMT_NODEMETADATA>() as u32,
        };
        // SAFETY: an open adapter and a structure of the size given.
        let status = unsafe { D3DKMTQueryAdapterInfo(&mut q) };
        let kind = data.NodeData.EngineType;
        status >= 0 && kind == DXGK_ENGINE_TYPE_3D
    };
    let found: Vec<u32> = (0..count.min(64)).filter(is_3d).collect();
    // SAFETY: the adapter opened above.
    unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: open.hAdapter }) };
    (!found.is_empty()).then_some(found)
}

/// How long the engine `node` ran since the system started, in 100 ns.
fn ran(luid: LUID, node: u32) -> Option<i64> {
    // SAFETY: the kind asked for fills in this part of the result.
    ask(luid, D3DKMT_QUERYSTATISTICS_NODE, node).map(|r| unsafe { r.NodeInformation.GlobalInformation.RunningTime })
}

/// The busiest engine's share of the `passed` 100 ns, in percent, from how
/// long each had run before and has now; an engine whose count went back
/// is left out, and with none left there is no figure.
fn busiest(before: &[i64], now: &[i64], passed: u64) -> Option<u8> {
    before
        .iter()
        .zip(now)
        .filter_map(|(&a, &b)| u64::try_from(b.checked_sub(a)?).ok())
        .max()
        .filter(|_| passed > 0)
        .map(|ran| ((ran * 100 + passed / 2) / passed).min(100) as u8)
}

/// The card's use, from one reading to the next.
pub(super) struct Use {
    luid: LUID,
    engines: Vec<u32>,
    /// When the last reading was; none, and the next one only begins.
    read: Option<Instant>,
    before: Vec<i64>,
    now: Vec<i64>,
    busy: Option<u8>,
}

impl Use {
    /// Of the adapter `luid`; `None` if the system does not describe it.
    pub(super) fn new(luid: LUID) -> Option<Use> {
        let engines = engines(luid)?;
        let zero = vec![0; engines.len()];
        Some(Use { luid, engines, read: None, before: zero.clone(), now: zero, busy: None })
    }

    /// Forgets the figure and the last reading.
    pub(super) fn restart(&mut self) {
        self.read = None;
        self.busy = None;
    }

    /// Reads the times. `false` if the system does not give them.
    pub(super) fn read(&mut self) -> bool {
        std::mem::swap(&mut self.before, &mut self.now);
        let at = Instant::now();
        for (&node, to) in self.engines.iter().zip(&mut self.now) {
            let Some(t) = ran(self.luid, node) else { return false };
            *to = t;
        }
        if let Some(last) = self.read.replace(at) {
            let passed = (at.duration_since(last).as_nanos() / 100) as u64;
            self.busy = busiest(&self.before, &self.now, passed).or(self.busy);
        }
        true
    }

    /// The last figure, in percent; `None` before the second reading.
    pub(super) fn busy(&self) -> Option<u8> {
        self.busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The host's adapter with the most memory of its own.
    fn card() -> Option<LUID> {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        // SAFETY: plain queries of the system's adapters.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let all = (0..).map_while(|n| factory.EnumAdapters1(n).ok()).filter_map(|a| a.GetDesc1().ok());
            let most = all.max_by_key(|d| d.DedicatedVideoMemory)?;
            Some(LUID { LowPart: most.AdapterLuid.LowPart, HighPart: most.AdapterLuid.HighPart })
        }
    }

    #[test]
    fn the_figure_is_the_busiest_engines_share() {
        assert_eq!(busiest(&[100], &[600], 1000), Some(50));
        assert_eq!(busiest(&[0, 0], &[200, 970], 1000), Some(97));
        assert_eq!(busiest(&[5], &[5], 1000), Some(0));
        // Packets that end just after a reading may count for more than passed.
        assert_eq!(busiest(&[0], &[1100], 1000), Some(100));
    }

    #[test]
    fn a_count_that_goes_back_or_no_time_gives_no_figure() {
        assert_eq!(busiest(&[100], &[99], 1000), None);
        assert_eq!(busiest(&[100, 0], &[99, 300], 1000), Some(30));
        assert_eq!(busiest(&[0], &[10], 0), None);
        assert_eq!(busiest(&[], &[], 1000), None);
    }

    #[test]
    fn an_adapter_that_is_not_there_gives_none() {
        assert!(Use::new(LUID { LowPart: 0xFFFF_FFF0, HighPart: 0x7FFF_FFFF }).is_none());
    }

    #[test]
    #[ignore = "needs a card"]
    fn the_card_gives_its_figure_from_the_second_reading_on() {
        let mut u = Use::new(card().expect("a card")).expect("its engines");
        assert!(u.read());
        assert_eq!(u.busy(), None);
        std::thread::sleep(Duration::from_millis(50));
        assert!(u.read());
        assert!(u.busy().is_some());
        u.restart();
        assert!(u.read());
        assert_eq!(u.busy(), None);
    }
}
