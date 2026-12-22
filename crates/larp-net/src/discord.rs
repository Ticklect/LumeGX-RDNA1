//! Discord Rich Presence: what the player's Discord profile shows while the launcher is open
//! ([`Card::launcher`]) and while the game runs ([`Card::game`]). A [`Presence`] keeps it there
//! by itself, over a Discord that opens late, closes or updates itself.
//!
//! Said to the Discord app on this PC through its own named pipe, `\\.\pipe\discord-ipc-0` to
//! `-9`: a frame is an opcode and a length (both little-endian `u32`) and that many bytes of
//! JSON. We open no network connection and read nothing of the account. Discord takes the
//! presence away when the pipe closes, so it ends with the process however the process ends.

use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// LumeGX's own application on Discord: whose presence the launcher's is.
const OURS: &str = "1529570866201886952";
/// Discord's own entry for the game: whose presence the game's is. Discord then takes the
/// process that says it for that game, and its panel shows the game's icon once the player has
/// added the process to their games ([`WINDOW`]).
const GAMES: &str = "1445160676522856458";
/// The icon of Discord's own entry for the game, and LumeGX's. Both are served by Discord: no
/// picture of the game is kept in this repository.
const GAME_ICON: &str = "https://cdn.discordapp.com/app-icons/1445160676522856458/251322eb2a778edc62ecce8d791e3701.png?size=512";
const OUR_ICON: &str = "https://cdn.discordapp.com/app-icons/1529570866201886952/9039a46b467941c454e035da0716c1c4.png?size=256";

/// How often a presence looks at its pipe.
const LOOK: Duration = Duration::from_millis(250);

/// How long a presence waits.
struct Pace {
    /// Between two looks for a Discord that is not running, or that closed. A look that finds
    /// none costs some microseconds.
    retry: Duration,
    /// The same for a Discord that answered and did not take the card: it does so at every try.
    refused: Duration,
}

const PACE: Pace = Pace { retry: Duration::from_secs(5), refused: Duration::from_secs(60) };

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

/// No answer of Discord's comes near this; a longer one is not Discord speaking.
const LONGEST: u32 = 1 << 20;

/// What the game's window is called for Discord, which names a program the player adds by its
/// window. It ends in a character that shows nothing (U+200B): of a program with exactly the
/// game's name Discord takes the entry ([`GAMES`]) as said, and gives the program neither its id
/// nor its icon.
pub const WINDOW: &str = "Grand Theft Auto VI\u{200b}";

/// What the profile shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    application: &'static str,
    name: &'static str,
    /// The line under the name; an empty one is not shown.
    details: String,
    icon: &'static str,
    /// Since when, in Unix seconds: the time played.
    since: Option<u64>,
}

impl Card {
    /// The game: its name, its icon and the time played, `since` then (Unix seconds).
    pub fn game(since: u64) -> Card {
        Card { application: GAMES, name: "Grand Theft Auto VI", details: String::new(), icon: GAME_ICON, since: Some(since) }
    }

    /// LumeGX, with `details` ("In the launcher", in the launcher's language).
    pub fn launcher(details: &str) -> Card {
        Card { application: OURS, name: "LumeGX", details: details.to_owned(), icon: OUR_ICON, since: None }
    }

    /// The command that shows it, for the process `pid`.
    fn command(&self, pid: u32) -> String {
        let (name, icon) = (quoted(self.name), quoted(self.icon));
        let details = if self.details.is_empty() { String::new() } else { format!(r#""details":{},"#, quoted(&self.details)) };
        let since = self.since.map_or(String::new(), |s| format!(r#""timestamps":{{"start":{s}}},"#));
        format!(
            r#"{{"cmd":"SET_ACTIVITY","nonce":"1","args":{{"pid":{pid},"activity":{{"name":{name},"type":0,{details}{since}"assets":{{"large_image":{icon},"large_text":{name}}}}}}}}}"#
        )
    }
}

/// Now, in Unix seconds.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `text` as a JSON string.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A presence that comes and goes while the process runs. Its thread starts with the
/// first card asked for, and ends when this is dropped.
#[derive(Default)]
pub struct Presence {
    wanted: Option<Card>,
    thread: Option<Sender<Option<Card>>>,
    say: Option<fn(&str)>,
}

impl Presence {
    /// One whose `say` is told when the profile shows a card, and why a connection ended (each
    /// reason once).
    pub fn saying(say: fn(&str)) -> Presence {
        Presence { say: Some(say), ..Presence::default() }
    }

    /// Shows `card`, or nothing. Asking again for what is already asked for does nothing.
    pub fn want(&mut self, card: Option<Card>) {
        if card == self.wanted {
            return;
        }
        self.wanted.clone_from(&card);
        let say = self.say.unwrap_or(|_| {});
        let thread = self.thread.get_or_insert_with(|| {
            let (tx, rx) = channel();
            // Not started: there is no presence, and nothing else is lost.
            let _ = std::thread::Builder::new().name("discord".to_owned()).stack_size(256 << 10).spawn(move || follow(&rx, open, &PACE, say));
            tx
        });
        let _ = thread.send(card);
    }
}

/// [`Presence`]'s thread: shows the last card `asked` for on what `open` finds, until the asker
/// is gone.
fn follow<P: Pipe>(asked: &Receiver<Option<Card>>, mut open: impl FnMut() -> Option<P>, pace: &Pace, mut say: impl FnMut(&str)) {
    let Ok(mut wanted) = asked.recv() else { return };
    let mut said = String::new();
    loop {
        let Some(card) = &wanted else {
            match asked.recv() {
                Ok(next) => wanted = next,
                Err(_) => return,
            }
            continue;
        };
        let mut wait = pace.retry;
        if let Some(mut pipe) = open() {
            let (mut shown, mut next) = (false, None);
            let end = session(&mut pipe, std::process::id(), card, |pipe| loop {
                if pipe.waiting()? > 0 {
                    return Ok(true);
                }
                match asked.recv_timeout(LOOK) {
                    Ok(card) => {
                        next = Some(card);
                        return Ok(false);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Ok(false),
                }
            }, || {
                shown = true;
                say("the player's profile shows it");
            });
            match (end, next) {
                // Something else is asked for: at once.
                (Ok(()), Some(next)) => {
                    wanted = next;
                    continue;
                }
                (Ok(()), None) => return,
                (Err(error), _) => {
                    // Its own answer, and not a Discord that is only starting or closing.
                    if !shown && error.kind() == io::ErrorKind::Other {
                        wait = pace.refused;
                    }
                    let error = error.to_string();
                    if error != said {
                        say(&format!("the presence ended: {error}"));
                        said = error;
                    }
                }
            }
        }
        // No Discord, or it closed: the same card again in a while.
        match asked.recv_timeout(wait) {
            Ok(next) => wanted = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Discord's end of a connection.
trait Pipe: Read + Write {
    /// The bytes that wait to be read.
    fn waiting(&mut self) -> io::Result<u32>;
}

impl Pipe for File {
    fn waiting(&mut self) -> io::Result<u32> {
        waiting(self)
    }
}

/// The bytes waiting in the pipe.
fn waiting(pipe: &File) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut bytes = 0;
    // SAFETY: our open pipe, and a count of our own; nothing is read out of it.
    let ok = unsafe { PeekNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut bytes, std::ptr::null_mut()) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(bytes) }
}

/// The first of Discord's pipes that opens (one for each Discord running: stable, PTB, Canary).
fn open() -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// The pipe's server may see who we are, not act as us.
    const SECURITY_IDENTIFICATION: u32 = 1 << 16;
    (0..10).find_map(|n| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(format!(r"\\.\pipe\discord-ipc-{n}"))
            .ok()
    })
}

/// One connection: the handshake, the card, then Discord's pings, while `more` says that a frame
/// waits. Discord closing is an error. `shown` is told when Discord has taken the card.
fn session<P: Read + Write>(
    pipe: &mut P,
    pid: u32,
    card: &Card,
    mut more: impl FnMut(&mut P) -> io::Result<bool>,
    mut shown: impl FnMut(),
) -> io::Result<()> {
    send(pipe, HANDSHAKE, format!(r#"{{"v":1,"client_id":"{}"}}"#, card.application).as_bytes())?;
    let mut ready = false;
    while more(pipe)? {
        let (op, body) = receive(pipe)?;
        match op {
            // The first frame is Discord's READY. It names the account: not kept, not logged.
            FRAME if !ready => {
                send(pipe, FRAME, card.command(pid).as_bytes())?;
                ready = true;
            }
            FRAME if refused(&body) => {
                return Err(io::Error::other(format!("refused: {}", String::from_utf8_lossy(&body))));
            }
            // The card is the only command we send: this is its answer.
            FRAME => shown(),
            PING => send(pipe, PONG, &body)?,
            CLOSE => return Err(io::Error::other(format!("closed: {}", String::from_utf8_lossy(&body)))),
            _ => {}
        }
    }
    Ok(())
}

/// Discord's answer to a command it did not take.
fn refused(body: &[u8]) -> bool {
    let error = br#""evt":"ERROR""#;
    body.windows(error.len()).any(|w| w == error)
}

/// One frame, in one write: Discord takes a header alone as a frame cut short.
fn send(pipe: &mut impl Write, op: u32, body: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&op.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    pipe.write_all(&frame)
}

fn receive(pipe: &mut impl Read) -> io::Result<(u32, Vec<u8>)> {
    let mut word = [0; 4];
    pipe.read_exact(&mut word)?;
    let op = u32::from_le_bytes(word);
    pipe.read_exact(&mut word)?;
    let len = u32::from_le_bytes(word);
    if len > LONGEST {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a frame of {len} bytes")));
    }
    let mut body = vec![0; len as usize];
    pipe.read_exact(&mut body)?;
    Ok((op, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// What Discord says, all at once, and what it was told.
    struct Discord {
        says: io::Cursor<Vec<u8>>,
        told: Vec<u8>,
    }

    impl Discord {
        fn saying(frames: &[(u32, &str)]) -> Discord {
            let mut says = Vec::new();
            for (op, body) in frames {
                send(&mut says, *op, body.as_bytes()).unwrap();
            }
            Discord { says: io::Cursor::new(says), told: Vec::new() }
        }

        fn told(&self) -> Vec<(u32, String)> {
            let mut from = io::Cursor::new(&self.told);
            std::iter::from_fn(|| receive(&mut from).ok())
                .map(|(op, body)| (op, String::from_utf8(body).unwrap()))
                .collect()
        }
    }

    impl Read for Discord {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            self.says.read(to)
        }
    }

    impl Write for Discord {
        fn write(&mut self, from: &[u8]) -> io::Result<usize> {
            self.told.write(from)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const READY: (u32, &str) = (FRAME, r#"{"cmd":"DISPATCH","evt":"READY","data":{"user":{"username":"someone"}}}"#);
    const TAKEN: (u32, &str) = (FRAME, r#"{"cmd":"SET_ACTIVITY","evt":null}"#);

    fn game() -> Card {
        Card::game(1_797_843_109)
    }

    #[test]
    fn the_card_follows_ready_and_pings_are_answered() {
        let mut discord = Discord::saying(&[READY, TAKEN, (PING, r#"{"n":7}"#)]);
        let (card, mut shown) = (game(), 0);
        let end = session(&mut discord, 42, &card, |_| Ok(true), || shown += 1).unwrap_err();
        assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof, "Discord went away: {end}");
        assert_eq!(shown, 1, "told once, by the card's answer and not by READY");
        let told = discord.told();
        assert_eq!(told.len(), 3, "{told:?}");
        assert_eq!(told[0], (HANDSHAKE, r#"{"v":1,"client_id":"1445160676522856458"}"#.to_owned()), "the game's own entry");
        assert_eq!(told[1], (FRAME, card.command(42)));
        assert_eq!(told[2], (PONG, r#"{"n":7}"#.to_owned()));
    }

    #[test]
    fn a_session_ends_well_when_no_more_is_wanted() {
        let mut discord = Discord::saying(&[READY, TAKEN]);
        let mut reads = 0;
        session(&mut discord, 1, &Card::launcher("In the launcher"), |_| { reads += 1; Ok(reads < 3) }, || {}).unwrap();
        let told = discord.told();
        assert_eq!(told.len(), 2);
        assert_eq!(told[0].1, r#"{"v":1,"client_id":"1529570866201886952"}"#, "LumeGX's own application");
    }

    #[test]
    fn a_refusal_ends_the_session_and_the_account_is_never_in_its_text() {
        for (frames, why) in [
            (vec![(CLOSE, r#"{"code":4000,"message":"Invalid Client ID"}"#)], "Invalid Client ID"),
            (vec![READY, (FRAME, r#"{"cmd":"SET_ACTIVITY","data":{"code":4000},"evt":"ERROR"}"#)], "refused"),
        ] {
            let end = session(&mut Discord::saying(&frames), 1, &game(), |_| Ok(true), || panic!("not shown")).unwrap_err().to_string();
            assert!(end.contains(why), "{end}");
            assert!(!end.contains("someone"), "{end}");
        }
    }

    /// A Discord that answers each frame as the real one does, and may be closed.
    #[derive(Clone, Default)]
    struct Live(std::sync::Arc<std::sync::Mutex<LiveState>>);

    #[derive(Default)]
    struct LiveState {
        running: bool,
        /// Not one more card is taken.
        refuses: bool,
        connections: usize,
        says: std::collections::VecDeque<u8>,
        /// What the profile shows, each card once it is taken.
        shown: Vec<String>,
    }

    impl Live {
        fn set(&self, change: impl FnOnce(&mut LiveState)) {
            change(&mut self.0.lock().unwrap());
        }

        fn open(&self) -> Option<Live> {
            let mut state = self.0.lock().unwrap();
            state.connections += usize::from(state.running);
            state.says.clear();
            state.running.then(|| self.clone())
        }

        /// Waits for `done`, and fails after a while.
        fn until(&self, what: &str, done: impl Fn(&LiveState) -> bool) {
            let start = Instant::now();
            while !done(&self.0.lock().unwrap()) {
                assert!(start.elapsed() < Duration::from_secs(10), "{what}: {:?}", self.0.lock().unwrap().shown);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    impl Read for Live {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            self.0.lock().unwrap().says.read(to)
        }
    }

    impl Write for Live {
        fn write(&mut self, from: &[u8]) -> io::Result<usize> {
            let mut state = self.0.lock().unwrap();
            let (op, body) = receive(&mut io::Cursor::new(from))?;
            let body = String::from_utf8(body).unwrap();
            let answer = match op {
                HANDSHAKE => READY,
                FRAME if state.refuses => (FRAME, r#"{"cmd":"SET_ACTIVITY","evt":"ERROR"}"#),
                _ => {
                    state.shown.push(body);
                    TAKEN
                }
            };
            send(&mut state.says, answer.0, answer.1.as_bytes())?;
            Ok(from.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Pipe for Live {
        fn waiting(&mut self) -> io::Result<u32> {
            let state = self.0.lock().unwrap();
            if state.running { Ok(state.says.len() as u32) } else { Err(io::ErrorKind::BrokenPipe.into()) }
        }
    }

    /// The follower over a Discord that opens late, closes and comes back: the last card asked
    /// for is always the one shown, with nothing done by the player.
    #[test]
    fn the_last_card_is_kept_over_discords_that_come_and_go() {
        let (discord, (tx, rx)) = (Live::default(), channel());
        let of = discord.clone();
        let pace = Pace { retry: Duration::from_millis(40), refused: Duration::from_millis(40) };
        let thread = std::thread::spawn(move || {
            let mut said = Vec::new();
            follow(&rx, || of.open(), &pace, |what| said.push(what.to_owned()));
            said
        });
        let holds = |s: &LiveState, n: usize, card: &Card| s.connections == n && s.shown.len() == n && s.shown[n - 1] == card.command(std::process::id());
        // Asked for before Discord runs.
        tx.send(Some(game())).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        discord.set(|s| s.running = true);
        discord.until("a Discord opened late", |s| holds(s, 1, &game()));
        // Discord updates itself.
        discord.set(|s| s.running = false);
        std::thread::sleep(Duration::from_millis(400));
        discord.set(|s| s.running = true);
        discord.until("a Discord opened again", |s| holds(s, 2, &game()));
        // Another card takes its place; none ends it.
        tx.send(Some(Card::launcher("In the launcher"))).unwrap();
        discord.until("the launcher's", |s| holds(s, 3, &Card::launcher("In the launcher")));
        tx.send(None).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        discord.until("none", |s| s.shown.len() == 3 && s.connections == 3);
        drop(tx);
        let said = thread.join().unwrap();
        assert_eq!(said.iter().filter(|s| s.contains("ended")).count(), 1, "{said:?}");
    }

    #[test]
    fn a_reason_is_said_once_for_a_discord_that_always_refuses() {
        let (discord, (tx, rx)) = (Live::default(), channel());
        discord.set(|s| (s.running, s.refuses) = (true, true));
        let of = discord.clone();
        let pace = Pace { retry: Duration::from_secs(60), refused: Duration::from_millis(10) };
        let thread = std::thread::spawn(move || {
            let mut said = 0;
            follow(&rx, || of.open(), &pace, |_| said += 1);
            said
        });
        tx.send(Some(game())).unwrap();
        discord.until("tries", |s| s.connections >= 3);
        drop(tx);
        assert_eq!(thread.join().unwrap(), 1);
    }

    #[test]
    fn a_frame_too_long_to_be_discords_is_not_read() {
        let mut from = io::Cursor::new([1, 0, 0, 0, 0, 0, 0, 0x80]);
        assert_eq!(receive(&mut from).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn the_command_is_whole_json() {
        let playing = game().command(4242);
        assert!(playing.contains(r#""pid":4242,"#) && playing.contains(r#""timestamps":{"start":1797843109},"#), "{playing}");
        assert!(playing.contains(r#""name":"Grand Theft Auto VI""#) && playing.contains(GAME_ICON), "{playing}");
        assert!(!playing.contains("details"), "the game and its icon, nothing else: {playing}");
        let launcher = Card::launcher("No \"launcher\"").command(1);
        assert!(launcher.contains(r#""name":"LumeGX""#) && launcher.contains(r#""details":"No \"launcher\"""#), "{launcher}");
        assert!(!launcher.contains("timestamps"), "{launcher}");
        for text in [&playing, &launcher] {
            let count = |c: char| text.matches(c).count();
            assert_eq!(count('{'), count('}'), "{text}");
            assert_eq!(count('"') % 2, 0, "{text}");
            assert!(!text.contains(",}") && !text.contains(",,"), "{text}");
        }
        assert_eq!(quoted("a\"b\\c\nd"), r#""a\"b\\c\u000ad""#);
    }

    #[test]
    fn the_window_reads_as_the_game_and_is_not_exactly_its_name() {
        let name = game().name;
        assert_ne!(WINDOW.trim().to_lowercase(), name.to_lowercase(), "as Discord compares them");
        assert_eq!(WINDOW.trim_end_matches('\u{200b}'), name);
    }

    /// The Discord running on this PC takes both cards as they are written here. They show on the
    /// profile for some seconds: `cargo test -p larp-net discord -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the Discord app, and shows on its profile"]
    fn this_pcs_discord_takes_it() {
        for card in [Card::launcher("No launcher"), Card::game(now())] {
            let mut pipe = open().expect("no Discord running");
            let (mut shown, mut looks) = (0, 0);
            session(&mut pipe, std::process::id(), &card, |pipe| loop {
                if pipe.waiting()? > 0 {
                    return Ok(true);
                }
                looks += 1;
                if looks > 24 {
                    return Ok(false);
                }
                std::thread::sleep(LOOK);
            }, || shown += 1).unwrap();
            assert_eq!(shown, 1, "{card:?}");
        }
    }
}
