//! Start-with-Windows registry entry under HKCU\Software\Microsoft\Windows\CurrentVersion\Run.
#![allow(
    unsafe_code,
    reason = "calls Win32 Registry APIs through the windows crate"
)]

use windows::core::PCWSTR;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};

use crate::native_interop::wide_str;

const STARTUP_REGISTRY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_REGISTRY_KEY: &str = "UsageMonitorLite";

fn startup_command(executable: &str) -> String {
    format!("\"{executable}\"")
}

fn startup_command_targets(command: &str, executable: &str) -> bool {
    let command = command.trim();
    let target = command
        .strip_prefix('"')
        .and_then(|quoted| quoted.strip_suffix('"'))
        .unwrap_or(command);
    !target.contains('"') && target.eq_ignore_ascii_case(executable)
}

fn read_startup_command() -> Option<String> {
    // SAFETY: `path` and `key_name` are NUL-terminated wide buffers outliving every Win32 call;
    // `hkey` is only used after RegOpenKeyExW succeeds and is closed once. `buf` is sized from
    // `data_size` and passed with its true byte length.
    unsafe {
        let path = wide_str(STARTUP_REGISTRY_PATH);
        let key_name = wide_str(STARTUP_REGISTRY_KEY);

        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }

        let mut data_size: u32 = 0;
        let query = RegQueryValueExW(
            hkey,
            PCWSTR::from_raw(key_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut data_size),
        );
        if query.is_err() || data_size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }

        let mut buf = vec![0u16; (data_size as usize).div_ceil(2)];
        data_size = (buf.len() * 2) as u32;
        let query = RegQueryValueExW(
            hkey,
            PCWSTR::from_raw(key_name.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut data_size),
        );
        let _ = RegCloseKey(hkey);
        if query.is_err() {
            return None;
        }

        let wide_slice = &buf[..(data_size as usize / 2).min(buf.len())];
        Some(
            String::from_utf16_lossy(wide_slice)
                .trim_end_matches('\0')
                .to_string(),
        )
    }
}

fn current_executable_path() -> Option<String> {
    let mut exe_buf = [0u16; 512];
    // SAFETY: `exe_buf` is a live local buffer; GetModuleFileNameW writes at most its length.
    let len = unsafe { GetModuleFileNameW(None, &mut exe_buf) } as usize;
    (len > 0 && len < exe_buf.len()).then(|| String::from_utf16_lossy(&exe_buf[..len]))
}

pub fn is_startup_enabled() -> bool {
    match (read_startup_command(), current_executable_path()) {
        (Some(command), Some(executable)) => startup_command_targets(&command, &executable),
        _ => false,
    }
}

pub fn set_startup_enabled(enable: bool) {
    // SAFETY: `path`, `key_name`, and `command` are NUL-terminated wide buffers outliving every
    // call; the byte slice for `command` spans exactly `command.len() * 2` bytes; `hkey` is
    // closed once after a successful open.
    unsafe {
        let path = wide_str(STARTUP_REGISTRY_PATH);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return;
        }

        let key_name = wide_str(STARTUP_REGISTRY_KEY);
        if enable {
            if let Some(executable) = current_executable_path() {
                let command = wide_str(&startup_command(&executable));
                let _ = RegSetValueExW(
                    hkey,
                    PCWSTR::from_raw(key_name.as_ptr()),
                    None,
                    REG_SZ,
                    Some(std::slice::from_raw_parts(
                        command.as_ptr() as *const u8,
                        command.len() * 2,
                    )),
                );
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR::from_raw(key_name.as_ptr()));
        }

        let _ = RegCloseKey(hkey);
    }
}

#[cfg(test)]
mod tests {
    use super::{startup_command, startup_command_targets};

    const EXE: &str = r"C:\Program Files\UsageMonitorLite\usage-monitor-lite.exe";

    #[test]
    fn startup_command_quotes_path() {
        let cmd = startup_command(EXE);
        assert_eq!(cmd, format!("\"{EXE}\""));
        assert!(startup_command_targets(&cmd, EXE));
    }

    #[test]
    fn rejects_other_paths_and_extra_args() {
        assert!(!startup_command_targets(
            r"C:\Other\usage-monitor-lite.exe",
            EXE
        ));
        assert!(!startup_command_targets(
            &format!("\"{EXE}\" --diagnose"),
            EXE
        ));
        assert!(!startup_command_targets("", EXE));
    }
}
