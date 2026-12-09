//! LoL assistant: periodic in-game beep reminding the player to look at the minimap.
//!
//! A background thread (see [`spawn`]) polls the process list for the League of
//! Legends game client. While a game is running and the feature is enabled in
//! the settings, it pushes a short sine beep to the default audio output at the
//! configured interval. The settings page also calls [`play_test`] for its
//! "Test" button. Audio goes through `cpal`, with a small ring buffer between
//! this thread and the audio callback.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Process name of the in-game client (lowercase, as returned by `games::running_exes`).
/// Data: it is compared against process names, never shown to the user.
const LOL_EXE: &str = "league of legends.exe";
/// How often the background thread re-checks settings and game state while in game.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// No beep before this much game time has elapsed (the first minute is laning setup).
const FIRST_BEEP_DELAY: Duration = Duration::from_secs(60);
/// Pitch of the beep (A5): high enough to cut through game audio without being harsh.
const FREQ_HZ: f64 = 880.0;
/// Length of the beep.
const DURATION_MS: u64 = 80;
/// Length of the linear fade-in and fade-out, which avoids an audible click.
const FADE_MS: u64 = 5;

/// Generates an 880 Hz sine beep lasting 80 ms with a 5 ms fade in and out.
///
/// The result is interleaved (`channels` copies of each frame) at `sample_rate`,
/// ready to be queued as-is on the output stream. `volume` is clamped to 0..=1.
/// Returns an empty buffer for a degenerate format.
fn generate_beep(sample_rate: u32, channels: usize, volume: f32) -> Vec<f32> {
    if sample_rate == 0 || channels == 0 {
        return Vec::new();
    }
    let vol = volume.clamp(0.0, 1.0);
    let frames = ((sample_rate as u64 * DURATION_MS) / 1000) as usize;
    let fade_frames = ((sample_rate as u64 * FADE_MS) / 1000) as usize;
    let mut buf = Vec::with_capacity(frames * channels);

    // Per-frame envelope: ramp up over the first `fade_frames`, ramp down over
    // the last ones, flat at 1.0 in between. Taking the minimum of both ramps
    // also handles a beep shorter than two fades.
    for i in 0..frames {
        let env_in = if fade_frames > 0 && i < fade_frames {
            i as f32 / fade_frames as f32
        } else {
            1.0
        };
        let rem = frames - 1 - i;
        let env_out = if fade_frames > 0 && rem < fade_frames {
            rem as f32 / fade_frames as f32
        } else {
            1.0
        };
        let env = env_in.min(env_out);
        let phase = 2.0 * std::f64::consts::PI * FREQ_HZ * (i as f64) / (sample_rate as f64);
        let sample = (phase.sin() as f32) * env * vol;
        // Same sample on every channel: the beep is mono, duplicated.
        for _ in 0..channels {
            buf.push(sample);
        }
    }
    buf
}

/// An open audio output stream plus the queue of samples it plays.
struct BeepOutput {
    /// Kept alive only so the stream keeps running; dropping it closes the device.
    _stream: cpal::Stream,
    /// Samples waiting to be played, shared with the audio callback.
    ring: Arc<Mutex<VecDeque<f32>>>,
    /// Sample rate of the device, in Hz.
    rate: u32,
    /// Number of interleaved channels the device expects.
    channels: usize,
}

impl BeepOutput {
    /// Queues one beep at the given volume; it plays as the callback drains the ring.
    fn play_beep(&self, volume: f32) {
        let samples = generate_beep(self.rate, self.channels, volume);
        if let Ok(mut r) = self.ring.lock() {
            r.extend(samples);
        }
    }
}

/// Builds and starts an output stream of sample type `T` that drains `ring`.
///
/// Generic because the default device may ask for f32, i16 or u16 samples;
/// the ring always holds f32 and each sample is converted on the way out.
/// Returns `None` if the device refuses the configuration.
fn build_stream<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    ring: Arc<Mutex<VecDeque<f32>>>,
) -> Option<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let stream = dev
        .build_output_stream(
            cfg,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if let Ok(mut r) = ring.lock() {
                    for s in data.iter_mut() {
                        // Silence when the ring is empty: the stream stays open
                        // between beeps so the next one starts without latency.
                        *s = match r.pop_front() {
                            Some(x) => T::from_sample(x),
                            None => T::EQUILIBRIUM,
                        };
                    }
                } else {
                    // Poisoned lock: output silence instead of stale buffer contents.
                    data.fill(T::EQUILIBRIUM);
                }
            },
            |e| eprintln!("audio beep: {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(stream)
}

/// Opens the default audio output to play the beeps.
///
/// Returns `None` when there is no output device or it cannot be opened.
fn open_output() -> Option<BeepOutput> {
    let host = cpal::default_host();
    let dev = host.default_output_device()?;
    let sup = dev.default_output_config().ok()?;
    let rate = sup.sample_rate().0;
    let channels = sup.channels() as usize;
    let fmt = sup.sample_format();
    let cfg: cpal::StreamConfig = sup.config();
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    // Use whatever sample format the device reports as its default; unknown
    // formats fall back to f32, which most WASAPI devices accept.
    let stream = match fmt {
        cpal::SampleFormat::F32 => build_stream::<f32>(&dev, &cfg, ring.clone()),
        cpal::SampleFormat::I16 => build_stream::<i16>(&dev, &cfg, ring.clone()),
        cpal::SampleFormat::U16 => build_stream::<u16>(&dev, &cfg, ring.clone()),
        _ => build_stream::<f32>(&dev, &cfg, ring.clone()),
    }?;
    Some(BeepOutput { _stream: stream, ring, rate, channels })
}

/// Plays a single beep right away on a throwaway thread (the "Test" button).
pub fn play_test(volume: f32) {
    std::thread::spawn(move || {
        let Some(out) = open_output() else {
            return;
        };
        out.play_beep(volume);
        // Wait (at most 500 ms) for the callback to drain the ring.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            if out.ring.lock().map(|r| r.is_empty()).unwrap_or(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Let the hardware buffer finish playing the beep before closing the stream.
        std::thread::sleep(Duration::from_millis(120));
    });
}

/// Starts the background thread that watches for LoL games and plays the minimap beep.
pub fn spawn(shared: crate::recorder::Shared) {
    std::thread::spawn(move || {
        // When the last beep was played; `None` means "beep as soon as allowed".
        let mut last_beep: Option<Instant> = None;
        // Output stream, opened lazily and dropped when leaving a game or when
        // the feature is turned off, so the audio device is not held for nothing.
        let mut output: Option<BeepOutput> = None;
        // Whether the feature was active on the previous iteration (edge detection).
        let mut was_active = false;

        loop {
            std::thread::sleep(POLL_INTERVAL);

            // Copy the settings out so the lock is not held while doing audio work.
            let (enabled, interval_s, volume) = {
                let s = &shared.lock().unwrap().settings;
                (s.map_beep_enabled, s.map_beep_interval_s, s.map_beep_volume)
            };

            let in_game = crate::games::running_exes().contains(LOL_EXE);
            if !in_game {
                last_beep = None;
                output = None;
                was_active = false;
                // Out of game: no need to list processes twice a second.
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }

            let now = Instant::now();

            if !enabled {
                output = None;
                was_active = false;
                continue;
            }

            // Just became active (game started or setting switched on): open the device.
            if !was_active {
                output = open_output();
                was_active = true;
            }

            // Real game time (Live Client API): nothing during the loading
            // screen, first beep one minute after the game starts.
            let game_time = crate::lol::live().map(|s| s.now()).unwrap_or(0.0);
            if game_time < FIRST_BEEP_DELAY.as_secs_f64() {
                continue;
            }

            // Clamp defensively: the settings file can be edited by hand.
            let interval = Duration::from_secs(interval_s.clamp(3, 60) as u64);
            let due = match last_beep {
                None => true,
                Some(prev) => now.duration_since(prev) >= interval,
            };

            if due {
                // The previous beep was never played: the stream died (headset
                // unplugged, device changed). Open a new one.
                if output.as_ref().is_some_and(|o| o.ring.lock().map(|r| !r.is_empty()).unwrap_or(true)) {
                    output = None;
                }
                // Retry if opening failed earlier (e.g. the audio device changed).
                if output.is_none() {
                    output = open_output();
                }
                if let Some(out) = &output {
                    out.play_beep(volume);
                }
                last_beep = Some(now);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_length_depends_on_sample_rate_and_channels() {
        assert_eq!(generate_beep(48_000, 2, 0.5).len(), 3_840 * 2);
        assert_eq!(generate_beep(44_100, 1, 0.5).len(), 3_528);
        assert_eq!(generate_beep(44_100, 2, 0.5).len(), 3_528 * 2);
        assert_eq!(generate_beep(96_000, 6, 0.5).len(), 7_680 * 6);
        assert!(generate_beep(0, 2, 0.5).is_empty());
        assert!(generate_beep(48_000, 0, 0.5).is_empty());
    }

    #[test]
    fn amplitude_never_exceeds_volume() {
        let vol = 0.4;
        let buf = generate_beep(48_000, 2, vol);
        let peak = buf.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(peak <= vol + 1e-6, "peak {peak} exceeds volume {vol}");
        assert!(peak > vol * 0.9, "peak {peak} too low for volume {vol}");

        let silent = generate_beep(48_000, 2, 0.0);
        assert!(silent.iter().all(|&s| s == 0.0));

        let clamped_high = generate_beep(48_000, 1, 2.5);
        assert!(clamped_high.iter().all(|s| s.abs() <= 1.0 + 1e-6));

        let clamped_low = generate_beep(48_000, 1, -0.5);
        assert!(clamped_low.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn start_and_end_fade_to_zero() {
        let channels = 2;
        let buf = generate_beep(48_000, channels, 0.8);
        assert!(!buf.is_empty());

        // First and last frames at ~0 (no click).
        for ch in 0..channels {
            assert!(buf[ch].abs() < 1e-4, "non-zero start: {}", buf[ch]);
            let last = buf[buf.len() - channels + ch];
            assert!(last.abs() < 1e-4, "non-zero end: {last}");
        }

        // Both channels of a frame are identical.
        for frame in buf.chunks_exact(channels) {
            assert_eq!(frame[0], frame[1]);
        }

        // The envelope at the very start and very end stays well below the middle.
        let fade_samples = ((48_000 * FADE_MS) / 1000) as usize * channels;
        let start_max = buf[..fade_samples / 4].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        let end_max = buf[buf.len() - fade_samples / 4..].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        let mid_start = buf.len() / 3;
        let mid_end = (buf.len() * 2) / 3;
        let mid_max = buf[mid_start..mid_end].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(start_max < mid_max * 0.3, "fade-in too loud: {start_max} vs {mid_max}");
        assert!(end_max < mid_max * 0.3, "fade-out too loud: {end_max} vs {mid_max}");
    }
}
