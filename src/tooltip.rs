//! Explorer-style native hover tooltip with Traditional Chinese usage & reset countdowns.
#![allow(unsafe_code, reason = "calls Win32 Common Controls tooltip APIs")]

use std::cell::RefCell;
use std::time::SystemTime;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, SetWindowTheme, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW,
    TTF_TRACK, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE, TTM_TRACKPOSITION,
    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, KillTimer, SendMessageW, SetTimer, WINDOW_STYLE,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::models::{AppUsageData, UsageSection};
use crate::native_interop::{get_window_rect_safe, wide_str};
use crate::poller::PollFailure;
use crate::providers::{ProviderId, ProviderSet};

pub const TIMER_TOOLTIP_REFRESH: usize = 15;

thread_local! {
    static TOOLTIP: RefCell<Option<WidgetTooltip>> = const { RefCell::new(None) };
}

struct WidgetTooltip {
    window: HWND,
    owner: HWND,
    controller: HWND,
    text: Vec<u16>,
    dark: bool,
}

impl WidgetTooltip {
    fn tool_info(&mut self) -> TTTOOLINFOW {
        TTTOOLINFOW {
            cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_TRACK,
            hwnd: self.owner,
            uId: 1,
            lpszText: PWSTR(self.text.as_mut_ptr()),
            ..Default::default()
        }
    }
}

impl Drop for WidgetTooltip {
    fn drop(&mut self) {
        // SAFETY: tooltip is owned and dropped exclusively on the UI thread.
        unsafe {
            let _ = KillTimer(Some(self.controller), TIMER_TOOLTIP_REFRESH);
            let _ = DestroyWindow(self.window);
        }
    }
}

pub fn format_reset_countdown_zh(reset: SystemTime, now: SystemTime) -> String {
    let seconds = reset.duration_since(now).unwrap_or_default().as_secs();
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3_600;
    let minutes = seconds % 3_600 / 60;
    if days > 0 {
        format!("{days}天 {hours}時")
    } else if hours > 0 {
        format!("{hours}時 {minutes}分")
    } else if minutes > 0 {
        format!("{minutes}分")
    } else if seconds > 0 {
        format!("{seconds}秒")
    } else {
        "即將重置".into()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_summary_text(
    data: Option<&AppUsageData>,
    failure: Option<PollFailure>,
    providers: ProviderSet,
    countdown: bool,
    show_agy_gemini: bool,
    show_agy_external: bool,
    poll_ok: bool,
    detailed_at: Option<SystemTime>,
) -> String {
    let mut errors = Vec::new();
    if let Some(data) = data {
        let mut accounts: Vec<_> = data
            .accounts
            .iter()
            .filter(|a| providers.contains(a.provider) && a.profile.enabled)
            .filter_map(|a| a.error.map(|e| (a, e)))
            .collect();
        accounts.sort_by_key(|(a, _)| !a.selected);
        for (account, error) in accounts {
            errors.push(format!(
                "{} ({}): {}",
                account.provider.descriptor().display_name,
                account.profile.name,
                error.message_zh_tw()
            ));
        }
    }
    if let Some(f) = failure.filter(|f| providers.contains(f.provider)) {
        let already = data.is_some_and(|d| {
            d.accounts
                .iter()
                .any(|a| a.provider == f.provider && a.error.is_some())
        });
        if !already {
            errors.push(format!(
                "{}: {}",
                f.provider.descriptor().display_name,
                f.error.message_zh_tw()
            ));
        }
    }
    if !errors.is_empty() && !poll_ok {
        return errors.join("\n");
    }

    let Some(data) = data.filter(|_| poll_ok) else {
        return "正在讀取用量資料…".into();
    };

    let shown = |pct: f64| if countdown { 100.0 - pct } else { pct };
    let fmt_section = |sec: &UsageSection| -> String {
        if !sec.available {
            return "--".into();
        }
        if let Some(now) = detailed_at {
            let pct = format!("{:.1}%", shown(sec.percentage));
            match sec.resets_at {
                Some(reset) => format!("{pct} ({})", format_reset_countdown_zh(reset, now)),
                None => pct,
            }
        } else {
            format!("{:.0}%", shown(sec.percentage))
        }
    };

    let mut lines = Vec::new();
    for provider in providers.iter() {
        if provider == ProviderId::Antigravity {
            if show_agy_gemini {
                if let Some(usage) = data.get(ProviderId::Antigravity) {
                    let s_label = usage.session_label.as_deref().unwrap_or("5h");
                    let w_label = usage.weekly_label.as_deref().unwrap_or("7d");
                    lines.push(format!(
                        "Antigravity (Gemini) {s_label}: {} | {w_label}: {}",
                        fmt_section(&usage.session),
                        fmt_section(&usage.weekly),
                    ));
                }
            }
            if show_agy_external {
                if let Some(usage) = data.antigravity_external() {
                    let s_label = usage.session_label.as_deref().unwrap_or("5h");
                    let w_label = usage.weekly_label.as_deref().unwrap_or("7d");
                    lines.push(format!(
                        "Antigravity (Claude/GPT) {s_label}: {} | {w_label}: {}",
                        fmt_section(&usage.session),
                        fmt_section(&usage.weekly),
                    ));
                } else if data.get(ProviderId::Antigravity).is_some() {
                    lines.push("Antigravity (Claude/GPT): --".into());
                }
            }
        } else {
            let Some(usage) = data.get(provider) else {
                continue;
            };
            let name = provider.descriptor().display_name;
            let s_label = usage.session_label.as_deref().unwrap_or("5h");
            let w_label = usage.weekly_label.as_deref().unwrap_or("7d");
            if provider == ProviderId::Claude && !usage.session.available {
                lines.push(format!("{name} {w_label}: {}", fmt_section(&usage.weekly)));
            } else {
                lines.push(format!(
                    "{name} {s_label}: {} | {w_label}: {}",
                    fmt_section(&usage.session),
                    fmt_section(&usage.weekly),
                ));
            }
        }
    }
    if !errors.is_empty() {
        lines.extend(errors);
    }
    if lines.is_empty() {
        "Usage Monitor Lite".into()
    } else {
        lines.join("\n")
    }
}

fn cursor_over(owner: HWND) -> Option<POINT> {
    let rect = get_window_rect_safe(owner)?;
    let mut pt = POINT::default();
    // SAFETY: `pt` is a live local out-pointer.
    let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
    (ok && pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom)
        .then_some(pt)
}

fn apply_theme(window: HWND, dark: bool) {
    let class = wide_str(if dark {
        "DarkMode_Explorer"
    } else {
        "Explorer"
    });
    // SAFETY: `class` is a NUL-terminated wide string outliving the call.
    unsafe {
        let _ = SetWindowTheme(window, PCWSTR(class.as_ptr()), PCWSTR::null());
    }
}

pub fn show(owner: HWND, controller: HWND, text: &str, dark: bool) {
    hide();
    let Some(cursor) = cursor_over(owner) else {
        return;
    };
    // SAFETY: runs on the UI thread owning `owner` and `controller`; `controls`, `info`, and
    // `tooltip.text` stay alive across every SendMessageW call.
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        };
        if !InitCommonControlsEx(&controls).as_bool() {
            return;
        }
        let Ok(window) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            0,
            0,
            0,
            0,
            Some(controller),
            None,
            None,
            None,
        ) else {
            return;
        };
        let mut tooltip = WidgetTooltip {
            window,
            owner,
            controller,
            text: wide_str(text),
            dark,
        };
        apply_theme(window, dark);
        let info = tooltip.tool_info();
        if SendMessageW(
            window,
            TTM_ADDTOOLW,
            None,
            Some(LPARAM(&info as *const _ as isize)),
        )
        .0 == 0
        {
            return;
        }
        let dpi = GetDpiForWindow(owner).max(96);
        SendMessageW(
            window,
            TTM_SETMAXTIPWIDTH,
            None,
            Some(LPARAM((640 * dpi / 96) as isize)),
        );
        let x = cursor.x;
        let y = cursor.y + (20 * dpi / 96) as i32;
        let packed = (x as u32 & 0xffff) | ((y as u32 & 0xffff) << 16);
        SendMessageW(
            window,
            TTM_TRACKPOSITION,
            None,
            Some(LPARAM(packed as isize)),
        );
        SendMessageW(
            window,
            TTM_TRACKACTIVATE,
            Some(WPARAM(1)),
            Some(LPARAM(&info as *const _ as isize)),
        );
        SetTimer(Some(controller), TIMER_TOOLTIP_REFRESH, 1_000, None);
        TOOLTIP.with(|slot| {
            *slot.borrow_mut() = Some(tooltip);
        });
    }
}

pub fn refresh(text: &str, dark: bool) {
    let mut should_hide = false;
    TOOLTIP.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(tooltip) = slot.as_mut() else {
            return;
        };
        if cursor_over(tooltip.owner).is_none() {
            should_hide = true;
            return;
        }
        if tooltip.dark != dark {
            apply_theme(tooltip.window, dark);
            tooltip.dark = dark;
        }
        let next = wide_str(text);
        if tooltip.text != next {
            tooltip.text = next;
            let info = tooltip.tool_info();
            // SAFETY: `info.lpszText` points into `tooltip.text`, which lives for the call.
            unsafe {
                SendMessageW(
                    tooltip.window,
                    TTM_UPDATETIPTEXTW,
                    None,
                    Some(LPARAM(&info as *const _ as isize)),
                );
            }
        }
    });
    if should_hide {
        hide();
    }
}

pub fn visible() -> bool {
    TOOLTIP.with(|slot| slot.borrow().is_some())
}

pub fn hide() {
    let previous = TOOLTIP.with(|slot| slot.borrow_mut().take());
    drop(previous);
}
