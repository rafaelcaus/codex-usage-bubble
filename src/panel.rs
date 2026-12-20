// Expanded panel shown when a bubble is left-clicked.
//
// One compact view, with one line per active quota cycle.

use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::codex_tokens::format_tokens;
use crate::i18n::LocaleStrings;
use crate::ledger::Stats;
use crate::os::dpi::scale as scale_to_dpi;
use crate::os::{to_utf16_nul as wide_str, Rgb as Color};
use crate::usage::ProviderId;

const CLASS_NAME: &str = "ClaudeCodeUsageBubblePanel";
const PANEL_W_LOGICAL: i32 = 422;
const PADDING_LOGICAL: i32 = 16;
const HEADER_GAP_LOGICAL: i32 = 32;
const QUOTA_STEP_LOGICAL: i32 = 30;
const QUOTA_NOTE_HEIGHT_LOGICAL: i32 = 18;
const QUOTA_NOTE_GAP_LOGICAL: i32 = 5;
pub const MODEL_START: &str = "Por modelo";
pub const MODEL_END: &str = "Fim dos modelos";

const COVERAGE: &str = "Cobertura";
const COMPLETE: &str = "Completa nos registros";
const NET: &str = "Sem leitura de cache";

fn token_amount(count: Option<u64>) -> String {
    match count {
        Some(1) => "1 token".into(),
        Some(n) => format!("{} tokens", format_tokens(n)),
        None => "Não informado".into(),
    }
}

fn collection_age(seconds: i64) -> String {
    match seconds {
        ..=-1 => "Horário indisponível".into(),
        0 => "Agora".into(),
        1..=59 => format!("Há {seconds} s"),
        60..=3599 => format!("Há {} min", seconds / 60),
        3600..=86399 => format!("Há {} h {} min", seconds / 3600, seconds % 3600 / 60),
        _ => format!("Há {} d", seconds / 86400),
    }
}

/// Only describes the records eligible for today's measurement. Official quota
/// and account activity use separate sources and don't contribute to this sum.
pub fn summary(stats: Stats, source: &str, age_secs: i64) -> Vec<(String, String)> {
    let quality = if stats.inconsistent {
        "Com inconsistências"
    } else if stats.partial || stats.net.is_none() || stats.output.is_none() {
        "Parcial"
    } else {
        COMPLETE
    };
    vec![
        (
            "Hoje · inclui cache".into(),
            token_amount(Some(stats.gross)),
        ),
        (NET.into(), token_amount(stats.net)),
        (COVERAGE.into(), quality.into()),
        ("Origem".into(), source.into()),
        ("Idade dos dados".into(), collection_age(age_secs)),
    ]
}

/// Present cache as a breakdown of total input for both providers. Claude's
/// separate creation count is already part of gross, as is Codex's write count.
pub fn composition(stats: Stats, id: ProviderId) -> Vec<String> {
    let input = stats.output.and_then(|n| stats.gross.checked_sub(n));
    let read = stats.net.and_then(|n| stats.gross.checked_sub(n));
    let other = stats
        .net
        .zip(stats.output)
        .and_then(|(n, output)| n.checked_sub(output))
        .zip(stats.write)
        .and_then(|(uncached, write)| uncached.checked_sub(write));
    let write_label = if id == ProviderId::Claude {
        "↳ Criação de cache"
    } else {
        "↳ Escrita de cache"
    };
    let mut lines: Vec<_> = [
        (NET, stats.net),
        ("Entrada total", input),
        ("↳ Leitura de cache", read),
        (write_label, stats.write),
        ("↳ Demais entradas", other),
        ("Saída total", stats.output),
        ("↳ Raciocínio", stats.reasoning),
    ]
    .into_iter()
    .map(|(label, n)| format!("{label}: {}", token_amount(n)))
    .collect();
    lines.push(format!(
        "Registros únicos: {}",
        format_tokens(stats.count as u64)
    ));
    lines
}

#[derive(Clone)]
pub struct PanelData {
    pub today: (String, String),
    pub compact_cycles: Vec<(String, String)>,
    pub summary: Vec<(String, String)>,
    pub windows: crate::usage::UsageWindows,
    pub quota_note: Option<String>,
    pub model: ProviderId,
    pub is_dark: bool,
    pub strings: LocaleStrings,
}

impl PanelData {
    fn quota_note(&self) -> Option<&str> {
        self.quota_note
            .as_deref()
            .filter(|note| !note.trim().is_empty())
    }

    fn window_title(&self) -> Vec<u16> {
        match self.quota_note() {
            Some(note) => wide_str(&format!("Detalhes do consumo · {note}")),
            None => wide_str("Detalhes do consumo"),
        }
    }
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
    let title = data.window_title();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(title.as_ptr()));
    }

    {
        let mut guard = lock_state();
        *guard = Some(PanelState {
            hwnd,
            anchor: anchor_rect,
            data,
        });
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

        let _ = InvalidateRect(hwnd, None, true);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn panel_height(data: &PanelData, dpi: u32) -> i32 {
    let (rows, footer) = compact_rows(data);
    details_top(data, dpi)
        + scale_to_dpi(
            42 + 30 * rows.len() as i32 + if footer.is_empty() { 12 } else { 36 },
            dpi,
        )
}
fn visible_height(data: &PanelData, dpi: u32, bounds: RECT) -> i32 {
    panel_height(data, dpi).min((bounds.bottom - bounds.top).max(1))
}
fn compact_rows(data: &PanelData) -> (Vec<(&str, &str)>, String) {
    let find = |key: &str| {
        data.summary
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let mut rows = Vec::new();
    if data.today.0 != crate::bubble::USD_TITLE {
        if let Some((k, v)) = data.summary.iter().find(|(k, _)| k.starts_with("API ·")) {
            rows.push((
                if k.ends_with("parcial") {
                    "API estimada · parcial"
                } else {
                    "API estimada hoje"
                },
                v.as_str(),
            ));
        }
    } else if let Some(v) = find(NET) {
        rows.push(("Sem leitura de cache", v));
    }
    rows.extend(
        data.compact_cycles
            .iter()
            .take(2)
            .map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let quality = find(COVERAGE).filter(|&q| q != COMPLETE).or_else(|| {
        data.summary
            .iter()
            .any(|(k, _)| {
                matches!(
                    (data.today.0.as_str(), k.as_str()),
                    (crate::bubble::USD_TITLE, "API · parcial")
                        | (crate::bubble::WEIGHTED_TITLE, "Ponderado · parcial")
                )
            })
            .then_some("Parcial")
    });
    let footer = [quality, find("Origem"), find("Idade dos dados")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
    (rows, footer)
}

fn quota_note_top(quota_count: usize, dpi: u32) -> i32 {
    scale_to_dpi(PADDING_LOGICAL + HEADER_GAP_LOGICAL, dpi)
        + quota_count.max(1) as i32 * scale_to_dpi(QUOTA_STEP_LOGICAL, dpi)
}

fn details_top(data: &PanelData, dpi: u32) -> i32 {
    let top = quota_note_top(data.windows.displayed().len(), dpi);
    if data.quota_note().is_some() {
        top + scale_to_dpi(QUOTA_NOTE_HEIGHT_LOGICAL + QUOTA_NOTE_GAP_LOGICAL, dpi)
    } else {
        top
    }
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
    let (hwnd, anchor, height, title) = {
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
        let title = (p.data.quota_note() != data.quota_note()).then(|| data.window_title());
        p.data = data;
        (p.hwnd, p.anchor, height, title)
    };
    unsafe {
        if let Some(title) = title {
            let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(title.as_ptr()));
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && rect.bottom - rect.top != height {
            let width = rect.right - rect.left;
            let (x, y) = place_near(anchor, width, height);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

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
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            hide();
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
    let Some(data) = lock_state().as_ref().map(|p| p.data.clone()) else {
        return;
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    let scaled = |v| scale_to_dpi(v, dpi);
    let pad = scaled(PADDING_LOGICAL);
    let width = rc.right - 2 * pad;
    let palette = |dark, light| Color::from_hex(if data.is_dark { dark } else { light });
    let bg = palette("#151723", "#FAFBFE");
    let fg = palette("#F1F3FC", "#191B32");
    let muted = palette("#AFB6CD", "#505871");
    let surface = palette("#23273A", "#E8ECF6");
    let rule = palette("#2F344A", "#DFE4F0");
    let accent = palette("#63DCD9", "#016B72");

    fill(hdc, rc, bg, 0);
    let header = match data.model {
        ProviderId::Claude => &data.strings.claude_label,
        ProviderId::ChatGpt => &data.strings.chatgpt_label,
        ProviderId::OpenCodeGo => &data.strings.opencode_go_label,
    };
    let text = |value: &str, x, y, w, h, size, bold, color, align| {
        draw_text(
            hdc,
            value,
            rect(x, y, w, h),
            scaled(size),
            bold,
            color,
            align,
        )
    };
    text(
        header,
        pad,
        scaled(10),
        width / 2,
        scaled(29),
        18,
        true,
        fg,
        DT_LEFT,
    );
    text(
        "Cota da conta",
        pad + width / 2,
        scaled(10),
        width / 2,
        scaled(29),
        12,
        true,
        muted,
        DT_RIGHT,
    );

    let windows = data.windows.displayed();
    let mut y = scaled(PADDING_LOGICAL + HEADER_GAP_LOGICAL);
    let h = scaled(22);
    if windows.is_empty() {
        text(
            "Cota indisponível",
            pad,
            y,
            width,
            h,
            13,
            false,
            muted,
            DT_LEFT,
        );
    }
    for window in &windows {
        let used = window.utilization.clamp(0., 100.);
        let remaining = 100. - used;
        let accent = crate::bubble::visual::balance_color(used, data.is_dark);
        let reset = crate::i18n::format_countdown(window.resets_at, &data.strings);
        let reset_w = if reset.is_empty() { 0 } else { scaled(94) };
        let right_w = scaled(107);
        let label_w = scaled(38);
        let left = pad + label_w;
        let track_w = width - label_w - right_w - reset_w;
        let bar_height = scaled(4);
        let bar_y = y + (h - bar_height) / 2;
        text(&window.label(), pad, y, label_w, h, 13, true, fg, DT_LEFT);
        fill(
            hdc,
            rect(left, bar_y, track_w, bar_height),
            rule,
            bar_height,
        );
        let filled = (track_w as f64 * remaining / 100.).round() as i32;
        if filled > 0 {
            fill(
                hdc,
                rect(left, bar_y, filled, bar_height),
                accent,
                bar_height.min(filled),
            );
        }
        text(
            &format!("{} restantes", crate::bubble::visual::pct(used)),
            left + track_w,
            y,
            right_w,
            h,
            13,
            true,
            accent,
            DT_RIGHT,
        );
        if !reset.is_empty() {
            text(
                &format!("renova em {reset}"),
                left + track_w + right_w,
                y,
                reset_w,
                h,
                12,
                false,
                muted,
                DT_RIGHT,
            );
        }
        y += scaled(QUOTA_STEP_LOGICAL);
    }
    if let Some(note) = data.quota_note() {
        text(
            note,
            pad,
            quota_note_top(windows.len(), dpi),
            width,
            scaled(QUOTA_NOTE_HEIGHT_LOGICAL),
            12,
            false,
            muted,
            DT_LEFT,
        );
    }
    let (rows, footer) = compact_rows(&data);
    let top = details_top(&data, dpi);
    let title = match data.today.0.as_str() {
        crate::bubble::DAILY_TITLE => "Hoje · sem leitura de cache",
        crate::bubble::WEIGHTED_TITLE => "Hoje · ponderado",
        crate::bubble::USD_TITLE => "Hoje · API estimada",
        crate::bubble::GROSS_TITLE => "Hoje · com cache",
        "Consumo da API:" => "Consumo da API",
        _ => "Hoje",
    };
    let value = if data.today.1.is_empty() {
        "Indisponível"
    } else {
        &data.today.1
    };
    fill(hdc, rect(pad, top, width, scaled(38)), surface, scaled(12));
    let inset = scaled(10);
    text(
        title,
        pad + inset,
        top,
        width / 2 - inset,
        scaled(38),
        13,
        true,
        fg,
        DT_LEFT,
    );
    text(
        value,
        pad + width / 2,
        top,
        width - width / 2 - inset,
        scaled(38),
        16,
        true,
        accent,
        DT_RIGHT,
    );
    for (i, (label, value)) in rows.iter().enumerate() {
        let y = top + scaled(42 + 30 * i as i32);
        text(
            label,
            pad + inset,
            y,
            width / 2 - inset,
            scaled(30),
            13,
            false,
            muted,
            DT_LEFT,
        );
        text(
            value,
            pad + width / 2,
            y,
            width - width / 2 - inset,
            scaled(30),
            14,
            true,
            fg,
            DT_RIGHT,
        );
    }
    if !footer.is_empty() {
        let y = top + scaled(44 + 30 * rows.len() as i32);
        fill(hdc, rect(pad, y, width, 1), rule, 0);
        text(
            &footer,
            pad,
            y + scaled(3),
            width,
            scaled(24),
            12,
            false,
            muted,
            DT_CENTER,
        );
    }
}

fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn fill(hdc: HDC, bounds: RECT, color: Color, radius: i32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color.into_colorref()));
        if radius > 0 {
            let region = CreateRoundRectRgn(
                bounds.left,
                bounds.top,
                bounds.right + 1,
                bounds.bottom + 1,
                radius,
                radius,
            );
            let _ = FillRgn(hdc, region, brush);
            let _ = DeleteObject(region);
        } else {
            FillRect(hdc, &bounds, brush);
        }
        let _ = DeleteObject(brush);
    }
}

fn draw_text(
    hdc: HDC,
    text: &str,
    mut bounds: RECT,
    size: i32,
    bold: bool,
    color: Color,
    align: DRAW_TEXT_FORMAT,
) {
    let mut chars: Vec<u16> = text.encode_utf16().collect();
    let name = wide_str("Segoe UI");
    let weight = if bold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
    unsafe {
        SetTextColor(hdc, COLORREF(color.into_colorref()));
        SetBkMode(hdc, TRANSPARENT);
        let min_size = (size * 3 / 4).max(9);
        for px in (min_size..=size).rev() {
            let font = CreateFontW(
                -px,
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
                PCWSTR::from_raw(name.as_ptr()),
            );
            let old = SelectObject(hdc, font);
            let mut extent = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, &chars, &mut extent);
            let fits = extent.cx <= bounds.right - bounds.left || px == min_size;
            if fits {
                let _ = DrawTextW(
                    hdc,
                    &mut chars,
                    &mut bounds,
                    align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            SelectObject(hdc, old);
            let _ = DeleteObject(font);
            if fits {
                break;
            }
        }
    }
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

    fn audited_sample(model: ProviderId) -> Stats {
        if model == ProviderId::Claude {
            Stats {
                gross: 194_398,
                net: Some(4_363),
                write: Some(2_667),
                output: Some(1_694),
                reasoning: Some(688),
                count: 1,
                ..Default::default()
            }
        } else {
            Stats {
                gross: 356_507,
                net: Some(539),
                write: Some(0),
                output: Some(353),
                reasoning: Some(224),
                count: 1,
                ..Default::default()
            }
        }
    }

    fn fixture(model: ProviderId) -> PanelData {
        let stats = audited_sample(model);
        let mut data = PanelData {
            today: (
                crate::bubble::WEIGHTED_TITLE.into(),
                "≈ 17.259.517 equiv.".into(),
            ),
            compact_cycles: vec![(
                "Desde o reset · 7d · parcial".into(),
                "≈ 10.933.115 equiv.".into(),
            )],
            summary: summary(stats, "2 PCs", 23),
            windows: crate::usage::UsageWindows {
                primary: crate::usage::Window {
                    reported: true,
                    utilization: 27.0,
                    duration_secs: Some(18_000),
                    resets_at: Some(
                        std::time::SystemTime::now() + std::time::Duration::from_secs(9_000),
                    ),
                },
                secondary: crate::usage::Window {
                    reported: true,
                    utilization: 52.0,
                    duration_secs: Some(604_800),
                    resets_at: Some(
                        std::time::SystemTime::now() + std::time::Duration::from_secs(480_000),
                    ),
                },
            },
            model,
            quota_note: (model == ProviderId::Claude)
                .then(|| "Claude Desktop · última leitura às 14:23".into()),
            is_dark: true,
            strings: crate::i18n::I18n::load().strings().clone(),
        };
        if model == ProviderId::Claude {
            data.compact_cycles.insert(
                0,
                ("Desde o reset · 5h".into(), "≈ 1.240.513 equiv.".into()),
            );
        } else {
            data.summary
                .push(("Conta · 12/12".into(), "1.234.567.890 tokens".into()));
            data.windows.primary = Default::default();
            data.windows.secondary.utilization = 81.0;
        }
        data.summary
            .push(("API · estimativa".into(), "≈ US$ 134,20".into()));
        data
    }

    #[test]
    fn audited_counts_show_included_components_without_adding_them_again() {
        for (provider, input, read, write, other, output, reasoning) in [
            (ProviderId::ChatGpt, 356_154, 355_968, 0, 186, 353, 224),
            (ProviderId::Claude, 192_704, 190_035, 2_667, 2, 1_694, 688),
        ] {
            let data = fixture(provider);
            let lines = composition(audited_sample(provider), provider);
            let details: Vec<_> = lines.iter().filter_map(|s| s.split_once(": ")).collect();
            let stats = audited_sample(provider);
            assert_eq!(input + output, stats.gross);
            assert_eq!(read + write + other, input);
            assert_eq!(Some(write + other + output), stats.net);
            for (row, expected) in details[1..7]
                .iter()
                .zip([input, read, write, other, output, reasoning])
            {
                assert_eq!(row.1, token_amount(Some(expected)));
            }
            assert_eq!(details[7], ("Registros únicos", "1"));
            assert_eq!(data.summary[2].1, COMPLETE);
            assert_eq!(data.summary[3].1, "2 PCs");
            assert_eq!(data.summary[4].1, "Há 23 s");
        }
    }

    #[test]
    fn missing_detail_does_not_turn_into_a_measured_zero() {
        let mut stats = audited_sample(ProviderId::ChatGpt);
        stats.net = None;
        stats.write = None;
        stats.reasoning = None;
        let details = composition(stats, ProviderId::ChatGpt);
        for index in [0, 2, 3, 4, 6] {
            assert!(details[index].ends_with("Não informado"));
        }
        let rows = summary(stats, "Este PC", -1);
        assert_eq!(rows[0].1, "356.507 tokens");
        assert_eq!(rows[1].1, "Não informado");
        assert_eq!(rows[2].1, "Parcial");
        assert_eq!(rows[4].1, "Horário indisponível");
        stats.inconsistent = true;
        assert_eq!(summary(stats, "Este PC", 185)[2].1, "Com inconsistências");
        assert_eq!(collection_age(0), "Agora");
        assert_eq!(collection_age(60), "Há 1 min");
        assert_eq!(collection_age(3720), "Há 1 h 2 min");
        assert_eq!(collection_age(86400), "Há 1 d");
    }

    #[test]
    fn compact_summary_fits_and_ignores_long_lists() {
        for provider in [ProviderId::ChatGpt, ProviderId::Claude] {
            let mut d = fixture(provider);
            let expected = if provider == ProviderId::Claude { 3 } else { 2 };
            assert_eq!(compact_rows(&d).0.len(), expected);
            let h = panel_height(&d, 96);
            d.summary
                .extend(vec![("Histórico".into(), "x".into()); 500]);
            assert_eq!(panel_height(&d, 96), h);
            for dpi in [96, 120, 144, 192] {
                assert!(panel_height(&d, dpi) <= scale_to_dpi(310, dpi));
            }
            d.today.0 = crate::bubble::USD_TITLE.into();
            d.summary.push(("API · parcial".into(), "≈ US$ 4".into()));
            let (rows, footer) = compact_rows(&d);
            assert_eq!(rows[0].0, NET);
            assert!(footer.contains("Parcial") && footer.contains("2 PCs"));
        }
    }
    #[test]
    fn selected_dollars_are_not_repeated() {
        let mut d = fixture(ProviderId::Claude);
        d.today.0 = crate::bubble::USD_TITLE.into();
        let (rows, _) = compact_rows(&d);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, NET);
        assert!(rows[1].0.contains("5h") && rows[2].0.contains("7d"));
        assert!(rows[2].0.contains("parcial"));
    }
    #[test]
    fn missing_usage_never_implies_zero() {
        let mut d = fixture(ProviderId::Claude);
        d.summary.clear();
        d.compact_cycles.clear();
        assert_eq!(compact_rows(&d), (vec![], String::new()));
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
        let mut data = fixture(model);
        if model == ProviderId::Claude {
            data.windows.primary.utilization = 14.;
            data.windows.secondary.utilization = 11.;
        }
        let mut initial = fixture(model);
        initial.compact_cycles.clear();
        register_class();
        let hwnd = create_panel_window(0, 0, PANEL_W_LOGICAL, panel_height(&initial, 96)).unwrap();
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
        let width = scale_to_dpi(PANEL_W_LOGICAL, dpi);
        let anchor = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 75,
        };
        let height = visible_height(&data, dpi, work_area(anchor));
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                width,
                panel_height(&initial, dpi),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        *lock_state() = Some(PanelState {
            hwnd,
            anchor,
            data: initial,
        });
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
            let pixels =
                std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
            for (pixel, rgba) in pixels
                .chunks_exact(4)
                .zip(pixmap.data_mut().chunks_exact_mut(4))
            {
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
