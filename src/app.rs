//! Core Win32 application loop, taskbar child embedding, background polling, and zh-TW context menu.
#![allow(
    unsafe_code,
    reason = "calls Win32 windowing, timers, hooks, and menu APIs"
)]

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetParent, GetTopWindow, GetWindowRect, IsWindow,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
    CS_DBLCLKS, HWND_TOP, HWND_TOPMOST, IDC_ARROW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, SWP_NOACTIVATE, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_SETTINGCHANGE,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::app_settings::{
    self, SettingsFile, WidgetStyle, POLL_15_MIN, POLL_1_HOUR, POLL_1_MIN, POLL_30_SEC, POLL_5_MIN,
};
use crate::classic_render::{self, RenderParams};
use crate::diagnose;
use crate::models::AppUsageData;
use crate::native_interop::{
    self, wide_str, WM_APP_TRAY, WM_APP_TRAY_REPOSITION, WM_APP_USAGE_UPDATED,
};
use crate::poller::{self, CredentialWatchMode, CredentialWatchSnapshot, PollFailure};
use crate::providers::ProviderId;
use crate::{startup, theme, tooltip, tray};

const CONTROLLER_CLASS: &str = "UsageMonitorLiteController";
const SURFACE_CLASS: &str = "UsageMonitorLiteSurface";
const SINGLE_INSTANCE_MUTEX: &str = r"Local\UsageMonitorLite_SingleInstance";

const TIMER_POLL: usize = 1;
const TIMER_COUNTDOWN: usize = 2;
const TIMER_RESET_POLL: usize = 3;
const TIMER_RECONCILE: usize = 4;
const TIMER_WATCHDOG: usize = 5;
const TIMER_TRAY_REPOSITION: usize = 6;
const TIMER_CROSSFADE_SCHEDULE: usize = 7;
const TIMER_CROSSFADE_ANIM: usize = 8;

const CROSSFADE_HOLD_MS: u32 = 4_000;
const CROSSFADE_STEP_MS: u32 = 33;
const CROSSFADE_STEP_DELTA: f64 = 0.1;

const WM_DPICHANGED_MSG: u32 = 0x02E0;
const WM_MOUSEHOVER: u32 = 0x02A1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const HOVER_DEFAULT: u32 = 0xFFFF_FFFF;
const WM_APP_TRAY_DISPATCH: u32 = WM_APP + 20;
const WM_APP_SHELL_READY: u32 = WM_APP + 21;
const RETRY_BASE_MS: u32 = 30_000;

// Context menu command IDs
const IDM_REFRESH: u32 = 100;
const IDM_PROVIDER_CLAUDE: u32 = 110;
const IDM_PROVIDER_CODEX: u32 = 111;
const IDM_PROVIDER_AGY_GEMINI: u32 = 112;
const IDM_PROVIDER_AGY_EXTERNAL: u32 = 113;
const IDM_STYLE_CLASSIC_V1: u32 = 115;
const IDM_STYLE_FLUENT_QUAD: u32 = 116;
const IDM_STYLE_CLASSIC_VERTICAL: u32 = 117;
const IDM_DOCK_TASKBAR: u32 = 118;
const IDM_COUNTDOWN: u32 = 120;
const IDM_LOCK_TASKBAR: u32 = 121;
const IDM_STARTUP: u32 = 122;
const IDM_FREQ_30S: u32 = 130;
const IDM_FREQ_1M: u32 = 131;
const IDM_FREQ_5M: u32 = 132;
const IDM_FREQ_15M: u32 = 133;
const IDM_FREQ_1H: u32 = 134;
const IDM_OPEN_SETTINGS: u32 = 140;
const IDM_QUIT: u32 = 150;

#[derive(Clone, Copy)]
struct SendHwnd(isize);

impl SendHwnd {
    fn from(hwnd: HWND) -> Self {
        Self(hwnd.0 as isize)
    }
    fn get(self) -> HWND {
        HWND(self.0 as *mut _)
    }
}

#[derive(Clone, Copy)]
struct SendHook(isize);

impl SendHook {
    fn from(hook: HWINEVENTHOOK) -> Self {
        Self(hook.0 as isize)
    }
    fn get(self) -> HWINEVENTHOOK {
        HWINEVENTHOOK(self.0 as *mut _)
    }
}

struct AppState {
    controller: SendHwnd,
    surface: SendHwnd,
    settings: SettingsFile,
    data: Option<AppUsageData>,
    last_poll_ok: bool,
    last_poll_failure: Option<PollFailure>,
    retry_count: u32,
    auth_paused: bool,
    auth_watch_mode: CredentialWatchMode,
    auth_watch_snapshot: CredentialWatchSnapshot,
    force_poll: bool,
    taskbar_hwnd: Option<SendHwnd>,
    tray_notify_hwnd: Option<SendHwnd>,
    win_event_hook: Option<SendHook>,
    floating_mode: bool,
    crossfade_gemini_opacity: f64,
    crossfade_target_gemini: bool,
    dragging: bool,
    drag_start_cursor_x: i32,
    drag_start_offset: i32,
    drag_anchor_dx: i32,
    drag_anchor_dy: i32,
}

static STATE: Mutex<Option<AppState>> = Mutex::new(None);
static CONTROLLER_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED_MSG: AtomicIsize = AtomicIsize::new(0);
static POLL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static POLL_PENDING: AtomicBool = AtomicBool::new(false);

fn lock_state() -> std::sync::MutexGuard<'static, Option<AppState>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn controller_hwnd() -> HWND {
    HWND(CONTROLLER_HWND.load(Ordering::Relaxed) as *mut _)
}

fn taskbar_created_msg() -> u32 {
    TASKBAR_CREATED_MSG.load(Ordering::Relaxed) as u32
}

pub fn run() {
    let mutex_name = wide_str(SINGLE_INSTANCE_MUTEX);
    // SAFETY: `mutex_name` is a NUL-terminated wide string outliving the call. The handle stays
    // open until process exit to enforce single-instance ownership.
    let _mutex = unsafe {
        let handle = CreateMutexW(None, false, PCWSTR::from_raw(mutex_name.as_ptr()));
        if handle.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            diagnose::log("another UsageMonitorLite instance is already running; exiting");
            return;
        }
        handle.ok()
    };

    let settings = app_settings::load_settings();
    diagnose::log("UsageMonitorLite starting");

    // SAFETY: registers window classes and creates message-loop windows owned by this thread.
    unsafe {
        let msg_name = wide_str("TaskbarCreated");
        let registered = RegisterWindowMessageW(PCWSTR::from_raw(msg_name.as_ptr()));
        TASKBAR_CREATED_MSG.store(registered as isize, Ordering::Relaxed);

        let Ok(instance) = GetModuleHandleW(PCWSTR::null()) else {
            return;
        };

        let ctrl_class = wide_str(CONTROLLER_CLASS);
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(controller_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR::from_raw(ctrl_class.as_ptr()),
            ..Default::default()
        });

        let surf_class = wide_str(SURFACE_CLASS);
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(surface_wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR::from_raw(surf_class.as_ptr()),
            ..Default::default()
        });

        let Ok(controller) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR::from_raw(ctrl_class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        CONTROLLER_HWND.store(controller.0 as isize, Ordering::Relaxed);

        let surface = create_surface_window();
        if surface.is_invalid() {
            let _ = DestroyWindow(controller);
            return;
        }

        let poll_interval_ms = settings.poll_interval_ms;
        {
            let mut guard = lock_state();
            *guard = Some(AppState {
                controller: SendHwnd::from(controller),
                surface: SendHwnd::from(surface),
                settings,
                data: None,
                last_poll_ok: false,
                last_poll_failure: None,
                retry_count: 0,
                auth_paused: false,
                auth_watch_mode: CredentialWatchMode::ActiveSource(ProviderId::Claude),
                auth_watch_snapshot: Vec::new(),
                force_poll: false,
                taskbar_hwnd: None,
                tray_notify_hwnd: None,
                win_event_hook: None,
                floating_mode: false,
                crossfade_gemini_opacity: 1.0,
                crossfade_target_gemini: true,
                dragging: false,
                drag_start_cursor_x: 0,
                drag_start_offset: 0,
                drag_anchor_dx: 0,
                drag_anchor_dy: 0,
            });
        }

        attach_and_position();
        render_widget();
        let _ = ShowWindow(surface, SW_SHOWNOACTIVATE);
        sync_tray();
        sync_crossfade_timer();

        SetTimer(Some(controller), TIMER_POLL, poll_interval_ms, None);
        SetTimer(Some(controller), TIMER_WATCHDOG, 3_000, None);
        request_poll(true);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn create_surface_window() -> HWND {
    let Ok(instance) = GetModuleHandleW(PCWSTR::null()) else {
        return HWND::default();
    };
    let surf_class = wide_str(SURFACE_CLASS);
    CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        PCWSTR::from_raw(surf_class.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        Some(instance.into()),
        None,
    )
    .unwrap_or_default()
}

fn find_target_taskbar(
    preferred_device: Option<&str>,
) -> Option<(native_interop::TaskbarWindow, f64)> {
    let displays = native_interop::find_monitors();
    let taskbars = native_interop::find_taskbars();
    if taskbars.is_empty() {
        return None;
    }
    let display = preferred_device
        .and_then(|dev| {
            displays
                .iter()
                .find(|d| native_interop::monitor_device_name(d.handle).as_deref() == Some(dev))
        })
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first())
        .copied();

    let taskbar = display
        .and_then(|d| native_interop::taskbar_for_monitor(&taskbars, &displays, d.handle).copied())
        .or_else(|| taskbars.iter().find(|t| t.primary).copied())
        .or_else(|| taskbars.first().copied())?;

    let scale = display.map(monitor_scale).unwrap_or_else(system_scale);
    Some((taskbar, scale))
}

fn monitor_scale(display: native_interop::DisplayMonitor) -> f64 {
    let mut dpi_x = 96;
    let mut dpi_y = 96;
    // SAFETY: `display.handle` comes from EnumDisplayMonitors; out-pointers are live locals.
    if unsafe { GetDpiForMonitor(display.handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .is_ok()
        && dpi_x > 0
    {
        (dpi_x as f64 / 96.0).clamp(0.5, 4.0)
    } else {
        system_scale()
    }
}

fn system_scale() -> f64 {
    // SAFETY: GetDpiForSystem takes no arguments.
    let dpi = unsafe { GetDpiForSystem() };
    if dpi > 0 {
        (dpi as f64 / 96.0).clamp(0.5, 4.0)
    } else {
        1.0
    }
}

fn current_scale(surface: HWND, preferred_device: Option<&str>) -> f64 {
    // SAFETY: GetDpiForWindow validates the handle and returns 0 if invalid.
    let dpi = unsafe { GetDpiForWindow(surface) };
    if dpi > 0 {
        (dpi as f64 / 96.0).clamp(0.5, 4.0)
    } else {
        find_target_taskbar(preferred_device)
            .map(|(_, s)| s)
            .unwrap_or_else(system_scale)
    }
}

fn attach_and_position() {
    let (
        surface,
        style,
        preferred_device,
        provider_count,
        tray_offset,
        user_floating,
        float_x,
        float_y,
        dragging,
        old_taskbar,
        old_hook,
    ) = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return;
        };
        (
            s.surface.get(),
            s.settings.style,
            s.settings.monitor_device.clone(),
            s.settings.enabled_providers().len(),
            s.settings.tray_offset,
            s.settings.floating,
            s.settings.float_x,
            s.settings.float_y,
            s.dragging,
            s.taskbar_hwnd.map(SendHwnd::get),
            s.win_event_hook.map(SendHook::get),
        )
    };
    if dragging {
        return;
    }

    let Some((taskbar, scale)) = find_target_taskbar(preferred_device.as_deref()) else {
        return;
    };

    let horizontal = native_interop::is_taskbar_horizontal(taskbar.rect);
    let forced_floating = style == WidgetStyle::ClassicVertical && horizontal;
    let floating = user_floating || forced_floating;

    let tray_notify = native_interop::find_child_window(taskbar.hwnd, "TrayNotifyWnd");
    if old_taskbar != Some(taskbar.hwnd) || old_hook.is_none() {
        if let Some(hook) = old_hook {
            native_interop::unhook_win_event(hook);
        }
        let thread_id = tray_notify
            .map(native_interop::get_window_thread_id)
            .filter(|&id| id != 0)
            .unwrap_or_else(|| native_interop::get_window_thread_id(taskbar.hwnd));
        let new_hook = if thread_id != 0 {
            native_interop::set_tray_event_hook(thread_id, tray_win_event_proc)
        } else {
            None
        };
        if let Some(s) = lock_state().as_mut() {
            s.taskbar_hwnd = Some(SendHwnd::from(taskbar.hwnd));
            s.tray_notify_hwnd = tray_notify.map(SendHwnd::from);
            s.win_event_hook = new_hook.map(SendHook::from);
        }
    }
    if let Some(s) = lock_state().as_mut() {
        s.floating_mode = floating;
    }

    let (w, h) = classic_render::physical_dimensions(style, provider_count, floating, scale);
    let (w, h) = (w as i32, h as i32);
    let tray_rect = tray_notify.and_then(native_interop::get_window_rect_safe);

    if floating {
        native_interop::make_popup(surface, true);
        let (x, y) = if user_floating && (float_x != 0 || float_y != 0) {
            clamp_floating_to_monitors(float_x, float_y, w, h)
        } else {
            let margin = (8.0 * scale).round() as i32;
            let anchor_right = taskbar.rect.right - margin;
            let max_offset = (anchor_right - taskbar.rect.left - w).max(0);
            let clamped = tray_offset.clamp(0, max_offset);
            (
                anchor_right - w - clamped,
                (taskbar.rect.top - h - margin).max(0),
            )
        };
        // SAFETY: SetWindowPos validates `surface`.
        unsafe {
            let _ = SetWindowPos(surface, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        }
        return;
    }

    native_interop::embed_as_child(surface, taskbar.hwnd);

    let (screen_x, screen_y, clamped_offset) =
        compute_taskbar_position(taskbar.rect, tray_rect, w, h, tray_offset);

    if clamped_offset != tray_offset {
        let to_save = {
            let mut guard = lock_state();
            guard.as_mut().map(|s| {
                s.settings.tray_offset = clamped_offset;
                s.settings.clone()
            })
        };
        if let Some(settings) = to_save {
            let _ = app_settings::save_settings(&settings);
        }
    }

    let mut pt = [POINT {
        x: screen_x,
        y: screen_y,
    }];
    // SAFETY: `pt` is a live one-element array; Windows validates `taskbar.hwnd`.
    unsafe {
        MapWindowPoints(None, Some(taskbar.hwnd), &mut pt);
        let already_placed = is_already_placed(surface, taskbar.hwnd, pt[0], w, h);
        if !already_placed {
            let _ = SetWindowPos(
                surface,
                Some(HWND_TOP),
                pt[0].x,
                pt[0].y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
    }
}

unsafe fn is_already_placed(hwnd: HWND, parent: HWND, origin: POINT, w: i32, h: i32) -> bool {
    if GetTopWindow(Some(parent)).ok() != Some(hwnd) {
        return false;
    }
    let Some(rect) = native_interop::get_window_rect_safe(hwnd) else {
        return false;
    };
    let mut current = [POINT {
        x: rect.left,
        y: rect.top,
    }];
    MapWindowPoints(None, Some(parent), &mut current);
    current[0].x == origin.x
        && current[0].y == origin.y
        && rect.right - rect.left == w
        && rect.bottom - rect.top == h
}

fn clamp_floating_to_monitors(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let displays = native_interop::find_monitors();
    if displays.is_empty() {
        return (x, y);
    }
    let visible = displays.iter().any(|d| {
        x + w > d.rect.left + 16
            && x < d.rect.right - 16
            && y + h > d.rect.top + 16
            && y < d.rect.bottom - 16
    });
    if visible {
        (x, y)
    } else {
        let primary = displays.iter().find(|d| d.primary).unwrap_or(&displays[0]);
        let cx = x.clamp(
            primary.rect.left,
            (primary.rect.right - w).max(primary.rect.left),
        );
        let cy = y.clamp(
            primary.rect.top,
            (primary.rect.bottom - h).max(primary.rect.top),
        );
        (cx, cy)
    }
}

fn compute_taskbar_position(
    taskbar: RECT,
    tray: Option<RECT>,
    width: i32,
    height: i32,
    offset: i32,
) -> (i32, i32, i32) {
    let horizontal = native_interop::is_taskbar_horizontal(taskbar);
    let tray_left = tray.map(|t| t.left).unwrap_or(taskbar.right);
    let tray_top = tray.map(|t| t.top).unwrap_or(taskbar.bottom);
    if horizontal {
        let max_offset = (tray_left - taskbar.left - width).max(0);
        let clamped = offset.clamp(0, max_offset);
        let x = tray_left - width - clamped;
        let bar_h = taskbar.bottom - taskbar.top;
        let y = taskbar.top + (bar_h - height) / 2;
        (x, y, clamped)
    } else {
        let max_offset = (tray_top - taskbar.top - height).max(0);
        let clamped = offset.clamp(0, max_offset);
        let bar_w = taskbar.right - taskbar.left;
        let x = taskbar.left + (bar_w - width) / 2;
        let y = tray_top - height - clamped;
        (x, y, clamped)
    }
}

fn render_widget() {
    let (surface, data, params) = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return;
        };
        let scale = current_scale(s.surface.get(), s.settings.monitor_device.as_deref());
        let has_error = !s.last_poll_ok && s.last_poll_failure.is_some();
        (
            s.surface.get(),
            s.data.clone(),
            RenderParams {
                style: s.settings.style,
                providers: s.settings.enabled_providers(),
                show_antigravity_gemini: s.settings.antigravity_gemini_enabled(),
                show_antigravity_external: s.settings.antigravity_external_enabled(),
                crossfade_gemini_opacity: s.crossfade_gemini_opacity,
                floating_card: s.floating_mode,
                countdown: s.settings.usage_countdown,
                dark_mode: theme::is_dark_mode(),
                poll_ok: s.last_poll_ok,
                has_error,
                scale,
                now: SystemTime::now(),
            },
        )
    };
    let frame = classic_render::render(data.as_ref(), params);
    classic_render::present_to_layered_window(surface, &frame);
    schedule_countdown_timer(data.as_ref());
}

fn sync_crossfade_timer() {
    let ctrl = controller_hwnd();
    if ctrl.is_invalid() {
        return;
    }
    let needs_crossfade = {
        let mut guard = lock_state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let active = s.settings.style == WidgetStyle::FluentQuad
            && s.settings.antigravity_gemini_enabled()
            && s.settings.antigravity_external_enabled();
        if !active {
            s.crossfade_gemini_opacity = 1.0;
            s.crossfade_target_gemini = true;
        }
        active
    };
    // SAFETY: SetTimer/KillTimer take only integer IDs.
    unsafe {
        let _ = KillTimer(Some(ctrl), TIMER_CROSSFADE_ANIM);
        if needs_crossfade {
            SetTimer(
                Some(ctrl),
                TIMER_CROSSFADE_SCHEDULE,
                CROSSFADE_HOLD_MS,
                None,
            );
        } else {
            let _ = KillTimer(Some(ctrl), TIMER_CROSSFADE_SCHEDULE);
        }
    }
}

fn step_crossfade(ctrl: HWND) {
    let done = {
        let mut guard = lock_state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        if s.crossfade_target_gemini {
            s.crossfade_gemini_opacity =
                (s.crossfade_gemini_opacity + CROSSFADE_STEP_DELTA).min(1.0);
            s.crossfade_gemini_opacity >= 1.0
        } else {
            s.crossfade_gemini_opacity =
                (s.crossfade_gemini_opacity - CROSSFADE_STEP_DELTA).max(0.0);
            s.crossfade_gemini_opacity <= 0.0
        }
    };
    render_widget();
    if done {
        // SAFETY: KillTimer takes only integer ID.
        unsafe {
            let _ = KillTimer(Some(ctrl), TIMER_CROSSFADE_ANIM);
        }
    }
}

fn schedule_countdown_timer(data: Option<&AppUsageData>) {
    let ctrl = controller_hwnd();
    if ctrl.is_invalid() {
        return;
    }
    let next_ms = data
        .into_iter()
        .flat_map(AppUsageData::all_usage)
        .flat_map(|u| u.sections())
        .filter_map(|s| poller::time_until_display_change(s.resets_at))
        .min()
        .map(|d| (d.as_millis().min(60_000) as u32).max(1_000));

    // SAFETY: SetTimer/KillTimer take only HWND and integer ID/interval.
    unsafe {
        let _ = KillTimer(Some(ctrl), TIMER_COUNTDOWN);
        if let Some(ms) = next_ms {
            SetTimer(Some(ctrl), TIMER_COUNTDOWN, ms, None);
        }
    }
}

fn sync_tray() {
    let (ctrl, summary) = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return;
        };
        let text = tooltip::build_summary_text(
            s.data.as_ref(),
            s.last_poll_failure,
            s.settings.enabled_providers(),
            s.settings.usage_countdown,
            s.settings.antigravity_gemini_enabled(),
            s.settings.antigravity_external_enabled(),
            s.last_poll_ok,
            None,
        );
        (s.controller.get(), text)
    };
    tray::sync(ctrl, &summary);
}

fn detailed_tooltip_text() -> Option<(HWND, String, bool)> {
    let guard = lock_state();
    let s = guard.as_ref()?;
    if s.dragging {
        return None;
    }
    let text = tooltip::build_summary_text(
        s.data.as_ref(),
        s.last_poll_failure,
        s.settings.enabled_providers(),
        s.settings.usage_countdown,
        s.settings.antigravity_gemini_enabled(),
        s.settings.antigravity_external_enabled(),
        s.last_poll_ok,
        Some(SystemTime::now()),
    );
    Some((s.controller.get(), text, theme::is_dark_mode()))
}

fn reconcile_surface() {
    let (surface, taskbar, floating) = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return;
        };
        (
            s.surface.get(),
            s.taskbar_hwnd.map(SendHwnd::get),
            s.floating_mode,
        )
    };
    // SAFETY: IsWindow and GetParent validate window handles without dereferencing pointers.
    let (surface_alive, parent_ok) = unsafe {
        let surface_alive = IsWindow(Some(surface)).as_bool();
        let taskbar_alive = taskbar.is_some_and(|tb| IsWindow(Some(tb)).as_bool());
        let parent_ok = if floating {
            surface_alive && taskbar_alive
        } else {
            surface_alive && taskbar_alive && GetParent(surface).ok() == taskbar
        };
        (surface_alive, parent_ok)
    };

    if !surface_alive {
        // SAFETY: runs on the UI thread; recreates the layered surface window.
        let replacement = unsafe { create_surface_window() };
        if replacement.is_invalid() {
            return;
        }
        if let Some(s) = lock_state().as_mut() {
            s.surface = SendHwnd::from(replacement);
            s.taskbar_hwnd = None;
            s.tray_notify_hwnd = None;
            s.dragging = false;
        }
        attach_and_position();
        render_widget();
        // SAFETY: ShowWindow validates the handle.
        unsafe {
            let _ = ShowWindow(replacement, SW_SHOWNOACTIVATE);
        }
        return;
    }

    if !parent_ok {
        if let Some(s) = lock_state().as_mut() {
            s.taskbar_hwnd = None;
            s.tray_notify_hwnd = None;
        }
        attach_and_position();
        render_widget();
        // SAFETY: ShowWindow validates the handle.
        unsafe {
            let _ = ShowWindow(surface, SW_SHOWNOACTIVATE);
        }
    }
}

unsafe extern "system" fn tray_win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 {
        return;
    }
    let ctrl = controller_hwnd();
    if ctrl.is_invalid() {
        return;
    }
    let relevant = lock_state().as_ref().is_some_and(|s| {
        s.tray_notify_hwnd.map(SendHwnd::get) == Some(hwnd)
            || s.taskbar_hwnd.map(SendHwnd::get) == Some(hwnd)
    });
    if relevant {
        let _ = PostMessageW(Some(ctrl), WM_APP_TRAY_REPOSITION, WPARAM(0), LPARAM(0));
    }
}

fn request_poll(manual: bool) {
    if manual {
        if let Some(s) = lock_state().as_mut() {
            s.force_poll = true;
            s.auth_paused = false;
        }
    }
    if POLL_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if manual {
            POLL_PENDING.store(true, Ordering::Release);
        }
        return;
    }
    let ctrl = SendHwnd::from(controller_hwnd());
    std::thread::spawn(move || poll_worker(ctrl, !manual));
}

fn poll_worker(ctrl: SendHwnd, mut scheduled: bool) {
    loop {
        if !scheduled || scheduled_poll_needed() {
            do_poll_once(ctrl.get());
        }
        scheduled = false;
        if POLL_PENDING.swap(false, Ordering::AcqRel) {
            continue;
        }
        POLL_IN_FLIGHT.store(false, Ordering::Release);
        if !POLL_PENDING.swap(false, Ordering::AcqRel) {
            break;
        }
        if POLL_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            break;
        }
    }
}

fn scheduled_poll_needed() -> bool {
    let watch = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return false;
        };
        if !s.auth_paused {
            return true;
        }
        (s.auth_watch_mode, s.auth_watch_snapshot.clone())
    };
    poller::credential_watch_snapshot(watch.0) != watch.1
}

fn do_poll_once(ctrl: HWND) {
    let started = Instant::now();
    let (providers, accounts, previous, force) = {
        let mut guard = lock_state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        (
            s.settings.enabled_providers(),
            s.settings.accounts.clone(),
            s.data.clone(),
            std::mem::take(&mut s.force_poll),
        )
    };

    let result = poller::poll(providers, &accounts, previous.as_ref(), force, |update| {
        {
            let mut guard = lock_state();
            let Some(s) = guard.as_mut() else {
                return;
            };
            if s.settings.enabled_providers() != providers {
                return;
            }
            let merged =
                poller::merge_poll_progress(update, &s.data.clone().unwrap_or_default(), &accounts);
            s.data = Some(merged);
            s.last_poll_ok = true;
            s.last_poll_failure = None;
        }
        // SAFETY: PostMessageW posts an integer message to the controller HWND.
        unsafe {
            let _ = PostMessageW(Some(ctrl), WM_APP_USAGE_UPDATED, WPARAM(0), LPARAM(0));
        }
    });

    match result {
        Ok(data) => {
            let mut notify_auth: Vec<String> = Vec::new();
            {
                let mut guard = lock_state();
                let Some(s) = guard.as_mut() else {
                    return;
                };
                if s.settings.enabled_providers() != providers {
                    return;
                }
                let mut merged = match s.data.as_ref() {
                    Some(prev) => poller::carry_forward_failures(data, prev, providers),
                    None => data,
                };
                merged.select_accounts(&accounts);
                for acc in merged.new_auth_failures(previous.as_ref(), force) {
                    notify_auth.push(format!(
                        "{}: {}",
                        acc.provider.descriptor().display_name,
                        acc.error
                            .map(|e| e.message_zh_tw())
                            .unwrap_or_else(|| "請重新登入".into())
                    ));
                }
                let past_reset = poller::app_is_past_reset(&merged);
                s.data = Some(merged);
                s.last_poll_ok = true;
                s.last_poll_failure = None;
                s.auth_paused = false;
                s.auth_watch_snapshot.clear();
                if s.retry_count > 0 {
                    s.retry_count = 0;
                    // SAFETY: SetTimer uses integer interval only.
                    unsafe {
                        SetTimer(Some(ctrl), TIMER_POLL, s.settings.poll_interval_ms, None);
                    }
                }
                // SAFETY: KillTimer/SetTimer use integer IDs only.
                unsafe {
                    if past_reset {
                        SetTimer(Some(ctrl), TIMER_RESET_POLL, 15_000, None);
                    } else {
                        let _ = KillTimer(Some(ctrl), TIMER_RESET_POLL);
                    }
                }
            }
            if !notify_auth.is_empty() {
                tray::notify_balloon(ctrl, "請重新登入", &notify_auth.join("\n"));
            }
        }
        Err(failure) => {
            let auth_watch = if failure.error.is_auth() {
                let mode = CredentialWatchMode::ActiveSource(failure.provider);
                Some((mode, poller::credential_watch_snapshot(mode)))
            } else if failure.error == poller::PollError::NoCredentials {
                let mode = CredentialWatchMode::AllSources(failure.provider);
                Some((mode, poller::credential_watch_snapshot(mode)))
            } else {
                None
            };
            let mut should_notify = false;
            {
                let mut guard = lock_state();
                let Some(s) = guard.as_mut() else {
                    return;
                };
                if s.settings.enabled_providers() != providers {
                    return;
                }
                if failure.error.is_transient() {
                    if let Some(prev) = s.data.as_ref() {
                        s.data = Some(poller::carry_forward_failures(
                            AppUsageData::default(),
                            prev,
                            providers,
                        ));
                    }
                }
                s.last_poll_ok = false;
                s.last_poll_failure = Some(failure);
                match auth_watch {
                    Some((mode, snapshot)) => {
                        if s.retry_count == 0 || force {
                            should_notify = true;
                        }
                        s.auth_paused = true;
                        s.auth_watch_mode = mode;
                        s.auth_watch_snapshot = snapshot;
                        s.retry_count = s.retry_count.saturating_add(1);
                        // SAFETY: SetTimer/KillTimer take only integer IDs.
                        unsafe {
                            let _ = KillTimer(Some(ctrl), TIMER_RESET_POLL);
                            SetTimer(Some(ctrl), TIMER_POLL, s.settings.poll_interval_ms, None);
                        }
                    }
                    None => {
                        s.auth_paused = false;
                        s.retry_count = s.retry_count.saturating_add(1);
                        let shift = (s.retry_count - 1).min(8);
                        let backoff = RETRY_BASE_MS
                            .saturating_mul(1u32 << shift)
                            .min(s.settings.poll_interval_ms);
                        let retry_ms = poller::retry_delay_ms(backoff, started);
                        // SAFETY: SetTimer/KillTimer take only integer IDs.
                        unsafe {
                            let _ = KillTimer(Some(ctrl), TIMER_RESET_POLL);
                            SetTimer(Some(ctrl), TIMER_POLL, retry_ms, None);
                        }
                    }
                }
            }
            if should_notify {
                tray::notify_balloon(
                    ctrl,
                    failure.provider.descriptor().display_name,
                    &failure.error.message_zh_tw(),
                );
            }
        }
    }

    // SAFETY: PostMessageW posts an integer message to the controller HWND.
    unsafe {
        let _ = PostMessageW(Some(ctrl), WM_APP_USAGE_UPDATED, WPARAM(0), LPARAM(0));
    }
}

fn show_context_menu(owner: HWND) {
    tooltip::hide();
    let settings = {
        let guard = lock_state();
        let Some(s) = guard.as_ref() else {
            return;
        };
        s.settings.clone()
    };
    let startup_on = startup::is_startup_enabled();
    let enabled_count = settings.enabled_providers().len();

    // SAFETY: menus are created, shown via TrackPopupMenu (TPM_RETURNCMD), and destroyed here.
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let Ok(style_menu) = CreatePopupMenu() else {
            let _ = DestroyMenu(menu);
            return;
        };
        let Ok(freq_menu) = CreatePopupMenu() else {
            let _ = DestroyMenu(style_menu);
            let _ = DestroyMenu(menu);
            return;
        };

        let add_item = |hmenu, id: u32, text: &str, checked: bool, disabled: bool| {
            let mut flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            if disabled {
                flags |= MF_GRAYED;
            }
            let wide = wide_str(text);
            let _ = AppendMenuW(hmenu, flags, id as usize, PCWSTR::from_raw(wide.as_ptr()));
        };

        add_item(menu, IDM_REFRESH, "立即重新整理", false, false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let only_claude = enabled_count == 1 && settings.show_claude_code;
        let only_codex = enabled_count == 1 && settings.show_codex;
        let agy_gemini = settings.antigravity_gemini_enabled();
        let agy_external = settings.antigravity_external_enabled();
        let only_agy_gemini =
            !settings.show_claude_code && !settings.show_codex && agy_gemini && !agy_external;
        let only_agy_external =
            !settings.show_claude_code && !settings.show_codex && !agy_gemini && agy_external;

        add_item(
            menu,
            IDM_PROVIDER_CLAUDE,
            "Claude Code",
            settings.show_claude_code,
            only_claude,
        );
        add_item(
            menu,
            IDM_PROVIDER_CODEX,
            "Codex",
            settings.show_codex,
            only_codex,
        );
        add_item(
            menu,
            IDM_PROVIDER_AGY_GEMINI,
            "Antigravity (Gemini)",
            agy_gemini,
            only_agy_gemini,
        );
        add_item(
            menu,
            IDM_PROVIDER_AGY_EXTERNAL,
            "Antigravity (Claude/GPT)",
            agy_external,
            only_agy_external,
        );

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        add_item(
            style_menu,
            IDM_STYLE_CLASSIC_V1,
            "Classic v1（經典橫向）",
            settings.style == WidgetStyle::ClassicV1,
            false,
        );
        add_item(
            style_menu,
            IDM_STYLE_FLUENT_QUAD,
            "Compact Fluent Quad（Win11 精簡）",
            settings.style == WidgetStyle::FluentQuad,
            false,
        );
        add_item(
            style_menu,
            IDM_STYLE_CLASSIC_VERTICAL,
            "Classic Vertical（經典垂直）",
            settings.style == WidgetStyle::ClassicVertical,
            false,
        );
        let style_title = wide_str("外觀樣式");
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            style_menu.0 as usize,
            PCWSTR::from_raw(style_title.as_ptr()),
        );

        add_item(
            menu,
            IDM_COUNTDOWN,
            "顯示剩餘額度（倒數模式）",
            settings.usage_countdown,
            false,
        );

        add_item(
            freq_menu,
            IDM_FREQ_30S,
            "30 秒",
            settings.poll_interval_ms == POLL_30_SEC,
            false,
        );
        add_item(
            freq_menu,
            IDM_FREQ_1M,
            "1 分鐘",
            settings.poll_interval_ms == POLL_1_MIN,
            false,
        );
        add_item(
            freq_menu,
            IDM_FREQ_5M,
            "5 分鐘",
            settings.poll_interval_ms == POLL_5_MIN,
            false,
        );
        add_item(
            freq_menu,
            IDM_FREQ_15M,
            "15 分鐘",
            settings.poll_interval_ms == POLL_15_MIN,
            false,
        );
        add_item(
            freq_menu,
            IDM_FREQ_1H,
            "1 小時",
            settings.poll_interval_ms == POLL_1_HOUR,
            false,
        );
        let freq_title = wide_str("更新頻率");
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            freq_menu.0 as usize,
            PCWSTR::from_raw(freq_title.as_ptr()),
        );

        add_item(
            menu,
            IDM_LOCK_TASKBAR,
            "鎖定位置",
            settings.lock_taskbar,
            false,
        );
        if settings.floating && settings.style != WidgetStyle::ClassicVertical {
            add_item(menu, IDM_DOCK_TASKBAR, "歸位回工作列", false, false);
        }
        add_item(menu, IDM_STARTUP, "開機時自動啟動", startup_on, false);

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(
            menu,
            IDM_OPEN_SETTINGS,
            "開啟設定檔 (settings.json)",
            false,
            false,
        );
        add_item(menu, IDM_QUIT, "結束", false, false);

        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            cursor.x,
            cursor.y,
            Some(0),
            owner,
            None,
        )
        .0 as u32;
        let _ = DestroyMenu(menu);
        chosen
    };

    handle_menu_command(cmd);
}

fn handle_menu_command(cmd: u32) {
    match cmd {
        0 => {}
        IDM_REFRESH => request_poll(true),
        IDM_PROVIDER_CLAUDE => update_settings_and_refresh(
            |s| {
                let _ = s.toggle_provider(ProviderId::Claude);
            },
            true,
        ),
        IDM_PROVIDER_CODEX => update_settings_and_refresh(
            |s| {
                let _ = s.toggle_provider(ProviderId::Codex);
            },
            true,
        ),
        IDM_PROVIDER_AGY_GEMINI => update_settings_and_refresh(
            |s| {
                let _ = s.toggle_antigravity_gemini();
            },
            true,
        ),
        IDM_PROVIDER_AGY_EXTERNAL => update_settings_and_refresh(
            |s| {
                let _ = s.toggle_antigravity_external();
            },
            true,
        ),
        IDM_STYLE_CLASSIC_V1 => {
            update_settings_and_refresh(|s| s.style = WidgetStyle::ClassicV1, false)
        }
        IDM_STYLE_FLUENT_QUAD => {
            update_settings_and_refresh(|s| s.style = WidgetStyle::FluentQuad, false)
        }
        IDM_STYLE_CLASSIC_VERTICAL => {
            update_settings_and_refresh(|s| s.style = WidgetStyle::ClassicVertical, false)
        }
        IDM_DOCK_TASKBAR => update_settings_and_refresh(
            |s| {
                s.floating = false;
            },
            false,
        ),
        IDM_COUNTDOWN => update_settings_and_refresh(
            |s| {
                s.usage_countdown = !s.usage_countdown;
            },
            false,
        ),
        IDM_LOCK_TASKBAR => update_settings_and_refresh(
            |s| {
                s.lock_taskbar = !s.lock_taskbar;
            },
            false,
        ),
        IDM_STARTUP => {
            let enabled = startup::is_startup_enabled();
            startup::set_startup_enabled(!enabled);
        }
        IDM_FREQ_30S => set_poll_interval(POLL_30_SEC),
        IDM_FREQ_1M => set_poll_interval(POLL_1_MIN),
        IDM_FREQ_5M => set_poll_interval(POLL_5_MIN),
        IDM_FREQ_15M => set_poll_interval(POLL_15_MIN),
        IDM_FREQ_1H => set_poll_interval(POLL_1_HOUR),
        IDM_OPEN_SETTINGS => {
            let path = app_settings::settings_path();
            if !path.is_file() {
                if let Some(s) = lock_state().as_ref() {
                    let _ = app_settings::save_settings(&s.settings);
                }
            }
            let _ = native_interop::open_local_file(Some(controller_hwnd()), &path);
        }
        IDM_QUIT => {
            // SAFETY: PostMessageW posts WM_CLOSE to the controller window.
            unsafe {
                let _ = PostMessageW(Some(controller_hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        _ => {}
    }
}

fn set_poll_interval(ms: u32) {
    update_settings_and_refresh(|s| s.poll_interval_ms = ms, false);
    // SAFETY: SetTimer takes only integer interval.
    unsafe {
        SetTimer(Some(controller_hwnd()), TIMER_POLL, ms, None);
    }
}

fn update_settings_and_refresh(mutate: impl FnOnce(&mut SettingsFile), repoll: bool) {
    let saved = {
        let mut guard = lock_state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        mutate(&mut s.settings);
        s.settings.normalize();
        s.settings.clone()
    };
    let _ = app_settings::save_settings(&saved);
    sync_crossfade_timer();
    attach_and_position();
    render_widget();
    sync_tray();
    if repoll {
        request_poll(true);
    }
}

unsafe extern "system" fn controller_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            CONTROLLER_HWND.store(0, Ordering::Relaxed);
            tooltip::hide();
            let (hook, surface) = {
                let mut guard = lock_state();
                match guard.take() {
                    Some(s) => (s.win_event_hook, Some(s.surface)),
                    None => (None, None),
                }
            };
            if let Some(hook) = hook {
                native_interop::unhook_win_event(hook.get());
            }
            if let Some(surface) = surface {
                if IsWindow(Some(surface.get())).as_bool() {
                    let _ = DestroyWindow(surface.get());
                }
            }
            tray::remove(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_APP_USAGE_UPDATED => {
            attach_and_position();
            render_widget();
            sync_tray();
            if tooltip::visible() {
                if let Some((_, text, dark)) = detailed_tooltip_text() {
                    tooltip::refresh(&text, dark);
                }
            }
            native_interop::trim_working_set();
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let _ = PostMessageW(Some(hwnd), WM_APP_TRAY_DISPATCH, wparam, lparam);
            LRESULT(0)
        }
        WM_APP_TRAY_DISPATCH => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_TRAY_REPOSITION => {
            SetTimer(Some(hwnd), TIMER_TRAY_REPOSITION, 40, None);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
            SetTimer(Some(hwnd), TIMER_RECONCILE, 80, None);
            LRESULT(0)
        }
        _ if msg != 0 && msg == taskbar_created_msg() => {
            let _ = PostMessageW(Some(hwnd), WM_APP_SHELL_READY, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        WM_APP_SHELL_READY => {
            sync_tray();
            if let Some(s) = lock_state().as_mut() {
                s.taskbar_hwnd = None;
                s.tray_notify_hwnd = None;
            }
            SetTimer(Some(hwnd), TIMER_RECONCILE, 150, None);
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_POLL => request_poll(false),
                TIMER_RESET_POLL => {
                    let _ = KillTimer(Some(hwnd), TIMER_RESET_POLL);
                    request_poll(false);
                }
                TIMER_COUNTDOWN => {
                    render_widget();
                    let past = lock_state()
                        .as_ref()
                        .and_then(|s| s.data.as_ref())
                        .is_some_and(poller::app_is_past_reset);
                    if past {
                        SetTimer(Some(hwnd), TIMER_RESET_POLL, 5_000, None);
                    }
                }
                TIMER_RECONCILE => {
                    let _ = KillTimer(Some(hwnd), TIMER_RECONCILE);
                    reconcile_surface();
                    attach_and_position();
                    render_widget();
                }
                TIMER_TRAY_REPOSITION => {
                    let _ = KillTimer(Some(hwnd), TIMER_TRAY_REPOSITION);
                    attach_and_position();
                }
                TIMER_WATCHDOG => {
                    reconcile_surface();
                }
                TIMER_CROSSFADE_SCHEDULE => {
                    if let Some(s) = lock_state().as_mut() {
                        s.crossfade_target_gemini = !s.crossfade_target_gemini;
                    }
                    SetTimer(Some(hwnd), TIMER_CROSSFADE_ANIM, CROSSFADE_STEP_MS, None);
                }
                TIMER_CROSSFADE_ANIM => {
                    step_crossfade(hwnd);
                }
                tooltip::TIMER_TOOLTIP_REFRESH => {
                    if let Some((_, text, dark)) = detailed_tooltip_text() {
                        tooltip::refresh(&text, dark);
                    } else {
                        tooltip::hide();
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn surface_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => LRESULT(0),
        WM_DPICHANGED_MSG => {
            attach_and_position();
            render_widget();
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_context_menu(controller_hwnd());
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let locked = lock_state()
                .as_ref()
                .is_none_or(|s| s.settings.lock_taskbar);
            if !locked {
                tooltip::hide();
                let mut cursor = POINT::default();
                let _ = GetCursorPos(&mut cursor);
                let rect = native_interop::get_window_rect_safe(hwnd).unwrap_or_default();
                if let Some(s) = lock_state().as_mut() {
                    s.dragging = true;
                    s.drag_start_cursor_x = cursor.x;
                    s.drag_start_offset = s.settings.tray_offset;
                    s.drag_anchor_dx = (cursor.x - rect.left).max(0);
                    s.drag_anchor_dy = (cursor.y - rect.top).max(0);
                }
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let dragging_info = lock_state().as_ref().and_then(|s| {
                s.dragging.then_some((
                    s.drag_start_cursor_x,
                    s.drag_start_offset,
                    s.drag_anchor_dx,
                    s.drag_anchor_dy,
                    s.floating_mode,
                    s.settings.style,
                    s.settings.enabled_providers().len(),
                    s.taskbar_hwnd.map(SendHwnd::get),
                    s.tray_notify_hwnd.map(SendHwnd::get),
                ))
            });
            if let Some((
                start_x,
                start_offset,
                anchor_dx,
                anchor_dy,
                floating,
                style,
                provider_count,
                taskbar_opt,
                tray_notify,
            )) = dragging_info
            {
                let mut cursor = POINT::default();
                if GetCursorPos(&mut cursor).is_ok() {
                    let taskbars = native_interop::find_taskbars();
                    let hovered_tb = taskbars.iter().find(|tb| {
                        cursor.x >= tb.rect.left
                            && cursor.x <= tb.rect.right
                            && cursor.y >= tb.rect.top
                            && cursor.y <= tb.rect.bottom
                    });

                    if !floating {
                        // Currently docked on taskbar: detach to floating if cursor leaves taskbar vertically by > 32px
                        let tb_rect = taskbar_opt.and_then(native_interop::get_taskbar_rect);
                        let pulled_away = tb_rect.is_some_and(|r| {
                            let pad = 32;
                            cursor.y < r.top - pad
                                || cursor.y > r.bottom + pad
                                || cursor.x < r.left - pad
                                || cursor.x > r.right + pad
                        });
                        if pulled_away {
                            let scale = current_scale(hwnd, None);
                            let (fw, fh) = classic_render::physical_dimensions(
                                style,
                                provider_count,
                                true,
                                scale,
                            );
                            let (fw, fh) = (fw as i32, fh as i32);
                            let new_dx = anchor_dx.clamp(8, (fw - 8).max(8));
                            let new_dy = anchor_dy.clamp(8, (fh - 8).max(8));
                            let x = cursor.x - new_dx;
                            let y = cursor.y - new_dy;
                            if let Some(s) = lock_state().as_mut() {
                                s.floating_mode = true;
                                s.settings.floating = true;
                                s.settings.float_x = x;
                                s.settings.float_y = y;
                                s.drag_anchor_dx = new_dx;
                                s.drag_anchor_dy = new_dy;
                            }
                            native_interop::make_popup(hwnd, true);
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                x,
                                y,
                                fw,
                                fh,
                                SWP_NOACTIVATE,
                            );
                            render_widget();
                        } else if let (Some(taskbar), Some(tb_rect)) = (taskbar_opt, tb_rect) {
                            let delta = start_x - cursor.x;
                            let desired = (start_offset + delta).max(0);
                            let mut rect = RECT::default();
                            if GetWindowRect(hwnd, &mut rect).is_ok() {
                                let w = rect.right - rect.left;
                                let h = rect.bottom - rect.top;
                                let tray_rect =
                                    tray_notify.and_then(native_interop::get_window_rect_safe);
                                let (sx, sy, clamped) =
                                    compute_taskbar_position(tb_rect, tray_rect, w, h, desired);
                                if let Some(s) = lock_state().as_mut() {
                                    s.settings.tray_offset = clamped;
                                }
                                let mut pt = [POINT { x: sx, y: sy }];
                                MapWindowPoints(None, Some(taskbar), &mut pt);
                                let _ = SetWindowPos(
                                    hwnd,
                                    Some(HWND_TOP),
                                    pt[0].x,
                                    pt[0].y,
                                    w,
                                    h,
                                    SWP_NOACTIVATE,
                                );
                            }
                        }
                    } else {
                        // Currently floating: snap back into taskbar if cursor drops onto a compatible taskbar!
                        let can_dock_tb = hovered_tb.filter(|tb| {
                            let horiz = native_interop::is_taskbar_horizontal(tb.rect);
                            !(style == WidgetStyle::ClassicVertical && horiz)
                        });
                        if let Some(tb) = can_dock_tb {
                            let scale = current_scale(hwnd, None);
                            let (dw, dh) = classic_render::physical_dimensions(
                                style,
                                provider_count,
                                false,
                                scale,
                            );
                            let (dw, dh) = (dw as i32, dh as i32);
                            let tray_w =
                                native_interop::find_child_window(tb.hwnd, "TrayNotifyWnd");
                            let tray_rect = tray_w.and_then(native_interop::get_window_rect_safe);
                            let tray_left = tray_rect.map(|t| t.left).unwrap_or(tb.rect.right);
                            let desired_offset = (tray_left - (cursor.x - anchor_dx) - dw).max(0);
                            let (sx, sy, clamped) = compute_taskbar_position(
                                tb.rect,
                                tray_rect,
                                dw,
                                dh,
                                desired_offset,
                            );
                            let displays = native_interop::find_monitors();
                            let monitor_dev = displays
                                .iter()
                                .find(|d| {
                                    native_interop::taskbar_for_monitor(
                                        &taskbars, &displays, d.handle,
                                    )
                                    .is_some_and(|t| t.hwnd == tb.hwnd)
                                })
                                .and_then(|d| native_interop::monitor_device_name(d.handle));
                            if let Some(s) = lock_state().as_mut() {
                                s.floating_mode = false;
                                s.settings.floating = false;
                                s.settings.tray_offset = clamped;
                                s.settings.monitor_device = monitor_dev;
                                s.taskbar_hwnd = Some(SendHwnd::from(tb.hwnd));
                                s.tray_notify_hwnd = tray_w.map(SendHwnd::from);
                                s.drag_start_cursor_x = cursor.x;
                                s.drag_start_offset = clamped;
                            }
                            native_interop::embed_as_child(hwnd, tb.hwnd);
                            let mut pt = [POINT { x: sx, y: sy }];
                            MapWindowPoints(None, Some(tb.hwnd), &mut pt);
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOP),
                                pt[0].x,
                                pt[0].y,
                                dw,
                                dh,
                                SWP_NOACTIVATE,
                            );
                            render_widget();
                        } else {
                            let x = cursor.x - anchor_dx;
                            let y = cursor.y - anchor_dy;
                            let mut rect = RECT::default();
                            if GetWindowRect(hwnd, &mut rect).is_ok() {
                                let w = rect.right - rect.left;
                                let h = rect.bottom - rect.top;
                                if let Some(s) = lock_state().as_mut() {
                                    s.settings.floating = true;
                                    s.settings.float_x = x;
                                    s.settings.float_y = y;
                                }
                                let _ = SetWindowPos(
                                    hwnd,
                                    Some(HWND_TOPMOST),
                                    x,
                                    y,
                                    w,
                                    h,
                                    SWP_NOACTIVATE,
                                );
                            }
                        }
                    }
                }
            } else {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: if tooltip::visible() {
                        TME_LEAVE
                    } else {
                        TME_LEAVE | TME_HOVER
                    },
                    hwndTrack: hwnd,
                    dwHoverTime: HOVER_DEFAULT,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let saved = {
                let mut guard = lock_state();
                guard.as_mut().and_then(|s| {
                    if s.dragging {
                        s.dragging = false;
                        Some(s.settings.clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(settings) = saved {
                let _ = ReleaseCapture();
                let _ = app_settings::save_settings(&settings);
            }
            LRESULT(0)
        }
        WM_MOUSEHOVER => {
            if let Some((ctrl, text, dark)) = detailed_tooltip_text() {
                tooltip::show(hwnd, ctrl, &text, dark);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            tooltip::hide();
            LRESULT(0)
        }
        WM_DESTROY => {
            tooltip::hide();
            let ctrl = controller_hwnd();
            if !ctrl.is_invalid() {
                SetTimer(Some(ctrl), TIMER_RECONCILE, 100, None);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::compute_taskbar_position;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn horizontal_taskbar_anchors_left_of_tray_and_clamps_offset() {
        let taskbar = RECT {
            left: 0,
            top: 1032,
            right: 1920,
            bottom: 1080,
        };
        let tray = RECT {
            left: 1700,
            top: 1032,
            right: 1920,
            bottom: 1080,
        };
        let (x, y, offset) = compute_taskbar_position(taskbar, Some(tray), 375, 46, 0);
        assert_eq!((x, y, offset), (1325, 1033, 0));

        // Excessive offset clamps safely to taskbar left edge.
        let (x, _, offset) = compute_taskbar_position(taskbar, Some(tray), 375, 46, 5_000);
        assert_eq!(x, 0);
        assert_eq!(offset, 1325);
    }

    #[test]
    fn vertical_taskbar_anchors_above_tray_and_centers_horizontally() {
        let taskbar = RECT {
            left: 0,
            top: 0,
            right: 72,
            bottom: 1080,
        };
        let tray = RECT {
            left: 0,
            top: 900,
            right: 72,
            bottom: 1080,
        };
        let (x, y, offset) = compute_taskbar_position(taskbar, Some(tray), 62, 192, 10);
        assert_eq!((x, y, offset), (5, 698, 10));
    }
}
