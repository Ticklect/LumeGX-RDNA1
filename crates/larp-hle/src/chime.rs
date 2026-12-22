//! The sound of an achievement unlocked: "Level Up" by Universfield (Pixabay 191997), and for a
//! gold or platinum one "Success Vibraphone Triad" by chisper (Pixabay 638320); see the
//! launcher's `CREDITS.md`.
//!
//! It is played on the PC's default output beside the game's own sound, in this process, so
//! the volume the player gave the game in Windows holds for it too.

/// Two channels of 16 bits at [`RATE`].
static UNLOCKED: &[u8] = include_bytes!("../assets/unlocked.wav");
static GOLD: &[u8] = include_bytes!("../assets/unlocked-gold.wav");
const RATE: u32 = 48_000;

/// The frames of a WAV file of that form; none of any other.
fn frames(wav: &[u8]) -> Option<Vec<[f32; 2]>> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(wav.get(at..at + 4)?.try_into().ok()?));
    if wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut known) = (12, false);
    loop {
        let (name, long) = (wav.get(at..at + 4)?, u32_at(at + 4)? as usize);
        let body = wav.get(at + 8..(at + 8).checked_add(long)?)?;
        match name {
            b"fmt " => known = body.get(..4)? == [1, 0, 2, 0] && body.get(4..8)? == RATE.to_le_bytes() && body.get(14..16)? == [16, 0],
            b"data" if known => {
                let one = |b: &[u8]| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0;
                return Some(body.chunks_exact(4).map(|f| [one(&f[..2]), one(&f[2..])]).collect());
            }
            _ => {}
        }
        at += 8 + long + long % 2;
    }
}

/// Plays it (`gold`: the one of the hard ones), on a thread of its own that ends with it. Without an output nothing is heard.
pub(crate) fn play(gold: bool) {
    let spawned = std::thread::Builder::new().name("chime".into()).spawn(move || {
        let Some(_frames) = frames(if gold { GOLD } else { UNLOCKED }) else { return };
        #[cfg(windows)]
        if let Err(e) = sound::play(&_frames) {
            tracing::debug!(error = %e, "chime: not played");
        }
    });
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "chime: no thread");
    }
}

#[cfg(windows)]
mod sound {
    use std::time::Duration;

    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

    use super::RATE;

    /// `WAVE_FORMAT_IEEE_FLOAT`.
    const FLOAT_TAG: u16 = 3;
    /// 200 ms, in units of 100 ns.
    const BUFFER: i64 = 2_000_000;

    pub(super) fn play(frames: &[[f32; 2]]) -> windows::core::Result<()> {
        // SAFETY: COM for this thread of ours, given back once all that `stream` made is gone.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let done = stream(frames);
        // SAFETY: as above.
        unsafe { CoUninitialize() };
        done
    }

    fn stream(mut left: &[[f32; 2]]) -> windows::core::Result<()> {
        let format = WAVEFORMATEX {
            wFormatTag: FLOAT_TAG,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // SAFETY: COM calls with parameters built here; the buffer is written only between
        // `GetBuffer` and `ReleaseBuffer`, no more than was asked for.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            // Windows brings it to the output's own rate and channels.
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)?;
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let mut started = false;
            loop {
                let waiting = client.GetCurrentPadding()?;
                let n = left.len().min((size - waiting) as usize);
                if n > 0 {
                    let data = render.GetBuffer(n as u32)?;
                    std::ptr::copy_nonoverlapping(left.as_ptr().cast::<f32>(), data.cast::<f32>(), n * 2);
                    render.ReleaseBuffer(n as u32, 0)?;
                    left = &left[n..];
                } else if left.is_empty() && waiting == 0 {
                    break;
                }
                if !started {
                    client.Start()?;
                    started = true;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            client.Stop()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sounds_are_whole_and_end_in_silence() {
        assert_ne!(UNLOCKED, GOLD);
        for file in [UNLOCKED, GOLD] {
            let s = frames(file).expect("a WAV file of the form played");
            let loudest = |part: &[[f32; 2]]| part.iter().flatten().fold(0.0f32, |m, v| m.max(v.abs()));
            let long = s.len() as f32 / RATE as f32;
            assert!((0.3..3.0).contains(&long), "{long} s");
            assert!((0.2..0.75).contains(&loudest(&s)), "{}", loudest(&s));
            assert!(loudest(&s[..48]) < 0.05 && loudest(&s[s.len() - 48..]) < 0.01);
            // Each is heard at once: the picture leaps with it.
            assert!(loudest(&s[..RATE as usize / 20]) > 0.05);
        }
    }

    #[test]
    fn a_file_of_another_form_is_not_played() {
        for cut in [0, 11, 20, 43] {
            assert!(frames(&UNLOCKED[..cut]).is_none());
        }
        let mut other = UNLOCKED.to_vec();
        other[22] = 1;
        assert!(frames(&other).is_none(), "one channel");
    }
}
