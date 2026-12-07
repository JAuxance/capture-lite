//! Copie d'un fichier dans le presse-papiers (format CF_HDROP, comme
//! « Copier » dans l'Explorateur) : Discord, l'Explorateur ou un mail le
//! collent alors comme pièce jointe avec Ctrl+V.

use std::path::Path;

/// En-tête DROPFILES (shlobj_core.h), suivi des chemins UTF-16.
#[repr(C)]
struct DropFiles {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

/// Contenu du bloc CF_HDROP pour un fichier : en-tête puis chemin UTF-16
/// terminé par deux zéros (fin du chemin, fin de la liste).
pub fn hdrop_bytes(path: &str) -> Vec<u8> {
    let header = std::mem::size_of::<DropFiles>();
    let mut out = Vec::with_capacity(header + (path.len() + 2) * 2);
    for v in [header as u32, 0, 0, 0, 1] {
        out.extend_from_slice(&v.to_le_bytes()); // p_files, pt, f_nc, f_wide = vrai
    }
    for u in path.encode_utf16().chain([0, 0]) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[cfg(windows)]
pub fn copy_file(path: &Path) -> Result<(), String> {
    const CF_HDROP: u32 = 15;

    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // canonicalize renvoie « \\?\C:\… », que certaines applis refusent.
    let s = abs.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    set_data(CF_HDROP, &hdrop_bytes(s))
}

/// Copie du texte (Ctrl+V dans le chat du jeu, par exemple).
#[cfg(windows)]
pub fn copy_text(text: &str) -> Result<(), String> {
    const CF_UNICODETEXT: u32 = 13;
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set_data(CF_UNICODETEXT, &bytes)
}

#[cfg(not(windows))]
pub fn copy_text(_text: &str) -> Result<(), String> {
    Err("Presse-papiers indisponible".into())
}

/// Remplace le contenu du presse-papiers par `bytes` au format `format`.
#[cfg(windows)]
fn set_data(format: u32, bytes: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    unsafe {
        // Le presse-papiers peut être tenu un instant par une autre appli.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !opened {
            return Err("Presse-papiers occupé".into());
        }
        let res = (|| {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if mem.is_null() {
                return Err("Mémoire insuffisante".to_string());
            }
            let ptr = GlobalLock(mem) as *mut u8;
            if ptr.is_null() {
                GlobalFree(mem);
                return Err("Mémoire insuffisante".to_string());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(mem);
            EmptyClipboard();
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return Err("Copie refusée par Windows".to_string());
            }
            // Le presse-papiers possède désormais la mémoire.
            Ok(())
        })();
        CloseClipboard();
        res
    }
}

#[cfg(not(windows))]
pub fn copy_file(_path: &Path) -> Result<(), String> {
    Err("Presse-papiers de fichiers indisponible".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdrop_layout() {
        let b = hdrop_bytes("C:\\a.mp4");
        assert_eq!(&b[0..4], &20u32.to_le_bytes());
        assert_eq!(&b[16..20], &1u32.to_le_bytes()); // chemins larges
        assert_eq!(b.len(), 20 + (8 + 2) * 2);
        assert_eq!(&b[20..22], &[b'C', 0]);
        assert_eq!(&b[b.len() - 4..], &[0, 0, 0, 0]);
    }

    /// Essai réel : copie un fichier puis le relit avec PowerShell.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn real_copy() {
        let f = std::env::temp_dir().join("cl clip test.txt");
        std::fs::write(&f, "x").unwrap();
        copy_file(&f).unwrap();
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", "Add-Type -AssemblyName System.Windows.Forms; [Windows.Forms.Clipboard]::GetFileDropList()"])
            .output()
            .unwrap();
        let got = String::from_utf8_lossy(&out.stdout).trim().to_string();
        println!("presse-papiers : {got}");
        assert!(got.ends_with("cl clip test.txt"), "{got}");
    }
}
