//! The achievements on the game's page in the Steam library.
//!
//! Steam's window is a browser. Started with `-cef-enable-debugging` it opens the DevTools
//! protocol on this PC alone (127.0.0.1); over it `steam_page.js` is run in Steam's own script
//! context, which gives Steam's achievements card the ones kept here, for the game's shortcut
//! and no other game. Nothing of Steam's is changed on the disk, and it ends with Steam.
//!
//! While the port is open any program on this PC could steer the Steam window through it, so it
//! is only opened when the player starts Steam from here; a page in a browser cannot (it names
//! its origin, which Chromium refuses). [`PORT`] is not the 8080 other tools expect.
//!
//! After Cinder Deck (Doug-metria/cinder-deck, Apache-2.0: `lib/steam-inject.mjs`).

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use larp_achievements::{Achievement, Entry, LIST, Progress, Sessions, art};
use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, ResetEvent, SetEvent, WaitForSingleObject};

use crate::paths::wide;
use crate::steam::{self, Steam};

/// The port Steam is asked to open.
pub const PORT: u16 = 48_763;
const SCRIPT: &str = include_str!("steam_page.js");
/// How often the achievements' file is looked at, and how often the page is filled again all the
/// same (Steam's window was made anew, or dropped what it had).
const LOOK: Duration = Duration::from_secs(2);
const AGAIN: Duration = Duration::from_secs(60);
/// Steam takes this long to start at the most: it is asked at every look meanwhile, so that the
/// page is filled as soon as it can be.
const STARTS: Duration = Duration::from_secs(120);
/// The longest wait after that between two tries to reach a Steam that does not answer (opened
/// without the port, most likely): each waits twice as long as the one before, so that a game that
/// runs meanwhile is left alone.
const PATIENCE: Duration = Duration::from_secs(16);

/// How long to wait before the next try, `wait` after the last one and `up` since Steam is there.
fn next_wait(wait: Duration, up: Duration) -> Duration {
    if up < STARTS { LOOK } else { (wait * 2).min(PATIENCE) }
}

/// The page's words for the days played, in the languages the achievements have.
fn words(lang: &str) -> Value {
    let [activity, today, yesterday, run, runs] = match lang.get(..2).unwrap_or_default() {
        "pt" => ["Atividade", "Hoje", "Ontem", "Você jogou por {0}", "Você jogou por {0} em {1} sessões"],
        "es" => ["Actividad", "Hoy", "Ayer", "Jugaste {0}", "Jugaste {0} en {1} sesiones"],
        _ => ["Activity", "Today", "Yesterday", "You played for {0}", "You played for {0} in {1} sessions"],
    };
    json!({ "activity": activity, "today": today, "yesterday": yesterday, "run": run, "runs": runs })
}

/// Bytes as base64 writes them.
fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let n = three.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - three.len()));
        for i in 0..4 {
            out.push(if i <= three.len() { LETTERS[(n >> (18 - 6 * i)) as usize & 63].into() } else { '=' });
        }
    }
    out
}

/// The picture of an achievement as it stands, as an address of its own: in colour once earned,
/// a lock for a secret one before. Kept: the page is filled again every minute.
fn picture(a: &Achievement, e: Entry) -> String {
    /// Twice what Steam draws them at, for a screen of a high density.
    const SIDE: u32 = 128;
    static MADE: Mutex<BTreeMap<(u32, bool), String>> = Mutex::new(BTreeMap::new());
    let id = if a.secret && !e.earned { art::LOCK } else { a.id };
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.entry((id, e.earned))
        .or_insert_with(|| {
            let mut file = Vec::new();
            let pixels = art::picture(id, SIDE, e.earned).into_flattened();
            match image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 88).encode(&pixels, SIDE, SIDE, image::ExtendedColorType::Rgb8) {
                Ok(()) => format!("data:image/jpeg;base64,{}", base64(&file)),
                Err(_) => String::new(),
            }
        })
        .clone()
}

/// What the page shows: the shortcut's id, what is kept of the achievements, and when the game
/// was played.
fn payload(app: u32, progress: &Progress, sessions: &Sessions, lang: &str) -> Value {
    let rows: Vec<Value> = LIST
        .iter()
        .map(|a| {
            let e = progress.entries.get(&a.id).copied().unwrap_or_default();
            json!({
                "id": a.id, "name": a.name_in(lang), "about": a.about.of(lang), "secret": a.secret, "picture": picture(a, e),
                "earned": e.earned, "time": e.time, "percent": e.percent,
            })
        })
        .collect();
    // Dates are written in the words' language.
    let written = if matches!(lang.get(..2), Some("pt" | "es")) { lang } else { "en" };
    json!({ "app": app, "rows": rows, "sessions": sessions.list, "minutes": sessions.minutes(), "lang": written, "words": words(lang) })
}

/// The script with its data. The data is JSON, which a script takes as it is but for two line
/// separators older engines end a line at.
fn script(payload: &Value) -> String {
    let data = payload.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    SCRIPT.replacen("= __PAYLOAD__;", &format!("= {data};"), 1)
}

/// The turn to fill the game's page: one process of this PC has it at a time, and gives it up to a
/// newer one that asks. Without that, the one an older version left running went on showing that
/// version's names and pictures for as long as Steam ran.
pub struct Turn {
    held: HANDLE,
    asked: HANDLE,
}

impl Turn {
    /// None where another process has it: at once without `over`, else when it was asked for and
    /// not given up in that time.
    pub fn take(name: &str, over: Option<Duration>) -> Option<Turn> {
        let (held, asked) = (wide(&format!("Local\\{name}")), wide(&format!("Local\\{name}-asked")));
        let until = Instant::now() + over.unwrap_or_default();
        // SAFETY: terminated names; every handle made is closed, here or as the turn ends.
        unsafe {
            let asked = CreateEventW(std::ptr::null(), 0, 0, asked.as_ptr());
            if asked.is_null() {
                return None;
            }
            for tries in 0.. {
                let made = CreateMutexW(std::ptr::null(), 0, held.as_ptr());
                let first = GetLastError() != ERROR_ALREADY_EXISTS;
                if !made.is_null() && first {
                    // Asked for by this one, and the other had gone by itself.
                    ResetEvent(asked);
                    return Some(Turn { held: made, asked });
                }
                if !made.is_null() {
                    CloseHandle(made);
                }
                if Instant::now() >= until {
                    break;
                }
                if tries == 0 {
                    SetEvent(asked);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // Not to be found later by one that would leave with nobody to follow.
            if over.is_some() {
                ResetEvent(asked);
            }
            CloseHandle(asked);
        }
        None
    }

    /// Whether another process has asked for it; said once.
    pub fn over(&self) -> bool {
        // SAFETY: the handle is open for as long as this is.
        unsafe { WaitForSingleObject(self.asked, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: made in `take`, closed once.
        unsafe {
            CloseHandle(self.held);
            CloseHandle(self.asked);
        }
    }
}

/// Fills the game's page for as long as `on` says so: whenever the achievements or the launcher's
/// language change, and again whenever Steam is started anew. `file` is the achievements' file.
pub fn attend(exe: PathBuf, file: PathBuf, lang: impl Fn() -> &'static str, on: impl Fn() -> bool) {
    let played = file.with_file_name(larp_achievements::sessions::FILE);
    let changed = || std::fs::metadata(&file).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut link: Option<Link> = None;
    let mut shown: Option<((SystemTime, &str), Instant)> = None;
    let (mut wait, mut from, mut since) = (LOOK, Instant::now(), Instant::now());
    while on() {
        if !steam::running() {
            (link, shown) = (None, None);
            (wait, from, since) = (LOOK, Instant::now(), Instant::now());
        } else if Instant::now() >= from {
            let now = (changed(), lang());
            if shown.is_none_or(|(at, when)| at != now || when.elapsed() >= AGAIN) {
                let filled = Steam::find().and_then(|s| s.shortcut(&exe)).context("no shortcut").and_then(|app| {
                    let open = match link.take() {
                        Some(open) => open,
                        None => Link::open(PORT)?,
                    };
                    fill(link.insert(open), &payload(app, &Progress::load(&file), &Sessions::load(&played), now.1))
                });
                match filled {
                    Ok(_) => {
                        shown = Some((now, Instant::now()));
                        wait = LOOK;
                    }
                    // Steam is not open to this, still starting, or its window was made anew.
                    Err(_) => {
                        (link, shown) = (None, None);
                        wait = next_wait(wait, since.elapsed());
                        from = Instant::now() + wait;
                    }
                }
            }
        }
        std::thread::sleep(LOOK);
    }
}

/// Whether Steam is open to the launcher now.
pub fn open() -> bool {
    steam::running() && target(PORT).is_ok()
}

/// Runs the script; what it says it did.
fn fill(link: &mut Link, payload: &Value) -> Result<Value> {
    let said = link.evaluate(&script(payload))?;
    let report: Value = serde_json::from_str(said.as_str().context("the script said nothing")?)?;
    if let Some(e) = report.get("error").and_then(Value::as_str) {
        bail!("{e}");
    }
    ensure!(report["data"] == true, "Steam's window is not ready");
    Ok(report)
}

// ---- the DevTools protocol, as much of it as this takes ----

fn connect(port: u16) -> Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(400))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

/// The path of the socket of Steam's script context; an error where the port is not Steam's.
fn target(port: u16) -> Result<String> {
    let mut stream = connect(port)?;
    write!(stream, "GET /json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
    let (head, mut body) = head(&mut stream)?;
    ensure!(head.starts_with("HTTP/1.1 200"), "no list of windows");
    let length = head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))?.1.trim().parse::<usize>().ok());
    let length = length.context("no length")?.min(4 << 20);
    while body.len() < length {
        let mut part = [0u8; 8192];
        let n = stream.read(&mut part)?;
        ensure!(n > 0, "cut short");
        body.extend(&part[..n]);
    }
    let windows: Value = serde_json::from_slice(&body[..length])?;
    let text = |w: &Value, key: &str| w[key].as_str().unwrap_or_default().to_owned();
    let context = windows.as_array().into_iter().flatten().find(|w| text(w, "title") == "SharedJSContext" && text(w, "url").starts_with("https://steamloopback.host/"));
    let address = text(context.context("not Steam, or not ready")?, "webSocketDebuggerUrl");
    // ws://127.0.0.1:<port>/devtools/page/<id>: always this PC's, whatever name it gives.
    let path = address.strip_prefix("ws://").and_then(|r| r.find('/').map(|at| r[at..].to_owned())).context("no socket")?;
    ensure!(path.bytes().all(|b| b.is_ascii_graphic()), "no socket");
    Ok(path)
}

/// An answer's head, and what came after it.
fn head(stream: &mut TcpStream) -> Result<(String, Vec<u8>)> {
    let mut bytes = Vec::new();
    loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = bytes.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&bytes).into_owned(), rest));
        }
        ensure!(bytes.len() < 64 << 10, "no answer's head");
        let mut part = [0u8; 4096];
        let n = stream.read(&mut part)?;
        ensure!(n > 0, "closed");
        bytes.extend(&part[..n]);
    }
}

/// A WebSocket to Steam's script context.
struct Link {
    stream: TcpStream,
    /// Bytes read and not taken yet.
    kept: Vec<u8>,
    next: u64,
}

impl Link {
    fn open(port: u16) -> Result<Link> {
        let path = target(port)?;
        let mut stream = connect(port)?;
        // The key only tells a WebSocket's answer from another's: a fixed one does.
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: THVtZUdYLUxhdW5jaGVyIQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )?;
        let (head, kept) = head(&mut stream)?;
        ensure!(head.starts_with("HTTP/1.1 101"), "refused: {}", head.lines().next().unwrap_or_default());
        Ok(Link { stream, kept, next: 1 })
    }

    /// The value of `script`, run there.
    fn evaluate(&mut self, script: &str) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        let ask = json!({ "id": id, "method": "Runtime.evaluate", "params": { "expression": script, "returnByValue": true, "awaitPromise": true } });
        self.send(0x1, ask.to_string().as_bytes())?;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            ensure!(Instant::now() < until, "no answer");
            let answer: Value = serde_json::from_slice(&self.message()?)?;
            if answer["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(e) = answer["result"].get("exceptionDetails") {
                bail!("the script failed: {}", e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("?"));
            }
            ensure!(answer.get("error").is_none(), "refused: {}", answer["error"]["message"]);
            return Ok(answer["result"]["result"]["value"].clone());
        }
    }

    /// One frame, masked as a client's must be.
    fn send(&mut self, kind: u8, data: &[u8]) -> Result<()> {
        let mut frame = vec![0x80 | kind];
        match data.len() {
            n @ 0..=125 => frame.push(0x80 | n as u8),
            n @ 126..=0xFFFF => {
                frame.push(0x80 | 126);
                frame.extend((n as u16).to_be_bytes());
            }
            n => {
                frame.push(0x80 | 127);
                frame.extend((n as u64).to_be_bytes());
            }
        }
        // The mask keeps proxies from reading a frame as something else; there is none here.
        let mask = [0x5A, 0xC3, 0x17, 0x9E];
        frame.extend(mask);
        frame.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame)?;
        Ok(())
    }

    /// The next whole text message.
    fn message(&mut self) -> Result<Vec<u8>> {
        let mut message = Vec::new();
        loop {
            let start = self.take(2)?;
            let (last, kind) = (start[0] & 0x80 != 0, start[0] & 0x0F);
            ensure!(start[1] & 0x80 == 0, "a masked frame from a server");
            let len = match start[1] & 0x7F {
                126 => u64::from(u16::from_be_bytes(self.take(2)?.try_into().unwrap_or_default())),
                127 => u64::from_be_bytes(self.take(8)?.try_into().unwrap_or_default()),
                n => u64::from(n),
            };
            ensure!(len <= 16 << 20 && message.len() <= 16 << 20, "too long a message");
            let data = self.take(len as usize)?;
            match kind {
                0x0..=0x2 => {
                    message.extend(data);
                    if last {
                        return Ok(message);
                    }
                }
                0x8 => bail!("closed"),
                0x9 => self.send(0xA, &data)?,
                _ => {}
            }
        }
    }

    fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.kept.len() < n {
            let mut part = [0u8; 16384];
            match self.stream.read(&mut part) {
                Ok(0) => bail!("closed"),
                Ok(got) => self.kept.extend(&part[..got]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        let rest = self.kept.split_off(n);
        Ok(std::mem::replace(&mut self.kept, rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_achievements::Update;

    #[test]
    fn a_starting_steam_is_asked_at_every_look_and_a_silent_one_less_and_less() {
        assert_eq!(next_wait(LOOK, Duration::from_secs(40)), LOOK);
        let mut wait = LOOK;
        let waits: Vec<u64> = (0..5).map(|_| { wait = next_wait(wait, STARTS); wait.as_secs() }).collect();
        assert_eq!(waits, [4, 8, 16, 16, 16]);
    }

    #[test]
    fn the_page_is_one_s_at_a_time_and_goes_to_the_newer_that_asks() {
        let name = format!("LumeGX-test-{}", std::process::id());
        let soon = Some(Duration::from_secs(20));
        let first = Turn::take(&name, None).expect("nobody has it");
        assert!(Turn::take(&name, None).is_none() && !first.over(), "left to it, unasked");
        // One that does not give it up: the newer goes, and what it asked is not left behind.
        assert!(Turn::take(&name, Some(Duration::from_millis(150))).is_none());
        assert!(!first.over());
        drop(first);
        let (name, name_too) = (name.clone(), name);
        let (up, there) = std::sync::mpsc::channel();
        let older = std::thread::spawn(move || {
            let turn = Turn::take(&name_too, None).unwrap();
            up.send(()).unwrap();
            let from = Instant::now();
            while !turn.over() {
                assert!(from.elapsed() < Duration::from_secs(20), "never asked");
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        there.recv().unwrap();
        let newer = Turn::take(&name, soon).expect("given up to it");
        older.join().unwrap();
        assert!(!newer.over(), "its own asking is not taken for another's");
        drop(newer);
        assert!(!Turn::take(&name, soon).expect("free").over());
    }

    #[test]
    fn the_script_takes_the_data_as_it_is() {
        let mut p = Progress::default();
        p.take(Update { id: 1, percent: 100 }, 1_700_000_000);
        p.take(Update { id: 14, percent: 30 }, 1);
        let data = payload(0x9000_0001, &p, &Sessions { before: 600, list: vec![(0, 6000)] }, "pt-BR");
        assert_eq!((data["minutes"].clone(), data["lang"].clone(), data["sessions"][0].clone()), (json!(110), json!("pt-BR"), json!([0, 6000])));
        assert_eq!(payload(1, &p, &Sessions::default(), "de")["lang"], "en", "no German words: no German dates");
        assert_eq!(data["rows"][1]["name"], "Vivendo no paraíso");
        assert_eq!(data["rows"].as_array().unwrap().len(), LIST.len());
        let row = |id: u64| data["rows"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone();
        assert_eq!((row(1)["earned"].clone(), row(1)["time"].clone()), (json!(true), json!(1_700_000_000)));
        assert_eq!(row(14)["percent"], 30);
        // In colour, in grey, and a lock for each secret one: all pictures, none big.
        let picture = |id: u64| row(id)["picture"].as_str().unwrap().to_owned();
        assert!(picture(1) != picture(2) && picture(2) == picture(3) && picture(14) != picture(2));
        assert!(LIST.iter().all(|a| picture(a.id.into()).starts_with("data:image/jpeg;base64,/9j/")));
        let s = script(&data);
        assert!(s.len() < 700_000, "{} bytes", s.len());
        assert!(!s.contains("= __PAYLOAD__;") && s.contains("\"app\":2415919105"));
    }

    #[test]
    fn bytes_are_written_as_base64_does() {
        assert_eq!(["", "f", "fo", "foo", "foob"].map(|s| base64(s.as_bytes())), ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
        assert_eq!(base64(&[0xFB, 0xFF, 0xBF]), "+/+/");
    }

    /// A server that answers as Steam's does, frame by frame.
    #[test]
    fn a_script_is_run_and_its_answer_read() {
        use std::net::TcpListener;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            head(&mut s).unwrap();
            let list = json!([
                { "title": "SharedJSContext", "url": "https://evil.example/", "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/no") },
                { "title": "SharedJSContext", "url": "https://steamloopback.host/index.html", "webSocketDebuggerUrl": format!("ws://localhost:{port}/devtools/page/A") },
            ])
            .to_string();
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length:{}\r\n\r\n{list}", list.len()).unwrap();
            let (mut s, _) = listener.accept().unwrap();
            let (asked, _) = head(&mut s).unwrap();
            assert!(asked.starts_with("GET /devtools/page/A HTTP/1.1") && !asked.contains("Origin"));
            s.write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n").unwrap();
            // Its request: a masked frame of a two byte length.
            let mut start = [0u8; 8];
            s.read_exact(&mut start).unwrap();
            assert_eq!((start[0], start[1]), (0x81, 0x80 | 126));
            let mut data = vec![0u8; usize::from(u16::from_be_bytes([start[2], start[3]]))];
            s.read_exact(&mut data).unwrap();
            let data: Vec<u8> = data.iter().enumerate().map(|(i, b)| b ^ start[4 + i % 4]).collect();
            let ask: Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(ask["method"], "Runtime.evaluate");
            // A ping, an event of its own, then the answer in two parts.
            s.write_all(&[0x89, 2, 1, 2]).unwrap();
            let event = br#"{"method":"x"}"#;
            s.write_all(&[&[0x81, event.len() as u8][..], event].concat()).unwrap();
            let answer = json!({ "id": ask["id"], "result": { "result": { "value": "é".repeat(100) } } }).to_string().into_bytes();
            let (a, b) = answer.split_at(120);
            s.write_all(&[&[0x01, a.len() as u8][..], a].concat()).unwrap();
            s.write_all(&[&[0x80, 126][..], &(b.len() as u16).to_be_bytes(), b].concat()).unwrap();
            let mut pong = [0u8; 8];
            s.read_exact(&mut pong).unwrap();
            assert_eq!((pong[0], pong[1]), (0x8A, 0x82));
        });
        let mut link = Link::open(port).unwrap();
        assert_eq!(link.evaluate(&"x".repeat(300)).unwrap(), json!("é".repeat(100)));
        server.join().unwrap();
        assert!(target(port).is_err(), "nobody there any more");
    }

    /// Against a real browser's port with the page of `steam_page_test.html` open:
    /// `LUMEGX_CDP_PORT=9333 cargo test ... -- --ignored`.
    #[test]
    #[ignore = "needs a browser"]
    fn a_real_browser_runs_the_script() {
        let port: u16 = std::env::var("LUMEGX_CDP_PORT").expect("LUMEGX_CDP_PORT").parse().unwrap();
        let mut link = Link::open(port).unwrap();
        let mut p = Progress::default();
        for id in 1..=9 {
            p.take(Update { id, percent: 100 }, 1_797_000_000 + u64::from(id));
        }
        p.take(Update { id: 14, percent: 30 }, 1);
        // Two runs today, one yesterday and one eight days ago, by this PC's clock.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        let s = Sessions { before: 0, list: vec![(now - 8 * 86400, now - 8 * 86400 + 1920), (now - 86400, now - 86400 + 7200), (now - 200, now - 130), (now - 120, now)] };
        let report = fill(&mut link, &payload(0x9000_0001, &p, &s, "pt-BR")).unwrap();
        println!("{report}");
        assert_eq!((report["data"].clone(), report["page"].clone(), report["sections"].clone()), (json!(true), json!(true), json!(true)));
        // Again with one more: only the data changes.
        p.take(Update { id: 10, percent: 100 }, 1_797_000_100);
        fill(&mut link, &payload(0x9000_0001, &p, &s, "pt-BR")).unwrap();
        let seen = link.evaluate("window.lumegxTest()").unwrap();
        println!("{seen}");
        assert_eq!(seen, json!("ok"));
        // The same data again is not put again: the page would be drawn anew for nothing.
        let puts = link.evaluate("window.lumegxPuts()").unwrap();
        fill(&mut link, &payload(0x9000_0001, &p, &s, "pt-BR")).unwrap();
        assert_eq!(link.evaluate("window.lumegxPuts()").unwrap(), puts);
        // A launcher that knows of no runs takes over: the days of the other go.
        let boxes = "document.querySelectorAll('[data-lumegx]').length";
        assert_eq!(link.evaluate(boxes).unwrap(), 1);
        fill(&mut link, &payload(0x9000_0001, &p, &Sessions::default(), "pt-BR")).unwrap();
        assert_eq!(link.evaluate(boxes).unwrap(), 0);
    }
}
