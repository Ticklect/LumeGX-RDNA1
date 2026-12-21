#![allow(dead_code)]
//! LumeGX launcher audio: the intro sound, then the menu songs.
//!
//! Cargo.toml:
//!   rodio = { version = "0.23", default-features = false, features = ["playback", "vorbis"] }
//! (Linux builds also need the ALSA dev package, e.g. libasound2-dev.)
//!
//! Timing, from the first frame of the splash:
//!   0.00 s  intro starts (sun opens at 0.85 s, launcher fades in 2.34 to 2.87 s)
//!   2.34 s  song 1 "Daybreak" hits bar 1 (kick + hook) as the launcher appears
//!   after that, the playlist moves on to a random song, overlapping the end of one
//!   with the start of the next by that song's `overlap` so there is never a gap.
//! Everything is scheduled on the audio clock, so it does not depend on egui repaints.
//! Songs are streamed from the embedded OGG files, not decoded into memory up front.

use std::io::Cursor;
use std::time::{Duration, Instant};

use rodio::{ChannelCount, Sample, SampleRate, Source};

/// Pick the intro: A sunrise (song 1 is written to follow it), B synthwave hit, C minimal chime.
static INTRO_OGG: &[u8] = include_bytes!("../assets/sound/lumegx_intro_A_sunrise.ogg");

/// One menu song. `frames` is its exact length at 48 kHz; the OGG decoder can add a few ms
/// of silence at the end, so playback stops at `frames`. `overlap` is how much of the song's
/// ending (its ring-out) plays under the start of the next song.
pub struct Track {
    pub name: &'static str,
    pub ogg: &'static [u8],
    pub frames: usize,
    pub overlap: Duration,
}

/// The first entry always plays first, right after the intro. Add more songs here;
/// after the first, the playlist picks at random and never plays the same song twice in a row.
pub static TRACKS: &[Track] = &[
    Track { name: "Daybreak", ogg: include_bytes!("../assets/sound/lumegx_song1_daybreak.ogg"), frames: 9_212_307, overlap: Duration::from_secs(3) },
    Track { name: "Horizon Line", ogg: include_bytes!("../assets/sound/lumegx_song2_horizon_line.ogg"), frames: 8_722_909, overlap: Duration::from_secs(3) },
    Track { name: "Afterglow", ogg: include_bytes!("../assets/sound/lumegx_song3_afterglow.ogg"), frames: 8_696_170, overlap: Duration::from_secs(3) },
    Track { name: "Night Drive", ogg: include_bytes!("../assets/sound/lumegx_song4_night_drive.ogg"), frames: 8_147_796, overlap: Duration::from_secs(3) },
    // A calmer song, if you want it in the rotation:
    // Track { name: "Sunrise", ogg: include_bytes!("../assets/sound/lumegx_song1_sunrise.ogg"), frames: 14_368_000, overlap: Duration::from_secs(6) },
];

/// Song 1 starts with its hook on bar 1, timed to the launcher appearing.
const SONG_DELAY: Duration = Duration::from_millis(2340);
const SONG_FADE_IN: Duration = Duration::from_millis(10); // just enough to rule out a click

// ---------------------------------------------------------------- playlist source

struct Voice {
    dec: rodio::Decoder<Cursor<&'static [u8]>>,
    left: usize,    // samples (not frames) still to play
    overlap: usize, // samples of this song's ending that play under the next song
}

impl Voice {
    fn open(t: &Track, channels: u16, rate: u32) -> Option<Self> {
        let dec = rodio::Decoder::try_from(Cursor::new(t.ogg)).ok()?;
        let overlap = (t.overlap.as_secs_f64() * rate as f64) as usize * channels as usize;
        Some(Self { dec, left: t.frames * channels as usize, overlap })
    }
    fn next_sample(&mut self) -> Sample {
        self.left -= 1;
        self.dec.next().unwrap_or(0.0)
    }
}

/// An endless source: song 1, then random songs, with an equal-power crossfade between them.
pub struct Playlist {
    tracks: &'static [Track],
    cur: Option<Voice>,
    next: Option<Voice>,
    last: usize,
    channels: ChannelCount,
    rate: SampleRate,
    rng: u64,
}

impl Playlist {
    pub fn new(tracks: &'static [Track]) -> Option<Self> {
        let first = rodio::Decoder::try_from(Cursor::new(tracks.first()?.ogg)).ok()?;
        let (channels, rate) = (first.channels(), first.sample_rate());
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        Some(Self {
            tracks,
            cur: Voice::open(&tracks[0], channels.get(), rate.get()),
            next: None,
            last: 0,
            channels,
            rate,
            rng: seed | 1,
        })
    }

    fn pick(&mut self) -> usize {
        let n = self.tracks.len();
        if n <= 1 {
            return 0;
        }
        // xorshift64, good enough for shuffling songs
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let k = (self.rng % (n as u64 - 1)) as usize;
        if k >= self.last { k + 1 } else { k } // never the same song twice in a row
    }
}

impl Iterator for Playlist {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        if self.cur.as_ref().is_none_or(|v| v.left == 0) {
            self.cur = self.next.take();
            if self.cur.is_none() {
                let i = self.pick();
                self.last = i;
                self.cur = Voice::open(&self.tracks[i], self.channels.get(), self.rate.get());
            }
        }
        if self.next.is_none() && self.cur.as_ref().is_some_and(|v| v.left == v.overlap) {
            let i = self.pick();
            self.last = i;
            self.next = Voice::open(&self.tracks[i], self.channels.get(), self.rate.get());
        }
        let cur = self.cur.as_mut()?;
        let a = cur.next_sample();
        match self.next.as_mut() {
            Some(nx) => {
                // progress through the crossfade, 0 -> 1, equal power
                let p = 1.0 - cur.left as f32 / cur.overlap.max(1) as f32;
                let (g_out, g_in) = ((p * std::f32::consts::FRAC_PI_2).cos(), (p * std::f32::consts::FRAC_PI_2).sin());
                Some(a * g_out + nx.next_sample() * g_in)
            }
            None => Some(a),
        }
    }
}

impl Source for Playlist {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.channels
    }
    fn sample_rate(&self) -> SampleRate {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

// ---------------------------------------------------------------- launcher audio

struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    len: Duration,
}

pub struct LauncherAudio {
    // The device sink must stay alive while anything plays.
    _sink: Option<rodio::MixerDeviceSink>,
    intro: Option<rodio::Player>,
    music: Option<rodio::Player>,
    music_volume: f32,
    fade: Option<Fade>,
}

impl LauncherAudio {
    /// Call on the splash's first frame. With no audio device, everything stays silent.
    pub fn start(intro_volume: f32, music_volume: f32) -> Self {
        let silent = Self { _sink: None, intro: None, music: None, music_volume, fade: None };
        let Ok(sink) = rodio::DeviceSinkBuilder::open_default_sink() else { return silent };

        let intro = rodio::Player::connect_new(sink.mixer());
        if let Ok(src) = rodio::Decoder::try_from(Cursor::new(INTRO_OGG)) {
            intro.set_volume(intro_volume);
            intro.append(src);
        }

        let music = rodio::Player::connect_new(sink.mixer());
        if let Some(list) = Playlist::new(TRACKS) {
            music.set_volume(music_volume);
            music.append(list.fade_in(SONG_FADE_IN).delay(SONG_DELAY));
        }

        Self { _sink: Some(sink), intro: Some(intro), music: Some(music), music_volume, fade: None }
    }

    /// Fade the music out, e.g. when a game launches. Call `tick` every frame afterwards.
    pub fn fade_out_music(&mut self, secs: f32) {
        if let Some(m) = &self.music {
            self.fade = Some(Fade { from: m.volume(), to: 0.0, start: Instant::now(), len: Duration::from_secs_f32(secs) });
        }
    }

    /// Bring the music back, e.g. when the player returns to the launcher.
    pub fn fade_in_music(&mut self, secs: f32) {
        if let Some(m) = &self.music {
            self.fade = Some(Fade { from: m.volume(), to: self.music_volume, start: Instant::now(), len: Duration::from_secs_f32(secs) });
        }
    }

    /// Advance any running fade. Returns true while a fade still needs repaints.
    pub fn tick(&mut self) -> bool {
        let (Some(f), Some(m)) = (&self.fade, &self.music) else { return false };
        let p = (f.start.elapsed().as_secs_f32() / f.len.as_secs_f32().max(1e-3)).min(1.0);
        let g = if f.to < f.from { (p * std::f32::consts::FRAC_PI_2).cos() } else { (p * std::f32::consts::FRAC_PI_2).sin() };
        m.set_volume(f.from.min(f.to) + (f.from - f.to).abs() * g);
        if p >= 1.0 {
            self.fade = None;
            return false;
        }
        true
    }

    /// The music's level (the footer's slider). Heard at once while the music plays; kept for
    /// the next fade in while it is off.
    pub fn set_music_volume(&mut self, volume: f32, playing: bool) {
        self.music_volume = volume;
        if playing && self.fade.is_none() && let Some(m) = &self.music {
            m.set_volume(volume);
        }
    }

    /// Music off or back on (the footer's switch): a short fade either way.
    pub fn set_music(&mut self, on: bool) {
        if on { self.fade_in_music(0.6) } else { self.fade_out_music(0.4) }
    }

    /// Music silent from the start (the switch was off): no fade, the songs stay scheduled so
    /// that switching it on brings them in at once.
    pub fn mute_music_now(&mut self) {
        if let Some(m) = &self.music {
            m.set_volume(0.0);
        }
        self.fade = None;
    }

    /// Stop everything at once (e.g. the user turns sound off).
    pub fn stop(&self) {
        for p in [&self.intro, &self.music].into_iter().flatten() {
            p.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(t: &Track) -> Vec<f32> {
        rodio::Decoder::try_from(Cursor::new(t.ogg)).unwrap().collect()
    }

    #[test]
    fn every_track_decodes_to_at_least_its_length() {
        for t in TRACKS {
            let n = decode(t).len() / 2;
            println!("{}: decoded {} frames, plays {}", t.name, n, t.frames);
            assert!(n >= t.frames);
        }
    }

    #[test]
    fn playlist_plays_song_one_then_hands_over_to_another_song() {
        let t = &TRACKS[0];
        let full = decode(t);
        let n = t.frames * 2;
        let ov = (t.overlap.as_secs_f64() * 48_000.0) as usize * 2;
        let mut list = Playlist::new(TRACKS).unwrap();
        let out: Vec<f32> = list.by_ref().take(n + 20 * 48_000 * 2).collect();
        // before the hand-over, the output is song 1 exactly
        assert!(out[..n - ov].iter().zip(&full[..n - ov]).all(|(a, b)| a == b));
        // the next song is a different one, and after the hand-over it plays exactly
        let next = &TRACKS[list.last];
        println!("next song: {}", next.name);
        assert!(TRACKS.len() == 1 || list.last != 0);
        let nf = decode(next);
        assert!(out[n + 48_000..n + 96_000].iter().zip(&nf[ov + 48_000..ov + 96_000]).all(|(a, b)| a == b));
        // no jumps at the hand-over bigger than the song's own drum hits
        let region = &out[n - ov - 96_000..n + 96_000];
        let max_step = region.windows(3).map(|w| (w[2] - w[0]).abs()).fold(0f32, f32::max);
        let body_step = out[48_000 * 60..48_000 * 120].windows(3).map(|w| (w[2] - w[0]).abs()).fold(0f32, f32::max);
        println!("max step at hand-over {max_step:.4}, mid-song {body_step:.4}");
        assert!(max_step <= body_step);
    }

    #[test]
    fn shuffle_never_repeats_a_song_back_to_back() {
        let mut list = Playlist::new(TRACKS).unwrap();
        let mut prev = 0;
        let mut seen = vec![0; TRACKS.len()];
        for _ in 0..200 {
            let i = list.pick();
            list.last = i;
            if TRACKS.len() > 1 {
                assert_ne!(i, prev);
            }
            seen[i] += 1;
            prev = i;
        }
        println!("picks over 200 hand-overs: {seen:?}");
    }
}
