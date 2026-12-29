//! Pure CPU + Win32 GDI renderer for Classic v1, Compact Fluent Quad, and Classic Vertical styles.
#![allow(unsafe_code, reason = "calls Win32 GDI and UpdateLayeredWindow APIs")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::SystemTime;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GetDC,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_TT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, SetWindowLongW, UpdateLayeredWindow, GWL_EXSTYLE, ULW_ALPHA, WS_EX_LAYERED,
};

use crate::app_settings::WidgetStyle;
use crate::diagnose;
use crate::models::{AppUsageData, UsageData, UsageSection};
use crate::providers::{ProviderId, ProviderSet};

pub const LOGICAL_HEIGHT: u32 = 46;
const BAR_HEIGHT: u32 = 13;
const TOP_ROW_Y: u32 = 5;
const BOTTOM_ROW_Y: u32 = 28;
const CENTER_ROW_Y: u32 = 16;
const VALUE_WIDTH: u32 = 62;
const VALUE_GAP: u32 = 4;
const CLASSIC_PROVIDER_GAP: u32 = 3;
const CLASSIC_PROVIDER_ROW_X: u32 = 41;

const FLUENT_PROVIDER_GAP: u32 = 6;
const FLUENT_BAR_H: u32 = 9;
const FLUENT_DUAL_BAR_H: u32 = 4;
const FLUENT_TOP_BAR_Y: u32 = 11;
const FLUENT_TOP_TEXT_Y: u32 = 9;
const FLUENT_BOT_BAR_Y: u32 = 27;
const FLUENT_BOT_TEXT_Y: u32 = 25;

const HORIZ_FLOATING_PAD_X: u32 = 10;
const HORIZ_FLOATING_PAD_Y: u32 = 2;

const VERTICAL_WIDTH: u32 = 62;
const VERTICAL_SLOT_H: u32 = 64;
const VERTICAL_FLOATING_PAD: u32 = 4;

#[derive(Clone, Copy, Debug)]
struct Rgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl Rgba {
    const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

#[derive(Clone, Copy, Debug)]
enum TextAlign {
    Left,
    Center,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderParams {
    pub style: WidgetStyle,
    pub providers: ProviderSet,
    pub show_antigravity_gemini: bool,
    pub show_antigravity_external: bool,
    /// 0.0 = fully showing External, 1.0 = fully showing Gemini (used in Fluent Quad dual mode).
    pub crossfade_gemini_opacity: f64,
    /// True when Classic Vertical is rendered as a floating card above a horizontal taskbar.
    pub floating_card: bool,
    pub countdown: bool,
    pub dark_mode: bool,
    pub poll_ok: bool,
    pub has_error: bool,
    pub scale: f64,
    pub now: SystemTime,
}

pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

/// Logical dimensions (at 96 DPI) for the selected widget style and enabled provider count.
pub fn logical_dimensions(
    style: WidgetStyle,
    provider_count: usize,
    floating_card: bool,
) -> (u32, u32) {
    let count = provider_count.max(1) as u32;
    match style {
        WidgetStyle::ClassicV1 => {
            let segments = segment_count(count);
            let bar_w = segments * 11 - 1;
            let slot_w = bar_w + VALUE_GAP + VALUE_WIDTH;
            let width = 42 + count * slot_w + count.saturating_sub(1) * CLASSIC_PROVIDER_GAP;
            if floating_card {
                (
                    width + HORIZ_FLOATING_PAD_X * 2,
                    LOGICAL_HEIGHT + HORIZ_FLOATING_PAD_Y * 2,
                )
            } else {
                (width, LOGICAL_HEIGHT)
            }
        }
        WidgetStyle::FluentQuad => {
            let segments = segment_count(count);
            let bar_w = segments * 11 - 1;
            let slot_w = bar_w + VALUE_GAP + VALUE_WIDTH;
            let width = count * slot_w + count.saturating_sub(1) * FLUENT_PROVIDER_GAP;
            if floating_card {
                (
                    width + HORIZ_FLOATING_PAD_X * 2,
                    LOGICAL_HEIGHT + HORIZ_FLOATING_PAD_Y * 2,
                )
            } else {
                (width, LOGICAL_HEIGHT)
            }
        }
        WidgetStyle::ClassicVertical => {
            let pad = if floating_card {
                VERTICAL_FLOATING_PAD * 2
            } else {
                0
            };
            (VERTICAL_WIDTH + pad, count * VERTICAL_SLOT_H + pad)
        }
    }
}

fn segment_count(provider_count: u32) -> u32 {
    10_u32.div_ceil(provider_count.max(1))
}

pub fn physical_dimensions(
    style: WidgetStyle,
    provider_count: usize,
    floating_card: bool,
    scale: f64,
) -> (u32, u32) {
    let scale = normalized_scale(scale);
    let (lw, lh) = logical_dimensions(style, provider_count, floating_card);
    (scaled_dim(lw, scale), scaled_dim(lh, scale))
}

fn normalized_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

fn scaled_dim(logical: u32, scale: f64) -> u32 {
    (logical as f64 * scale).round().clamp(1.0, 4096.0) as u32
}

/// Render the selected widget style into premultiplied 0xAARRGGBB pixels.
pub fn render(data: Option<&AppUsageData>, params: RenderParams) -> RenderedFrame {
    match params.style {
        WidgetStyle::ClassicV1 => {
            let inner = render_classic_v1(data, params);
            if params.floating_card {
                wrap_floating_card(inner, params.dark_mode, params.scale)
            } else {
                inner
            }
        }
        WidgetStyle::FluentQuad => {
            let inner = render_fluent_quad(data, params);
            if params.floating_card {
                wrap_floating_card(inner, params.dark_mode, params.scale)
            } else {
                inner
            }
        }
        WidgetStyle::ClassicVertical => render_classic_vertical(data, params),
    }
}

fn wrap_floating_card(inner: RenderedFrame, dark: bool, scale: f64) -> RenderedFrame {
    let scale = normalized_scale(scale);
    let pad_x = (HORIZ_FLOATING_PAD_X as f64 * scale).round() as u32;
    let pad_y = (HORIZ_FLOATING_PAD_Y as f64 * scale).round() as u32;
    let width = inner.width + pad_x * 2;
    let height = inner.height + pad_y * 2;
    let mut pixels = vec![0u32; width as usize * height as usize];
    let card = if dark {
        Rgba::from_rgba(24, 24, 32, 232)
    } else {
        Rgba::from_rgba(243, 243, 243, 238)
    };
    let border = if dark {
        Rgba::from_rgba(255, 255, 255, 38)
    } else {
        Rgba::from_rgba(0, 0, 0, 42)
    };
    let radius = 8.0 * scale;
    fill_rounded(&mut pixels, width, height, card, radius);
    stroke_rounded(
        &mut pixels,
        width,
        height,
        border,
        radius,
        (1.0 * scale).max(1.0),
    );
    blit(
        &mut pixels,
        width,
        height,
        &inner.pixels,
        inner.width,
        inner.height,
        pad_x,
        pad_y,
        1.0,
    );
    RenderedFrame {
        width,
        height,
        pixels,
    }
}

fn render_classic_v1(data: Option<&AppUsageData>, params: RenderParams) -> RenderedFrame {
    let scale = normalized_scale(params.scale);
    let enabled: Vec<ProviderId> = params.providers.iter().collect();
    let count = enabled.len().max(1);
    let segments = segment_count(count as u32);
    let bar_w = segments * 11 - 1;
    let slot_w = bar_w + VALUE_GAP + VALUE_WIDTH;
    let (logical_w, logical_h) = logical_dimensions(WidgetStyle::ClassicV1, count, false);
    let width = scaled_dim(logical_w, scale);
    let height = scaled_dim(logical_h, scale);

    let mut pixels = vec![0u32; width as usize * height as usize];
    let dark = params.dark_mode;

    let sep_primary = if dark {
        Rgba::rgb(0x50, 0x50, 0x50)
    } else {
        Rgba::rgb(0xA0, 0xA0, 0xA0)
    };
    let sep_secondary = if dark {
        Rgba::rgb(0x28, 0x28, 0x28)
    } else {
        Rgba::rgb(0xE6, 0xE6, 0xE6)
    };
    fill_rect_logical(&mut pixels, width, height, 0, 10, 2, 25, sep_primary, scale);
    fill_rect_logical(
        &mut pixels,
        width,
        height,
        2,
        10,
        1,
        25,
        sep_secondary,
        scale,
    );

    let claude_weekly_only = count == 1
        && enabled.first() == Some(&ProviderId::Claude)
        && data
            .and_then(|d| d.get(ProviderId::Claude))
            .is_some_and(|u| u.weekly.available && !u.session.available);

    let label_color = if dark {
        Rgba::rgb(0x88, 0x88, 0x88)
    } else {
        Rgba::rgb(0x40, 0x40, 0x40)
    };
    if !claude_weekly_only {
        draw_text_logical(
            &mut pixels,
            width,
            height,
            13,
            TOP_ROW_Y,
            26,
            BAR_HEIGHT,
            "5h",
            12.0,
            TextAlign::Left,
            label_color,
            1.0,
            scale,
        );
    }
    let weekly_label_y = if claude_weekly_only {
        CENTER_ROW_Y
    } else {
        BOTTOM_ROW_Y
    };
    draw_text_logical(
        &mut pixels,
        width,
        height,
        13,
        weekly_label_y,
        26,
        BAR_HEIGHT,
        "7d",
        12.0,
        TextAlign::Left,
        label_color,
        1.0,
        scale,
    );

    let track_color = track_color(dark);
    let credits_color = credits_color(dark);

    for (index, provider) in enabled.iter().copied().enumerate() {
        let slot_x = CLASSIC_PROVIDER_ROW_X + index as u32 * (slot_w + CLASSIC_PROVIDER_GAP);
        let (fill_color, text_color) = classic_provider_colors(provider, dark);
        let usage = resolve_primary_provider_usage(provider, data, params);
        let provider_has_error = provider_error_state(provider, data, params);

        let show_session = match provider {
            ProviderId::Claude => usage.is_none_or(|u| u.session.available),
            ProviderId::Codex | ProviderId::Antigravity => true,
        };

        if show_session {
            let section = usage.map(|u| &u.session);
            let display_pct = section_display_pct(section, params.countdown);
            draw_segmented_bar_logical(
                &mut pixels,
                width,
                height,
                slot_x,
                TOP_ROW_Y,
                bar_w,
                BAR_HEIGHT,
                display_pct / 100.0,
                fill_color,
                track_color,
                segments,
                2.0,
                scale,
            );
            let line = format_usage_line(provider, usage, section, provider_has_error, params);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                TOP_ROW_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &line,
                12.0,
                TextAlign::Left,
                text_color,
                1.0,
                scale,
            );
        }

        let weekly_y = if provider == ProviderId::Claude && claude_weekly_only {
            CENTER_ROW_Y
        } else {
            BOTTOM_ROW_Y
        };
        let weekly_section = usage.map(|u| &u.weekly);
        let weekly_display_pct = section_display_pct(weekly_section, params.countdown);
        draw_segmented_bar_logical(
            &mut pixels,
            width,
            height,
            slot_x,
            weekly_y,
            bar_w,
            BAR_HEIGHT,
            weekly_display_pct / 100.0,
            fill_color,
            track_color,
            segments,
            2.0,
            scale,
        );

        let credits = usage
            .filter(|_| matches!(provider, ProviderId::Claude | ProviderId::Codex))
            .and_then(|u| u.credits.as_ref());

        if let Some(credits) = credits {
            let credit_pct = if params.countdown {
                (100.0 - credits.percentage).clamp(0.0, 100.0)
            } else {
                credits.percentage.clamp(0.0, 100.0)
            };
            draw_segmented_bar_logical(
                &mut pixels,
                width,
                height,
                slot_x,
                weekly_y,
                bar_w,
                BAR_HEIGHT,
                credit_pct / 100.0,
                credits_color,
                Rgba::from_rgba(0, 0, 0, 0),
                segments,
                2.0,
                scale,
            );
            let balance_text = format!("${:.2}", credits.remaining);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                weekly_y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &balance_text,
                12.0,
                TextAlign::Left,
                credits_color,
                1.0,
                scale,
            );
        } else {
            let line =
                format_usage_line(provider, usage, weekly_section, provider_has_error, params);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                weekly_y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &line,
                12.0,
                TextAlign::Left,
                text_color,
                1.0,
                scale,
            );
        }
    }

    RenderedFrame {
        width,
        height,
        pixels,
    }
}

fn render_fluent_quad(data: Option<&AppUsageData>, params: RenderParams) -> RenderedFrame {
    let scale = normalized_scale(params.scale);
    let enabled: Vec<ProviderId> = params.providers.iter().collect();
    let count = enabled.len().max(1);
    let segments = segment_count(count as u32);
    let bar_w = segments * 11 - 1;
    let slot_w = bar_w + VALUE_GAP + VALUE_WIDTH;
    let (logical_w, logical_h) = logical_dimensions(WidgetStyle::FluentQuad, count, false);
    let width = scaled_dim(logical_w, scale);
    let height = scaled_dim(logical_h, scale);

    let mut pixels = vec![0u32; width as usize * height as usize];
    let dark = params.dark_mode;
    let track = track_color(dark);
    let credits_col = credits_color(dark);

    for (index, provider) in enabled.iter().copied().enumerate() {
        let slot_x = index as u32 * (slot_w + FLUENT_PROVIDER_GAP);
        let provider_has_error = provider_error_state(provider, data, params);

        if provider == ProviderId::Antigravity {
            render_fluent_antigravity(
                &mut pixels,
                width,
                height,
                slot_x,
                bar_w,
                segments,
                data,
                provider_has_error,
                params,
                scale,
            );
            continue;
        }

        let (fill_color, text_color) = fluent_provider_colors(provider, dark);
        let usage = data.and_then(|d| d.get(provider));

        let show_session = match provider {
            ProviderId::Claude => usage.is_none_or(|u| u.session.available),
            _ => true,
        };
        if show_session {
            let section = usage.map(|u| &u.session);
            let pct = section_display_pct(section, params.countdown);
            draw_segmented_bar_logical(
                &mut pixels,
                width,
                height,
                slot_x,
                FLUENT_TOP_BAR_Y,
                bar_w,
                FLUENT_BAR_H,
                pct / 100.0,
                fill_color,
                track,
                segments,
                1.5,
                scale,
            );
            let line = format_usage_line(provider, usage, section, provider_has_error, params);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_TOP_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &line,
                12.0,
                TextAlign::Left,
                text_color,
                1.0,
                scale,
            );
        }

        let weekly_section = usage.map(|u| &u.weekly);
        let weekly_pct = section_display_pct(weekly_section, params.countdown);
        draw_segmented_bar_logical(
            &mut pixels,
            width,
            height,
            slot_x,
            FLUENT_BOT_BAR_Y,
            bar_w,
            FLUENT_BAR_H,
            weekly_pct / 100.0,
            fill_color,
            track,
            segments,
            1.5,
            scale,
        );

        let credits = usage.and_then(|u| u.credits.as_ref());
        if let Some(credits) = credits {
            let credit_pct = if params.countdown {
                (100.0 - credits.percentage).clamp(0.0, 100.0)
            } else {
                credits.percentage.clamp(0.0, 100.0)
            };
            draw_segmented_bar_logical(
                &mut pixels,
                width,
                height,
                slot_x,
                FLUENT_BOT_BAR_Y,
                bar_w,
                FLUENT_BAR_H,
                credit_pct / 100.0,
                credits_col,
                Rgba::from_rgba(0, 0, 0, 0),
                segments,
                1.5,
                scale,
            );
            let balance = format!("${:.2}", credits.remaining);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_BOT_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &balance,
                12.0,
                TextAlign::Left,
                credits_col,
                1.0,
                scale,
            );
        } else {
            let line =
                format_usage_line(provider, usage, weekly_section, provider_has_error, params);
            draw_text_logical(
                &mut pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_BOT_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &line,
                12.0,
                TextAlign::Left,
                text_color,
                1.0,
                scale,
            );
        }
    }

    RenderedFrame {
        width,
        height,
        pixels,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_fluent_antigravity(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    slot_x: u32,
    bar_w: u32,
    segments: u32,
    data: Option<&AppUsageData>,
    provider_has_error: Option<bool>,
    params: RenderParams,
    scale: f64,
) {
    let dark = params.dark_mode;
    let track = track_color(dark);
    let gemini_fill = if dark {
        Rgba::rgb(0x00, 0xD2, 0xB4)
    } else {
        Rgba::rgb(0x00, 0xA8, 0x96)
    };
    let gemini_text = if dark {
        Rgba::rgb(0x5E, 0xEA, 0xD4)
    } else {
        Rgba::rgb(0x00, 0x7A, 0x6C)
    };
    let ext_fill = if dark {
        Rgba::rgb(0x6E, 0xB4, 0xC8)
    } else {
        Rgba::rgb(0x4A, 0x8B, 0x9E)
    };
    let ext_text = if dark {
        Rgba::rgb(0x98, 0xD0, 0xE0)
    } else {
        Rgba::rgb(0x2D, 0x6F, 0x82)
    };

    let gemini_usage = data.and_then(|d| d.get(ProviderId::Antigravity));
    let ext_usage = data.and_then(|d| d.antigravity_external());
    let dual = params.show_antigravity_gemini && params.show_antigravity_external;

    if dual {
        // Dual 4px stacked bars for both 5h (y=11,16) and 7d (y=27,32)
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_TOP_BAR_Y,
            bar_w,
            FLUENT_DUAL_BAR_H,
            section_display_pct(gemini_usage.map(|u| &u.session), params.countdown) / 100.0,
            gemini_fill,
            track,
            segments,
            1.5,
            scale,
        );
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_TOP_BAR_Y + 5,
            bar_w,
            FLUENT_DUAL_BAR_H,
            section_display_pct(ext_usage.map(|u| &u.session), params.countdown) / 100.0,
            ext_fill,
            track,
            segments,
            1.5,
            scale,
        );
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_BOT_BAR_Y,
            bar_w,
            FLUENT_DUAL_BAR_H,
            section_display_pct(gemini_usage.map(|u| &u.weekly), params.countdown) / 100.0,
            gemini_fill,
            track,
            segments,
            1.5,
            scale,
        );
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_BOT_BAR_Y + 5,
            bar_w,
            FLUENT_DUAL_BAR_H,
            section_display_pct(ext_usage.map(|u| &u.weekly), params.countdown) / 100.0,
            ext_fill,
            track,
            segments,
            1.5,
            scale,
        );

        let gem_op = params.crossfade_gemini_opacity.clamp(0.0, 1.0);
        let ext_op = (1.0 - gem_op).clamp(0.0, 1.0);

        if gem_op > 0.02 {
            let s_line = format_usage_line(
                ProviderId::Antigravity,
                gemini_usage,
                gemini_usage.map(|u| &u.session),
                provider_has_error,
                params,
            );
            let w_line = format_usage_line(
                ProviderId::Antigravity,
                gemini_usage,
                gemini_usage.map(|u| &u.weekly),
                provider_has_error,
                params,
            );
            draw_text_logical(
                pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_TOP_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &s_line,
                12.0,
                TextAlign::Left,
                gemini_text,
                gem_op,
                scale,
            );
            draw_text_logical(
                pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_BOT_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &w_line,
                12.0,
                TextAlign::Left,
                gemini_text,
                gem_op,
                scale,
            );
        }
        if ext_op > 0.02 {
            let s_line = format_usage_line(
                ProviderId::Antigravity,
                ext_usage,
                ext_usage.map(|u| &u.session),
                provider_has_error,
                params,
            );
            let w_line = format_usage_line(
                ProviderId::Antigravity,
                ext_usage,
                ext_usage.map(|u| &u.weekly),
                provider_has_error,
                params,
            );
            draw_text_logical(
                pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_TOP_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &s_line,
                12.0,
                TextAlign::Left,
                ext_text,
                ext_op,
                scale,
            );
            draw_text_logical(
                pixels,
                width,
                height,
                slot_x + bar_w + VALUE_GAP,
                FLUENT_BOT_TEXT_Y,
                VALUE_WIDTH,
                BAR_HEIGHT,
                &w_line,
                12.0,
                TextAlign::Left,
                ext_text,
                ext_op,
                scale,
            );
        }
    } else {
        let (usage, fill, text) = if params.show_antigravity_gemini {
            (gemini_usage, gemini_fill, gemini_text)
        } else {
            (ext_usage, ext_fill, ext_text)
        };
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_TOP_BAR_Y,
            bar_w,
            FLUENT_BAR_H,
            section_display_pct(usage.map(|u| &u.session), params.countdown) / 100.0,
            fill,
            track,
            segments,
            1.5,
            scale,
        );
        draw_segmented_bar_logical(
            pixels,
            width,
            height,
            slot_x,
            FLUENT_BOT_BAR_Y,
            bar_w,
            FLUENT_BAR_H,
            section_display_pct(usage.map(|u| &u.weekly), params.countdown) / 100.0,
            fill,
            track,
            segments,
            1.5,
            scale,
        );
        let s_line = format_usage_line(
            ProviderId::Antigravity,
            usage,
            usage.map(|u| &u.session),
            provider_has_error,
            params,
        );
        let w_line = format_usage_line(
            ProviderId::Antigravity,
            usage,
            usage.map(|u| &u.weekly),
            provider_has_error,
            params,
        );
        draw_text_logical(
            pixels,
            width,
            height,
            slot_x + bar_w + VALUE_GAP,
            FLUENT_TOP_TEXT_Y,
            VALUE_WIDTH,
            BAR_HEIGHT,
            &s_line,
            12.0,
            TextAlign::Left,
            text,
            1.0,
            scale,
        );
        draw_text_logical(
            pixels,
            width,
            height,
            slot_x + bar_w + VALUE_GAP,
            FLUENT_BOT_TEXT_Y,
            VALUE_WIDTH,
            BAR_HEIGHT,
            &w_line,
            12.0,
            TextAlign::Left,
            text,
            1.0,
            scale,
        );
    }
}

fn render_classic_vertical(data: Option<&AppUsageData>, params: RenderParams) -> RenderedFrame {
    let scale = normalized_scale(params.scale);
    let enabled: Vec<ProviderId> = params.providers.iter().collect();
    let count = enabled.len().max(1);
    let pad = if params.floating_card {
        VERTICAL_FLOATING_PAD
    } else {
        0
    };
    let (logical_w, logical_h) =
        logical_dimensions(WidgetStyle::ClassicVertical, count, params.floating_card);
    let width = scaled_dim(logical_w, scale);
    let height = scaled_dim(logical_h, scale);
    let mut pixels = vec![0u32; width as usize * height as usize];
    let dark = params.dark_mode;

    if params.floating_card {
        let card = if dark {
            Rgba::from_rgba(24, 24, 32, 232)
        } else {
            Rgba::from_rgba(243, 243, 243, 238)
        };
        let border = if dark {
            Rgba::from_rgba(255, 255, 255, 38)
        } else {
            Rgba::from_rgba(0, 0, 0, 42)
        };
        let radius = 8.0 * scale;
        fill_rounded(&mut pixels, width, height, card, radius);
        stroke_rounded(
            &mut pixels,
            width,
            height,
            border,
            radius,
            (1.0 * scale).max(1.0),
        );
    }

    let value_color = if dark {
        Rgba::rgb(0xF5, 0xF5, 0xF5)
    } else {
        Rgba::rgb(0x20, 0x20, 0x20)
    };
    let track = track_color(dark);

    for (index, provider) in enabled.iter().copied().enumerate() {
        let base_y = pad + index as u32 * VERTICAL_SLOT_H;
        let (title, title_color, bar_fill) = vertical_provider_style(provider, dark);
        let usage = resolve_primary_provider_usage(provider, data, params);
        let err = provider_error_state(provider, data, params);

        draw_text_logical(
            &mut pixels,
            width,
            height,
            pad + 2,
            base_y + 2,
            VERTICAL_WIDTH - 4,
            14,
            title,
            10.0,
            TextAlign::Center,
            title_color,
            1.0,
            scale,
        );

        let s_badge = format_usage_badge(provider, usage, usage.map(|u| &u.session), err, params);
        let s_label = usage
            .and_then(|u| u.session_label.as_deref())
            .unwrap_or("5h");
        draw_text_logical(
            &mut pixels,
            width,
            height,
            pad + 2,
            base_y + 18,
            VERTICAL_WIDTH - 4,
            14,
            &format!("{s_label} {s_badge}"),
            10.0,
            TextAlign::Center,
            value_color,
            1.0,
            scale,
        );
        draw_segmented_bar_logical(
            &mut pixels,
            width,
            height,
            pad + 4,
            base_y + 33,
            VERTICAL_WIDTH - 8,
            3,
            section_display_pct(usage.map(|u| &u.session), params.countdown) / 100.0,
            bar_fill,
            track,
            1,
            1.0,
            scale,
        );

        let w_badge = format_usage_badge(provider, usage, usage.map(|u| &u.weekly), err, params);
        let w_label = usage
            .and_then(|u| u.weekly_label.as_deref())
            .unwrap_or("7d");
        draw_text_logical(
            &mut pixels,
            width,
            height,
            pad + 2,
            base_y + 40,
            VERTICAL_WIDTH - 4,
            14,
            &format!("{w_label} {w_badge}"),
            10.0,
            TextAlign::Center,
            value_color,
            1.0,
            scale,
        );
        draw_segmented_bar_logical(
            &mut pixels,
            width,
            height,
            pad + 4,
            base_y + 55,
            VERTICAL_WIDTH - 8,
            3,
            section_display_pct(usage.map(|u| &u.weekly), params.countdown) / 100.0,
            bar_fill,
            track,
            1,
            1.0,
            scale,
        );
    }

    RenderedFrame {
        width,
        height,
        pixels,
    }
}

fn track_color(dark: bool) -> Rgba {
    if dark {
        Rgba::rgb(0x44, 0x44, 0x44)
    } else {
        Rgba::rgb(0xAA, 0xAA, 0xAA)
    }
}

fn credits_color(dark: bool) -> Rgba {
    if dark {
        Rgba::rgb(0xF5, 0xA6, 0x23)
    } else {
        Rgba::rgb(0xC7, 0x77, 0x00)
    }
}

fn classic_provider_colors(provider: ProviderId, dark: bool) -> (Rgba, Rgba) {
    match provider {
        ProviderId::Claude => (
            Rgba::rgb(0xD9, 0x77, 0x57),
            if dark {
                Rgba::rgb(0xF0, 0x9A, 0x7A)
            } else {
                Rgba::rgb(0xA9, 0x4F, 0x32)
            },
        ),
        ProviderId::Codex => {
            let c = if dark {
                Rgba::rgb(0xF5, 0xF5, 0xF5)
            } else {
                Rgba::rgb(0x1F, 0x1F, 0x1F)
            };
            (c, c)
        }
        ProviderId::Antigravity => (
            Rgba::rgb(0x42, 0x85, 0xF4),
            if dark {
                Rgba::rgb(0x8A, 0xB4, 0xF8)
            } else {
                Rgba::rgb(0x19, 0x67, 0xD2)
            },
        ),
    }
}

fn fluent_provider_colors(provider: ProviderId, dark: bool) -> (Rgba, Rgba) {
    match provider {
        ProviderId::Claude => classic_provider_colors(ProviderId::Claude, dark),
        ProviderId::Codex => (
            if dark {
                Rgba::rgb(0x3B, 0x82, 0xF6)
            } else {
                Rgba::rgb(0x25, 0x63, 0xEB)
            },
            if dark {
                Rgba::rgb(0x93, 0xC5, 0xFD)
            } else {
                Rgba::rgb(0x1D, 0x4E, 0xD8)
            },
        ),
        ProviderId::Antigravity => (
            if dark {
                Rgba::rgb(0x00, 0xD2, 0xB4)
            } else {
                Rgba::rgb(0x00, 0xA8, 0x96)
            },
            if dark {
                Rgba::rgb(0x5E, 0xEA, 0xD4)
            } else {
                Rgba::rgb(0x00, 0x7A, 0x6C)
            },
        ),
    }
}

fn vertical_provider_style(provider: ProviderId, dark: bool) -> (&'static str, Rgba, Rgba) {
    match provider {
        ProviderId::Claude => (
            "Claude",
            if dark {
                Rgba::rgb(0xD9, 0x77, 0x57)
            } else {
                Rgba::rgb(0x8B, 0x3E, 0x25)
            },
            Rgba::rgb(0xD9, 0x77, 0x57),
        ),
        ProviderId::Codex => (
            "Codex",
            if dark {
                Rgba::rgb(0x4C, 0xAF, 0x50)
            } else {
                Rgba::rgb(0x1B, 0x5E, 0x20)
            },
            Rgba::rgb(0x4C, 0xAF, 0x50),
        ),
        ProviderId::Antigravity => (
            "Antigravity",
            if dark {
                Rgba::rgb(0x21, 0x96, 0xF3)
            } else {
                Rgba::rgb(0x0B, 0x5C, 0x9E)
            },
            Rgba::rgb(0x21, 0x96, 0xF3),
        ),
    }
}

fn resolve_primary_provider_usage(
    provider: ProviderId,
    data: Option<&AppUsageData>,
    params: RenderParams,
) -> Option<&UsageData> {
    let data = data?;
    if provider == ProviderId::Antigravity {
        let gemini = data.get(ProviderId::Antigravity);
        if params.show_antigravity_gemini {
            gemini
        } else if params.show_antigravity_external {
            gemini.and_then(|u| u.external_pool.as_deref())
        } else {
            None
        }
    } else {
        data.get(provider)
    }
}

fn provider_error_state(
    provider: ProviderId,
    data: Option<&AppUsageData>,
    params: RenderParams,
) -> Option<bool> {
    if let Some(data) = data {
        if let Some(account) = data
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.selected)
        {
            return Some(account.error.is_some());
        }
    }
    if params.has_error {
        Some(true)
    } else {
        None
    }
}

fn section_display_pct(section: Option<&UsageSection>, countdown: bool) -> f64 {
    let Some(section) = section.filter(|s| s.available) else {
        return 0.0;
    };
    let raw = if countdown {
        100.0 - section.percentage
    } else {
        section.percentage
    };
    raw.clamp(0.0, 100.0)
}

pub fn format_usage_badge(
    provider: ProviderId,
    usage: Option<&UsageData>,
    section: Option<&UsageSection>,
    scoped_error: Option<bool>,
    params: RenderParams,
) -> String {
    let line = format_usage_line(provider, usage, section, scoped_error, params);
    line.split_once(" · ")
        .map(|(pct, _)| pct.to_string())
        .unwrap_or(line)
}

pub fn format_usage_line(
    provider: ProviderId,
    usage: Option<&UsageData>,
    section: Option<&UsageSection>,
    scoped_error: Option<bool>,
    params: RenderParams,
) -> String {
    let loading = !params.poll_ok && !params.has_error;
    if scoped_error.is_none() && loading {
        return "--".into();
    }
    let available = usage.is_some();
    if provider == ProviderId::Antigravity
        && (!available || section.is_none_or(|s| !s.available))
        && params.poll_ok
        && !params.has_error
    {
        return "--".into();
    }
    if scoped_error == Some(false) && !available {
        return "--".into();
    }
    if scoped_error
        .map(|err| err && !available)
        .unwrap_or(params.has_error)
        || (params.poll_ok && !available)
    {
        return "!".into();
    }
    let Some(section) = section.filter(|s| s.available) else {
        return "--".into();
    };
    let display = if params.countdown {
        100.0 - section.percentage
    } else {
        section.percentage
    };
    let pct = display.clamp(0.0, 100.0).round() as i64;
    let Some(reset) = section.resets_at else {
        return format!("{pct}%");
    };
    let seconds = reset
        .duration_since(params.now)
        .unwrap_or_default()
        .as_secs();
    format!("{pct}% · {}", format_duration_short(seconds))
}

fn format_half_step(val: f64, suffix: &str) -> String {
    let rounded = (val * 2.0).round() / 2.0;
    if rounded.fract().abs() < 1e-4 {
        format!("{rounded:.0}{suffix}")
    } else {
        format!("{rounded:.1}{suffix}")
    }
}

pub fn format_duration_short(seconds: u64) -> String {
    if seconds >= 86_400 {
        if seconds >= 864_000 {
            let days = seconds / 86_400 + u64::from(seconds % 86_400 >= 43_200);
            format!("{days}d")
        } else {
            format_half_step(seconds as f64 / 86_400.0, "d")
        }
    } else if seconds >= 3_600 {
        if seconds >= 36_000 {
            let hours = (seconds + 1_800) / 3_600;
            if hours >= 24 {
                "1d".into()
            } else {
                format!("{hours}h")
            }
        } else {
            format_half_step(seconds as f64 / 3_600.0, "h")
        }
    } else if seconds >= 60 {
        let mins = (seconds + 30) / 60;
        if mins >= 60 {
            "1h".into()
        } else {
            format!("{mins}m")
        }
    } else if seconds > 0 {
        format!("{seconds}s")
    } else {
        "now".into()
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_logical(
    target: &mut [u32],
    target_w: u32,
    target_h: u32,
    lx: u32,
    ly: u32,
    lw: u32,
    lh: u32,
    color: Rgba,
    scale: f64,
) {
    let x0 = (lx as f64 * scale).round() as u32;
    let y0 = (ly as f64 * scale).round() as u32;
    let w = (lw as f64 * scale).round().max(1.0) as u32;
    let h = (lh as f64 * scale).round().max(1.0) as u32;
    let src = premultiply(color);
    for dy in 0..h {
        let py = y0 + dy;
        if py >= target_h {
            break;
        }
        for dx in 0..w {
            let px = x0 + dx;
            if px >= target_w {
                break;
            }
            blend(&mut target[(py * target_w + px) as usize], src, 1.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segmented_bar_logical(
    target: &mut [u32],
    target_w: u32,
    target_h: u32,
    lx: u32,
    ly: u32,
    lw: u32,
    lh: u32,
    amount: f64,
    fill_color: Rgba,
    track_color: Rgba,
    segments: u32,
    logical_radius: f64,
    scale: f64,
) {
    let x0 = (lx as f64 * scale).round() as u32;
    let y0 = (ly as f64 * scale).round() as u32;
    let w = (lw as f64 * scale).round().max(1.0) as u32;
    let h = (lh as f64 * scale).round().max(1.0) as u32;
    let radius = logical_radius * scale;
    let gap = 1.0 * scale;

    let mut local = vec![0u32; w as usize * h as usize];
    if track_color.a > 0 {
        draw_progress(&mut local, w, h, track_color, radius, 1.0, segments, gap);
    }
    let amount = amount.clamp(0.0, 1.0);
    if amount > 0.0 && fill_color.a > 0 {
        draw_progress(&mut local, w, h, fill_color, radius, amount, segments, gap);
    }
    blit(target, target_w, target_h, &local, w, h, x0, y0, 1.0);
}

#[allow(clippy::too_many_arguments)]
fn draw_progress(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    color: Rgba,
    radius: f64,
    amount: f64,
    segments: u32,
    gap: f64,
) {
    let layout = SegmentLayout::new(width, segments, gap);
    let used = layout.map_or(width, |l| l.extent());
    let mut fill = vec![0u32; used as usize * height as usize];
    fill_rounded(&mut fill, used, height, color, radius);
    for y in 0..height {
        for x in 0..used {
            let progress = (x + 1) as f64 / used as f64;
            if progress <= amount && layout.is_none_or(|l| l.contains(x)) {
                blend(
                    &mut pixels[(y * width + x) as usize],
                    fill[(y * used + x) as usize],
                    1.0,
                );
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SegmentLayout {
    count: u32,
    segment: u32,
    gap: u32,
}

impl SegmentLayout {
    fn new(extent: u32, count: u32, gap: f64) -> Option<Self> {
        if count <= 1 || extent <= 1 {
            return None;
        }
        let count = count.min(extent);
        let gap = (gap.max(0.0).round() as u32).min((extent - count) / (count - 1));
        if gap == 0 {
            return None;
        }
        let segment = (extent - gap * (count - 1)) / count;
        Some(Self {
            count,
            segment,
            gap,
        })
    }

    fn extent(self) -> u32 {
        self.segment * self.count + self.gap * (self.count - 1)
    }

    fn contains(self, along: u32) -> bool {
        along < self.extent() && along % (self.segment + self.gap) < self.segment
    }
}

fn fill_rounded(pixels: &mut [u32], width: u32, height: u32, color: Rgba, radius: f64) {
    let radius = radius.clamp(0.0, width.min(height) as f64 / 2.0);
    let source = premultiply(color);
    if radius <= 0.0 {
        for pixel in pixels {
            blend(pixel, source, 1.0);
        }
        return;
    }
    for y in 0..height {
        for x in 0..width {
            let fx = x as f64 + 0.5;
            let fy = y as f64 + 0.5;
            let dx = if fx < radius {
                radius - fx
            } else if fx > width as f64 - radius {
                fx - (width as f64 - radius)
            } else {
                0.0
            };
            let dy = if fy < radius {
                radius - fy
            } else if fy > height as f64 - radius {
                fy - (height as f64 - radius)
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt();
            let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend(&mut pixels[(y * width + x) as usize], source, coverage);
            }
        }
    }
}

fn stroke_rounded(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    color: Rgba,
    radius: f64,
    stroke_w: f64,
) {
    let mut outer = vec![0u32; pixels.len()];
    fill_rounded(&mut outer, width, height, color, radius);
    if width as f64 > stroke_w * 2.0 && height as f64 > stroke_w * 2.0 {
        let iw = (width as f64 - stroke_w * 2.0).max(1.0) as u32;
        let ih = (height as f64 - stroke_w * 2.0).max(1.0) as u32;
        let mut inner = vec![0u32; iw as usize * ih as usize];
        fill_rounded(
            &mut inner,
            iw,
            ih,
            Rgba::rgb(0, 0, 0),
            (radius - stroke_w).max(0.0),
        );
        let offset = stroke_w.round() as u32;
        for iy in 0..ih {
            for ix in 0..iw {
                let cov = inner[(iy * iw + ix) as usize] >> 24;
                if cov != 0 {
                    let idx = ((iy + offset) * width + (ix + offset)) as usize;
                    let keep = 255 - cov;
                    let p = outer[idx];
                    let sc = |c: u32| (c * keep + 127) / 255;
                    outer[idx] = (sc(p >> 24) << 24)
                        | (sc((p >> 16) & 0xff) << 16)
                        | (sc((p >> 8) & 0xff) << 8)
                        | sc(p & 0xff);
                }
            }
        }
    }
    for (dst, src) in pixels.iter_mut().zip(outer) {
        if src != 0 {
            blend(dst, src, 1.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_logical(
    target: &mut [u32],
    target_w: u32,
    target_h: u32,
    lx: u32,
    ly: u32,
    lw: u32,
    lh: u32,
    text: &str,
    logical_font_size: f64,
    align: TextAlign,
    color: Rgba,
    opacity: f64,
    scale: f64,
) {
    if text.is_empty() || opacity <= 0.0 {
        return;
    }
    let x0 = (lx as f64 * scale).round() as u32;
    let y0 = (ly as f64 * scale).round() as u32;
    let w = (lw as f64 * scale).round().max(1.0) as u32;
    let h = (lh as f64 * scale).round().max(1.0) as u32;
    let mut local = vec![0u32; w as usize * h as usize];
    render_text_mask(
        &mut local,
        w,
        h,
        text,
        logical_font_size * scale,
        500,
        align,
        color,
    );
    blit(target, target_w, target_h, &local, w, h, x0, y0, opacity);
}

struct CachedDib {
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u32,
    width: u32,
    height: u32,
}

/// Reusable thread-local GDI resources (Memory DC, cached Segoe UI HFONTs, and scratch DIB)
/// so frequent repaints and crossfade animations perform zero GDI handle churn.
struct GdiTextCache {
    memory_dc: HDC,
    dib: Option<CachedDib>,
    fonts: HashMap<(i32, i32), HFONT>,
}

impl GdiTextCache {
    fn new() -> Self {
        // SAFETY: CreateCompatibleDC(None) creates a memory DC compatible with the screen.
        let memory_dc = unsafe { CreateCompatibleDC(None) };
        if !memory_dc.is_invalid() {
            // SAFETY: `memory_dc` is a valid memory DC owned by this cache.
            unsafe {
                let _ = SetBkMode(memory_dc, TRANSPARENT);
                let _ = SetTextColor(memory_dc, COLORREF(0x00FF_FFFF));
            }
        }
        Self {
            memory_dc,
            dib: None,
            fonts: HashMap::new(),
        }
    }

    fn ensure_dib(&mut self, min_w: u32, min_h: u32) -> Option<(*mut u32, u32)> {
        if self.memory_dc.is_invalid() {
            return None;
        }
        if let Some(ref dib) = self.dib {
            if dib.width >= min_w && dib.height >= min_h {
                return Some((dib.bits, dib.width));
            }
        }
        // Release existing DIB before allocating a larger one.
        if let Some(old) = self.dib.take() {
            // SAFETY: reselect original bitmap before deleting our owned DIB.
            unsafe {
                SelectObject(self.memory_dc, old.old_bitmap);
                let _ = DeleteObject(old.bitmap.into());
            }
        }
        let alloc_w = min_w.max(128);
        let alloc_h = min_h.max(32);
        let bitmap_info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: alloc_w as i32,
                biHeight: -(alloc_h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: `self.memory_dc` is valid; `bitmap_info` describes a 32bpp top-down DIB.
        let bitmap = unsafe {
            CreateDIBSection(
                Some(self.memory_dc),
                &bitmap_info,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .unwrap_or_default()
        };
        if bitmap.is_invalid() || bits.is_null() {
            return None;
        }
        // SAFETY: selects our newly created DIB into `self.memory_dc` and saves the prior handle.
        let old_bitmap = unsafe { SelectObject(self.memory_dc, bitmap.into()) };
        let ptr = bits.cast::<u32>();
        self.dib = Some(CachedDib {
            bitmap,
            old_bitmap,
            bits: ptr,
            width: alloc_w,
            height: alloc_h,
        });
        Some((ptr, alloc_w))
    }

    fn font(&mut self, height_px: i32, weight: i32) -> HFONT {
        let key = (height_px, weight);
        if let Some(&font) = self.fonts.get(&key) {
            return font;
        }
        let font_name: Vec<u16> = "Segoe UI".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `font_name` is NUL-terminated and outlives CreateFontW; handle is freed on Drop.
        let font = unsafe {
            CreateFontW(
                -height_px,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                PCWSTR::from_raw(font_name.as_ptr()),
            )
        };
        self.fonts.insert(key, font);
        font
    }
}

impl Drop for GdiTextCache {
    fn drop(&mut self) {
        if !self.memory_dc.is_invalid() {
            if let Some(old) = self.dib.take() {
                // SAFETY: restore original bitmap and destroy owned DIB before deleting DC.
                unsafe {
                    SelectObject(self.memory_dc, old.old_bitmap);
                    let _ = DeleteObject(old.bitmap.into());
                }
            }
            for (_, font) in self.fonts.drain() {
                // SAFETY: each cached HFONT is unselected after DrawTextW and owned by this cache.
                unsafe {
                    let _ = DeleteObject(font.into());
                }
            }
            // SAFETY: owned memory DC freed once on thread exit.
            unsafe {
                let _ = DeleteDC(self.memory_dc);
            }
        }
    }
}

thread_local! {
    static GDI_CACHE: RefCell<GdiTextCache> = RefCell::new(GdiTextCache::new());
}

#[allow(clippy::too_many_arguments)]
fn render_text_mask(
    target: &mut [u32],
    width: u32,
    height: u32,
    text: &str,
    font_size: f64,
    font_weight: i32,
    align: TextAlign,
    color: Rgba,
) {
    if text.is_empty() || width == 0 || height == 0 || target.is_empty() {
        return;
    }
    GDI_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some((bits, stride)) = cache.ensure_dib(width, height) else {
            return;
        };
        let height_px = font_size.round().max(1.0) as i32;
        let font = cache.font(height_px, font_weight);
        let dc = cache.memory_dc;
        // SAFETY: `bits` points to a live 32bpp top-down DIB of at least `stride * height` u32s
        // owned by `cache` for the entire scope. `wide` is non-empty (checked above). The cached
        // font is unselected back to `old_font` before returning so it is never active when freed.
        unsafe {
            std::ptr::write_bytes(bits, 0, stride as usize * height as usize);
            let old_font = SelectObject(dc, font.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let align_flag = match align {
                TextAlign::Left => DT_LEFT,
                TextAlign::Center => DT_CENTER,
            };
            let _ = DrawTextW(
                dc,
                &mut wide,
                &mut rect,
                align_flag | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(dc, old_font);
            let src = premultiply(color);
            for y in 0..height as usize {
                let mask_row =
                    std::slice::from_raw_parts(bits.add(y * stride as usize), width as usize);
                let dst_row = &mut target[y * width as usize..(y + 1) * width as usize];
                for (dst, &pixel) in dst_row.iter_mut().zip(mask_row) {
                    let b = (pixel & 0xFF) as f64;
                    let g = ((pixel >> 8) & 0xFF) as f64;
                    let r = ((pixel >> 16) & 0xFF) as f64;
                    let coverage = ((r + g + b) / (3.0 * 255.0)).clamp(0.0, 1.0);
                    if coverage > 0.0 {
                        blend(dst, src, coverage);
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn blit(
    target: &mut [u32],
    target_w: u32,
    target_h: u32,
    source: &[u32],
    src_w: u32,
    src_h: u32,
    x0: u32,
    y0: u32,
    opacity: f64,
) {
    for sy in 0..src_h {
        let dy = y0 + sy;
        if dy >= target_h {
            break;
        }
        for sx in 0..src_w {
            let dx = x0 + sx;
            if dx >= target_w {
                break;
            }
            let pixel = source[(sy * src_w + sx) as usize];
            if pixel != 0 {
                blend(&mut target[(dy * target_w + dx) as usize], pixel, opacity);
            }
        }
    }
}

fn premultiply(color: Rgba) -> u32 {
    let a = color.a as u32;
    let r = color.r as u32 * a / 255;
    let g = color.g as u32 * a / 255;
    let b = color.b as u32 * a / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

fn blend(destination: &mut u32, source: u32, opacity: f64) {
    let opacity = opacity.clamp(0.0, 1.0);
    let sa = (((source >> 24) & 0xFF) as f64 * opacity).round() as u32;
    if sa == 0 {
        return;
    }
    let sr = (((source >> 16) & 0xFF) as f64 * opacity).round() as u32;
    let sg = (((source >> 8) & 0xFF) as f64 * opacity).round() as u32;
    let sb = ((source & 0xFF) as f64 * opacity).round() as u32;
    let da = (*destination >> 24) & 0xFF;
    let dr = (*destination >> 16) & 0xFF;
    let dg = (*destination >> 8) & 0xFF;
    let db = *destination & 0xFF;
    let inv = 255 - sa;
    let oa = sa + da * inv / 255;
    let or = sr + dr * inv / 255;
    let og = sg + dg * inv / 255;
    let ob = sb + db * inv / 255;
    *destination = (oa << 24) | (or << 16) | (og << 8) | ob;
}

/// Present a rendered premultiplied frame to a WS_EX_LAYERED Win32 window.
pub fn present_to_layered_window(hwnd: HWND, frame: &RenderedFrame) {
    let width = frame.width as i32;
    let height = frame.height as i32;
    if width <= 0 || height <= 0 {
        return;
    }
    // SAFETY: DCs and bitmap are owned locally and released before return; `bits` is checked
    // non-null and holds `width * height` u32s matching `frame.pixels`.
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if ex_style & WS_EX_LAYERED.0 as i32 == 0 {
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style | WS_EX_LAYERED.0 as i32);
        }
        let screen_dc = GetDC(None);
        let memory_dc = CreateCompatibleDC(Some(screen_dc));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(memory_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_default();
        if bitmap.is_invalid() || bits.is_null() {
            let _ = DeleteDC(memory_dc);
            ReleaseDC(None, screen_dc);
            return;
        }
        let old = SelectObject(memory_dc, bitmap.into());
        let dst = std::slice::from_raw_parts_mut(
            bits as *mut u32,
            frame.width as usize * frame.height as usize,
        );
        for (target, &source) in dst.iter_mut().zip(&frame.pixels) {
            *target = if source >> 24 == 0 {
                0x0100_0000
            } else {
                source
            };
        }
        let source = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let blend_fn = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        if let Err(error) = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            None,
            Some(&size),
            Some(memory_dc),
            Some(&source),
            COLORREF(0),
            Some(&blend_fn),
            ULW_ALPHA,
        ) {
            diagnose::log(format!("UpdateLayeredWindow failed: {error}"));
        }
        SelectObject(memory_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory_dc);
        ReleaseDC(None, screen_dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn logical_dimensions_match_all_three_styles() {
        assert_eq!(
            logical_dimensions(WidgetStyle::ClassicV1, 1, false),
            (217, 46)
        );
        assert_eq!(
            logical_dimensions(WidgetStyle::ClassicV1, 2, false),
            (285, 46)
        );
        assert_eq!(
            logical_dimensions(WidgetStyle::ClassicV1, 3, false),
            (375, 46)
        );

        assert_eq!(
            logical_dimensions(WidgetStyle::FluentQuad, 1, false),
            (175, 46)
        );
        assert_eq!(
            logical_dimensions(WidgetStyle::FluentQuad, 2, false),
            (246, 46)
        );
        assert_eq!(
            logical_dimensions(WidgetStyle::FluentQuad, 3, false),
            (339, 46)
        );

        assert_eq!(
            logical_dimensions(WidgetStyle::ClassicVertical, 3, false),
            (62, 192)
        );
        assert_eq!(
            logical_dimensions(WidgetStyle::ClassicVertical, 3, true),
            (70, 200)
        );
    }

    #[test]
    fn duration_short_formats_match_classic_v1() {
        assert_eq!(format_duration_short(0), "now");
        assert_eq!(format_duration_short(45), "45s");
        assert_eq!(format_duration_short(125), "2m");
        assert_eq!(format_duration_short(5_400), "1.5h");
        assert_eq!(format_duration_short(10_800), "3h");
        assert_eq!(format_duration_short(86_400 * 3), "3d");
        assert_eq!(format_duration_short(86_400 * 2 + 43_200), "2.5d");
    }

    #[test]
    fn renders_all_three_styles_with_dual_antigravity() {
        let now = SystemTime::now();
        let make = |s, w| UsageData {
            session: UsageSection {
                available: true,
                percentage: s,
                resets_at: Some(now + Duration::from_secs(7_200)),
            },
            weekly: UsageSection {
                available: true,
                percentage: w,
                resets_at: Some(now + Duration::from_secs(86_400 * 4)),
            },
            ..Default::default()
        };
        let mut agy = make(80.0, 20.0);
        agy.external_pool = Some(Box::new(make(45.0, 12.0)));
        let data = AppUsageData::from_iter([
            (ProviderId::Claude, make(42.0, 68.0)),
            (ProviderId::Codex, make(15.0, 30.0)),
            (ProviderId::Antigravity, agy),
        ]);
        for (style, floating) in [
            (WidgetStyle::ClassicV1, false),
            (WidgetStyle::FluentQuad, false),
            (WidgetStyle::ClassicVertical, false),
            (WidgetStyle::ClassicVertical, true),
        ] {
            let frame = render(
                Some(&data),
                RenderParams {
                    style,
                    providers: ProviderSet::from_enabled(ProviderId::ALL),
                    show_antigravity_gemini: true,
                    show_antigravity_external: true,
                    crossfade_gemini_opacity: 0.5,
                    floating_card: floating,
                    countdown: false,
                    dark_mode: true,
                    poll_ok: true,
                    has_error: false,
                    scale: 1.25,
                    now,
                },
            );
            assert!(frame.width > 0 && frame.height > 0);
            assert!(frame.pixels.iter().any(|&p| (p >> 24) > 0));
        }
    }
}
