//! `larp zip-logs`: bundles the latest logs and settings into a single
//! compressed `.zip` with the Windows user and computer names stripped out
//! for safe bug reporting.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// What gives the player away in a log, and what is written in its place.
struct Private {
    /// `(found, written instead, whole word)`, longest first. ASCII case is
    /// ignored (Windows paths are not case-sensitive, and logs print them
    /// as `C:\USERS\…` as well as `c:\users\…`). A path is matched only
    /// where its last name ends (`\Users\Al` is not found in
    /// `\Users\Alice`); a whole word also only where it starts.
    found: Vec<(String, String, bool)>,
}

impl Private {
    /// From this PC's `USERPROFILE`, `USERNAME` and `COMPUTERNAME`. The
    /// profile folder is taken as well as the user name, because the two
    /// differ once an account is renamed or a profile is made on a domain.
    fn of_this_pc() -> Self {
        let var = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
        Self::of(var("USERPROFILE"), var("USERNAME"), var("COMPUTERNAME"))
    }

    fn of(profile: Option<String>, user: Option<String>, computer: Option<String>) -> Self {
        let mut found = Vec::new();
        let mut names: Vec<String> = Vec::new();
        let profile = profile.map(|p| p.trim_end_matches(['\\', '/']).to_owned());
        if let Some(profile) = &profile
            && let Some((parent, leaf)) = profile.rsplit_once(['\\', '/'])
            && leaf.len() >= 2
            && !parent.is_empty()
        {
            let instead = format!("{parent}\\<user>");
            found.push((profile.replace('/', "\\"), instead.clone(), false));
            found.push((profile.replace('\\', "/"), instead.replace('\\', "/"), false));
            found.push((profile.replace('\\', "\\\\"), instead.replace('\\', "\\\\"), false));
            names.push(leaf.to_owned());
        }
        if let Some(user) = user.filter(|u| u.len() >= 2)
            && !names.iter().any(|n| n.eq_ignore_ascii_case(&user))
        {
            names.push(user);
        }
        for name in names {
            for sep in ["\\", "/", "\\\\"] {
                found.push((
                    format!("{sep}Users{sep}{name}"),
                    format!("{sep}Users{sep}<user>"),
                    false,
                ));
            }
        }
        if let Some(computer) = computer.filter(|c| c.len() >= 3) {
            found.push((computer, "<computer>".to_owned(), true));
        }
        found.sort_by_key(|(f, ..)| std::cmp::Reverse(f.len()));
        Self { found }
    }

    fn strip(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (found, instead, word) in &self.found {
            out = replace_private(&out, found, instead, *word);
        }
        out
    }
}

/// A character that goes on a name: a name that `found` ends (or, for a
/// whole word, starts) beside one of these is someone else's.
fn continues_name(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// `text` with each `found` in it written as `instead`: ASCII case ignored
/// when `found` is ASCII; otherwise as written, all lower case or all upper
/// case.
fn replace_private(text: &str, found: &str, instead: &str, word: bool) -> String {
    let fits = |start: usize, end: usize| {
        !continues_name(text[end..].chars().next())
            && !(word && continues_name(text[..start].chars().next_back()))
    };
    let mut hits: Vec<(usize, usize)> = Vec::new();
    if found.is_ascii() {
        // Lowering ASCII keeps every byte where it was, and an ASCII needle
        // never starts or ends inside a longer UTF-8 character.
        let lower = text.to_ascii_lowercase();
        let needle = found.to_ascii_lowercase();
        hits.extend(memchr::memmem::find_iter(lower.as_bytes(), needle.as_bytes()).map(|i| (i, i + needle.len())));
    } else {
        for variant in [found.to_owned(), found.to_lowercase(), found.to_uppercase()] {
            hits.extend(memchr::memmem::find_iter(text.as_bytes(), variant.as_bytes()).map(|i| (i, i + variant.len())));
        }
        hits.sort_unstable();
        hits.dedup();
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, end) in hits {
        if start >= done && fits(start, end) {
            out.push_str(&text[done..start]);
            out.push_str(instead);
            done = end;
        }
    }
    out.push_str(&text[done..]);
    out
}

/// An entry as the zip keeps it.
struct Packed {
    /// 0 Store, 8 deflate, 14 LZMA.
    method: u16,
    /// General purpose flags: bit 1 with LZMA, its stream ending in an end marker.
    flags: u16,
    /// The "version needed to extract": 2.0, or 6.3 for LZMA.
    needs: u16,
    data: Vec<u8>,
}

/// A deflated entry larger than this is tried with LZMA as well.
const LZMA_FROM: usize = 2 << 20;

/// An entry's bytes as the zip keeps them. Raw deflate at level 6, which any
/// unzip opens (Windows' own included): a play log shrinks to about a tenth.
/// Where that still leaves more than [`LZMA_FROM`], LZMA as well, the smaller
/// kept: a debug log repeats the same lines further apart than deflate's
/// 32 KB window, and LZMA (preset 2, a 2 MB dictionary) takes it to about a quarter of
/// deflate's size (two real logs, 87 MB: 10.6 MB deflated, 2.5 MB with LZMA),
/// under Discord's 10 MB and GitHub's 25 MB. Such an entry opens in 7-Zip
/// and other full unzips, not in Windows' own. The bytes as they are (Store)
/// when neither makes them smaller.
fn packed(data: &[u8]) -> Packed {
    let mut buf = vec![0u8; zlib_rs::compress_bound(data.len())];
    // Negative window bits: a raw deflate stream, with no zlib header.
    let config = zlib_rs::DeflateConfig {
        window_bits: -15,
        ..zlib_rs::DeflateConfig::new(6)
    };
    let mut best = Packed { method: 0, flags: 0, needs: 20, data: data.to_vec() };
    if let (deflated, zlib_rs::ReturnCode::Ok) = zlib_rs::compress_slice(&mut buf, data, config)
        && deflated.len() < best.data.len()
    {
        best = Packed { method: 8, flags: 0, needs: 20, data: deflated.to_vec() };
    }
    if best.data.len() > LZMA_FROM
        && let Some(lzma) = lzma(data)
        && lzma.len() < best.data.len()
    {
        best = Packed { method: 14, flags: 1 << 1, needs: 63, data: lzma };
    }
    best
}

/// `data` as a zip LZMA entry (APPNOTE 5.8.8): the LZMA SDK version (2
/// bytes), the size of the properties (2), the properties (the lc/lp/pb
/// byte and the dictionary size), then the stream, ended by its end marker.
/// Preset 2: on a 47 MB log 1.74 MB in 0.7 s, where preset 6 (xz's default) makes
/// 1.65 MB in 9.9 s, too long for the launcher's window to wait.
fn lzma(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write as _;
    let options = lzma_rust2::LzmaOptions::with_preset(2);
    let mut out = vec![9, 20, 5, 0];
    out.extend_from_slice(&[0; 5]);
    let mut writer = lzma_rust2::LzmaWriter::new_no_header(out, &options, true).ok()?;
    let props = writer.props();
    writer.write_all(data).ok()?;
    let mut out = writer.finish().ok()?;
    out[4] = props;
    out[5..9].copy_from_slice(&options.dict_size.to_le_bytes());
    Some(out)
}

/// The text of a log or settings file whatever its encoding: UTF-16 by its
/// byte order mark (LE or BE), UTF-8 without its mark, and anything else as
/// UTF-8 with the bytes that are not UTF-8 replaced, so no file is left out of
/// the zip for its encoding. A UTF-16 file cut off after an odd byte ends
/// in U+FFFD for it.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        let mut text: String = char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect();
        if !rest.len().is_multiple_of(2) {
            text.push('\u{FFFD}');
        }
        text
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Adds the file at `path`, decoded ([`decode_text`]) and redacted
/// ([`Private::strip`]), to `entries` as `zip_name`; a file that cannot be
/// read is left out.
fn add_text_file(entries: &mut Vec<(String, Vec<u8>)>, private: &Private, zip_name: String, path: &Path) {
    if let Ok(bytes) = fs::read(path) {
        let clean = private.strip(&decode_text(&bytes));
        entries.push((zip_name, clean.into_bytes()));
    }
}

/// Writes a standard ZIP file of `(name, bytes)` entries, each deflated, or
/// for a large one LZMA, where that makes it smaller ([`packed`]).
fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let mut f = File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut central = Vec::new();
    let mut offset = 0u32;

    for (name, raw) in entries {
        let name_bytes = name.as_bytes();
        let crc = zlib_rs::crc32::crc32(0, raw);
        let size = raw.len() as u32;
        let Packed { method, flags, needs, data } = packed(raw);
        let packed_size = data.len() as u32;

        // Local file header
        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&needs.to_le_bytes()); // version needed
        local.extend_from_slice(&flags.to_le_bytes()); // flags
        local.extend_from_slice(&method.to_le_bytes()); // method: Store, deflate or LZMA
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&packed_size.to_le_bytes()); // compressed size
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);

        f.write_all(&local)?;
        f.write_all(&data)?;

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&needs.to_le_bytes()); // version made by
        central.extend_from_slice(&needs.to_le_bytes()); // version needed
        central.extend_from_slice(&flags.to_le_bytes()); // flags
        central.extend_from_slice(&method.to_le_bytes()); // method: Store, deflate or LZMA
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&packed_size.to_le_bytes()); // compressed size
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset = offset.wrapping_add((local.len() + data.len()) as u32);
    }

    let cd_offset = offset;
    let cd_size = central.len() as u32;
    f.write_all(&central)?;

    // End of central directory record
    let count = entries.len() as u16;
    f.write_all(&0x0605_4B50u32.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&cd_size.to_le_bytes())?;
    f.write_all(&cd_offset.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

/// How many of the title's own crash reports go into the zip, the newest.
const CRASH_CONTEXTS: usize = 3;

/// The title's own crash reports in `temp` (its `T:` drive,
/// `data\<title>\temp`), the newest `n` first: its Breakpad writes one a
/// crash, `<exe>-<date>-<time>-<pid>.crash.log`, some 2.5 KB naming the
/// script program running, the mission and its stage, the animated scene
/// and the player's position. A crash inside the title's script
/// interpreter names nothing else (gabztoo/LumeGX-RDNA1 #7, #8). The
/// minidump beside them (tens of MB) is left out.
fn newest_crash_contexts(temp: &Path, n: usize) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(temp) else {
        return Vec::new();
    };
    let mut found: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().ends_with(".crash.log"))
        })
        .map(|p| (fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), p))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(n).map(|(_, p)| p).collect()
}

pub fn run() -> Result<()> {
    let exe = std::env::current_exe().context("locating larp.exe")?;
    let bin_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_dir.parent().unwrap_or(bin_dir);

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let private = Private::of_this_pc();
    let mut add_file = |zip_name: String, path: &Path| add_text_file(&mut entries, &private, zip_name, path);

    // 1. logs\*.log beside larp
    for dir in [root.join("logs"), bin_dir.join("logs")] {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("log")) {
                    if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                        add_file(format!("logs/{name}"), &p);
                    }
                }
            }
        }
    }

    // 2. options.ini & controls.ini
    for name in ["options.ini", "controls.ini"] {
        let p = root.join(name);
        if p.is_file() {
            add_file(name.to_owned(), &p);
        }
    }

    // 3. data\*\crashes.log & settings.ini
    let data_dir = std::env::var_os("LARP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("data"));
    if let Ok(rd) = fs::read_dir(&data_dir) {
        for ent in rd.flatten() {
            let sub = ent.path();
            if sub.is_dir() {
                let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                for fname in ["crashes.log", "settings.ini"] {
                    let p = sub.join(fname);
                    if p.is_file() {
                        add_file(format!("data/{title_id}/{fname}"), &p);
                    }
                }
                // 4. the title's own crash reports, data\*\temp\*.crash.log
                for p in newest_crash_contexts(&sub.join("temp"), CRASH_CONTEXTS) {
                    if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                        add_file(format!("data/{title_id}/temp/{name}"), &p);
                    }
                }
            }
        }
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out_dir = if root.join("logs").is_dir() {
        root.join("logs")
    } else {
        root.to_path_buf()
    };
    let zip_path = out_dir.join(format!("larp-logs-{stamp}.zip"));
    write_zip(&zip_path, &entries)?;

    for (name, _) in &entries {
        println!("in the zip: {name}");
    }
    if entries.is_empty() {
        println!("No log files found yet.");
    }
    let kb = fs::metadata(&zip_path).map_or(0, |m| m.len()).div_ceil(1024);
    println!("Logs zipped ({kb} KB, Windows user and computer names stripped): {}", zip_path.display());
    Ok(())
}

#[cfg(test)]
mod encoding_tests {
    use super::{add_text_file, decode_text};

    /// A play.log written as UTF-16 LE (with its byte order mark) goes into
    /// the zip, decoded, with the profile path in it redacted. It was left
    /// out before: `fs::read_to_string` refused it and nothing said so.
    #[test]
    fn a_utf16_play_log_is_included_and_redacted() {
        let user = std::env::var("USERNAME").expect("USERNAME, which the redaction reads");
        assert!(user.len() >= 2, "a USERNAME the redaction acts on");
        let text = format!(r"INFO mods: C:\Users\{user}\Larp\bin\larp.exe")
            + "\r\nERROR device removed\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let dir = std::env::temp_dir().join(format!("larp-ziplogs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("play.log");
        std::fs::write(&path, &bytes).expect("the log written");
        let mut entries = Vec::new();
        add_text_file(&mut entries, &super::Private::of_this_pc(), "logs/play.log".to_owned(), &path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(entries.len(), 1, "the log is in the zip");
        let got = String::from_utf8(entries[0].1.clone()).expect("UTF-8 in the zip");
        assert_eq!(
            got,
            r"INFO mods: C:\Users\<user>\Larp\bin\larp.exe".to_owned()
                + "\r\nERROR device removed\r\n"
        );
    }

    #[test]
    fn every_encoding_decodes() {
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("é ok".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&be), "é ok", "UTF-16 BE");
        // Cut off after an odd byte, and a lone surrogate: each a U+FFFD.
        assert_eq!(
            decode_text(&[0xFF, 0xFE, b'o', 0, b'k', 0, b'!']),
            "ok\u{FFFD}"
        );
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), "\u{FFFD}a");
        assert_eq!(
            decode_text(b"\xEF\xBB\xBFkey = 1"),
            "key = 1",
            "UTF-8 without its mark"
        );
        assert_eq!(decode_text("plain é".as_bytes()), "plain é");
        // A code-page byte (0xE9, é in Windows-1252) is replaced, the rest kept.
        assert_eq!(
            decode_text(b"caf\xE9 crash at +0x19f4f58"),
            "caf\u{FFFD} crash at +0x19f4f58"
        );
    }
}

#[cfg(test)]
mod crash_context_tests {
    use super::newest_crash_contexts;
    use std::time::{Duration, SystemTime};

    /// The title's crash reports in its temp folder, the newest first and at
    /// most as many as asked; its minidump and other files are left out.
    #[test]
    fn the_newest_title_crash_reports_are_taken() {
        let dir = std::env::temp_dir().join(format!("larp-ziplogs-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let base = SystemTime::now() - Duration::from_secs(3600);
        let names = [
            "game_scarlett_master-20261210-170000-1.crash.log",
            "game_scarlett_master-20261210-180000-2.crash.log",
            "game_scarlett_master-20261210-190000-3.CRASH.LOG",
            "game_scarlett_master-20261210-200000-4.crash.log",
            "00000000-0000-0000-0000-000000000000.dmp",
            "telemetrycache.dat",
            "other.log",
        ];
        for (i, name) in names.iter().enumerate() {
            let path = dir.join(name);
            std::fs::write(&path, b"x").expect("a file written");
            let file = std::fs::File::options().write(true).open(&path).expect("the file opened");
            // The minidump and the others newest of all: still left out.
            let age = if name.to_ascii_lowercase().contains("crash") { i as u64 } else { 100 };
            file.set_modified(base + Duration::from_secs(age * 60)).expect("its time set");
        }
        let got: Vec<String> = newest_crash_contexts(&dir, 3)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(newest_crash_contexts(&dir.join("none"), 3).is_empty(), "no folder, nothing");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, [names[3], names[2], names[1]]);
    }
}

#[cfg(test)]
mod private_tests {
    use super::Private;

    fn on(profile: &str, user: &str, computer: &str) -> Private {
        Private::of(Some(profile.to_owned()), Some(user.to_owned()), Some(computer.to_owned()))
    }

    /// The profile path in any case and with either slash, the user name
    /// under any `Users` folder, and the computer's name as a word.
    #[test]
    fn user_and_computer_names_are_stripped_in_any_case() {
        let p = on(r"C:\Users\Maria", "Maria", "DESKTOP-7Q2K9");
        assert_eq!(p.strip(r"C:\USERS\MARIA\Larp\bin"), r"C:\Users\<user>\Larp\bin");
        assert_eq!(p.strip(r"c:\users\maria\x"), r"C:\Users\<user>\x");
        assert_eq!(p.strip("C:/Users/Maria/x"), "C:/Users/<user>/x");
        assert_eq!(p.strip(r#"{"dir":"C:\\Users\\Maria\\x"}"#), r#"{"dir":"C:\\Users\\<user>\\x"}"#);
        assert_eq!(p.strip(r"D:\Users\Maria\Games"), r"D:\Users\<user>\Games");
        assert_eq!(p.strip("host desktop-7q2k9 up"), "host <computer> up");
        assert_eq!(p.strip("\"DESKTOP-7Q2K9\"."), "\"<computer>\".");
    }

    /// A profile folder that is not the user name (a renamed account, a
    /// domain profile) is stripped by the folder's own name as well.
    #[test]
    fn a_profile_folder_other_than_the_user_name_is_stripped() {
        let p = on(r"C:\Users\mjsilva.CORP", "Maria", "PC-01");
        assert_eq!(p.strip(r"C:\Users\mjsilva.CORP\AppData"), r"C:\Users\<user>\AppData");
        assert_eq!(p.strip(r"E:\Users\MJSILVA.CORP\x"), r"E:\Users\<user>\x");
        assert_eq!(p.strip(r"C:\Users\Maria\x"), r"C:\Users\<user>\x");
    }

    /// A short name is not taken out of a longer one, nor out of words.
    #[test]
    fn names_inside_other_names_are_left_alone() {
        let p = on(r"C:\Users\Al", "Al", "LARP");
        assert_eq!(p.strip(r"C:\Users\Alice\x"), r"C:\Users\Alice\x");
        assert_eq!(p.strip(r"C:\Users\Al\x"), r"C:\Users\<user>\x");
        assert_eq!(p.strip("LARP_DLSS_PATH larpLarp"), "LARP_DLSS_PATH larpLarp");
        assert_eq!(p.strip("on larp, ok"), "on <computer>, ok");
    }

    /// Names with letters outside ASCII are found as written and in either case.
    #[test]
    fn names_outside_ascii_are_stripped() {
        let p = on(r"C:\Users\José", "José", "ÉQUIPE");
        assert_eq!(p.strip(r"C:\Users\José\x C:\USERS\JOSÉ\y"), r"C:\Users\<user>\x C:\Users\<user>\y");
        assert_eq!(p.strip("pc équipe"), "pc <computer>");
    }

    /// No variables: the text is left as it is.
    #[test]
    fn nothing_known_strips_nothing() {
        let p = Private::of(None, None, None);
        assert_eq!(p.strip(r"C:\Users\Maria\x"), r"C:\Users\Maria\x");
    }
}

#[cfg(test)]
mod zip_tests {
    use super::write_zip;

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes([b[i], b[i + 1]])
    }
    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
    }

    /// Each entry read back from the zip by its central directory: method,
    /// sizes and CRC agree, and a deflated entry inflates to the original.
    #[test]
    fn the_zip_is_compressed_and_reads_back() {
        let log: Vec<u8> = (0..20_000)
            .flat_map(|i| format!("INFO frame {i}: 16.6 ms, gpu 12.1 ms\r\n").into_bytes())
            .collect();
        // 1 MB of varied text, eight times: deflate's 32 KB window misses the
        // repeats (8 MB deflated is well over 2 MB), LZMA's dictionary takes them.
        let mut seed = 0x2545_F491_u32;
        let block: Vec<u8> = (0..1 << 20)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                b"abcdefghijklmnopqrstuvwxyz0123456789 \n"[(seed % 38) as usize]
            })
            .collect();
        let debug_log = block.repeat(8);
        let entries = vec![
            ("logs/play.log".to_owned(), log.clone()),
            ("empty.ini".to_owned(), Vec::new()),
            ("tiny.ini".to_owned(), b"a=1".to_vec()),
            ("logs/debug.log".to_owned(), debug_log.clone()),
        ];
        let path = std::env::temp_dir().join(format!("larp-ziplogs-zip-{}.zip", std::process::id()));
        write_zip(&path, &entries).expect("the zip written");
        let zip = std::fs::read(&path).expect("the zip read");
        let _ = std::fs::remove_file(&path);
        assert!(zip.len() < log.len() / 10 + (2 << 20), "{} bytes for {} + {} bytes of logs", zip.len(), log.len(), debug_log.len());
        let mut methods = Vec::new();

        let end = zip.len() - 22;
        assert_eq!(u32_at(&zip, end), 0x0605_4B50, "end of central directory");
        assert_eq!(u16_at(&zip, end + 10) as usize, entries.len());
        let mut at = u32_at(&zip, end + 16) as usize;
        for (name, raw) in &entries {
            assert_eq!(u32_at(&zip, at), 0x0201_4B50, "central header of {name}");
            let method = u16_at(&zip, at + 10);
            methods.push(method);
            let crc = u32_at(&zip, at + 16);
            let packed = u32_at(&zip, at + 20) as usize;
            let size = u32_at(&zip, at + 24) as usize;
            let name_len = u16_at(&zip, at + 28) as usize;
            let local = u32_at(&zip, at + 42) as usize;
            assert_eq!(&zip[at + 46..at + 46 + name_len], name.as_bytes());
            assert_eq!(size, raw.len(), "{name}");
            assert_eq!(crc, zlib_rs::crc32::crc32(0, raw), "{name}");
            // The local header says the same.
            assert_eq!(u16_at(&zip, local + 8), method, "{name}");
            assert_eq!(u32_at(&zip, local + 18) as usize, packed, "{name}");
            let start = local + 30 + u16_at(&zip, local + 26) as usize;
            let data = &zip[start..start + packed];
            let got = match method {
                0 => data.to_vec(),
                8 => {
                    let mut out = vec![0u8; size];
                    let config = zlib_rs::InflateConfig { window_bits: -15 };
                    let (got, rc) = zlib_rs::decompress_slice(&mut out, data, config);
                    assert_eq!(rc, zlib_rs::ReturnCode::Ok, "{name}");
                    got.to_vec()
                }
                14 => {
                    use std::io::Read as _;
                    assert_eq!(u16_at(&zip, at + 8) & 2, 2, "{name}: the end marker flag");
                    assert_eq!(&data[2..4], &[5, 0], "{name}: five property bytes");
                    let dict = u32_at(data, 5);
                    let mut reader =
                        lzma_rust2::LzmaReader::new_with_props(&data[9..], size as u64, data[4], dict, None)
                            .expect("an LZMA stream");
                    let mut got = Vec::new();
                    reader.read_to_end(&mut got).expect("the stream read");
                    got
                }
                m => panic!("{name}: method {m}"),
            };
            assert_eq!(&got, raw, "{name}");
            at += 46 + name_len;
        }
        assert_eq!(methods, [8, 0, 0, 14], "play.log deflated, the small files stored, the debug log LZMA");
    }
}

