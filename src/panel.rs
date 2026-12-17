// Expanded panel shown when a bubble is left-clicked.
//
// Account summary and local detail tabs. The quota header stays visible while scrolling.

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
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_TAB, VK_UP,
};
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
const TAB_HEIGHT: i32 = 34;
const DETAIL_STEP_LOGICAL: i32 = 23;
const SUMMARY_STEP_LOGICAL: i32 = 35;
const TAB_LABELS: [&str; 3] = ["Resumo", "Composição", "Ciclos no PC"];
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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Tab {
    #[default]
    Summary,
    Day,
    Cycles,
}

const TABS: [Tab; 3] = [Tab::Summary, Tab::Day, Tab::Cycles];

#[derive(Clone)]
pub struct PanelData {
    pub summary: Vec<(String, String)>,
    pub windows: crate::usage::UsageWindows,
    pub quota_note: Option<String>,
    pub model: ProviderId,
    pub reset_text: String,
    pub tokens_text: String,
    pub token_breakdown: Vec<String>,
    pub budget_text: String,
    pub pace_text: String,
    pub tokens_today_text: String,
    pub cycle_lines: Vec<String>,
    pub credits_count_text: String,
    pub credits_expiry_text: String,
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
    tab: Tab,
    expanded: [bool; 3],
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
            tab: Tab::Summary,
            expanded: [false; 3],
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
        sync_scrollbar(hwnd, true);
        let _ = InvalidateRect(hwnd, None, true);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn panel_height(data: &PanelData, dpi: u32) -> i32 {
    // Keep components together and the tab strip in place across pages.
    let summary = data.summary.len().clamp(4, 6) as i32 * row_height(Tab::Summary, dpi);
    let components = rows(data, Tab::Day, false).len().min(9) as i32 * row_height(Tab::Day, dpi);
    details_top(data, dpi) + summary.max(components) + scale_to_dpi(PADDING_LOGICAL, dpi)
}

fn visible_height(data: &PanelData, dpi: u32, bounds: RECT) -> i32 {
    let available = (bounds.bottom - bounds.top).max(1);
    panel_height(data, dpi).min(available * 4 / 5)
}

fn row_height(tab: Tab, dpi: u32) -> i32 {
    scale_to_dpi(
        if tab == Tab::Summary {
            SUMMARY_STEP_LOGICAL
        } else {
            DETAIL_STEP_LOGICAL
        },
        dpi,
    )
}

fn visible_rows(data: &PanelData, tab: Tab, dpi: u32, height: i32) -> usize {
    let space = height - details_top(data, dpi) - scale_to_dpi(PADDING_LOGICAL, dpi);
    (space / row_height(tab, dpi)).max(1) as usize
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
        info.nPage = visible_rows(&panel.data, panel.tab, dpi, rect.bottom) as u32;
        info.nMax = rows(&panel.data, panel.tab, panel.expanded[panel.tab as usize])
            .len()
            .max(1) as i32
            - 1;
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

fn quota_note_top(quota_count: usize, dpi: u32) -> i32 {
    scale_to_dpi(PADDING_LOGICAL + HEADER_GAP_LOGICAL, dpi)
        + quota_count.max(1) as i32 * scale_to_dpi(QUOTA_STEP_LOGICAL, dpi)
}

fn tab_top(data: &PanelData, dpi: u32) -> i32 {
    let top = quota_note_top(data.windows.displayed().len(), dpi);
    if data.quota_note().is_some() {
        top + scale_to_dpi(QUOTA_NOTE_HEIGHT_LOGICAL + QUOTA_NOTE_GAP_LOGICAL, dpi)
    } else {
        top
    }
}

fn details_top(data: &PanelData, dpi: u32) -> i32 {
    tab_top(data, dpi) + scale_to_dpi(TAB_HEIGHT + 9, dpi)
}

fn rows(data: &PanelData, tab: Tab, expanded: bool) -> Vec<(&str, &str)> {
    let mut rows: Vec<_> = match tab {
        Tab::Summary => data
            .summary
            .iter()
            .map(|(label, value)| (label.as_str(), value.as_str()))
            .collect(),
        Tab::Day => std::iter::once(&data.tokens_today_text)
            .chain(&data.token_breakdown)
            .filter(|line| !line.is_empty())
            .map(|line| line.split_once(": ").unwrap_or((line, "")))
            .collect(),
        Tab::Cycles => data
            .cycle_lines
            .iter()
            .chain([
                &data.reset_text,
                &data.budget_text,
                &data.pace_text,
                &data.tokens_text,
                &data.credits_count_text,
                &data.credits_expiry_text,
            ])
            .filter(|line| !line.is_empty())
            .map(|line| (line.as_str(), ""))
            .collect(),
    };
    if tab != Tab::Summary {
        let mut in_block = false;
        rows.retain(|&(label, _)| match label {
            MODEL_START => {
                in_block = true;
                true
            }
            MODEL_END => {
                in_block = false;
                false
            }
            _ => !in_block || expanded,
        });
    }
    if rows.is_empty() {
        rows.push((
            match tab {
                Tab::Summary => "Aguardando dados de consumo",
                Tab::Day => "Sem registros de hoje",
                Tab::Cycles => "Aguardando dados do ciclo",
            },
            "",
        ));
    }
    rows
}

fn select_tab(hwnd: HWND, tab: Tab) {
    {
        let mut guard = lock_state();
        let Some(panel) = guard.as_mut() else { return };
        if panel.tab == tab {
            return;
        }
        panel.tab = tab;
    }
    sync_scrollbar(hwnd, true);
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn toggle_models(hwnd: HWND, clicked_row: Option<usize>) {
    let mut scroll = scrollbar(hwnd);
    {
        let mut guard = lock_state();
        let Some(panel) = guard.as_mut() else { return };
        let tab = panel.tab;
        if tab == Tab::Summary {
            return;
        }
        let expanded = &mut panel.expanded[tab as usize];
        let current = rows(&panel.data, tab, *expanded);
        let Some(index) =
            clicked_row.or_else(|| current.iter().position(|row| row.0 == MODEL_START))
        else {
            return;
        };
        if current.get(index).is_none_or(|row| row.0 != MODEL_START) {
            return;
        }
        let block = current[..index]
            .iter()
            .filter(|row| row.0 == MODEL_START)
            .count();
        *expanded = !*expanded;
        let updated = rows(&panel.data, tab, *expanded);
        if let Some((next, _)) = updated
            .iter()
            .enumerate()
            .filter(|(_, row)| row.0 == MODEL_START)
            .nth(block)
        {
            scroll.nPos = if *expanded {
                next as i32
            } else {
                (scroll.nPos + next as i32 - index as i32).max(0)
            };
        }
    }
    sync_scrollbar(hwnd, false);
    scroll.fMask = SIF_POS;
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &scroll, true);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn click_panel(hwnd: HWND, x: i32, y: i32) {
    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
    }
    let (top, rows_top, tab) = {
        let guard = lock_state();
        let Some(panel) = guard.as_ref() else { return };
        (
            tab_top(&panel.data, dpi),
            details_top(&panel.data, dpi),
            panel.tab,
        )
    };
    let pad = scale_to_dpi(PADDING_LOGICAL, dpi);
    if (top..top + scale_to_dpi(TAB_HEIGHT, dpi)).contains(&y)
        && (pad..rect.right - pad).contains(&x)
    {
        let index = (x - pad) * TABS.len() as i32 / (rect.right - 2 * pad);
        select_tab(hwnd, TABS[index as usize]);
    } else if (pad..rect.right - pad).contains(&x) {
        let row = row_height(tab, dpi);
        if (rows_top..rect.bottom - pad).contains(&y) {
            let first = scrollbar(hwnd).nPos.max(0) as usize;
            toggle_models(hwnd, Some(first + ((y - rows_top) / row) as usize));
        }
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
        WM_LBUTTONDOWN => {
            click_panel(hwnd, lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            LRESULT(0)
        }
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
                VK_LEFT | VK_RIGHT | VK_TAB => {
                    let current = lock_state().as_ref().map_or(0, |p| p.tab as usize);
                    let step = if wparam.0 == VK_LEFT.0 as usize {
                        TABS.len() - 1
                    } else {
                        1
                    };
                    select_tab(hwnd, TABS[(current + step) % TABS.len()]);
                }
                VK_UP => scroll(hwnd, SB_LINEUP, 1),
                VK_RETURN => toggle_models(hwnd, None),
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
    let (data, tab, expanded) = {
        let guard = lock_state();
        let Some(panel) = guard.as_ref() else { return };
        (
            panel.data.clone(),
            panel.tab,
            panel.expanded[panel.tab as usize],
        )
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
    let selected = palette("#393F5A", "#FFFFFF");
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
    let top = tab_top(&data, dpi);
    let tab_h = scaled(TAB_HEIGHT);
    fill(hdc, rect(pad, top, width, tab_h), surface, scaled(14));
    for (index, label) in TAB_LABELS.iter().enumerate() {
        let x = pad + width * index as i32 / TABS.len() as i32;
        let w = width / TABS.len() as i32;
        let active = TABS[index] == tab;
        if active {
            let gap = scaled(3);
            fill(
                hdc,
                rect(x + gap, top + gap, w - 2 * gap, tab_h - 2 * gap),
                selected,
                scaled(10),
            );
        }
        text(
            label,
            x,
            top,
            w,
            tab_h,
            13,
            active,
            if active { fg } else { muted },
            DT_CENTER,
        );
    }

    let row_h = row_height(tab, dpi);
    let mut y = details_top(&data, dpi);
    let first = scrollbar(hwnd).nPos.max(0) as usize;
    let visible = visible_rows(&data, tab, dpi, rc.bottom);
    let lines = rows(&data, tab, expanded);
    for (index, &(label, value)) in lines.iter().enumerate().skip(first).take(visible) {
        if label == MODEL_START {
            fill(
                hdc,
                rect(pad, y, width, row_h - scaled(1)),
                surface,
                scaled(8),
            );
            text(
                if expanded {
                    "−   Por modelo neste PC"
                } else {
                    "+   Por modelo neste PC"
                },
                pad + scaled(8),
                y,
                width - scaled(16),
                row_h,
                13,
                true,
                accent,
                DT_LEFT,
            );
            text(
                if expanded { "Recolher" } else { "Expandir" },
                pad,
                y,
                width - scaled(8),
                row_h,
                12,
                false,
                muted,
                DT_RIGHT,
            );
        } else if !value.is_empty() {
            let label_w = width * 46 / 100;
            let component = label.starts_with('↳');
            let highlight = index == 0 && tab != Tab::Cycles;
            let warning = label == COVERAGE && value != COMPLETE;
            text(
                label,
                pad,
                y,
                label_w,
                row_h,
                if component { 12 } else { 13 },
                false,
                if component { muted } else { fg },
                DT_LEFT,
            );
            let size = if highlight && tab == Tab::Summary {
                16
            } else if tab == Tab::Summary || highlight {
                14
            } else {
                13
            };
            text(
                value,
                pad + label_w + scaled(4),
                y,
                width - label_w - scaled(4),
                row_h,
                size,
                !component,
                if warning {
                    palette("#FFCA82", "#84430A")
                } else if highlight {
                    fg
                } else if component || value == "Não informado" {
                    muted
                } else {
                    fg
                },
                DT_RIGHT,
            );
        } else {
            let heading = index == 0
                || label.contains("desde o reset")
                || label.contains("após ajuste")
                || label.starts_with("gpt-")
                || label.starts_with("claude-")
                || label.starts_with("Haiku ");
            text(
                label,
                pad,
                y,
                width,
                row_h,
                13,
                heading,
                if heading { accent } else { fg },
                DT_LEFT,
            );
        }
        y += row_h;
        if tab == Tab::Summary && index + 1 < lines.len() {
            fill(hdc, rect(pad, y, width, 1), rule, 0);
        }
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
            reset_text: "Falta para resetar: 2h 30min".into(),
            tokens_text: "Média informada pela conta 03/12–09/12: 123.456.789 tokens/dia".into(),
            budget_text: "Orçamento: 17%/dia".into(),
            pace_text: "Ritmo: 2%/h".into(),
            tokens_today_text: format!("Hoje · inclui cache: {}", token_amount(Some(stats.gross))),
            cycle_lines: [
                "5h desde o reset · 123.456.789 tokens locais",
                "Início 11/12 09:30 · 2h 42min decorridos",
                "7d desde o reset · 123.456.789 tokens locais",
                "Início 09/12 23:00 · 2d 13h decorridos",
                "Cota semanal lida no Desktop em 11/12 12:12",
            ]
            .map(String::from)
            .into(),
            token_breakdown: composition(stats, model),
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
        } else {
            data.summary
                .push(("Conta · 12/12".into(), "1.234.567.890 tokens".into()));
            data.cycle_lines.pop();
            data.windows.primary = Default::default();
            data.windows.secondary.utilization = 81.0;
            data.cycle_lines.drain(0..2);
            data.token_breakdown.extend([
                MODEL_START.into(),
                "gpt-6.2-sol · padrão presumido".into(),
                "356.507 brutos".into(),
                "Entrada 186 · saída 353".into(),
                "Cache lido 355.968".into(),
                MODEL_END.into(),
            ]);
            data.cycle_lines
                .extend([MODEL_START.into(), "gpt-6.3-astra".into(), MODEL_END.into()]);
        }
        data
    }

    #[test]
    fn audited_counts_show_included_components_without_adding_them_again() {
        for (provider, input, read, write, other, output, reasoning) in [
            (ProviderId::ChatGpt, 356_154, 355_968, 0, 186, 353, 224),
            (ProviderId::Claude, 192_704, 190_035, 2_667, 2, 1_694, 688),
        ] {
            let data = fixture(provider);
            let details = rows(&data, Tab::Day, false);
            let stats = audited_sample(provider);
            assert_eq!(input + output, stats.gross);
            assert_eq!(read + write + other, input);
            assert_eq!(Some(write + other + output), stats.net);
            for (row, expected) in details[2..8]
                .iter()
                .zip([input, read, write, other, output, reasoning])
            {
                assert_eq!(row.1, token_amount(Some(expected)));
            }
            assert_eq!(details[8], ("Registros únicos", "1"));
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
    fn quota_note_reserves_only_the_space_it_needs_on_all_tabs() {
        let mut data = fixture(ProviderId::ChatGpt);
        for dpi in [96, 120, 144, 192] {
            data.quota_note = Some("  ".into());
            let top = details_top(&data, dpi);
            let original_height = panel_height(&data, dpi);
            data.quota_note = Some("Codex · visto às 14:23".into());
            let delta = scale_to_dpi(QUOTA_NOTE_HEIGHT_LOGICAL + QUOTA_NOTE_GAP_LOGICAL, dpi);
            assert_eq!(details_top(&data, dpi), top + delta);
            assert_eq!(panel_height(&data, dpi), original_height + delta);
        }
    }

    #[test]
    fn summary_is_short_and_details_are_separate() {
        for model in ProviderId::LIVE_USAGE {
            let data = fixture(model);
            assert_eq!(rows(&data, Tab::Summary, false).len(), data.summary.len());
            let day = rows(&data, Tab::Day, false);
            assert_eq!(day[0].0, "Hoje · inclui cache");
            assert_eq!(day[1].0, NET);
            assert_eq!(day[0].1, data.summary[0].1);
            assert_eq!(day[1].1, data.summary[1].1);
            assert!(!day.iter().any(|row| row.0.starts_with("gpt-")));
            assert_eq!(rows(&data, Tab::Cycles, false)[0].0, data.cycle_lines[0]);
            if model == ProviderId::ChatGpt {
                assert!(rows(&data, Tab::Day, true)
                    .iter()
                    .any(|r| r.0.starts_with("gpt-")));
                assert!(!rows(&data, Tab::Cycles, false)
                    .iter()
                    .any(|r| r.0 == MODEL_END));
            }
            for dpi in [96, 120, 144, 192] {
                let height = panel_height(&data, dpi);
                assert!(visible_rows(&data, Tab::Summary, dpi, height) >= data.summary.len());
                assert!(visible_rows(&data, Tab::Day, dpi, height) >= 9);
            }
        }
    }

    #[test]
    fn long_model_lists_scroll_to_last_row_and_clamp_after_refresh() {
        let _native = NATIVE_PANEL.lock().unwrap();
        let mut data = fixture(ProviderId::ChatGpt);
        data.cycle_lines
            .extend((0..80).map(|i| format!("Modelo {i}")));
        let count = rows(&data, Tab::Cycles, false).len();
        data.quota_note = Some("Codex · visto às 14:23".into());
        let anchor = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 75,
        };
        for dpi in [96, 120, 144, 192] {
            let bounds = RECT {
                bottom: 720,
                ..Default::default()
            };
            let height = visible_height(&data, dpi, bounds);
            assert!(height <= 576);
            let rows = visible_rows(&data, Tab::Cycles, dpi, height);
            assert!(rows > 0 && rows < count);
        }
        register_class();
        let hwnd = create_panel_window(0, 0, PANEL_W_LOGICAL, 420).unwrap();
        *lock_state() = Some(PanelState {
            hwnd,
            anchor,
            data,
            tab: Tab::Summary,
            expanded: [false; 3],
        });
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
        let (y, model_y) = {
            let guard = lock_state();
            let panel = guard.as_ref().unwrap();
            (
                tab_top(&panel.data, dpi) + 4,
                details_top(&panel.data, dpi)
                    + rows(&panel.data, Tab::Day, false)
                        .iter()
                        .position(|row| row.0 == MODEL_START)
                        .unwrap() as i32
                        * row_height(Tab::Day, dpi)
                    + 2,
            )
        };
        unsafe {
            SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                WPARAM(0),
                LPARAM(((y << 16) | 210) as isize),
            );
        }
        assert_eq!(lock_state().as_ref().unwrap().tab, Tab::Day);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                422,
                model_y + 100,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                WPARAM(0),
                LPARAM(((model_y << 16) | 100) as isize),
            );
        }
        assert!(lock_state().as_ref().unwrap().expanded[Tab::Day as usize]);
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
        }
        assert!(!lock_state().as_ref().unwrap().expanded[Tab::Day as usize]);
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_RIGHT.0 as usize), LPARAM(0));
        }
        assert_eq!(lock_state().as_ref().unwrap().tab, Tab::Cycles);
        sync_scrollbar(hwnd, true);
        assert_eq!(scrollbar(hwnd).nPos, 0);
        unsafe {
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                WPARAM(((-120i16 as u16) as usize) << 16),
                LPARAM(0),
            );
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
        let mut data = fixture(model);
        if model == ProviderId::Claude {
            data.windows.primary.utilization = 14.;
            data.windows.secondary.utilization = 11.;
        }
        let mut initial = fixture(model);
        initial.cycle_lines.clear();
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
            tab: Tab::Summary,
            expanded: [false; 3],
        });
        refresh_data(data);
        match std::env::var("CODEX_WIDGET_PREVIEW_TAB").as_deref() {
            Ok("day") => select_tab(hwnd, Tab::Day),
            Ok("models") => {
                select_tab(hwnd, Tab::Day);
                toggle_models(hwnd, None);
            }
            Ok("cycles") => select_tab(hwnd, Tab::Cycles),
            _ => (),
        }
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
