//! Which of our two lights the screen probes have where the host has no ray queries (`crate::screenprobes`): the normal
//! one, their trace with the lighting set, or the simple one (`LARP_SCREEN_PROBES_LIGHT=simple`, the `F10` menu's
//! `lighting`). It can change while the title runs.
//!
//! Each light has its own text, programs and kept light ([`PerLight`]), as a run with that light alone would make them.
//! Both are made at the start, the one asked for first ([`prepare`]), and a choice made before the other is ready waits for
//! it, the light before drawn meanwhile. So a switch compiles nothing and no frame waits for it. The title records a frame
//! on several threads: whatever records for the probes keeps to one light from its first question to its last ([`hold`]).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Light {
    Normal = 0,
    Simple = 1,
}

impl Light {
    pub(crate) const ALL: [Light; 2] = [Light::Normal, Light::Simple];

    pub(crate) fn other(self) -> Light {
        if self == Light::Normal { Light::Simple } else { Light::Normal }
    }

    fn of(number: u8) -> Light {
        if number == Light::Simple as u8 { Light::Simple } else { Light::Normal }
    }

    /// For a value of the variable: only its name, or its number in the menu, asks for the simple one.
    fn for_value(value: Option<&str>) -> Light {
        if value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "simple" | "1")) { Light::Simple } else { Light::Normal }
    }
}

/// What decides which light is drawn. A light is `made` once its programs are; until any pass is `used`, nothing is drawn
/// with either and a choice counts at once.
struct Choice {
    asked: AtomicU8,
    drawn: AtomicU8,
    used: AtomicBool,
    made: [AtomicU8; 2],
}

/// Neither asked nor drawn yet: the variable decides.
const UNSET: u8 = 255;
const MADE: u8 = 1;
const FAILED: u8 = 2;

/// What an ask or a light made comes to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Came {
    /// The light asked for is drawn, as before.
    Same,
    /// It is from now on.
    Changed,
    /// It has to be made first.
    ToMake,
    /// It could not be made; the other stays.
    Failed,
}

impl Choice {
    const fn new() -> Choice {
        Choice { asked: AtomicU8::new(UNSET), drawn: AtomicU8::new(UNSET), used: AtomicBool::new(false), made: [const { AtomicU8::new(0) }; 2] }
    }

    fn drawn(&self) -> Light {
        match self.drawn.load(Relaxed) {
            UNSET => {
                let light = Light::for_value(std::env::var("LARP_SCREEN_PROBES_LIGHT").ok().as_deref());
                // (A choice made meanwhile stays.)
                let _ = self.drawn.compare_exchange(UNSET, light as u8, Relaxed, Relaxed);
                Light::of(self.drawn.load(Relaxed))
            }
            n => Light::of(n),
        }
    }

    fn asked(&self) -> Light {
        match self.asked.load(Relaxed) {
            UNSET => self.drawn(),
            n => Light::of(n),
        }
    }

    /// The light asked for drawn, if it can be. One caller at a time.
    fn settle(&self) -> Came {
        let asked = self.asked();
        if asked == self.drawn() {
            return Came::Same;
        }
        match self.made[asked as usize].load(Relaxed) {
            _ if !self.used.load(Relaxed) => {}
            MADE => {}
            FAILED => return Came::Failed,
            _ => return Came::ToMake,
        }
        self.drawn.store(asked as u8, Relaxed);
        Came::Changed
    }
}

static CHOICE: Choice = Choice::new();
/// Taken while the light drawn is decided.
static TURN: Mutex<()> = Mutex::new(());

thread_local! {
    static HELD: Cell<Option<Light>> = const { Cell::new(None) };
}

/// The light this thread records for: the one it holds, else the one drawn.
pub(crate) fn now() -> Light {
    HELD.get().unwrap_or_else(|| CHOICE.drawn())
}

/// Keeps this thread to a light until dropped.
pub(crate) struct Hold(Option<Light>);

impl Drop for Hold {
    fn drop(&mut self) {
        HELD.set(self.0);
    }
}

/// The light of [`now`] held by this thread, whatever is chosen meanwhile.
#[must_use]
pub(crate) fn hold() -> Hold {
    hold_to(now())
}

#[must_use]
pub(crate) fn hold_to(light: Light) -> Hold {
    Hold(HELD.replace(Some(light)))
}

/// A value for each light, made at its first use with that light held.
pub(crate) struct PerLight<T>([OnceLock<T>; 2]);

impl<T> PerLight<T> {
    pub(crate) const fn new() -> PerLight<T> {
        PerLight([const { OnceLock::new() }; 2])
    }

    pub(crate) fn get_or_init(&self, make: impl FnOnce() -> T) -> &T {
        let light = now();
        self.0[light as usize].get_or_init(|| {
            let _held = hold_to(light);
            make()
        })
    }

    /// Either light's, if one was made.
    pub(crate) fn any(&self) -> Option<&T> {
        self.0.iter().find_map(OnceLock::get)
    }
}

/// A pass of the light held is in use (`crate::screenprobes`): from now on a light is drawn only once it is made.
pub(crate) fn used() {
    CHOICE.used.store(true, Relaxed);
}

/// Asks for `light` from now on: at once where its programs are made, else as soon as they are.
pub fn ask(light: Light) {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    CHOICE.asked.store(light as u8, Relaxed);
    settled(CHOICE.settle());
}

/// How the light asked for stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// It is drawn.
    Drawn,
    /// Neither is: the title's ray tracing runs.
    RayTracing,
    /// Neither is: the title's own programs or none run in their place (`LARP_SCREEN_PROBES`, `LARP_SCREEN_PROBES_TRACE`).
    LeftOut,
    /// Its programs are being compiled; the other is drawn until then.
    Making,
    /// Its programs could not be made; the other stays.
    Failed,
}

pub fn standing() -> Standing {
    if larp_shader::emit::host_ray_queries() {
        return Standing::RayTracing;
    }
    if !crate::screenprobes::lights() {
        return Standing::LeftOut;
    }
    let asked = CHOICE.asked();
    if asked == CHOICE.drawn() {
        Standing::Drawn
    } else if CHOICE.made[asked as usize].load(Relaxed) == FAILED {
        Standing::Failed
    } else {
        Standing::Making
    }
}

/// How it stands, as a line for the settings menu; empty where the choice is drawn.
pub fn status() -> String {
    let key = match standing() {
        Standing::Drawn => return String::new(),
        Standing::RayTracing => "status.light_ray_tracing",
        Standing::LeftOut => "status.light_left_out",
        Standing::Making => "status.light_making",
        Standing::Failed => "status.light_failed",
    };
    larp_core::i18n::text(key).to_owned()
}

/// The notice in play counts the light waited for as one being compiled.
static NOTICED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn made(light: Light) -> bool {
    CHOICE.made[light as usize].load(Relaxed) == MADE
}

/// Follows what was decided; the turn is taken.
fn settled(came: Came) {
    if came == Came::ToMake {
        if !NOTICED.swap(true, Relaxed) {
            crate::pipeline::notice::needed();
        }
        // Being made already, where the start makes both.
        if !PREPARING.swap(true, Relaxed) {
            let spawned = std::thread::Builder::new().name("larp-lighting".into()).spawn(make_both);
            if let Err(e) = spawned {
                PREPARING.store(false, Relaxed);
                tracing::warn!(error = %e, "lighting: no thread to make the other light; it stays as it is");
            }
        }
        return;
    }
    if NOTICED.swap(false, Relaxed) {
        crate::pipeline::notice::no_longer_needed();
    }
    match came {
        Came::Changed if CHOICE.used.load(Relaxed) => tracing::info!(light = ?CHOICE.drawn(), "lighting: changed while the game runs"),
        Came::Failed => tracing::warn!(asked = ?CHOICE.asked(), "lighting: the light asked for could not be made; the other stays"),
        _ => {}
    }
}

static PREPARING: AtomicBool = AtomicBool::new(false);

/// Makes both lights' programs, the one drawn first (`crate::ours::warm`, at the start). Whether it made any.
pub(crate) fn prepare() -> bool {
    if PREPARING.swap(true, Relaxed) {
        return false;
    }
    make_both();
    true
}

fn make_both() {
    let first = CHOICE.drawn();
    for light in [first, first.other()] {
        if light != first {
            tracing::info!(?light, "lighting: the other light's programs made too, for the F10 menu's choice (its parts are named below; it is not drawn)");
        }
        let made = crate::screenprobes::make(light);
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        CHOICE.made[light as usize].store(if made { MADE } else { FAILED }, Relaxed);
        settled(CHOICE.settle());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_name_or_number_asks_for_the_simple_light() {
        for v in ["simple", " Simple ", "1"] {
            assert_eq!(Light::for_value(Some(v)), Light::Simple);
        }
        for v in [None, Some("0"), Some("normal"), Some("trace")] {
            assert_eq!(Light::for_value(v), Light::Normal);
        }
    }

    fn asked(c: &Choice, light: Light) -> Came {
        c.asked.store(light as u8, Relaxed);
        c.settle()
    }

    /// Before any pass is used a choice counts at once; after it, only once its programs are made, and one that could not
    /// be made leaves the other drawn.
    #[test]
    fn a_light_is_drawn_only_once_it_is_made() {
        let c = Choice::new();
        c.drawn.store(Light::Normal as u8, Relaxed);
        assert_eq!((asked(&c, Light::Simple), c.drawn()), (Came::Changed, Light::Simple));
        c.used.store(true, Relaxed);
        c.made[Light::Simple as usize].store(MADE, Relaxed);
        assert_eq!((asked(&c, Light::Normal), c.drawn()), (Came::ToMake, Light::Simple));
        c.made[Light::Normal as usize].store(MADE, Relaxed);
        assert_eq!((c.settle(), c.drawn()), (Came::Changed, Light::Normal));
        assert_eq!((asked(&c, Light::Simple), asked(&c, Light::Simple)), (Came::Changed, Came::Same));
        c.made[Light::Normal as usize].store(FAILED, Relaxed);
        assert_eq!((asked(&c, Light::Normal), c.drawn()), (Came::Failed, Light::Simple));
        // Back to what is drawn while the other is still to come.
        assert_eq!(asked(&c, Light::Simple), Came::Same);
    }

    /// What is held stays for its thread, one in another, and the one before comes back; each light has its own value.
    #[test]
    fn a_thread_keeps_to_the_light_it_holds() {
        let each: PerLight<Light> = PerLight::new();
        {
            let _a = hold_to(Light::Simple);
            assert_eq!(*each.get_or_init(now), Light::Simple);
            {
                let _b = hold_to(Light::Normal);
                assert_eq!(*each.get_or_init(now), Light::Normal);
                let _c = hold();
                assert_eq!(now(), Light::Normal);
            }
            assert_eq!(now(), Light::Simple);
            assert_eq!(*each.get_or_init(|| unreachable!()), Light::Simple);
        }
        assert!(HELD.get().is_none());
    }
}
