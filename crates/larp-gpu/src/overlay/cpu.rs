//! How busy the PC's processor is, whole and by core, for the performance
//! panel and the compact meter ([`super::perf`]). It is the whole PC's use,
//! not the title's alone.
//!
//! The times come from the system's count of each hardware thread's time
//! (`NtQuerySystemInformation`); which threads make a core, and which cores are the faster kind,
//! from `GetLogicalProcessorInformationEx`, read once. The thread of
//! [`super::reader`] reads them.

use std::sync::OnceLock;

use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessorPerformanceInformation};
use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationProcessorCore};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION as Times;

use super::{Band, Row, Span, Tone};

/// The hardware threads a processor group holds at most.
const GROUP: usize = 64;
/// The columns before the bars: "CPU", a space, "100%" and a space.
pub(super) const LABEL_COLUMNS: u16 = 9;

/// A core: its kind (the higher the faster), its processor group and its
/// hardware threads in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Core {
    class: u8,
    group: u16,
    threads: u64,
}

impl Core {
    /// The places of its threads' times, [`GROUP`] for each group.
    fn places(self) -> impl Iterator<Item = usize> {
        let base = usize::from(self.group) * GROUP;
        (0..GROUP).filter(move |&n| self.threads >> n & 1 != 0).map(move |n| base + n)
    }
}

/// The processor's cores, the fastest kind first.
#[derive(Debug, PartialEq, Eq)]
struct Cores {
    all: Vec<Core>,
    /// How many of them are of the fastest kind.
    fast: usize,
    groups: u16,
}

impl Cores {
    fn new(mut all: Vec<Core>) -> Option<Cores> {
        all.sort_by_key(|c| (std::cmp::Reverse(c.class), c.group, c.threads.trailing_zeros()));
        let fastest = all.first()?.class;
        let fast = all.iter().filter(|c| c.class == fastest).count();
        let groups = all.iter().map(|c| c.group).max()? + 1;
        Some(Cores { all, fast, groups })
    }

    /// From the system's entries for cores, one after another: each its
    /// relationship and size (4 bytes each), flags, kind (at 9), the
    /// groups' count at 30 (always one for a core), the threads' mask at 32
    /// and their group at 40.
    fn parse(bytes: &[u8]) -> Option<Cores> {
        let mut all = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let size = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?) as usize;
            let entry = rest.get(..size).filter(|e| e.len() >= 42)?;
            all.push(Core {
                class: entry[9],
                threads: u64::from_le_bytes(entry[32..40].try_into().ok()?),
                group: u16::from_le_bytes(entry[40..42].try_into().ok()?),
            });
            rest = &rest[size..];
        }
        Cores::new(all)
    }

    /// The host's; `None` if it does not describe them.
    fn host() -> Option<&'static Cores> {
        static CORES: OnceLock<Option<Cores>> = OnceLock::new();
        CORES
            .get_or_init(|| {
                let mut len = 0u32;
                // SAFETY: with no buffer the call only gives the length.
                unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len) };
                // (In 8-byte words: the entries hold 8-byte masks.)
                let mut words = vec![0u64; (len as usize).div_ceil(8)];
                // SAFETY: the buffer holds `len` bytes.
                let ok = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, words.as_mut_ptr().cast(), &mut len) };
                if ok == 0 {
                    return None;
                }
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
                Cores::parse(&bytes)
            })
            .as_ref()
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// [`NtQuerySystemInformation`] for a processor group (`input`, its
    /// number as a u16), not for the calling thread's own.
    fn NtQuerySystemInformationEx(
        class: i32,
        input: *const u16,
        input_len: u32,
        out: *mut core::ffi::c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
}

/// Reads the times of the threads of `group` (`None`: the only one) into
/// `to`, and gives how many there are.
fn read(group: Option<u16>, to: &mut [Times]) -> Option<usize> {
    let (len, mut got) = (size_of_val(to) as u32, 0u32);
    let class = SystemProcessorPerformanceInformation;
    // SAFETY: `to` is writable for `len` bytes, and the group's number is
    // read during the call only.
    let status = unsafe {
        match group {
            None => NtQuerySystemInformation(class, to.as_mut_ptr().cast(), len, &mut got),
            Some(g) => NtQuerySystemInformationEx(class, &g, size_of::<u16>() as u32, to.as_mut_ptr().cast(), len, &mut got),
        }
    };
    (status >= 0).then_some(got as usize / size_of::<Times>())
}

/// What a thread was busy and what passed in all between two readings;
/// `None` if nothing passed or a count went back. The kernel's time holds
/// the idle time.
fn passed(before: &Times, now: &Times) -> Option<(u64, u64)> {
    let since = |a: i64, b: i64| u64::try_from(b.checked_sub(a)?).ok();
    let idle = since(before.IdleTime, now.IdleTime)?;
    let all = since(before.KernelTime, now.KernelTime)? + since(before.UserTime, now.UserTime)?;
    (all > 0).then(|| (all.saturating_sub(idle), all))
}

fn percent((busy, all): (u64, u64)) -> u8 {
    ((busy * 100 + all / 2) / all).min(100) as u8
}

/// The use between two readings, in percent: of each core into `loads`
/// (its busier thread's; one with no reading keeps what it had), and of
/// the whole processor.
fn measure(cores: &[Core], before: &[Times], now: &[Times], loads: &mut [u8]) -> Option<u8> {
    let mut whole = (0, 0);
    for (core, load) in cores.iter().zip(loads) {
        let mut busiest = None;
        for at in core.places() {
            if let Some(p) = passed(&before[at], &now[at]) {
                whole = (whole.0 + p.0, whole.1 + p.1);
                busiest = busiest.max(Some(percent(p)));
            }
        }
        *load = busiest.unwrap_or(*load);
    }
    (whole.1 > 0).then(|| percent(whole))
}

/// The processor's use, from one reading of the times to the next.
pub(super) struct Use {
    cores: &'static Cores,
    /// Whether `now` holds a reading the next one counts from.
    begun: bool,
    before: Vec<Times>,
    now: Vec<Times>,
    loads: Vec<u8>,
    whole: Option<u8>,
}

impl Use {
    /// `None` if the host does not describe its cores.
    pub(super) fn new() -> Option<Use> {
        let cores = Cores::host()?;
        let room = usize::from(cores.groups) * GROUP;
        Some(Use {
            cores,
            begun: false,
            before: vec![Times::default(); room],
            now: vec![Times::default(); room],
            loads: vec![0; cores.all.len()],
            whole: None,
        })
    }

    /// Forgets the figures and the last reading: the next one only begins.
    pub(super) fn restart(&mut self) {
        self.begun = false;
        self.whole = None;
        self.loads.fill(0);
    }

    /// Reads the times. `false` if the system does not give them.
    pub(super) fn read(&mut self) -> bool {
        std::mem::swap(&mut self.before, &mut self.now);
        for (g, to) in self.now.chunks_mut(GROUP).enumerate() {
            let group = (self.cores.groups > 1).then_some(g as u16);
            if read(group, to).is_none_or(|n| n == 0) {
                return false;
            }
        }
        if self.begun {
            self.whole = measure(&self.cores.all, &self.before, &self.now, &mut self.loads).or(self.whole);
        }
        self.begun = true;
        true
    }

    pub(super) fn row(&self) -> Row {
        row(self.whole, &self.loads, self.cores.fast)
    }
}

/// The row before the thread has made one.
pub(super) fn pending() -> Row {
    row(None, &[], 0)
}

/// The row: the whole processor's use (a dash before there is one) and a
/// bar for each core, the first `fast` of them of the faster kind.
pub(super) fn row(whole: Option<u8>, loads: &[u8], fast: usize) -> Row {
    Row { band: Band::Cores { loads: loads.to_vec(), fast }, spans: label("CPU", whole) }
}

/// What stands before the bars: a name and a figure in percent (a dash
/// before there is one), in the first [`LABEL_COLUMNS`] columns.
pub(super) fn label(name: &str, percent: Option<u8>) -> Vec<Span> {
    let span = |column, text, tone| Span { column, text, tone };
    let (text, of) = percent.map_or(("-".to_owned(), Tone::Dim), |p| (format!("{p}%"), Tone::Value));
    let column = LABEL_COLUMNS - 1 - text.len() as u16;
    vec![span(0, name.to_owned(), Tone::Dim), span(column, text, of)]
}

/// A core's colour by its use: calm, busy (from 60%), near full (from 90%).
pub(super) fn tone(load: u8) -> Tone {
    match load {
        0..60 => Tone::Value,
        60..90 => Tone::Fixed,
        _ => Tone::Rgb([255, 98, 124]),
    }
}

/// How the cores' bars stand in a width, in the picture's pixels, so that
/// all are as wide and as far apart as each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bars {
    /// Neighbouring cores of a kind to a bar.
    pub(super) each: usize,
    /// From a bar's left to the next one's, and the bar's own width.
    pub(super) step: u32,
    pub(super) bar: u32,
    /// Between the faster cores' bars and the others', besides.
    pub(super) split: u32,
    /// From the first bar's left to the last one's right.
    pub(super) width: u32,
}

/// The bars of `fast` and `slow` cores in `width` pixels at `scale`: as
/// wide as fit up to a limit, and where one for each core would be too
/// thin, one for two of them, for three, and so on.
pub(super) fn bars(fast: usize, slow: usize, width: u32, scale: f32) -> Option<Bars> {
    let px = |v: f32| (v * scale) as u32;
    let split = if fast > 0 && slow > 0 { px(6.0).max(2) } else { 0 };
    let (least, most) = (px(3.0).max(2), px(10.0).max(2));
    (1..=fast.max(slow)).find_map(|each| {
        let count = (fast.div_ceil(each) + slow.div_ceil(each)) as u32;
        // (The last bar needs no gap after it.)
        let step = (width.checked_sub(split)? + 1) / count;
        let step = step.min(most);
        let gap = (step / 4).max(1);
        (step >= least).then(|| Bars { each, step, bar: step - gap, split, width: count * step - gap + split })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn times(idle: i64, kernel: i64, user: i64) -> Times {
        Times { IdleTime: idle, KernelTime: kernel, UserTime: user, ..Default::default() }
    }

    /// `count` cores of `threads` threads each, from thread `first` on.
    fn cores(class: u8, group: u16, first: u32, count: u32, threads: u32) -> Vec<Core> {
        let one = (1u64 << threads) - 1;
        (0..count).map(|n| Core { class, group, threads: one << (first + n * threads) }).collect()
    }

    fn entry(core: Core) -> Vec<u8> {
        let mut e = vec![0u8; 48];
        e[4] = 48;
        e[9] = core.class;
        e[30] = 1;
        e[32..40].copy_from_slice(&core.threads.to_le_bytes());
        e[40..42].copy_from_slice(&core.group.to_le_bytes());
        e
    }

    #[test]
    fn idle_time_is_inside_the_kernels() {
        // 100 passed: 70 in the kernel, 60 of them idle, and 30 of the user's.
        let p = passed(&times(1000, 2000, 500), &times(1060, 2070, 530));
        assert_eq!(p, Some((40, 100)));
        assert_eq!(percent(p.unwrap()), 40);
        // The idle count a little ahead of the others is no less than idle.
        assert_eq!(passed(&times(0, 0, 0), &times(101, 100, 0)), Some((0, 100)));
    }

    #[test]
    fn a_count_that_goes_back_or_stands_gives_no_figure() {
        assert_eq!(passed(&times(10, 10, 10), &times(9, 20, 20)), None);
        assert_eq!(passed(&times(10, 10, 10), &times(10, 9, 20)), None);
        assert_eq!(passed(&times(10, 10, 10), &times(10, 20, 9)), None);
        assert_eq!(passed(&times(10, 10, 10), &times(10, 10, 10)), None);
        // The core keeps what it had, and the whole is of the others.
        let two = cores(0, 0, 0, 2, 1);
        let mut loads = [33, 0];
        let whole = measure(&two, &[times(10, 10, 10), times(0, 0, 0)], &[times(9, 20, 20), times(50, 100, 0)], &mut loads);
        assert_eq!((whole, loads), (Some(50), [33, 50]));
    }

    #[test]
    fn a_core_shows_its_busier_thread() {
        let two = cores(0, 0, 0, 2, 2);
        let before = [times(0, 0, 0); 4];
        let now = [times(100, 100, 0), times(0, 0, 100), times(80, 100, 0), times(90, 100, 0)];
        let mut loads = [0; 2];
        // The whole is of all threads: 0 + 100 + 20 + 10 of 400.
        assert_eq!(measure(&two, &before, &now, &mut loads), Some(33));
        assert_eq!(loads, [100, 20]);
    }

    #[test]
    fn cores_are_read_with_the_faster_kind_first() {
        // 8 of two threads and 16 of one, given with the slower ones first.
        let given = [cores(0, 0, 16, 16, 1), cores(1, 0, 0, 8, 2)].concat();
        let c = Cores::parse(&given.iter().flat_map(|&c| entry(c)).collect::<Vec<_>>()).unwrap();
        assert_eq!((c.all.len(), c.fast, c.groups), (24, 8, 1));
        assert_eq!(c.all[0].places().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(c.all[8].places().collect::<Vec<_>>(), [16]);
        // One kind: no slower ones; two groups: the second's follow.
        for (n, threads) in [(4, 1), (6, 2), (32, 2)] {
            let c = Cores::new(cores(0, 0, 0, n, threads)).unwrap();
            assert_eq!((c.all.len(), c.fast), (n as usize, n as usize));
        }
        let c = Cores::new([cores(0, 1, 0, 32, 2), cores(0, 0, 0, 32, 2)].concat()).unwrap();
        assert_eq!((c.all.len(), c.fast, c.groups), (64, 64, 2));
        assert_eq!(c.all[32].places().next(), Some(64));
        assert_eq!(Cores::parse(&[]), None);
        assert_eq!(Cores::parse(&[0; 20]), None);
    }

    #[test]
    fn the_bars_fit_the_width_at_every_scale() {
        for (fast, slow) in [(4, 0), (6, 0), (8, 0), (8, 16), (16, 0), (24, 0), (8, 24), (32, 0), (64, 0), (128, 0)] {
            for columns in [18u32, 36] {
                for eighths in 4..=32 {
                    let scale = eighths as f32 / 8.0;
                    let width = ((columns - u32::from(LABEL_COLUMNS)) as f32 * 12.0 * scale) as u32;
                    let b = bars(fast, slow, width, scale).unwrap();
                    assert!(b.width <= width && b.bar >= 1 && b.step > b.bar, "{fast}+{slow} in {width}: {b:?}");
                    // A bar for each core up to 32, but in the meter at under 3/4.
                    if fast + slow <= 32 && (scale >= 0.75 || columns == 36) {
                        assert_eq!(b.each, 1, "{fast}+{slow} in {width} at {scale}");
                    }
                }
            }
        }
        assert_eq!(bars(64, 0, 81, 0.75).unwrap().each, 2);
        assert_eq!(bars(0, 0, 81, 0.75), None);
        assert_eq!(bars(4, 0, 0, 0.75), None);
    }

    #[test]
    fn the_row_has_a_dash_before_the_first_figure() {
        let texts = |r: Row| r.spans.iter().map(|s| (s.column, s.text.clone())).collect::<Vec<_>>();
        assert_eq!(texts(row(None, &[0; 6], 6)), [(0, "CPU".to_owned()), (7, "-".to_owned())]);
        assert_eq!(texts(row(Some(7), &[0; 6], 6)), [(0, "CPU".to_owned()), (6, "7%".to_owned())]);
        assert_eq!(texts(row(Some(100), &[0; 6], 6)), [(0, "CPU".to_owned()), (4, "100%".to_owned())]);
    }

    /// The host's own: described, read alone and by group alike.
    #[test]
    fn the_host_gives_its_cores_and_their_times() {
        let mut u = Use::new().expect("the host's cores");
        assert!(u.read());
        assert_eq!(u.whole, None);
        std::thread::sleep(Duration::from_millis(100));
        assert!(u.read());
        assert!(u.whole.is_some());
        // Begun anew, it has no figure until a second reading.
        u.restart();
        std::thread::sleep(Duration::from_millis(100));
        assert!(u.read());
        assert_eq!((u.whole, u.loads.iter().max()), (None, Some(&0)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(u.read());
        assert!(u.whole.is_some());
        let mut to = [Times::default(); GROUP];
        let threads = u.cores.all.iter().filter(|c| c.group == 0).map(|c| c.threads.count_ones() as usize).sum::<usize>();
        assert_eq!(read(Some(0), &mut to), Some(threads));
    }
}
