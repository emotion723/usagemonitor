//! Lightweight single system tray icon for Usage Monitor Lite.
#![allow(unsafe_code, reason = "calls Win32 Shell_NotifyIconW and icon APIs")]

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::UI::Shell::{
    ExtractIconExW, Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

use crate::native_interop::WM_APP_TRAY;

const TRAY_ICON_ID: u32 = 1;
const APP_TITLE: &str = "Usage Monitor Lite";

// Fixed shell GUID dedicated to UsageMonitorLite so it never collides with upstream.
const TRAY_GUID: GUID = GUID::from_u128(0x6b2f_9e41_8c3a_4f02_9d7e_1a5c_8b40_7e12);

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_GUID,
        guidItem: TRAY_GUID,
        ..Default::default()
    }
}

fn load_small_app_icon() -> HICON {
    // SAFETY: `exe_buf` is a live local buffer; ExtractIconExW reads the NUL-terminated path
    // and writes at most 1 icon handle into each out-pointer.
    unsafe {
        let mut exe_buf = [0u16; 512];
        let len = GetModuleFileNameW(None, &mut exe_buf) as usize;
        if len == 0 || len >= exe_buf.len() {
            return HICON::default();
        }
        let mut large = HICON::default();
        let mut small = HICON::default();
        let extracted = ExtractIconExW(
            PCWSTR::from_raw(exe_buf.as_ptr()),
            0,
            Some(&mut large),
            Some(&mut small),
            1,
        );
        if extracted == 0 {
            return HICON::default();
        }
        if !small.is_invalid() {
            if !large.is_invalid() {
                let _ = DestroyIcon(large);
            }
            small
        } else {
            large
        }
    }
}

pub fn sync(hwnd: HWND, tooltip: &str) {
    let icon = load_small_app_icon();
    if icon.is_invalid() {
        return;
    }
    let full_tip = if tooltip.trim().is_empty() {
        APP_TITLE.to_string()
    } else {
        format!("{APP_TITLE}\n{tooltip}")
    };
    // SAFETY: `nid` is a live local with `cbSize` set; Shell_NotifyIconW copies `icon`, which
    // we destroy immediately afterwards.
    unsafe {
        let mut nid = base_nid(hwnd);
        nid.uFlags |= NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = icon;
        copy_wide(&full_tip, &mut nid.szTip);
        if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
        let _ = DestroyIcon(icon);
    }
}

pub fn notify_balloon(hwnd: HWND, title: &str, body: &str) {
    // SAFETY: `nid` is a live local with `cbSize` set and fixed UTF-16 buffers filled safely.
    unsafe {
        let mut nid = base_nid(hwnd);
        nid.uFlags |= NIF_INFO;
        nid.dwInfoFlags = NIIF_WARNING;
        copy_wide(title, &mut nid.szInfoTitle);
        copy_wide(body, &mut nid.szInfo);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn remove(hwnd: HWND) {
    // SAFETY: `nid` is a live local with `cbSize` set; Windows validates `hwnd`.
    unsafe {
        let nid = base_nid(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn copy_wide(text: &str, buffer: &mut [u16]) {
    if buffer.is_empty() {
        return;
    }
    buffer.fill(0);
    let max_units = buffer.len() - 1;
    for (slot, unit) in buffer.iter_mut().take(max_units).zip(text.encode_utf16()) {
        *slot = unit;
    }
}
