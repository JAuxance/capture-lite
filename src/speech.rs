//! Annonces vocales (synthèse vocale de Windows, SAPI), jouées une par une
//! sur un thread dédié pour ne jamais bloquer l'overlay.

use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};

static TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();

/// Dit `text` avec la voix par défaut de Windows. Sans effet si la synthèse
/// vocale est indisponible.
pub fn say(text: String) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || run(rx));
        Mutex::new(tx)
    });
    if let Ok(tx) = tx.lock() {
        let _ = tx.send(text);
    }
}

#[cfg(windows)]
fn run(rx: std::sync::mpsc::Receiver<String>) {
    use windows::core::HSTRING;
    use windows::Win32::Media::Speech::{ISpVoice, SpVoice};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(voice) = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) else { return };
        for text in rx {
            // Synchrone : les annonces se suivent sans se couper.
            let _ = voice.Speak(&HSTRING::from(text), 0, None);
        }
    }
}

#[cfg(not(windows))]
fn run(rx: std::sync::mpsc::Receiver<String>) {
    for _ in rx {}
}

#[cfg(test)]
mod tests {
    /// Essai réel : doit s'entendre dans les haut-parleurs.
    #[test]
    #[ignore]
    fn speaks() {
        super::say("Ahri, Flash disponible".into());
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
}
