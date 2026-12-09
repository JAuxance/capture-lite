//! Copies a file to the clipboard (CF_HDROP format, like "Copy" in Explorer):
//! Discord, Explorer or a mail client then paste it as an attachment with
//! Ctrl+V.

use std::path::Path;

/// DROPFILES header (shlobj_core.h), followed by the UTF-16 paths.
#[repr(C)]
struct DropFiles {
    /// Offset of the file list from the start of the struct, in bytes.
    p_files: u32,
    /// Drop point X (unused for a clipboard copy).
    pt_x: i32,
    /// Drop point Y (unused for a clipboard copy).
    pt_y: i32,
    /// Whether the point is in non-client coordinates (unused).
    f_nc: i32,
    /// Non-zero when the paths are UTF-16 rather than ANSI.
    f_wide: i32,
}

/// Contents of the CF_HDROP block for one file: header, then the UTF-16 path
/// ending with two zeros (end of the path, end of the list).
pub fn hdrop_bytes(path: &str) -> Vec<u8> {
    let header = std::mem::size_of::<DropFiles>();
    let mut out = Vec::with_capacity(header + (path.len() + 2) * 2);
    for v in [header as u32, 0, 0, 0, 1] {
        out.extend_from_slice(&v.to_le_bytes()); // p_files, pt, f_nc, f_wide = true
    }
    for u in path.encode_utf16().chain([0, 0]) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Puts `path` on the clipboard as a copied file. The error is a short
/// message that can be shown to the user.
#[cfg(windows)]
pub fn copy_file(path: &Path) -> Result<(), String> {
    /// Standard clipboard format for a list of files.
    const CF_HDROP: u32 = 15;

    // Receiving apps need an absolute path: they do not share our working directory.
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // canonicalize returns "\\?\C:\…", which some apps refuse.
    let s = abs.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    set_data(CF_HDROP, &hdrop_bytes(s))
}

/// Replaces the clipboard contents with `bytes` in the given `format`.
#[cfg(windows)]
fn set_data(format: u32, bytes: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    unsafe {
        // The clipboard can be held for a moment by another app: retry for
        // up to half a second before giving up.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !opened {
            return Err("Clipboard busy".into());
        }
        // Closure so every exit path below still reaches CloseClipboard.
        let res = (|| {
            // The clipboard API requires a movable global memory block.
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if mem.is_null() {
                return Err("Not enough memory".to_string());
            }
            let ptr = GlobalLock(mem) as *mut u8;
            if ptr.is_null() {
                GlobalFree(mem);
                return Err("Not enough memory".to_string());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(mem);
            EmptyClipboard();
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return Err("Copy refused by Windows".to_string());
            }
            // The clipboard now owns the memory: it must not be freed here.
            Ok(())
        })();
        CloseClipboard();
        res
    }
}

/// Non-Windows stub: there is no file clipboard to write to.
#[cfg(not(windows))]
pub fn copy_file(_path: &Path) -> Result<(), String> {
    Err("File clipboard unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdrop_layout() {
        let b = hdrop_bytes("C:\\a.mp4");
        assert_eq!(&b[0..4], &20u32.to_le_bytes());
        assert_eq!(&b[16..20], &1u32.to_le_bytes()); // wide paths
        assert_eq!(b.len(), 20 + (8 + 2) * 2);
        assert_eq!(&b[20..22], &[b'C', 0]);
        assert_eq!(&b[b.len() - 4..], &[0, 0, 0, 0]);
    }

    /// Real-world check: copies a file, then reads it back with PowerShell.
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
        println!("clipboard: {got}");
        assert!(got.ends_with("cl clip test.txt"), "{got}");
    }
}
