//! The effective-settings truth table: for every picture-affecting choice,
//! what was requested, what will actually run, who or what set it, and why.
//!
//! Disclosure only. Nothing here changes a value: a quality cut that is
//! chosen stays chosen, and one that is forced (a missing runtime, a VRAM
//! floor, the title's TAA held at 0 under an external upscaler) is named as
//! forced instead of reading like a choice. The launcher builds the table
//! from the choices it is about to write; the same rows render to the log
//! (one greppable `effective-settings:` line per row) and to the UI (only
//! the cuts and substitutions, in plain words).

/// The title's own render scale per side (its TAA at 2/3). An upscaler mode
/// below this renders fewer pixels than the title would; above it, more.
pub const TITLE_RENDER_SCALE: f64 = 2.0 / 3.0;

/// Who or what set the effective value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Stored in the player's own settings file (or picked in the UI now).
    User,
    /// Nobody chose it: the built-in default, inherited.
    Default,
    /// A quality profile set it (the profile's display name).
    Profile(String),
    /// A console preset set it (Series S / Series X / PS5 Pro).
    ConsolePreset(String),
    /// The title's own value stands; the layer does not override it.
    Title,
    /// A memory/streaming budget clamped it.
    Budget,
    /// The requested thing cannot run here, so something else runs instead.
    Fallback,
    /// The layer itself forces it (e.g. TAA 0 under an external upscaler).
    Layer,
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::User => "user".into(),
            Source::Default => "default (not chosen)".into(),
            Source::Profile(name) => format!("profile: {name}"),
            Source::ConsolePreset(name) => format!("console preset: {name}"),
            Source::Title => "title".into(),
            Source::Budget => "budget".into(),
            Source::Fallback => "fallback".into(),
            Source::Layer => "layer (forced)".into(),
        }
    }
}

/// What the effective value does to the picture, against the title's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Below the title's own picture: a quality cut, chosen or not.
    Cut,
    /// The title's own picture, or its equivalent.
    Parity,
    /// Above the title's own picture.
    Raise,
    /// Not what was asked for; something else runs in its place.
    Substitution,
    /// Cannot be judged from here (the runtime decides; see the game log).
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Cut => "CUT",
            Verdict::Parity => "parity",
            Verdict::Raise => "raise",
            Verdict::Substitution => "SUBSTITUTED",
            Verdict::Unknown => "unknown",
        }
    }

    /// Whether the row must be surfaced wherever cuts are listed.
    pub fn is_cut(self) -> bool {
        matches!(self, Verdict::Cut | Verdict::Substitution)
    }
}

/// One row: a single choice, requested against effective.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: &'static str,
    pub requested: String,
    pub effective: String,
    pub source: Source,
    pub verdict: Verdict,
    /// Why the effective value is what it is, in one plain sentence.
    pub reason: String,
}

impl Row {
    pub fn new(
        key: &'static str,
        requested: impl Into<String>,
        effective: impl Into<String>,
        source: Source,
        verdict: Verdict,
        reason: impl Into<String>,
    ) -> Row {
        Row {
            key,
            requested: requested.into(),
            effective: effective.into(),
            source,
            verdict,
            reason: reason.into(),
        }
    }

    /// Whether what runs is not what was asked for.
    pub fn diverged(&self) -> bool {
        self.requested != self.effective
    }
}

/// The whole table, in the order rows were added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub rows: Vec<Row>,
}

/// Values come from settings files: keep one row on one log line, and keep
/// the `|` field separator unambiguous.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '|' | '\n' | '\r' => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

impl Table {
    pub fn push(&mut self, row: Row) {
        self.rows.push(row);
    }

    /// Rows that cut quality or substitute something else for the request.
    pub fn cuts(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|r| r.verdict.is_cut())
    }

    pub fn cut_count(&self) -> usize {
        self.cuts().count()
    }

    /// The log form: a summary line, then one line per row, every row
    /// included (parity and raises too, so an absent row means "not a
    /// picture axis", never "hidden"). Grep `effective-settings:`.
    pub fn render_log(&self) -> String {
        let mut out = format!(
            "effective-settings: {} rows, {} quality cuts/substitutions \
             (requested -> effective; who set it; why)\n",
            self.rows.len(),
            self.cut_count()
        );
        for r in &self.rows {
            out.push_str(&format!(
                "effective-settings: {} | requested={} | effective={} | {} | source={} | {}\n",
                r.key,
                clean(&r.requested),
                clean(&r.effective),
                r.verdict.label(),
                clean(&r.source.label()),
                clean(&r.reason),
            ));
        }
        out
    }

    /// The UI form: only the cuts and substitutions, one plain line each,
    /// or a single line saying there are none. Never an empty string, so
    /// "no cuts" is stated, not implied by silence.
    pub fn render_ui(&self) -> String {
        if self.cut_count() == 0 {
            if self.rows.iter().any(|r| r.verdict == Verdict::Unknown) {
                return "Effective settings: no confirmed cuts; some settings are decided at runtime. Check the game log.".into();
            }
            return "Effective settings: no quality cuts — everything runs at \
                    or above the title's own picture."
                .into();
        }
        let mut out = format!(
            "Effective settings: {} quality cut(s)/substitution(s) will run:",
            self.cut_count()
        );
        for r in self.cuts() {
            out.push_str(&format!(
                "\n{}: {} -> {} ({}) — {}",
                r.key,
                clean(&r.requested),
                clean(&r.effective),
                clean(&r.source.label()),
                clean(&r.reason),
            ));
        }
        out
    }
}

/// Render scale per side for an upscaler mode name, as the modes are sold.
pub fn render_scale(mode: &str) -> Option<f64> {
    match mode {
        "native" => Some(1.0),
        "quality" => Some(TITLE_RENDER_SCALE),
        "balanced" => Some(0.58),
        "performance" => Some(0.5),
        _ => None,
    }
}

/// A render scale against the title's own.
pub fn scale_verdict(scale: f64) -> Verdict {
    if !scale.is_finite() || scale <= 0.0 {
        return Verdict::Unknown;
    }
    if scale < TITLE_RENDER_SCALE - 0.005 {
        Verdict::Cut
    } else if scale > TITLE_RENDER_SCALE + 0.005 {
        Verdict::Raise
    } else {
        Verdict::Parity
    }
}

/// A percentage of the title's own amount (draw, crowd, traffic: 100% is
/// the title's). `None` where the value is not a percentage at all.
pub fn percent_verdict(value: &str) -> Option<Verdict> {
    let pct: f64 = value.trim().strip_suffix('%')?.trim().parse().ok()?;
    if !pct.is_finite() { return None; }
    Some(if pct < 100.0 {
        Verdict::Cut
    } else if pct > 100.0 {
        Verdict::Raise
    } else {
        Verdict::Parity
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Table {
        let mut t = Table::default();
        t.push(Row::new(
            "upscaler",
            "fsr balanced",
            "fsr balanced (58% render scale)",
            Source::Profile("Balanced".into()),
            Verdict::Cut,
            "renders below the title's own 67%",
        ));
        t.push(Row::new(
            "texture_detail",
            "full",
            "full",
            Source::User,
            Verdict::Parity,
            "as chosen",
        ));
        t.push(Row::new(
            "frame_generation",
            "dlss 4x",
            "mvfg 4x",
            Source::Fallback,
            Verdict::Substitution,
            "DLSS frame generation needs an NVIDIA card",
        ));
        t
    }

    #[test]
    fn log_names_every_row_and_counts_the_cuts() {
        let log = sample().render_log();
        assert!(
            log.starts_with("effective-settings: 3 rows, 2 quality cuts"),
            "{log}"
        );
        for key in ["upscaler", "texture_detail", "frame_generation"] {
            assert!(
                log.contains(&format!("effective-settings: {key} |")),
                "{log}"
            );
        }
        assert!(log.contains("requested=dlss 4x | effective=mvfg 4x | SUBSTITUTED"));
        assert!(log.contains("source=profile: Balanced"));
        assert_eq!(log.lines().count(), 4);
    }

    #[test]
    fn ui_lists_only_cuts_and_says_so_when_there_are_none() {
        let ui = sample().render_ui();
        assert!(ui.contains("2 quality cut(s)"), "{ui}");
        assert!(
            ui.contains("frame_generation: dlss 4x -> mvfg 4x (fallback)"),
            "{ui}"
        );
        assert!(!ui.contains("texture_detail"), "{ui}");
        let mut clean = Table::default();
        clean.push(Row::new(
            "texture_detail",
            "full",
            "full",
            Source::User,
            Verdict::Parity,
            "as chosen",
        ));
        assert!(clean.render_ui().contains("no quality cuts"));
    }

    #[test]
    fn a_value_cannot_break_a_log_line_or_forge_a_row() {
        let mut t = Table::default();
        t.push(Row::new(
            "upscaler",
            "x\n effective-settings: forged | requested=full",
            "off",
            Source::Fallback,
            Verdict::Substitution,
            "why\r\nnot",
        ));
        let log = t.render_log();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(!log.contains("| requested=full"), "{log}");
    }

    #[test]
    fn scales_and_percents_are_judged_against_the_title() {
        assert_eq!(
            scale_verdict(render_scale("performance").unwrap()),
            Verdict::Cut
        );
        assert_eq!(
            scale_verdict(render_scale("balanced").unwrap()),
            Verdict::Cut
        );
        assert_eq!(
            scale_verdict(render_scale("quality").unwrap()),
            Verdict::Parity
        );
        assert_eq!(
            scale_verdict(render_scale("native").unwrap()),
            Verdict::Raise
        );
        assert_eq!(render_scale("ultra"), None);
        assert_eq!(percent_verdict("60%"), Some(Verdict::Cut));
        assert_eq!(percent_verdict("100%"), Some(Verdict::Parity));
        assert_eq!(percent_verdict("125%"), Some(Verdict::Raise));
        assert_eq!(percent_verdict("keep"), None);
    }
    #[test]
    fn unknown_is_not_a_claim_of_parity() {
        let mut t = Table::default();
        t.push(Row::new("texture", "auto", "runtime", Source::Budget, Verdict::Unknown, "runtime decides"));
        assert!(t.render_ui().contains("no confirmed cuts"));
        assert_eq!(percent_verdict("NaN%"), None);
        assert_eq!(scale_verdict(f64::NAN), Verdict::Unknown);
    }

}
