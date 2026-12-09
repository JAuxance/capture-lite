//! Aperçu au survol d'une carte de la bibliothèque : un petit décodage muet
//! (480×270, 15 images/s) d'un extrait de la vidéo, sans sonde ni son.
//! Un seul aperçu à la fois ; il s'arrête dès que la souris quitte la carte.

use crate::ffmpeg;
use eframe::egui;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const W: usize = 480;
const H: usize = 270;
const FPS: f32 = 15.0;
/// Durée de l'extrait, rejoué en boucle.
pub const LOOP_SECS: f32 = 6.0;

pub struct Preview {
    child: Option<Child>,
    rx: Receiver<egui::ColorImage>,
    tex: Option<egui::TextureHandle>,
    /// Première image affichée : sert d'horloge.
    started: Option<Instant>,
    shown: u32,
    /// L'extrait est fini (ou FFmpeg s'est arrêté).
    pub done: bool,
}

impl Preview {
    /// Lance le décodage de `LOOP_SECS` secondes à partir de `at`.
    /// `keep` : texture de la boucle précédente, gardée à l'écran en attendant.
    pub fn start(ff: &Path, path: &Path, at: f64, keep: Option<egui::TextureHandle>) -> Option<Self> {
        let mut c = ffmpeg::command(ff);
        c.args(["-hide_banner", "-loglevel", "error", "-noaccurate_seek", "-threads", "1"]);
        ffmpeg::remote_input_args(&mut c, path);
        c.arg("-ss").arg(format!("{at:.3}")).arg("-i").arg(path);
        c.arg("-t").arg(format!("{LOOP_SECS}")).args(["-an", "-sn", "-vf"]);
        c.arg(format!("fps={FPS},scale={W}:{H}:force_original_aspect_ratio=increase:flags=fast_bilinear,crop={W}:{H}"));
        c.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
        c.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        let (tx, rx) = sync_channel::<egui::ColorImage>(3);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; W * H * 4];
            while out.read_exact(&mut buf).is_ok() {
                if tx.send(egui::ColorImage::from_rgba_premultiplied([W, H], &buf)).is_err() {
                    break;
                }
            }
        });
        Some(Self { child: Some(child), rx, tex: keep, started: None, shown: 0, done: false })
    }

    /// Avance l'aperçu ; renvoie l'image à afficher (aucune tant que rien n'est décodé).
    pub fn tick(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        let due = self.started.map_or(0, |s| (s.elapsed().as_secs_f32() * FPS) as u32);
        let mut last = None;
        while self.shown <= due {
            match self.rx.try_recv() {
                Ok(img) => {
                    last = Some(img);
                    self.shown += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.done = true;
                    break;
                }
            }
        }
        if let Some(img) = last {
            self.started.get_or_insert_with(Instant::now);
            match &mut self.tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.tex = Some(ctx.load_texture("preview", img, egui::TextureOptions::LINEAR)),
            }
        }
        ctx.request_repaint_after(Duration::from_millis(if self.started.is_some() { 1000 / FPS as u64 } else { 30 }));
        self.tex.as_ref().map(|t| t.id())
    }

    /// Avancement dans la boucle (0 à 1).
    pub fn progress(&self) -> f32 {
        (self.shown as f32 / (FPS * LOOP_SECS)).clamp(0.0, 1.0)
    }

    /// Rend la texture pour la boucle suivante.
    pub fn take_texture(&mut self) -> Option<egui::TextureHandle> {
        self.tex.take()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // Arrêt hors du fil d'interface : attendre FFmpeg ne doit pas figer l'app.
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || {
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}
