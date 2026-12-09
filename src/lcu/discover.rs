//! Finds running League clients and reads their connection details.
//!
//! The League client UI process (`LeagueClientUx.exe`) is started with its
//! local API port and password on its command line. We read that command
//! line the same way Task Manager does (`NtQueryInformationProcess`, class
//! 60); nothing is read from the process memory and nothing is injected.

/// Connection details of one running League client.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Creds {
    /// Local HTTPS/WebSocket port of the client API (`--app-port`).
    pub port: u16,
    /// Password of the client API, user `riot` (`--remoting-auth-token`).
    pub token: String,
    /// Process id of `LeagueClient.exe` (`--app-pid`).
    pub pid: u32,
    /// Region, e.g. `EUW` (`--region`), may be empty.
    pub region: String,
    /// RSO platform id, e.g. `EUW1` (`--rso_platform_id`), may be empty.
    pub platform: String,
    /// Riot Client API port (`--riotclient-app-port`), 0 when absent.
    pub rc_port: u16,
    /// Riot Client API password (`--riotclient-auth-token`), may be empty.
    pub rc_token: String,
}

/// Value of `--name=value` in a command line (first occurrence). `name` is
/// matched case-insensitively and `_`/`-` are interchangeable, like the
/// client's own argument parser.
fn arg(cmd: &str, name: &str) -> Option<String> {
    let norm = |s: &str| s.to_ascii_lowercase().replace('_', "-");
    let want = format!("--{}=", norm(name));
    let lower = norm(cmd);
    let at = lower.find(&want)? + want.len();
    // Values are unquoted tokens of word characters and dashes.
    let v: String = cmd[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    (!v.is_empty()).then_some(v)
}

/// Parses a `LeagueClientUx.exe` command line. `None` when the port,
/// password or pid is missing (the client is still starting, or this is not
/// a client command line).
pub fn parse(cmd: &str) -> Option<Creds> {
    Some(Creds {
        port: arg(cmd, "app-port")?.parse().ok()?,
        token: arg(cmd, "remoting-auth-token")?,
        pid: arg(cmd, "app-pid")?.parse().ok()?,
        region: arg(cmd, "region").unwrap_or_default(),
        platform: arg(cmd, "rso-platform-id").unwrap_or_default(),
        rc_port: arg(cmd, "riotclient-app-port").and_then(|p| p.parse().ok()).unwrap_or(0),
        rc_token: arg(cmd, "riotclient-auth-token").unwrap_or_default(),
    })
}

/// Every running League client whose command line could be read.
#[cfg(windows)]
pub fn find() -> Vec<Creds> {
    pids_of("leagueclientux.exe").into_iter().filter_map(command_line).filter_map(|c| parse(&c)).collect()
}

#[cfg(not(windows))]
pub fn find() -> Vec<Creds> {
    Vec::new()
}

/// True when `LeagueClient.exe` (the client back end) is running.
pub fn client_running() -> bool {
    crate::games::running_exes().contains("leagueclient.exe")
}

/// Process ids of every process whose executable is `exe` (lower case).
#[cfg(windows)]
fn pids_of(exe: &str) -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == exe {
                    out.push(e.th32ProcessID);
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

#[cfg(windows)]
#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process: windows_sys::Win32::Foundation::HANDLE,
        class: u32,
        info: *mut core::ffi::c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
}

/// Command line of process `pid`, or `None` when it cannot be opened (for
/// example a client started as administrator while Lookout is not).
#[cfg(windows)]
fn command_line(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    /// `ProcessCommandLineInformation`: returns a UNICODE_STRING followed by its text.
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        _max: u16,
        buffer: *const u16,
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        // First call only reports the size needed.
        let mut len = 0u32;
        NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut len);
        let mut out = None;
        if len as usize >= std::mem::size_of::<UnicodeString>() {
            // u64 elements keep the buffer aligned for the pointer inside.
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), len, &mut len) >= 0 {
                let us = &*(buf.as_ptr() as *const UnicodeString);
                if !us.buffer.is_null() {
                    let text = std::slice::from_raw_parts(us.buffer, us.length as usize / 2);
                    out = Some(String::from_utf16_lossy(text));
                }
            }
        }
        CloseHandle(h);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_client_command_line() {
        let cmd = r#""C:\Riot Games\League of Legends\LeagueClientUx.exe" "--riotclient-auth-token=abc-DEF_1" "--riotclient-app-port=51234" "--remoting-auth-token=Xy_z-9" "--app-port=60001" "--app-pid=4242" "--region=EUW" "--rso_platform_id=EUW1""#;
        let c = parse(cmd).unwrap();
        assert_eq!(c.port, 60001);
        assert_eq!(c.token, "Xy_z-9");
        assert_eq!(c.pid, 4242);
        assert_eq!(c.region, "EUW");
        assert_eq!(c.platform, "EUW1");
        assert_eq!(c.rc_port, 51234);
        assert_eq!(c.rc_token, "abc-DEF_1");
    }

    #[test]
    fn rejects_incomplete_command_line() {
        assert!(parse("LeagueClientUx.exe --app-port=1 --app-pid=2").is_none());
    }
}
