//! "Restore": the F10 menu's two ways back. One puts back the values this
//! session started with (what the launcher's profile and `settings.ini` gave
//! at launch, kept once in [`Snapshot`] when the settings were loaded); the
//! other puts back the built-in defaults (the launcher's where it started the
//! title and has one, `State::default_pick`, else the title's or the layer's
//! own; the first value of each start option). The menu's file then says when
//! (`restored`), by which the launcher puts back its own choices for the
//! game too (the console and what else it holds by the command line).
//!
//! Both go through the paths of a manual change (`menu::change` for the
//! options, `extra::set` for the start options), so an option that changes
//! at once does, one that waits for a restart is marked as one, and what an
//! environment variable or the command line fixes is left as it is. Not
//! restored: the language, the keys of the controls and their profile (their own
//! row resets them), the menu's looks (style, text size, see-through) and the
//! shader heap (Windows asks for an Administrator).

use larp_game::settings::Target;

use super::{Pick, State, extra, menu, save};
use crate::modules::gameinput::mouse;

/// Everything a restore sets, by position: the options (in `State::opts`
/// order), the start options (in `extra::STARTS` order), the console chosen
/// for the next start and keyboard driving.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) picks: Vec<Pick>,
    pub(super) starts: Vec<usize>,
    /// The start options' texts that are in no list (`extra::unlisted`).
    pub(super) unlisted: Vec<Option<String>>,
    pub(super) console: Option<String>,
    pub(super) keyboard_driving: bool,
    /// When the built-in defaults were last restored ([`RESTORED`]).
    pub(super) restored: Option<String>,
}

/// The menu file's key for when the built-in defaults were restored, in Unix
/// seconds; read by the launcher.
const RESTORED: &str = "restored";

/// Which way back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// What this session started with.
    Launch,
    /// The built-in defaults.
    Builtin,
}

impl Kind {
    /// The message key of the confirm line.
    pub(super) fn again(self) -> &'static str {
        match self {
            Kind::Launch => "look.defaults.launch.again",
            Kind::Builtin => "look.defaults.builtin.again",
        }
    }
}

/// What the state is now.
pub(super) fn read(s: &State) -> Snapshot {
    Snapshot {
        picks: s.opts.iter().map(|o| o.wanted).collect(),
        starts: (0..extra::STARTS.len()).map(|i| extra::current(s, i)).collect(),
        unlisted: (0..extra::STARTS.len()).map(|i| extra::unlisted(s, i)).collect(),
        console: menu::value(s, "console"),
        keyboard_driving: mouse::keyboard_driving_wanted(),
        restored: menu::value(s, RESTORED),
    }
}

/// The built-in defaults for `s`'s options and start options.
pub(super) fn builtin(s: &State) -> Snapshot {
    Snapshot {
        picks: (0..s.opts.len())
            .map(|o| if s.opts[o].def.target == Target::Language { s.opts[o].wanted } else { s.default_pick(o) })
            .collect(),
        starts: vec![0; extra::STARTS.len()],
        unlisted: vec![None; extra::STARTS.len()],
        console: None,
        keyboard_driving: mouse::keyboard_driving_default(),
        restored: Some(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs()).to_string()),
    }
}

/// What a restore changes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) picks: Vec<(usize, Pick)>,
    pub(super) starts: Vec<(usize, usize)>,
    pub(super) console: Option<Option<String>>,
    pub(super) keyboard_driving: Option<bool>,
    /// Entries that differ but are fixed by the environment or the command line.
    pub(super) fixed: usize,
}

impl Plan {
    pub(super) fn is_empty(&self) -> bool {
        self.picks.is_empty() && self.starts.is_empty() && self.console.is_none() && self.keyboard_driving.is_none()
    }
}

/// The steps from `now` to `target`; `option_fixed` and `start_fixed` say
/// which entries an environment variable or the command line fixes.
pub(super) fn plan(now: &Snapshot, target: &Snapshot, option_fixed: &[bool], start_fixed: &[bool]) -> Plan {
    let mut plan = Plan::default();
    for (o, (&n, &t)) in now.picks.iter().zip(&target.picks).enumerate() {
        if n != t {
            if option_fixed.get(o).copied().unwrap_or(false) {
                plan.fixed += 1;
            } else {
                plan.picks.push((o, t));
            }
        }
    }
    for (i, (&n, &t)) in now.starts.iter().zip(&target.starts).enumerate() {
        if n != t || now.unlisted.get(i) != target.unlisted.get(i) {
            if start_fixed.get(i).copied().unwrap_or(false) {
                plan.fixed += 1;
            } else {
                plan.starts.push((i, t));
            }
        }
    }
    if now.console != target.console {
        plan.console = Some(target.console.clone());
    }
    if now.keyboard_driving != target.keyboard_driving {
        plan.keyboard_driving = Some(target.keyboard_driving);
    }
    plan
}

/// Restores `kind`, as manual changes; the line the menu shows after.
pub(super) fn run(s: &mut State, kind: Kind) -> String {
    let target = match kind {
        Kind::Launch => s.launch.clone(),
        Kind::Builtin => builtin(s),
    };
    let option_fixed: Vec<bool> = s.opts.iter().map(|o| o.env.is_some()).collect();
    let start_fixed: Vec<bool> = (0..extra::STARTS.len()).map(extra::fixed).collect();
    let plan = plan(&read(s), &target, &option_fixed, &start_fixed);
    let mut failed: Option<String> = None;
    let (mut now, mut later) = (0usize, 0usize);
    for &(o, pick) in &plan.picks {
        if matches!(s.opts[o].when(s.live), larp_game::settings::When::Start(_)) {
            later += 1;
        } else {
            now += 1;
        }
        menu::change(s, o, pick);
    }
    for &(i, to) in &plan.starts {
        match target.unlisted.get(i).and_then(Option::as_deref) {
            Some(text) => extra::set_unlisted(s, i, text),
            None => failed = extra::keep(s, i, to).err().or(failed),
        }
        later += 1;
    }
    if let Some(console) = &plan.console {
        menu::set_value(s, "console", console.as_deref());
        later += 1;
    }
    if let Some(on) = plan.keyboard_driving {
        failed = mouse::set_keyboard_driving(on).err().map(|e| format!("controls.ini: {e}")).or(failed);
        later += 1;
    }
    // Both files once more as they stand, also where nothing differs: a write that failed before
    // leaves the old values in them.
    if let Err(e) = menu::keep_value(s, RESTORED, target.restored.as_deref()) {
        failed = Some(format!("menu_style.ini: {e}"));
    }
    if let Err(e) = save(&s.path, &s.file.text()) {
        failed = Some(format!("settings.ini: {e}"));
    }
    if let Some(why) = failed {
        println!("settings       menu: restored {kind:?}, not kept: {why}");
        return larp_core::i18n::format("look.defaults.unsaved", &[&why]);
    }
    if plan.is_empty() && plan.fixed == 0 {
        return larp_core::i18n::text("look.defaults.nothing").to_owned();
    }
    println!("settings       menu: restored {kind:?}: {now} at once, {later} at the next start, {} fixed", plan.fixed);
    larp_core::i18n::format("look.defaults.done", &[&now, &later, &plan.fixed])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(picks: &[Pick], starts: &[usize]) -> Snapshot {
        Snapshot {
            picks: picks.to_vec(),
            starts: starts.to_vec(),
            unlisted: vec![None; starts.len()],
            console: None,
            keyboard_driving: false,
            restored: None,
        }
    }

    #[test]
    fn nothing_changed_is_an_empty_plan() {
        let a = snap(&[None, Some(1)], &[0, 2]);
        assert!(plan(&a, &a.clone(), &[false; 2], &[false; 2]).is_empty());
    }

    #[test]
    fn restoring_the_launch_values_undoes_each_change_and_only_those() {
        let launch = snap(&[Some(2), None, Some(0)], &[1, 0]);
        let now = snap(&[Some(2), Some(1), None], &[0, 0]);
        let p = plan(&now, &launch, &[false; 3], &[false; 2]);
        assert_eq!(p.picks, vec![(1, None), (2, Some(0))]);
        assert_eq!(p.starts, vec![(0, 1)]);
        assert_eq!(p.fixed, 0);
    }

    #[test]
    fn what_the_environment_fixes_stays_fixed_and_is_counted() {
        let launch = snap(&[Some(1), None], &[1]);
        let now = snap(&[None, Some(1)], &[0]);
        let p = plan(&now, &launch, &[true, false], &[true]);
        assert_eq!(p.picks, vec![(1, None)]);
        assert!(p.starts.is_empty());
        assert_eq!(p.fixed, 2);
    }

    #[test]
    fn a_value_written_by_hand_comes_back_as_it_was() {
        let mut launch = snap(&[], &[0]);
        launch.unlisted[0] = Some("1.1".into());
        // Left alone, it is not touched; changed to the list's first, which has its index, it is.
        assert!(plan(&launch, &launch.clone(), &[], &[false]).is_empty());
        assert_eq!(plan(&snap(&[], &[0]), &launch, &[], &[false]).starts, vec![(0, 0)]);

        // Through the menu's own file, start to restore.
        let dir = std::env::temp_dir().join(format!("larp-restore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let mut s = crate::settings::test_state();
        s.path = dir.join("settings.ini");
        let i = extra::STARTS.iter().position(|o| o.key == "controls").expect("a start option of the menu's file");
        menu::set_value(&mut s, "controls", Some("by hand"));
        s.launch = read(&s);
        extra::set(&mut s, i, 2);
        assert_eq!(menu::value(&s, "controls").as_deref(), Some("pad"));
        run(&mut s, Kind::Launch);
        let back = menu::value(&s, "controls");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.as_deref(), Some("by hand"));
    }

    #[test]
    fn the_console_and_keyboard_driving_come_back_too() {
        let mut launch = snap(&[], &[]);
        launch.console = Some("series-s".into());
        launch.keyboard_driving = true;
        let now = snap(&[], &[]);
        let p = plan(&now, &launch, &[], &[]);
        assert_eq!(p.console, Some(Some("series-s".to_owned())));
        assert_eq!(p.keyboard_driving, Some(true));
        // And the built-in defaults take them out again.
        let back = plan(&launch, &now, &[], &[]);
        assert_eq!(back.console, Some(None));
        assert_eq!(back.keyboard_driving, Some(false));
    }

    #[test]
    fn the_builtin_snapshot_is_every_option_at_the_title_and_every_start_option_first() {
        let mut s = crate::settings::test_state();
        let language = s.opts.iter().position(|o| o.def.target == Target::Language).expect("the language");
        for o in &mut s.opts {
            o.wanted = Some(0);
        }
        let b = builtin(&s);
        assert_eq!(b.picks.len(), s.opts.len());
        assert!(b.picks.iter().enumerate().all(|(o, p)| if o == language { *p == Some(0) } else { p.is_none() }), "all but the language");
        assert_eq!(b.starts.len(), extra::STARTS.len());
        assert!(b.starts.iter().all(|&i| i == 0));
    }

    /// Every option and start option of the files off its default, restored:
    /// the files read again hold the launcher's defaults, else none at all.
    #[test]
    fn the_builtin_defaults_reach_the_files() {
        let dir = std::env::temp_dir().join(format!("larp-builtin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let mut s = crate::settings::test_state();
        s.path = dir.join("settings.ini");
        let given = "frame_rate=60;upscaler=fsr;upscaler_mode=balanced;upscaler_sharpening=0.2;no_such=1;exposure=9";
        s.defaults = crate::settings::defaults(given);
        assert_eq!(s.defaults.iter().flatten().count(), 4);
        let text: String = s.opts.iter().map(|o| format!("{} = {}\n", o.def.key, o.def.choices[o.def.choices.len() - 1].text)).collect();
        s.file = crate::settings::file::File::parse(&text);
        for o in &mut s.opts {
            o.wanted = Some(o.def.choices.len() - 1);
        }
        for o in extra::STARTS.iter().filter(|o| o.store == extra::Store::Menu) {
            menu::set_value(&mut s, o.key, Some(o.values[1].0));
        }
        menu::set_value(&mut s, "console", Some("series-x"));
        menu::set_value(&mut s, "see", Some("40"));
        s.launch = read(&s);

        let said = run(&mut s, Kind::Builtin);
        assert_ne!(said, larp_core::i18n::text("look.defaults.nothing"));
        let file = crate::settings::file::File::parse(&std::fs::read_to_string(&s.path).expect("settings.ini"));
        for e in file.entries() {
            let want = given.split(';').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == e.key && *k != "exposure").map_or("default", |(_, v)| v);
            if e.key == "language" {
                assert_ne!(e.value, "default", "kept");
            } else {
                assert_eq!(e.value, want, "{}", e.key);
            }
        }
        assert_eq!(file.entries().count(), s.opts.len());
        let kept = crate::settings::menu_values(&s.path);
        assert_eq!(kept.keys().collect::<Vec<_>>(), [RESTORED, "see"], "the menu's looks stay");
        // The menu shows them, and once more changes nothing.
        let shown = s.opts.iter().position(|o| o.def.key == "upscaler_mode").expect("a row");
        assert_eq!(s.opts[shown].text(s.opts[shown].wanted), "balanced");
        assert_eq!(run(&mut s, Kind::Builtin), larp_core::i18n::text("look.defaults.nothing"));

        // Back to the start: the launcher is told of no restore.
        run(&mut s, Kind::Launch);
        assert_eq!(std::fs::read_to_string(&s.path).expect("settings.ini"), text);
        assert_eq!(menu::value(&s, RESTORED), None);
        assert_eq!(menu::value(&s, "console").as_deref(), Some("series-x"));

        // A file that cannot be written is told of, also when the values stand already.
        let _ = std::fs::remove_file(&s.path);
        std::fs::create_dir_all(s.path.join("held")).expect("a folder in its place");
        for _ in 0..2 {
            assert!(run(&mut s, Kind::Builtin).contains("settings.ini"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_snapshot_of_a_fresh_state_is_what_the_options_hold() {
        let mut s = crate::settings::test_state();
        // (The first after the language, which the built-in defaults leave.)
        s.opts[1].wanted = Some(0);
        let taken = Snapshot { picks: s.opts.iter().map(|o| o.wanted).collect(), ..s.launch.clone() };
        assert_eq!(taken.picks[1], Some(0));
        // Restoring to it from the all-default state wants that one change.
        let p = plan(&builtin(&s), &taken, &vec![false; s.opts.len()], &vec![false; extra::STARTS.len()]);
        assert_eq!(p.picks, vec![(1, Some(0))]);
    }
}
