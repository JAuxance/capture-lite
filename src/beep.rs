//! Assistant LoL : bip régulier en partie pour rappeler de regarder la minimap.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LOL_EXE: &str = "league of legends.exe";
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const FIRST_BEEP_DELAY: Duration = Duration::from_secs(60);
const FREQ_HZ: f64 = 880.0;
const DURATION_MS: u64 = 80;
const FADE_MS: u64 = 5;

/// Génère un bip sinusoïdal à 880 Hz de 80 ms avec fondu entrée/sortie de 5 ms.
fn generate_beep(sample_rate: u32, channels: usize, volume: f32) -> Vec<f32> {
    if sample_rate == 0 || channels == 0 {
        return Vec::new();
    }
    let vol = volume.clamp(0.0, 1.0);
    let frames = ((sample_rate as u64 * DURATION_MS) / 1000) as usize;
    let fade_frames = ((sample_rate as u64 * FADE_MS) / 1000) as usize;
    let mut buf = Vec::with_capacity(frames * channels);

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
        for _ in 0..channels {
            buf.push(sample);
        }
    }
    buf
}

struct BeepOutput {
    _stream: cpal::Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
    rate: u32,
    channels: usize,
}

impl BeepOutput {
    fn play_beep(&self, volume: f32) {
        let samples = generate_beep(self.rate, self.channels, volume);
        if let Ok(mut r) = self.ring.lock() {
            r.extend(samples);
        }
    }
}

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
                        *s = match r.pop_front() {
                            Some(x) => T::from_sample(x),
                            None => T::EQUILIBRIUM,
                        };
                    }
                } else {
                    data.fill(T::EQUILIBRIUM);
                }
            },
            |e| eprintln!("bip audio : {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(stream)
}

/// Ouvre la sortie audio par défaut pour jouer les bips.
fn open_output() -> Option<BeepOutput> {
    let host = cpal::default_host();
    let dev = host.default_output_device()?;
    let sup = dev.default_output_config().ok()?;
    let rate = sup.sample_rate().0;
    let channels = sup.channels() as usize;
    let fmt = sup.sample_format();
    let cfg: cpal::StreamConfig = sup.config();
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stream = match fmt {
        cpal::SampleFormat::F32 => build_stream::<f32>(&dev, &cfg, ring.clone()),
        cpal::SampleFormat::I16 => build_stream::<i16>(&dev, &cfg, ring.clone()),
        cpal::SampleFormat::U16 => build_stream::<u16>(&dev, &cfg, ring.clone()),
        _ => build_stream::<f32>(&dev, &cfg, ring.clone()),
    }?;
    Some(BeepOutput { _stream: stream, ring, rate, channels })
}

/// Joue un bip unique immédiatement dans un thread jetable (bouton « Tester »).
pub fn play_test(volume: f32) {
    std::thread::spawn(move || {
        let Some(out) = open_output() else {
            return;
        };
        out.play_beep(volume);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            if out.ring.lock().map(|r| r.is_empty()).unwrap_or(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Laisse le tampon matériel finir de jouer le bip avant de fermer le flux.
        std::thread::sleep(Duration::from_millis(120));
    });
}

/// Lance le thread de fond qui surveille les parties LoL et joue le bip minimap.
pub fn spawn(shared: crate::recorder::Shared) {
    std::thread::spawn(move || {
        let mut last_beep: Option<Instant> = None;
        let mut output: Option<BeepOutput> = None;
        let mut was_active = false;

        loop {
            std::thread::sleep(POLL_INTERVAL);

            let (enabled, interval_s, volume) = {
                let s = &shared.lock().unwrap().settings;
                (s.map_beep_enabled, s.map_beep_interval_s, s.map_beep_volume)
            };

            let in_game = crate::games::running_exes().contains(LOL_EXE);
            if !in_game {
                last_beep = None;
                output = None;
                was_active = false;
                // Hors partie : pas besoin de lister les processus deux fois par seconde.
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }

            let now = Instant::now();

            if !enabled {
                output = None;
                was_active = false;
                continue;
            }

            if !was_active {
                output = open_output();
                was_active = true;
            }

            // Temps de partie réel (API Live Client) : rien pendant l'écran de
            // chargement, premier bip une minute après le début de la partie.
            let game_time = crate::lol::live().map(|s| s.now()).unwrap_or(0.0);
            if game_time < FIRST_BEEP_DELAY.as_secs_f64() {
                continue;
            }

            let interval = Duration::from_secs(interval_s.clamp(3, 60) as u64);
            let due = match last_beep {
                None => true,
                Some(prev) => now.duration_since(prev) >= interval,
            };

            if due {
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
        assert!(peak <= vol + 1e-6, "peak {peak} dépasse le volume {vol}");
        assert!(peak > vol * 0.9, "peak {peak} trop faible pour un volume {vol}");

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

        // Première et dernière trames à ~0 (pas de clic).
        for ch in 0..channels {
            assert!(buf[ch].abs() < 1e-4, "début non nul : {}", buf[ch]);
            let last = buf[buf.len() - channels + ch];
            assert!(last.abs() < 1e-4, "fin non nulle : {last}");
        }

        // Les 2 canaux d'une même trame sont identiques.
        for frame in buf.chunks_exact(channels) {
            assert_eq!(frame[0], frame[1]);
        }

        // L'enveloppe au tout début et à la toute fin reste bien inférieure au milieu.
        let fade_samples = ((48_000 * FADE_MS) / 1000) as usize * channels;
        let start_max = buf[..fade_samples / 4].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        let end_max = buf[buf.len() - fade_samples / 4..].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        let mid_start = buf.len() / 3;
        let mid_end = (buf.len() * 2) / 3;
        let mid_max = buf[mid_start..mid_end].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(start_max < mid_max * 0.3, "fondu d'entrée trop fort : {start_max} vs {mid_max}");
        assert!(end_max < mid_max * 0.3, "fondu de sortie trop fort : {end_max} vs {mid_max}");
    }
}
