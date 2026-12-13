// Expanded panel shown when a bubble is left-clicked.
//
// Plain opaque top-most popup with two horizontal usage bars (session/5h and
// weekly/7d) plus countdown text. Closes on focus loss.

use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::LocaleStrings;
use crate::os::dpi::scale as scale_to_dpi;
use crate::os::{to_utf16_nul as wide_str, Rgb as Color};
use crate::usage::ProviderId;

const CLASS_NAME: &str = "ClaudeCodeUsageBubblePanel";
const PANEL_W_LOGICAL: i32 = 422;
const PANEL_H_LOGICAL: i32 = 264;
const CODEX_PANEL_H_LOGICAL: i32 = 356;
const CLAUDE_PANEL_H_LOGICAL: i32 = 294;
const PADDING_LOGICAL: i32 = 14;
const HEADER_GAP_LOGICAL: i32 = 24;
const QUOTA_STEP_LOGICAL: i32 = 30;
const DETAILS_GAP_LOGICAL: i32 = 4;
const DETAIL_STEP_LOGICAL: i32 = 22;
const DETAIL_HEIGHT_LOGICAL: i32 = 18;
const LABEL_W_LOGICAL: i32 = 28;
const RIGHT_TEXT_W_LOGICAL: i32 = 200;
const BAR_HEIGHT_LOGICAL: i32 = 14;

pub struct PanelData {
    pub windows: crate::usage::UsageWindows,
    pub model: ProviderId,
    pub reset_text: String,
    pub tokens_text: String,
    pub token_breakdown: Vec<String>,
    pub budget_text: String,
    pub pace_text: String,
    pub tokens_today_text: String,
    pub cycle_lines: Vec<String>,
    pub credits_count_text:String,
    pub credits_expiry_text:String,
    pub is_dark: bool,
    pub strings: LocaleStrings,
}

struct PanelState {
    hwnd: HWND,
    anchor: RECT,
    data: PanelData,
}

// HWND wraps `*mut c_void` which is `!Send`, but the panel state is only ever
// accessed from the UI thread — the Mutex exists to satisfy the `OnceLock`
// static contract, not because of real cross-thread sharing.
unsafe impl Send for PanelState {}

fn state() -> &'static Mutex<Option<PanelState>> {
    static S: OnceLock<Mutex<Option<PanelState>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn lock_state() -> MutexGuard<'static, Option<PanelState>> {
    state().lock().expect("panel state mutex poisoned")
}

pub fn register_class() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| unsafe {
        let class_w = wide_str(CLASS_NAME);
        let hinstance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(hinstance.0),
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: PCWSTR::from_raw(class_w.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            log::error!("panel RegisterClassExW returned 0");
        }
    });
}

pub fn is_visible() -> bool {
    let s = lock_state();
    s.as_ref()
        .map(|p| unsafe { IsWindowVisible(p.hwnd).as_bool() })
        .unwrap_or(false)
}

pub fn current_model() -> Option<ProviderId> {
    lock_state().as_ref().map(|p| p.data.model)
}

/// Show the panel for the given model, anchored near the supplied bubble HWND.
/// If a panel is already visible, hide it instead (toggle).
pub fn toggle(data: PanelData, anchor_hwnd: HWND) {
    if is_visible() && current_model() == Some(data.model) {
        log::info!("panel toggle: hide (was visible)");
        hide();
        return;
    }
    log::info!("panel toggle: show");
    show(data, anchor_hwnd);
}

pub fn show(data: PanelData, anchor_hwnd: HWND) {
    register_class();

    let mut anchor_rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(anchor_hwnd, &mut anchor_rect);
    }
    let dpi = unsafe { GetDpiForWindow(anchor_hwnd).max(96) };
    let panel_w = scale_to_dpi(PANEL_W_LOGICAL, dpi);
    let panel_h = visible_height(&data, dpi, work_area(anchor_rect));
    let (x, y) = place_near(anchor_rect, panel_w, panel_h);

    let existing_hwnd = lock_state().as_ref().map(|p| p.hwnd);
    let hwnd = match existing_hwnd {
        Some(h) => h,
        None => match create_panel_window(x, y, panel_w, panel_h) {
            Some(h) => h,
            None => return,
        },
    };

    apply_win11_window_chrome(hwnd);

    {
        let mut guard = lock_state();
        *guard = Some(PanelState { hwnd, anchor: anchor_rect, data });
    }

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            x,
            y,
            panel_w,
            panel_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        sync_scrollbar(hwnd, true);
        let _ = InvalidateRect(hwnd, None, true);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn panel_height(data: &PanelData, dpi: u32) -> i32 {
    let base = match data.model {
        ProviderId::ChatGpt => CODEX_PANEL_H_LOGICAL,
        ProviderId::Claude => CLAUDE_PANEL_H_LOGICAL,
        ProviderId::OpenCodeGo => PANEL_H_LOGICAL,
    };
    let line_count = detail_lines(data).count().max(1) as i32;
    let detail_bottom = details_top(data.windows.displayed().len(), dpi)
        + (line_count - 1) * scale_to_dpi(DETAIL_STEP_LOGICAL, dpi)
        + scale_to_dpi(DETAIL_HEIGHT_LOGICAL, dpi);
    scale_to_dpi(base, dpi).max(detail_bottom + scale_to_dpi(PADDING_LOGICAL, dpi))
}

fn visible_height(data: &PanelData, dpi: u32, bounds: RECT) -> i32 {
    let available = (bounds.bottom - bounds.top).max(1);
    panel_height(data, dpi).min(available * 4 / 5)
}

fn visible_rows(data: &PanelData, dpi: u32, height: i32) -> usize {
    let space = height - details_top(data.windows.displayed().len(), dpi)
        - scale_to_dpi(PADDING_LOGICAL, dpi);
    let step = scale_to_dpi(DETAIL_STEP_LOGICAL, dpi);
    let row = scale_to_dpi(DETAIL_HEIGHT_LOGICAL, dpi);
    (1 + (space - row).max(0) / step) as usize
}

fn scrollbar(hwnd: HWND) -> SCROLLINFO {
    let mut info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        ..Default::default()
    };
    unsafe {
        let _ = GetScrollInfo(hwnd, SB_VERT, &mut info);
    }
    info
}

fn sync_scrollbar(hwnd: HWND, reset: bool) {
    let mut rect = RECT::default();
    let dpi = unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        GetDpiForWindow(hwnd).max(96)
    };
    let mut info = scrollbar(hwnd);
    {
        let guard = lock_state();
        let Some(panel) = guard.as_ref() else { return };
        info.nPage = visible_rows(&panel.data, dpi, rect.bottom) as u32;
        info.nMax = detail_lines(&panel.data).count().max(1) as i32 - 1;
    }
    info.fMask = SIF_RANGE | SIF_PAGE | SIF_POS;
    if reset {
        info.nPos = 0;
    }
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &info, true);
    }
}

fn scroll(hwnd: HWND, action: SCROLLBAR_COMMAND, rows: i32) {
    let mut info = scrollbar(hwnd);
    info.nPos = match action {
        SB_LINEUP => info.nPos - rows,
        SB_LINEDOWN => info.nPos + rows,
        SB_PAGEUP => info.nPos - info.nPage as i32,
        SB_PAGEDOWN => info.nPos + info.nPage as i32,
        SB_THUMBPOSITION | SB_THUMBTRACK => info.nTrackPos,
        SB_TOP => 0,
        SB_BOTTOM => info.nMax,
        _ => return,
    };
    info.fMask = SIF_POS;
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &info, true);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn details_top(quota_count: usize, dpi: u32) -> i32 {
    scale_to_dpi(PADDING_LOGICAL, dpi)
        + scale_to_dpi(HEADER_GAP_LOGICAL, dpi)
        + quota_count.max(1) as i32 * scale_to_dpi(QUOTA_STEP_LOGICAL, dpi)
        + scale_to_dpi(DETAILS_GAP_LOGICAL, dpi)
}

fn detail_lines(data: &PanelData) -> impl Iterator<Item = &str> {
    std::iter::once(&data.tokens_today_text)
        .chain(&data.token_breakdown)
        .chain(&data.cycle_lines)
        .chain([
            &data.reset_text,
            &data.budget_text,
            &data.pace_text,
            &data.tokens_text,
            &data.credits_count_text,
            &data.credits_expiry_text,
        ])
        .map(String::as_str)
        .filter(|line| !line.is_empty())
}

fn create_panel_window(x: i32, y: i32, w: i32, h: i32) -> Option<HWND> {
    let hwnd = unsafe {
        let class_w = wide_str(CLASS_NAME);
        let title_w = wide_str("Detalhes do consumo");
        let hinstance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PCWSTR::from_raw(class_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_POPUP,
            x,
            y,
            w,
            h,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };
    if hwnd == HWND::default() {
        log::error!("panel CreateWindowExW failed");
        None
    } else {
        Some(hwnd)
    }
}

/// Apply Windows 11 rounded corners. Win11-only — `DwmSetWindowAttribute`
/// returns an error on Win10 and earlier, which we deliberately swallow so
/// the panel falls back to square corners without complaint. Idempotent:
/// DWM ignores redundant identical-value sets, so calling this on every
/// `show()` is safe.
fn apply_win11_window_chrome(hwnd: HWND) {
    unsafe {
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

pub fn hide() {
    let hwnd_opt = lock_state().as_ref().map(|p| p.hwnd);
    if let Some(hwnd) = hwnd_opt {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn destroy() {
    let hwnd_opt = lock_state().as_ref().map(|p| p.hwnd);
    if let Some(hwnd) = hwnd_opt {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    *lock_state() = None;
}

/// Refresh the panel's data (called from app when poll cycle completes).
pub fn refresh_data(data: PanelData) {
    let (hwnd, anchor, height) = {
        let mut guard = lock_state();
        let Some(p) = guard.as_mut() else {
            return;
        };
        if p.data.model != data.model {
            // Showing a different model right now — caller can decide whether to swap.
            return;
        }
        let dpi = unsafe { GetDpiForWindow(p.hwnd).max(96) };
        let height = visible_height(&data, dpi, work_area(p.anchor));
        p.data = data;
        (p.hwnd, p.anchor, height)
    };
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && rect.bottom - rect.top != height {
            let width = rect.right - rect.left;
            let (x, y) = place_near(anchor, width, height);
            let _ = SetWindowPos(
                hwnd, HWND::default(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        sync_scrollbar(hwnd, false);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

// ---------- Window proc & painting ----------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(hwnd, hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as i16 as i32;
            let rows = (delta.abs() * 3 / WHEEL_DELTA as i32).max(1);
            scroll(hwnd, if delta < 0 { SB_LINEDOWN } else { SB_LINEUP }, rows);
            LRESULT(0)
        }
        WM_VSCROLL => {
            scroll(hwnd, SCROLLBAR_COMMAND((wparam.0 & 0xffff) as i32), 1);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wparam.0 as u16) {
                VK_UP => scroll(hwnd, SB_LINEUP, 1),
                VK_DOWN => scroll(hwnd, SB_LINEDOWN, 1),
                VK_PRIOR => scroll(hwnd, SB_PAGEUP, 1),
                VK_NEXT => scroll(hwnd, SB_PAGEDOWN, 1),
                VK_HOME => scroll(hwnd, SB_TOP, 1),
                VK_END => scroll(hwnd, SB_BOTTOM, 1),
                VK_ESCAPE => hide(),
                _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            // Close the panel when it loses focus. Use ShowWindow rather than
            // DestroyWindow so we can re-show it next click without re-creating.
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            *lock_state() = None;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn paint(hwnd: HWND, hdc: HDC) {
    let Some(data) = clone_data() else {
        return;
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    let scaled = |v: i32| scale_to_dpi(v, dpi);

    let bg = if data.is_dark {
        Color::from_hex("#1F1F1F")
    } else {
        Color::from_hex("#FAFAFA")
    };
    let text_color = if data.is_dark {
        Color::from_hex("#EAEAEA")
    } else {
        Color::from_hex("#1F1F1F")
    };
    let track = if data.is_dark {
        Color::from_hex("#3A3A3A")
    } else {
        Color::from_hex("#D6D6D6")
    };

    unsafe {
        let bg_brush = CreateSolidBrush(COLORREF(bg.into_colorref()));
        FillRect(hdc, &rc, bg_brush);
        let _ = DeleteObject(bg_brush);

        let stripe_color = crate::usage_color::accent_color_for(data.model, data.is_dark);
        let stripe_w = scaled(4);
        let stripe_rect = RECT {
            left: 0,
            top: 0,
            right: stripe_w,
            bottom: rc.bottom,
        };
        let stripe_brush = CreateSolidBrush(COLORREF(stripe_color.into_colorref()));
        FillRect(hdc, &stripe_rect, stripe_brush);
        let _ = DeleteObject(stripe_brush);

        // Header row: model label
        let header = match data.model {
            ProviderId::Claude => data.strings.claude_label.clone(),
            ProviderId::ChatGpt => data.strings.chatgpt_label.clone(),
            ProviderId::OpenCodeGo => data.strings.opencode_go_label.clone(),
        };
        draw_text(
            hdc,
            &header,
            text_color,
            scaled(PADDING_LOGICAL),
            scaled(PADDING_LOGICAL),
            rc.right - 2 * scaled(PADDING_LOGICAL),
            scaled(18),
            true,
            dpi,
        );

        let bar_x = scaled(PADDING_LOGICAL) + scaled(LABEL_W_LOGICAL) + scaled(4);
        let bar_w =
            rc.right - bar_x - scaled(PADDING_LOGICAL) - scaled(RIGHT_TEXT_W_LOGICAL) - scaled(4);
        let row1_y = scaled(PADDING_LOGICAL) + scaled(HEADER_GAP_LOGICAL);

        let windows=data.windows.displayed();
        let mut next_y=row1_y;
        for window in &windows {
            let label=window.label();
            let text=crate::i18n::format_window_remaining(window,&data.strings);
            let accent=crate::usage_color::bar_fill_color(data.model,data.is_dark,window.utilization);
            draw_row(hdc,&label,scaled(PADDING_LOGICAL),next_y,bar_x,bar_w,
                scaled(BAR_HEIGHT_LOGICAL),window.utilization,&text,text_color,track,accent,dpi);
            next_y+=scaled(QUOTA_STEP_LOGICAL);
        }
        if windows.is_empty() {
            draw_text(hdc,"Cota indisponível",text_color,scaled(PADDING_LOGICAL),next_y,
                rc.right-scaled(2*PADDING_LOGICAL),scaled(18),false,dpi);
        }
        let text_w = rc.right - 2 * scaled(PADDING_LOGICAL);
        let mut line_y = details_top(windows.len(), dpi);
        let line_step = scaled(DETAIL_STEP_LOGICAL);
        let first = scrollbar(hwnd).nPos.max(0) as usize;
        let rows = visible_rows(&data, dpi, rc.bottom);
        for line in detail_lines(&data).skip(first).take(rows) {
            draw_text(
                hdc,
                line,
                text_color,
                scaled(PADDING_LOGICAL),
                line_y,
                text_w,
                scaled(DETAIL_HEIGHT_LOGICAL),
                false,
                dpi,
            );
            line_y += line_step;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_row(
    hdc: HDC,
    label: &str,
    label_x: i32,
    row_y: i32,
    bar_x: i32,
    bar_w: i32,
    bar_h: i32,
    pct: f64,
    right_text: &str,
    text_color: Color,
    track: Color,
    accent: Color,
    dpi: u32,
) {
    let scaled = |v: i32| scale_to_dpi(v, dpi);
    let label_w = scaled(LABEL_W_LOGICAL);
    draw_text(
        hdc,
        label,
        text_color,
        label_x,
        row_y - scaled(2),
        label_w,
        bar_h + scaled(4),
        false,
        dpi,
    );

    unsafe {
        let track_brush = CreateSolidBrush(COLORREF(track.into_colorref()));
        let bar_rect = RECT {
            left: bar_x,
            top: row_y,
            right: bar_x + bar_w,
            bottom: row_y + bar_h,
        };
        FillRect(hdc, &bar_rect, track_brush);
        let _ = DeleteObject(track_brush);

        let fill_w = ((pct.clamp(0.0, 100.0) / 100.0) * bar_w as f64).round() as i32;
        if fill_w > 0 {
            let accent_brush = CreateSolidBrush(COLORREF(accent.into_colorref()));
            let fill_rect = RECT {
                left: bar_x,
                top: row_y,
                right: bar_x + fill_w,
                bottom: row_y + bar_h,
            };
            FillRect(hdc, &fill_rect, accent_brush);
            let _ = DeleteObject(accent_brush);
        }
    }

    let right_text_x = bar_x + bar_w + scaled(8);
    let right_text_w = scaled(RIGHT_TEXT_W_LOGICAL);
    draw_text(
        hdc,
        right_text,
        text_color,
        right_text_x,
        row_y - scaled(2),
        right_text_w,
        bar_h + scaled(4),
        false,
        dpi,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    hdc: HDC,
    text: &str,
    color: Color,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bold: bool,
    dpi: u32,
) {
    let mut text_w: Vec<u16> = text.encode_utf16().collect();
    let font_size = if bold {
        scale_to_dpi(13, dpi)
    } else {
        scale_to_dpi(11, dpi)
    };
    let font_name = wide_str("Segoe UI");
    unsafe {
        let weight = if bold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
        let font = CreateFontW(
            -font_size,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (FF_SWISS.0 | DEFAULT_PITCH.0) as u32,
            PCWSTR::from_raw(font_name.as_ptr()),
        );
        let old_font = SelectObject(hdc, font);
        SetTextColor(hdc, COLORREF(color.into_colorref()));
        SetBkMode(hdc, TRANSPARENT);
        let mut rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let _ = DrawTextW(
            hdc,
            &mut text_w,
            &mut rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SelectObject(hdc, old_font);
        let _ = DeleteObject(font);
    }
}

fn clone_data() -> Option<PanelData> {
    let guard = lock_state();
    let p = guard.as_ref()?;
    Some(PanelData {
        model: p.data.model,
        windows: p.data.windows,
        reset_text: p.data.reset_text.clone(),
        tokens_text: p.data.tokens_text.clone(),
        token_breakdown: p.data.token_breakdown.clone(),
        budget_text: p.data.budget_text.clone(),
        pace_text: p.data.pace_text.clone(),
        tokens_today_text: p.data.tokens_today_text.clone(),
        cycle_lines: p.data.cycle_lines.clone(),
        credits_count_text:p.data.credits_count_text.clone(),credits_expiry_text:p.data.credits_expiry_text.clone(),
        is_dark: p.data.is_dark,
        strings: p.data.strings.clone(),
    })
}

fn work_area(anchor: RECT) -> RECT {
    unsafe {
        let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcWork
        } else {
            let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            RECT {
                left,
                top,
                right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }
}

fn place_near(anchor: RECT, panel_w: i32, panel_h: i32) -> (i32, i32) {
    let bounds = work_area(anchor);
    let below = anchor.bottom + 8;
    let y = if below + panel_h <= bounds.bottom {
        below
    } else {
        anchor.top - panel_h - 8
    }
    .clamp(bounds.top, (bounds.bottom - panel_h).max(bounds.top));
    let x = anchor
        .left
        .clamp(bounds.left, (bounds.right - panel_w).max(bounds.left));
    (x, y)
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    static NATIVE_PANEL: Mutex<()> = Mutex::new(());

    fn fixture(model: ProviderId) -> PanelData {
        let mut data = PanelData {
            windows: crate::usage::UsageWindows {
                primary: crate::usage::Window {
                    reported: true,
                    utilization: 27.0,
                    duration_secs: Some(18_000),
                    ..Default::default()
                },
                secondary: crate::usage::Window {
                    reported: true,
                    utilization: 52.0,
                    duration_secs: Some(604_800),
                    ..Default::default()
                },
            },
            model,
            reset_text: "Falta para resetar: 2h 30min".into(),
            tokens_text: "Média bruta da conta 03/12–09/12: 123.456.789 tokens/dia".into(),
            budget_text: "Orçamento: 17%/dia".into(),
            pace_text: "Ritmo: 2%/h".into(),
            tokens_today_text: "Hoje neste PC (sem cache): 4.500.000 tokens".into(),
            cycle_lines: [
                "5h desde o reset · 123.456.789 tokens locais",
                "Início 11/12 09:30 · 2h 42min decorridos",
                "7d desde o reset · 123.456.789 tokens locais",
                "Início 09/12 23:00 · 2d 13h decorridos",
                "Cota semanal lida no Desktop em 11/12 12:12",
            ]
            .map(String::from)
            .into(),
            token_breakdown: [
                "Entrada sem cache: 4.000.000 tokens",
                "Entrada reutilizada do cache: 190.000.000 tokens",
                "Saída: 500.000 tokens",
                "Total bruto registrado: 194.500.000 tokens",
            ]
            .map(String::from)
            .into(),
            credits_count_text: "Resets disponíveis: 2".into(),
            credits_expiry_text: "Validade: 15/12 18:00".into(),
            is_dark: true,
            strings: crate::i18n::I18n::load().strings().clone(),
        };
        if model == ProviderId::Claude {
            data.tokens_text.clear();
            data.pace_text.clear();
            data.credits_count_text.clear();
            data.credits_expiry_text.clear();
            data.tokens_today_text = "Hoje neste PC (sem cache): 5.300.000 tokens".into();
            data.token_breakdown
                .insert(1, "Gravação de cache: 800.000 tokens".into());
            data.token_breakdown[4] = "Total bruto registrado: 195.300.000 tokens".into();
        } else {
            data.cycle_lines.pop();
        }
        data
    }

    #[test]
    fn panel_groups_daily_totals_and_breakdown_before_cycles_at_all_dpis() {
        for model in [ProviderId::ChatGpt, ProviderId::Claude] {
            let mut data = fixture(model);
            let lines: Vec<_> = detail_lines(&data).collect();
            let first_cycle = data.token_breakdown.len() + 1;
            assert_eq!(lines[0], data.tokens_today_text);
            assert_eq!(&lines[1..first_cycle], data.token_breakdown);
            assert_eq!(&lines[first_cycle..first_cycle + data.cycle_lines.len()], data.cycle_lines);
            let heights = [96, 120, 144, 192].map(|dpi| panel_height(&data, dpi));
            data.cycle_lines.clear();
            for (dpi, with_cycles) in [96, 120, 144, 192].into_iter().zip(heights) {
                assert!(with_cycles > panel_height(&data, dpi));
            }
        }
    }

    #[test]
    fn long_model_lists_scroll_to_last_row_and_clamp_after_refresh() {
        let _native = NATIVE_PANEL.lock().unwrap();
        let mut data = fixture(ProviderId::ChatGpt);
        data.cycle_lines.extend((0..80).map(|i| format!("Modelo {i}")));
        let count = detail_lines(&data).count();
        let anchor = RECT { left: 0, top: 0, right: 100, bottom: 75 };
        for dpi in [96, 120, 144, 192] {
            let bounds = RECT { bottom: 720, ..Default::default() };
            let height = visible_height(&data, dpi, bounds);
            assert_eq!(height, 576);
            let rows = visible_rows(&data, dpi, height);
            assert!(rows > 0 && rows < count);
        }
        register_class();
        let hwnd = create_panel_window(0, 0, PANEL_W_LOGICAL, 420).unwrap();
        *lock_state() = Some(PanelState { hwnd, anchor, data });
        sync_scrollbar(hwnd, true);
        assert_eq!(scrollbar(hwnd).nPos, 0);
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, WPARAM(((-120i16 as u16) as usize) << 16), LPARAM(0));
        }
        assert_eq!(scrollbar(hwnd).nPos, 3);
        scroll(hwnd, SB_BOTTOM, 1);
        let last = scrollbar(hwnd);
        assert_eq!(last.nPos as usize + last.nPage as usize, count);
        sync_scrollbar(hwnd, false);
        assert_eq!(scrollbar(hwnd).nPos, last.nPos);
        let mut short = fixture(ProviderId::ChatGpt);
        short.cycle_lines.clear();
        short.token_breakdown.clear();
        refresh_data(short);
        assert!(scrollbar(hwnd).nPos < last.nPos);
        destroy();
    }

    #[test]
    fn render_native_token_details_preview_when_requested() {
        let Some(path) = std::env::var_os("CODEX_WIDGET_PANEL_PREVIEW") else {
            return;
        };
        let _native = NATIVE_PANEL.lock().unwrap();
        let model = if std::env::var("CODEX_WIDGET_PREVIEW_PROVIDER").as_deref() == Ok("claude") {
            ProviderId::Claude
        } else {
            ProviderId::ChatGpt
        };
        let data = fixture(model);
        let mut initial = fixture(model);
        initial.cycle_lines.clear();
        register_class();
        let hwnd = create_panel_window(0, 0, PANEL_W_LOGICAL, panel_height(&initial, 96)).unwrap();
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
        let width = scale_to_dpi(PANEL_W_LOGICAL, dpi);
        let anchor = RECT { left: 0, top: 0, right: 100, bottom: 75 };
        let height = visible_height(&data, dpi, work_area(anchor));
        unsafe {
            let _ = SetWindowPos(
                hwnd, HWND::default(), 0, 0, width, panel_height(&initial, dpi),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        *lock_state() = Some(PanelState { hwnd, anchor, data: initial });
        refresh_data(data);
        let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32).unwrap();
        unsafe {
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect).unwrap();
            assert_eq!(rect.bottom, height);
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let previous = SelectObject(dc, bmp);
            paint(hwnd, dc);
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
            for (pixel, rgba) in pixels.chunks_exact(4).zip(pixmap.data_mut().chunks_exact_mut(4)) {
                rgba.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
            SelectObject(dc, previous);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
        }
        destroy();
        pixmap.save_png(path).unwrap();
    }
}
