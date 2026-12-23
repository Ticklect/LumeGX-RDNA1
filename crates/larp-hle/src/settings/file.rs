//! The settings file: an ini of `key = value` lines under `[section]`
//! headers, with `;` or `#` comments. Kept as its lines, so that a value
//! changed from the menu replaces its one line and every comment stays.

use larp_game::settings::{Page, SETTINGS, Setting, When};

pub(super) struct File {
    lines: Vec<String>,
}

/// One `key = value` line: its number (from 1), the key and the value,
/// trimmed, without an inline comment.
pub(super) struct Entry<'a> {
    pub(super) line: usize,
    pub(super) key: &'a str,
    pub(super) value: &'a str,
}

/// A line's key and value, if it is a `key = value` line.
fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

/// A `key = value` line's inline comment, from its `;` or `#` on (what
/// [`entry`] leaves out of the value), trailing spaces left out.
fn inline_comment(line: &str) -> Option<&str> {
    let (_, value) = line.split_once('=')?;
    let at = value.find([';', '#'])?;
    Some(value[at..].trim_end())
}

/// The section a page's options are in.
pub(super) fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

impl File {
    pub(super) fn parse(text: &str) -> File {
        // A byte order mark (an editor's "UTF-8 with BOM") would otherwise
        // stay on the first line and hide its key, as `controls.ini` skips it.
        File {
            lines: text.trim_start_matches('\u{FEFF}').lines().map(str::to_owned).collect(),
        }
    }

    /// Lines that are not entries, comments, blank or a section header.
    pub(super) fn strays(&self) -> impl Iterator<Item = usize> + '_ {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            let t = l.trim();
            let plain = t.is_empty()
                || t.starts_with([';', '#'])
                || (t.starts_with('[') && t.ends_with(']'));
            (!plain && entry(l).is_none()).then_some(i + 1)
        })
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            entry(l).map(|(key, value)| Entry {
                line: i + 1,
                key,
                value,
            })
        })
    }

    /// `key = value` in place of the key's last line; a key the file does
    /// not have goes at the end of its section, a section it does not have
    /// at the end of the file. The replaced line's inline comment stays
    /// after the new value.
    pub(super) fn set(&mut self, key: &str, value: &str, page: Page) {
        let line = format!("{key} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        let header = format!("[{}]", section(page));
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                // After the section's last entry, or its header.
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    pub(super) fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }
}

/// The values an option takes, for its comment and for a warning.
pub(super) fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers
            .windows(2)
            .all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

/// When a change takes effect, as the file's comments say it (always English).
pub(super) fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

/// Localised version of [`when`] for the F10 overlay menu.
pub(super) fn when_localized(when: When) -> String {
    match when {
        When::Now => larp_core::i18n::text("menu.effect.now").to_owned(),
        When::Reset => larp_core::i18n::text("menu.effect.reset").to_owned(),
        When::Start(why) => larp_core::i18n::format("menu.effect.start", &[&localize_start_reason(why)]),
    }
}

fn localize_start_reason(why: &str) -> &str {
    let key = match why {
        "the title makes its window and back buffers at this size once, at start" => "setting.start_reason.resolution",
        "no hook of the condition of the settings manager's update" => "setting.start_reason.no_update_hook",
        "neither DLSS nor FSR is there, or no hook of the title's frame reset" => "setting.start_reason.no_upscaler_or_reset",
        "its shadow texture is made only as the title starts" => "setting.start_reason.shadow_texture",
        "the scene its rays are traced in is made once, as the title starts" => "setting.start_reason.shadow_scene",
        _ => return why,
    };
    larp_core::i18n::text(key)
}

/// The file as it is written when there is none: every option at its
/// default, which leaves the title's own values.
pub(super) fn default_text() -> String {
    let mut out = String::from(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F10) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_line() {
        // Notepad's "UTF-8 with BOM" and PowerShell 5's `-Encoding UTF8`
        // start the file with U+FEFF.
        let file = File::parse("\u{FEFF}upscaler = fsr ; comment\n[picture]\nreflex = on\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "fsr"), ("reflex", "on")]);
        assert_eq!(file.strays().count(), 0);

        let commented = File::parse("\u{FEFF}; The settings\n[picture]\n");
        assert_eq!(commented.strays().count(), 0);
    }

    #[test]
    fn a_value_changed_from_the_menu_keeps_its_lines_comment() {
        let mut file = File::parse("[picture]\nupscaler = fsr ; best on my card\nreflex = on # boost stutters\nsharpening = 0.5\n");
        file.set("upscaler", "dlss", Page::Picture);
        file.set("reflex", "off", Page::Picture);
        file.set("sharpening", "0.2", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = dlss ; best on my card\nreflex = off # boost stutters\nsharpening = 0.2\n"
        );
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "dlss"), ("reflex", "off"), ("sharpening", "0.2")]);
    }

    #[test]
    fn entries_keep_unknown_and_duplicate_keys_and_strays_are_named() {
        // The file layer reports every `key = value` line in order, known or not, duplicates
        // included: warning about an unknown key and letting the last duplicate win is the
        // loader's work, and it needs the line numbers this keeps.
        let text = "; a comment = with an equals\n\
                    # another\n\
                    [picture]\n\
                    upscaler = fsr\n\
                    not_a_setting = 1\n\
                    upscaler = dlss ; changed my mind\n\
                    a line with no equals\n\
                    [unclosed\n\
                    reflex=on#boost\n\
                    extra = a=b\n\
                    \n\
                    = orphan\n";
        let file = File::parse(text);
        let entries: Vec<(usize, &str, &str)> =
            file.entries().map(|e| (e.line, e.key, e.value)).collect();
        assert_eq!(
            entries,
            [
                (4, "upscaler", "fsr"),
                (5, "not_a_setting", "1"),
                (6, "upscaler", "dlss"),
                (9, "reflex", "on"),
                (10, "extra", "a=b"),
                (12, "", "orphan"),
            ]
        );
        // Neither an entry, a comment, a blank line nor a section header: the loader warns
        // about these two lines by number.
        assert_eq!(file.strays().collect::<Vec<_>>(), [7, 8]);
    }

    #[test]
    fn an_entry_line_is_read_the_same_however_it_is_spaced() {
        assert_eq!(entry("  upscaler   =   fsr quality  "), Some(("upscaler", "fsr quality")));
        assert_eq!(entry("upscaler=fsr;fast"), Some(("upscaler", "fsr")));
        assert_eq!(entry("upscaler = fsr # fast"), Some(("upscaler", "fsr")));
        assert_eq!(entry("key ="), Some(("key", "")));
        assert_eq!(entry("; key = value"), None);
        assert_eq!(entry("# key = value"), None);
        assert_eq!(entry("[picture]"), None);
        assert_eq!(entry(""), None);
        assert_eq!(entry("   "), None);
        assert_eq!(entry("no equals here"), None);
        assert_eq!(inline_comment("upscaler = fsr ; best  "), Some("; best"));
        assert_eq!(inline_comment("upscaler = fsr"), None);
        assert_eq!(inline_comment("no equals ; here"), None);
    }

    #[test]
    fn setting_a_new_key_lands_in_its_section() {
        let mut file = File::parse("[picture]\nupscaler = fsr\n\n[untested]\ngamma = 15\n");
        file.set("reflex", "on", Page::Picture);
        file.set("taa", "1", Page::Untested);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = fsr\nreflex = on\n\n[untested]\ngamma = 15\ntaa = 1\n"
        );

        // A section the file does not have goes at the end, header and all.
        let mut file = File::parse("[picture]\nupscaler = fsr\n");
        file.set("gamma", "15", Page::Untested);
        assert_eq!(file.text(), "[picture]\nupscaler = fsr\n\n[untested]\ngamma = 15\n");

        // A duplicated key: the last line is the one the loader reads, so it is the one
        // replaced; the earlier line is left as the player wrote it.
        let mut file = File::parse("upscaler = fsr\nupscaler = dlss\n");
        file.set("upscaler", "xess", Page::Picture);
        assert_eq!(file.text(), "upscaler = fsr\nupscaler = xess\n");
    }

    #[test]
    fn the_generated_file_names_every_setting_once_at_default() {
        let text = default_text();
        let file = File::parse(&text);
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        let want: Vec<(&str, &str)> = SETTINGS.iter().map(|s| (s.key, "default")).collect();
        assert_eq!(entries, want);
        assert_eq!(file.strays().count(), 0, "the generated file has no stray lines");
        for page in [Page::Picture, Page::Untested] {
            assert!(text.contains(&format!("[{}]", section(page))), "{}", section(page));
        }
        // The values a comment lists: a run of numbers is a range, the rest are named.
        let of = |key: &str| values(SETTINGS.iter().find(|s| s.key == key).unwrap());
        assert_eq!(of("gamma"), "default, 0 to 30");
        assert_eq!(of("motion_blur"), "default, off, on");
        assert_eq!(of("texture_detail"), "default, full, 1 level down, 2 levels down");
        assert_ne!(when(When::Now), when(When::Reset));
    }
}
