//! Native settings window. Draft changes are applied only by Save; Cancel
//! never changes the live widget. API secrets are not part of Settings JSON.
use crate::external_usage::{ApiConfig, Source};
use crate::settings::Settings;
use crate::usage::ProviderId;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    SetScrollInfo, SetWindowTheme, DRAWITEMSTRUCT, EM_SETLIMITTEXT, MEASUREITEMSTRUCT,
    ODS_COMBOBOXEDIT, ODS_FOCUS, ODS_SELECTED, ODT_BUTTON, ODT_COMBOBOX,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "CodexClaudeWidgetSettings";
const SAVE: u16 = 1;
const CANCEL: u16 = 2;
const UPDATE: u16 = 3;
const SYNC: u16 = 4;
const SYNC_INFO: u16 = 5;
const VERSION: u16 = 6;
const SYNC_TIMER: usize = 71;
const NAV: u16 = 1000;
const VIEW: u16 = 1010;
const VIEW_END: u16 = VIEW + 2;
const TOKEN_METRIC: u16 = 163;
const INFO_ROW_STEP: i32 = 34;
const INFO_CARD_BOTTOM: i32 = 122 + 5 * INFO_ROW_STEP + 2;
const PAGE_ACCOUNTS: i32 = 2;
const API_PAGE: i32 = 3;
const LOGIN_PAGE: i32 = API_PAGE + 2;
const LOGIN: u16 = 11;
const LOGIN_STATUS: u16 = 12;
const LOGIN_HEIGHT: i32 = 68;
const ACCOUNT_BASE: u16 = 300;
const ACCOUNT_STRIDE: u16 = 20;
const ACCOUNT_END: u16 = ACCOUNT_BASE + 2 * ACCOUNT_STRIDE - 1;
const OFFICIAL: u16 = 0;
const API_MODE: u16 = 1;
const API_HELP: u16 = 2;
const URL: u16 = 3;
const KEY: u16 = 4;
const USED: u16 = 5;
const LIMIT: u16 = 6;
const RESET: u16 = 7;
const PERIOD: u16 = 8;
const UNITS: u16 = 9;
const HEADER: u16 = 10;
const ACCOUNTS: [(ProviderId, &str); 2] = [(ProviderId::ChatGpt, "Codex"), (ProviderId::Claude, "Claude")];
const WIDTH: i32 = 496;
mod placement;
mod toggles;
mod selects;
const HEIGHT: i32 = 468;
const CONTENT_TOP: i32 = 92;
const API_TOP: i32 = 218;
const API_SECTION_HEIGHT: i32 = 220;
const FOOTER: i32 = 54;
const TAB_BUTTON: WINDOW_STYLE = WINDOW_STYLE(WS_TABSTOP.0 | BS_OWNERDRAW as u32);
const BACKGROUND: COLORREF = rgb(31, 34, 59);
const CHROME: COLORREF = BACKGROUND;
const CARD: COLORREF = rgb(44, 49, 79);
const SURFACE: COLORREF = rgb(53, 59, 92);
const SELECTED: COLORREF = rgb(67, 76, 114);
const BORDER: COLORREF = rgb(77, 86, 126);
const TEXT: COLORREF = rgb(247, 248, 255);
const MUTED: COLORREF = rgb(195, 205, 238);
const ACCENT: COLORREF = rgb(93, 231, 227);
const ACCENT_INK: COLORREF = rgb(18, 36, 58);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn account_id(index: usize, item: u16) -> u16 {
    ACCOUNT_BASE + index as u16 * ACCOUNT_STRIDE + item
}

fn account_button(id: u16) -> Option<(usize, Source)> {
    if !(ACCOUNT_BASE..=ACCOUNT_END).contains(&id) {
        return None;
    }
    let relative = id - ACCOUNT_BASE;
    let index = usize::from(relative / ACCOUNT_STRIDE);
    let source = match relative % ACCOUNT_STRIDE {
        OFFICIAL => Source::Subscription,
        API_MODE => Source::ExternalApi,
        _ => return None,
    };
    Some((index, source))
}

const SIZES: [i32; 6] = [80, 110, 130, 160, 200, 240];
const POLLS: [u32; 4] = [60000, 300000, 900000, 3600000];
const UPDATES: [Option<u64>; 4] = [Some(86400), Some(3600), Some(604800), None];
const PERIODS: [u64; 4] = [0, 86400, 604800, 2592000];
const UNITS_VALUES: [&str; 3] = ["tokens", "créditos", "requisições"];
const HEADERS: [&str; 3] = ["bearer", "x-api-key", "none"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenMetric {
    #[default]
    Weighted,
    Net,
    Gross,
    Usd,
}

const TOKEN_METRICS: [(TokenMetric, &str); 4] = [
    (TokenMetric::Weighted, "Ponderado (padrão)"),
    (TokenMetric::Net, "Sem leitura de cache"),
    (TokenMetric::Gross, "Bruto com cache"),
    (TokenMetric::Usd, "Custo de API (US$)"),
];

#[derive(Clone, Copy)]
struct Control {
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    page: i32,
    kind: u8,
    font_index: usize,
}
struct Dialog {
    moving: bool,
    hwnd: HWND,
    controls: Vec<Control>,
    fonts: [HFONT; 3],
    dpi: u32,
    settings: Settings,
    startup: bool,
    page: i32,
    offset: i32,
    sources: [Source; 2],
    apply: fn(Settings, bool),
    action: fn(u32, HWND),
}
unsafe impl Send for Dialog {}
fn state() -> &'static Mutex<Option<Dialog>> {
    static S: OnceLock<Mutex<Option<Dialog>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}
fn lock() -> std::sync::MutexGuard<'static, Option<Dialog>> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}
fn wide(s: &str) -> Vec<u16> {
    crate::os::to_utf16_nul(s)
}
fn scale(n: i32, dpi: u32) -> i32 {
    crate::os::dpi::scale(n, dpi)
}
fn font(height: i32, weight: i32) -> HFONT {
    let name = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -height,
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
            PCWSTR(name.as_ptr()),
        )
    }
}
fn fonts(dpi: u32) -> [HFONT; 3] {
    [
        font(scale(13, dpi), 400),
        font(scale(14, dpi), 600),
        font(scale(20, dpi), 600),
    ]
}
pub fn route_message(msg: &MSG) -> bool {
    let hwnd = lock().as_ref().map(|s| s.hwnd);
    hwnd.is_some_and(|h| unsafe {
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_TAB.0 as usize {
            let focus = GetFocus();
            let reverse = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if let Some(next) = reveal_hidden_tab_target(h, focus, reverse) {
                let _ = SetFocus(next);
                return true;
            }
        }
        IsDialogMessageW(h, msg).as_bool()
    })
}

fn control_on_page(control: Control, page: i32, sources: [Source; 2]) -> bool {
    if control.page < 0 || control.page == page {
        return true;
    }
    if control.page >= LOGIN_PAGE {
        return page == PAGE_ACCOUNTS
            && sources[(control.page - LOGIN_PAGE) as usize] == Source::Subscription;
    }
    page == PAGE_ACCOUNTS
        && sources
            .get(control.page.wrapping_sub(API_PAGE) as usize)
            .is_some_and(|source| *source == Source::ExternalApi)
}

fn logical_y(control: Control, sources: [Source; 2]) -> i32 {
    if control.page >= LOGIN_PAGE {
        return control.y + if control.page == LOGIN_PAGE + 1 && sources[0] == Source::Subscription {
            LOGIN_HEIGHT
        } else {
            0
        };
    }
    if control.page == API_PAGE + 1 && sources[0] == Source::ExternalApi {
        return control.y + API_SECTION_HEIGHT;
    }
    if control.page >= API_PAGE && sources.contains(&Source::Subscription) {
        return control.y + LOGIN_HEIGHT;
    }
    control.y
}

fn viewport_top(page: i32) -> i32 {
    if page == PAGE_ACCOUNTS { API_TOP } else { CONTENT_TOP }
}

fn reveal_hidden_tab_target(h: HWND, focus: HWND, reverse: bool) -> Option<HWND> {
    let mut client = RECT::default();
    unsafe {
        GetClientRect(h, &mut client).ok()?;
    }
    let (next, is_combo) = {
        let guard = lock();
        let dialog = guard.as_ref()?;
        let tabs: Vec<_> = dialog
            .controls
            .iter()
            .copied()
            .filter(|c| control_on_page(*c, dialog.page, dialog.sources))
            .filter(|c| unsafe {
                GetWindowLongW(c.hwnd, GWL_STYLE) as u32 & WS_TABSTOP.0 != 0
            })
            .collect();
        let index = tabs.iter().position(|c| c.hwnd == focus)?;
        let step = if reverse { tabs.len() - 1 } else { 1 };
        (tabs[(index + step) % tabs.len()], tabs[index].kind == 3)
    };
    unsafe {
        let dropdown_open =
            is_combo && SendMessageW(focus, CB_GETDROPPEDSTATE, WPARAM(0), LPARAM(0)).0 != 0;
        if dropdown_open || GetWindowLongW(next.hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 {
            return None;
        }
    }
    if let Some(dialog) = lock().as_mut() {
        let top = scale(logical_y(next, dialog.sources), dialog.dpi);
        let bottom = top + scale(next.h, dialog.dpi);
        let first = scale(viewport_top(dialog.page), dialog.dpi);
        let last = client.bottom - scale(FOOTER, dialog.dpi);
        dialog.offset = dialog.offset.max(bottom - last).min(top - first);
    }
    layout(h);
    Some(next.hwnd)
}
pub fn draft_format() -> Option<u8> {
    lock().as_ref().map(|s| s.settings.widget_view)
}

pub fn preview_format(view: u8) -> bool {
    let target = {
        let mut dialog = lock();
        let Some(s) = dialog.as_mut() else { return false; };
        s.settings.widget_view = view;
        (s.hwnd, s.action)
    };
    for button in VIEW..=VIEW_END {
        unsafe { let _ = InvalidateRect(get(target.0, button), None, true); }
    }
    (target.1)(crate::app::PREVIEW_FORMAT + u32::from(view), target.0);
    avoid_widget();
    true
}

pub fn show(settings: Settings, startup: bool, apply: fn(Settings, bool), action: fn(u32, HWND)) {
    let existing = lock().as_ref().map(|s| s.hwnd);
    if let Some(hwnd) = existing {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            avoid_widget();
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    if let Some(hwnd) = create(settings, startup, apply, action) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
fn create(
    settings: Settings,
    startup: bool,
    apply: fn(Settings, bool),
    action: fn(u32, HWND),
) -> Option<HWND> {
    static REGISTER: OnceLock<()> = OnceLock::new();
    REGISTER.get_or_init(|| unsafe {
        let class = wide(CLASS);
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
    unsafe {
        let dpi = crate::os::dpi::for_system().max(96);
        let mut work = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let widget = crate::app::widget_bounds();
        let monitor = match widget {
            Some(bounds) => MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
        };
        let _ = GetMonitorInfoW(monitor, &mut work);
        let w = scale(WIDTH, dpi);
        let h = scale(HEIGHT, dpi).min((work.rcWork.bottom - work.rcWork.top - 24).max(360));
        let x = work.rcWork.left + ((work.rcWork.right - work.rcWork.left - w) / 2).max(0);
        let y = work.rcWork.top + ((work.rcWork.bottom - work.rcWork.top - h) / 2).max(0);
        let (x, y) = if let Some(b) = widget {
            let gap = scale(12, dpi);
            let left = if b.right + gap + w <= work.rcWork.right {
                b.right + gap
            } else if b.left - gap - w >= work.rcWork.left {
                b.left - gap - w
            } else {
                b.left
            };
            let rect = RECT { left, top: b.top, right: left + w, bottom: b.top + h };
            let pos = placement::fit(work.rcWork, rect, widget, gap);
            (pos.left, pos.top)
        } else {
            (x, y)
        };
        let class = wide(CLASS);
        let title = wide("Configurações · WIDGET CLAUDE CODEX");
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VSCROLL,
            x,
            y,
            w,
            h,
            None,
            None,
            HINSTANCE(module.0),
            None,
        )
        .ok()?;
        let dpi = crate::os::dpi::for_window(hwnd);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&round as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of_val(&round) as u32,
        );
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of_val(&dark) as u32,
        );
        for (attr, color) in [(DWMWA_CAPTION_COLOR, CHROME), (DWMWA_BORDER_COLOR, BORDER)] {
            let _ = DwmSetWindowAttribute(hwnd, attr, (&color as *const COLORREF).cast(), std::mem::size_of_val(&color) as u32);
        }
        let theme = wide("DarkMode_Explorer");
        let _ = SetWindowTheme(hwnd, PCWSTR(theme.as_ptr()), PCWSTR::null());
        let api = [settings.codex_api.clone(), settings.claude_api.clone()];
        let sources = [api[0].source, api[1].source];
        *lock() = Some(Dialog {
            moving: false,
            hwnd,
            controls: Vec::new(),
            fonts: fonts(dpi),
            dpi,
            settings,
            startup,
            page: 0,
            offset: 0,
            sources,
            apply,
            action,
        });
        build(hwnd);
        for (index, config) in api.iter().enumerate() {
            load_api(hwnd, index, config);
        }
        resize_for_page(hwnd);
        Some(hwnd)
    }
}
fn child(
    hwnd: HWND,
    class: &str,
    text: &str,
    id: u16,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    page: i32,
    kind: u8,
    font_index: usize,
) -> HWND {
    let (dpi, f) = lock()
        .as_ref()
        .map(|s| (s.dpi, s.fonts[font_index]))
        .unwrap();
    unsafe {
        let c = wide(class);
        let t = wide(text);
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let control = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(c.as_ptr()),
            PCWSTR(t.as_ptr()),
            WS_CHILD | WS_VISIBLE | style,
            scale(x, dpi),
            scale(y, dpi),
            scale(w, dpi),
            scale(if kind == 3 { 180 } else { h }, dpi),
            hwnd,
            HMENU(id as usize as *mut _),
            HINSTANCE(module.0),
            None,
        )
        .unwrap_or_default();
        if class != "STATIC" {
            let theme = wide("DarkMode_Explorer");
            let _ = SetWindowTheme(control, PCWSTR(theme.as_ptr()), PCWSTR::null());
        }
        SendMessageW(control, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
        if let Some(s) = lock().as_mut() {
            s.controls.push(Control {
                hwnd: control,
                x,
                y,
                w,
                h,
                page,
                kind,
                font_index,
            });
        }
        control
    }
}
fn label(h: HWND, t: &str, x: i32, y: i32, w: i32, page: i32, bold: bool) {
    child(
        h,
        "STATIC",
        t,
        0,
        WINDOW_STYLE(0),
        x,
        y,
        w,
        18,
        page,
        0,
        if bold { 1 } else { 0 },
    );
}
fn check(h: HWND, t: &str, id: u16, x: i32, y: i32, w: i32, page: i32, on: bool) {
    let c = child(
        h,
        "BUTTON",
        t,
        id,
        WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
        x,
        y,
        w,
        26,
        page,
        0,
        0,
    );
    toggles::install(c);
    unsafe {
        SendMessageW(c, BM_SETCHECK, WPARAM(usize::from(on)), LPARAM(0));
    }
}
fn combo(h: HWND, id: u16, values: &[&str], index: usize, x: i32, y: i32, w: i32, page: i32) {
    let c = child(
        h,
        "COMBOBOX",
        "",
        id,
        WS_TABSTOP
            | WS_VSCROLL
            | WINDOW_STYLE((CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32),
        x,
        y,
        w,
        22,
        page,
        3,
        0,
    );
    unsafe {
        for v in values {
            let text = wide(v);
            SendMessageW(c, CB_ADDSTRING, WPARAM(0), LPARAM(text.as_ptr() as isize));
        }
        SendMessageW(c, CB_SETCURSEL, WPARAM(index), LPARAM(0));
        let dpi = lock().as_ref().map(|s| s.dpi).unwrap_or(96);
        SendMessageW(c, CB_SETITEMHEIGHT, WPARAM(usize::MAX), LPARAM(scale(if page == 0 { 22 } else { 18 }, dpi) as isize));
        selects::install(c);
    }
}
fn edit(h: HWND, id: u16, x: i32, y: i32, w: i32, page: i32, password: bool) {
    let c = child(
        h,
        "EDIT",
        "",
        id,
        WS_TABSTOP
            | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | if password { ES_PASSWORD as u32 } else { 0 }),
        x,
        y,
        w,
        24,
        page,
        0,
        0,
    );
    unsafe {
        SendMessageW(c, 0x00D3 /* EM_SETMARGINS */, WPARAM(3), LPARAM(0x70007));
        SendMessageW(
            c,
            EM_SETLIMITTEXT,
            WPARAM(if password { 2560 } else { 2048 }),
            LPARAM(0),
        );
    }
}
fn sync_button() -> &'static str {
    if crate::pc_sync::enabled() { "Desligar sincronização..." }
    else { "Sincronizar PCs · Tailscale" }
}

fn refresh_sync(h: HWND) {
    for (id, value) in [
        (UPDATE, crate::app::update_button_label()),
        (SYNC, sync_button()),
        (SYNC_INFO, crate::pc_sync::settings_status()),
    ] {
        if text(h, id) != value {
            set_text(h, id, value);
            unsafe { let _ = InvalidateRect(get(h, id), None, true); }
        }
    }
}

fn build(h: HWND) {
    let (s, startup) = lock()
        .as_ref()
        .map(|s| (s.settings.clone(), s.startup))
        .unwrap();
    child(
        h, "STATIC", "Configurações", 0, WINDOW_STYLE(0), 58, 13, 260, 28, -1, 1, 2,
    );
    child(h, "STATIC", concat!("v", env!("CARGO_PKG_VERSION")), VERSION,
        WINDOW_STYLE(2 /* SS_RIGHT */), 344, 18, 116, 19, -1, 1, 0);
    for (i, title) in ["Geral", "Informações", "Contas"].into_iter().enumerate() {
        child(
            h, "BUTTON", title, NAV + i as u16, TAB_BUTTON,
            24 + i as i32 * 144, 51, 144, 29, -1, 1, 1,
        );
    }

    check(h, "Mostrar Codex", 110, 32, 104, 196, 0, s.show_codex);
    check(h, "Mostrar Claude", 111, 252, 104, 196, 0, s.show_claude_code);
    check(h, "Widget visível", 112, 32, 134, 196, 0, s.widget_visible);
    check(h, "Modo compacto", 113, 252, 134, 196, 0, s.compact_mode);
    check(h, "Só no Claude ou Codex", 114, 32, 164, 196, 0, s.only_over_chatgpt);
    check(h, "Iniciar com o Windows", 115, 252, 164, 196, 0, startup);
    label(h, "Formato", 20, 216, 100, 0, true);
    for (i, title) in ["Anéis", "Barras", "Faixa"].into_iter().enumerate() {
        child(
            h, "BUTTON", title, VIEW + i as u16, TAB_BUTTON,
            128 + i as i32 * 109, 210, 109, 29, 0, 0, 1,
        );
    }
    label(h, "Tamanho", 20, 250, 136, 0, false);
    combo(
        h, 160, &["Pequeno · 80", "110", "Padrão · 130", "160", "200", "Grande · 240"],
        SIZES.iter().position(|n| *n == s.bubble_size_logical).unwrap_or(2),
        20, 269, 136, 0,
    );
    label(h, "Consultar cota", 168, 250, 136, 0, false);
    combo(
        h, 161, &["1 minuto", "5 minutos", "15 minutos", "1 hora"],
        POLLS.iter().position(|n| *n == s.poll_interval_ms).unwrap_or(0),
        168, 269, 136, 0,
    );
    label(h, "Atualizar widget", 316, 250, 140, 0, false);
    combo(
        h, 162, &["Diária", "A cada hora", "Semanal", "Somente manual"],
        UPDATES.iter().position(|n| *n == s.update_check_interval_secs).unwrap_or(0),
        316, 269, 144, 0,
    );
    child(
        h, "BUTTON", "Buscar atualização", UPDATE, TAB_BUTTON,
        20, 307, 160, 32, 0, 0, 0,
    );

    child(h, "BUTTON", sync_button(), SYNC, TAB_BUTTON,
        190, 307, 270, 32, 0, 0, 0);
    child(h, "STATIC", crate::pc_sync::settings_status(), SYNC_INFO, WINDOW_STYLE(0),
        20, 347, 440, 21, 0, 0, 0);
    unsafe { SetTimer(h, SYNC_TIMER, 2000, None); }

    label(h, "O que mostrar no widget", 20, 99, 436, 1, true);
    for (i, title) in [
        "Tempo até renovar a cota",
        "Segundo limite, quando disponível",
        "Consumo de hoje",
        "Média da conta em 7 dias (Codex)",
        "Resets disponíveis do Codex",
    ]
    .into_iter()
    .enumerate()
    {
        check(
            h, title, 120 + i as u16, 34, 130 + i as i32 * INFO_ROW_STEP, 412, 1,
            s.visible_sections & (1 << i) != 0,
        );
    }
    label(h, "Métrica de consumo", 20, INFO_CARD_BOTTOM + 14, 145, 1, true);
    combo(
        h, TOKEN_METRIC, &TOKEN_METRICS.map(|(_, label)| label),
        TOKEN_METRICS.iter().position(|&(metric, _)| metric == s.token_metric).unwrap_or(0),
        168, INFO_CARD_BOTTOM + 11, 292, 1,
    );
    label(h, "O ponderado compara custos relativos pelas tarifas Standard.",
        20, INFO_CARD_BOTTOM + 42, 440, 1, false);
    label(h, "Em US$, o valor estima quanto esse uso custaria via API.",
        20, INFO_CARD_BOTTOM + 61, 440, 1, false);

    child(h, "STATIC", "Fonte dos limites", 0, WINDOW_STYLE(0), 20, 99, 400, 18, PAGE_ACCOUNTS, 1, 1);
    for (index, (_, name)) in ACCOUNTS.iter().enumerate() {
        let y = 131 + index as i32 * 42;
        child(
            h, "STATIC", name, 0, WINDOW_STYLE(0),
            34, y + 5, 180, 19, PAGE_ACCOUNTS, 1, 1,
        );
        for (choice, title, x, width) in [(OFFICIAL, "Oficial", 278, 94), (API_MODE, "API", 378, 68)] {
            child(
                h, "BUTTON", &format!("{title} — {name}"), account_id(index, choice), TAB_BUTTON,
                x, y, width, 29, PAGE_ACCOUNTS, 1, 0,
            );
        }
    }
    for (index, (_, name)) in ACCOUNTS.iter().enumerate() {
        let page = LOGIN_PAGE + index as i32;
        child(
            h, "BUTTON", &format!("Entrar no {name}"), account_id(index, LOGIN), TAB_BUTTON,
            20, API_TOP + 3, 145, 30, page, 0, 1,
        );
        child(
            h, "STATIC", "", account_id(index, LOGIN_STATUS), WINDOW_STYLE(0),
            174, API_TOP + 8, 282, 31, page, 0, 0,
        );
        let hint = if index == 0 {
            "Use sua conta ChatGPT. Se necessário, instale o Codex CLI."
        } else {
            "Se faltar o Claude Code, confirme a instalação para entrar."
        };
        label(h, hint,
            20, API_TOP + 39, 436, page, false);
    }
    for (index, (_, name)) in ACCOUNTS.iter().enumerate() {
        build_api_fields(h, index, name);
    }

    child(
        h, "BUTTON", "Cancelar", CANCEL, TAB_BUTTON, 249, 0, 97, 32, -1, 2, 0,
    );
    child(
        h, "BUTTON", "Salvar", SAVE, TAB_BUTTON, 356, 0, 104, 32, -1, 2, 1,
    );
}

fn build_api_fields(h: HWND, index: usize, name: &str) {
    let page = API_PAGE + index as i32;
    let y = API_TOP;
    let field = |item| account_id(index, item);

    label(h, &format!("API do {name}"), 20, y + 5, 315, page, true);
    child(
        h, "BUTTON", "Ajuda", field(API_HELP), TAB_BUTTON,
        397, y + 2, 59, 21, page, 0, 0,
    );
    label(h, "URL HTTPS de consumo", 20, y + 30, 436, page, false);
    edit(h, field(URL), 20, y + 49, 436, page, false);

    label(h, "Autenticação", 20, y + 77, 205, page, false);
    combo(
        h, field(HEADER), &["Bearer · Authorization", "x-api-key", "Sem autenticação"],
        0, 20, y + 96, 205, page,
    );
    label(h, "Chave da URL", 238, y + 77, 218, page, false);
    edit(h, field(KEY), 238, y + 96, 218, page, true);

    label(h, "Uso (caminho JSON)", 20, y + 124, 205, page, false);
    label(h, "Limite (caminho JSON)", 238, y + 124, 218, page, false);
    edit(h, field(USED), 20, y + 143, 205, page, false);
    edit(h, field(LIMIT), 238, y + 143, 218, page, false);

    label(h, "Renovação (JSON opcional)", 20, y + 171, 205, page, false);
    label(h, "Período", 238, y + 171, 102, page, false);
    label(h, "Unidade", 352, y + 171, 104, page, false);
    edit(h, field(RESET), 20, y + 190, 205, page, false);
    combo(
        h, field(PERIOD), &["Nenhum", "Diário", "Semanal", "30 dias"],
        0, 238, y + 190, 102, page,
    );
    combo(
        h, field(UNITS), &["Tokens", "Créditos", "Requisições"],
        0, 352, y + 190, 104, page,
    );
}

fn get(h: HWND, id: u16) -> HWND {
    unsafe { GetDlgItem(h, id as i32).unwrap_or_default() }
}
fn text(h: HWND, id: u16) -> String {
    unsafe {
        let c = get(h, id);
        let mut buf = vec![0u16; (GetWindowTextLengthW(c).max(0) as usize + 1).min(4096)];
        let n = GetWindowTextW(c, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}
fn set_text(h: HWND, id: u16, value: &str) {
    let value = wide(value);
    unsafe {
        let _ = SetWindowTextW(get(h, id), PCWSTR(value.as_ptr()));
    }
}
fn selected(h: HWND, id: u16) -> usize {
    unsafe {
        SendMessageW(get(h, id), CB_GETCURSEL, WPARAM(0), LPARAM(0))
            .0
            .max(0) as usize
    }
}
fn select(h: HWND, id: u16, index: usize) {
    unsafe {
        SendMessageW(get(h, id), CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}
fn checked(h: HWND, id: u16) -> bool {
    unsafe { SendMessageW(get(h, id), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 }
}
fn capture_api(h: HWND, index: usize, source: Source) -> ApiConfig {
    let field = |item| account_id(index, item);
    ApiConfig {
        source,
        url: text(h, field(URL)).trim().to_string(),
        used_pointer: text(h, field(USED)).trim().to_string(),
        limit_pointer: text(h, field(LIMIT)).trim().to_string(),
        reset_pointer: text(h, field(RESET)).trim().to_string(),
        period_secs: PERIODS[selected(h, field(PERIOD)).min(3)],
        units: UNITS_VALUES[selected(h, field(UNITS)).min(2)].into(),
        header: HEADERS[selected(h, field(HEADER)).min(2)].into(),
    }
}

fn load_api(h: HWND, index: usize, config: &ApiConfig) {
    let field = |item| account_id(index, item);
    for (id, value) in [
        (URL, &config.url),
        (USED, &config.used_pointer),
        (LIMIT, &config.limit_pointer),
        (RESET, &config.reset_pointer),
    ] {
        set_text(h, field(id), value);
    }
    select(
        h, field(PERIOD), PERIODS.iter().position(|n| *n == config.period_secs).unwrap_or(0),
    );
    select(
        h, field(UNITS), UNITS_VALUES.iter().position(|n| *n == config.units).unwrap_or(0),
    );
    select(
        h, field(HEADER), HEADERS.iter().position(|n| *n == config.header).unwrap_or(0),
    );
}

fn choose_source(h: HWND, index: usize, source: Source) {
    if let Some(s) = lock().as_mut() {
        s.sources[index] = source;
        s.offset = if index == 1
            && source == Source::ExternalApi
            && s.sources[0] == Source::ExternalApi
        {
            scale(API_SECTION_HEIGHT, s.dpi)
        } else {
            0
        };
    }
    resize_for_page(h);
}

fn refresh_login(h: HWND) {
    let Some(sources) = lock().as_ref().filter(|s| s.page == PAGE_ACCOUNTS).map(|s| s.sources)
    else { return };
    for (index, source) in sources.into_iter().enumerate() {
        if source != Source::Subscription { continue; }
        let running = crate::login::running(index == 1);
        let button = account_id(index, LOGIN);
        let status = account_id(index, LOGIN_STATUS);
        let title = if running { "Entrando…".to_owned() } else {
            format!("Entrar no {}", ACCOUNTS[index].1)
        };
        unsafe { let _ = EnableWindow(get(h, button), !running); }
        if text(h, button) != title { set_text(h, button, &title); }
        let message = crate::login::status(index == 1);
        if text(h, status) != message { set_text(h, status, &message); }
    }
}

// Don't overwrite a menu change with an older checkbox when the dialog is saved.
pub(crate) fn sync_display(compact: Option<bool>, visible: Option<bool>, focus: Option<bool>) {
    let target = lock().as_ref().map(|s| s.hwnd);
    if let Some(h) = target {
        for (id, value) in [(112, visible), (113, compact), (114, focus)] {
            if let Some(on) = value {
                unsafe {
                    let c = get(h, id);
                    SendMessageW(c, BM_SETCHECK, WPARAM(usize::from(on)), LPARAM(0));
                    let _ = InvalidateRect(c, None, true);
                }
            }
        }
    }
}

pub(crate) fn avoid_widget() {
    let hwnd = lock().as_ref().filter(|s| !s.moving).map(|s| s.hwnd);
    if let Some(h) = hwnd {
        if !unsafe { IsIconic(h) }.as_bool() {
            position_for_page(h);
        }
    }
}

fn resize_for_page(h: HWND) {
    refresh_login(h);
    position_for_page(h);
    layout(h);
}

fn position_for_page(h: HWND) {
    let (page, sources, dpi) = {
        let guard = lock();
        let Some(s) = guard.as_ref() else { return };
        (s.page, s.sources, s.dpi)
    };
    let logical_height = match page {
        PAGE_ACCOUNTS if sources == [Source::Subscription; 2] => 312 + 2 * LOGIN_HEIGHT,
        PAGE_ACCOUNTS if sources.contains(&Source::Subscription) => 534 + LOGIN_HEIGHT,
        PAGE_ACCOUNTS => 534,
        _ => HEIGHT,
    };
    unsafe {
        let mut rect = RECT::default();
        let mut work = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetWindowRect(h, &mut rect).is_ok()
            && GetMonitorInfoW(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST), &mut work).as_bool()
        {
            let area = work.rcWork;
            let desired = RECT {
                right: rect.left + scale(WIDTH, dpi),
                bottom: rect.top + scale(logical_height, dpi).min((area.bottom - area.top - 12).max(1)),
                ..rect
            };
            let next = placement::fit(area, desired, crate::app::widget_bounds(), scale(12, dpi));
            if next != rect {
                let _ = SetWindowPos(
                    h, None, next.left, next.top, next.right - next.left, next.bottom - next.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn layout(h: HWND) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut client);
    }
    let (controls, dpi, page, offset, max, sources) = {
        let mut guard = lock();
        let Some(s) = guard.as_mut() else { return };
        let external = s.sources.iter().filter(|source| **source == Source::ExternalApi).count();
        let bottom = match s.page {
            0 => 370,
            1 => INFO_CARD_BOTTOM + 81,
            _ => API_TOP + external as i32 * API_SECTION_HEIGHT + (2 - external as i32) * LOGIN_HEIGHT,
        };
        let max = (scale(bottom + FOOTER, s.dpi) - client.bottom).max(0);
        s.offset = s.offset.clamp(0, max);
        (s.controls.clone(), s.dpi, s.page, s.offset, max, s.sources)
    };
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: max + client.bottom - 1,
        nPage: client.bottom.max(1) as u32,
        nPos: offset,
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(h, SB_VERT, &info, true);
        let _ = GetClientRect(h, &mut client);
    }
    let nominal_width = scale(WIDTH - 16, dpi);
    let horizontal = |n| scale(n, dpi) * client.right.min(nominal_width) / nominal_width;
    for c in controls {
        let y = if c.kind == 2 {
            client.bottom - scale(43 - c.y, dpi)
        } else {
            scale(logical_y(c, sources), dpi) - if c.kind == 1 { 0 } else { offset }
        };
        let visible = control_on_page(c, page, sources)
            && (c.kind == 1
                || c.kind == 2
                || (y >= scale(viewport_top(page), dpi)
                    && y + scale(c.h, dpi) <= client.bottom - scale(FOOTER, dpi)));
        unsafe {
            let _ = MoveWindow(
                c.hwnd,
                horizontal(c.x),
                y,
                horizontal(c.w),
                scale(if c.kind == 3 { 180 } else { c.h }, dpi),
                true,
            );
            let _ = ShowWindow(c.hwnd, if visible { SW_SHOW } else { SW_HIDE });
            if c.kind == 1 {
                let _ = InvalidateRect(c.hwnd, None, true);
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(h, None, true);
    }
}
fn error(h: HWND, message: &str) {
    let m = wide(message);
    let title = wide("Confira a configuração");
    unsafe {
        MessageBoxW(
            h,
            PCWSTR(m.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn save(h: HWND) {
    let (mut s, sources, apply) = {
        let guard = lock();
        let Some(d) = guard.as_ref() else { return };
        (d.settings.clone(), d.sources, d.apply)
    };
    let startup = checked(h, 115);
    let api = std::array::from_fn::<_, 2, _>(|index| capture_api(h, index, sources[index]));
    let mut keys = [String::new(), String::new()];
    for (index, (provider, name)) in ACCOUNTS.iter().enumerate() {
        let config = &api[index];
        if config.source == Source::ExternalApi {
            if let Err(e) = crate::external_usage::validate(config) {
                error(h, &format!("{name}: {e}"));
                return;
            }
            if config.header != "none" {
                keys[index] = text(h, account_id(index, KEY));
                if keys[index].is_empty() {
                    if !crate::external_usage::has_key(*provider, config) {
                        error(h, &format!("{name}: informe a chave desta URL ou selecione Sem autenticação."));
                        return;
                    }
                } else if let Err(e) = crate::external_usage::validate_key(&keys[index]) {
                    error(h, &format!("{name}: {e}"));
                    return;
                }
            }
        }
    }
    for (index, (provider, name)) in ACCOUNTS.iter().enumerate() {
        if !keys[index].is_empty() {
            if let Err(e) = crate::external_usage::save_key(*provider, &api[index], &keys[index]) {
                error(h, &format!("{name}: {e}"));
                return;
            }
        }
    }
    s.show_codex = checked(h, 110);
    s.show_claude_code = checked(h, 111);
    s.widget_visible = checked(h, 112);
    s.compact_mode = checked(h, 113);
    s.only_over_chatgpt = checked(h, 114);
    s.visible_sections = (0..5).fold(0, |mask, i| {
        mask | if checked(h, 120 + i) { 1 << i } else { 0 }
    });
    s.bubble_size_logical = SIZES[selected(h, 160).min(5)];
    s.poll_interval_ms = POLLS[selected(h, 161).min(3)];
    s.update_check_interval_secs = UPDATES[selected(h, 162).min(3)];
    s.token_metric = TOKEN_METRICS.get(selected(h, TOKEN_METRIC))
        .map(|&(metric, _)| metric)
        .unwrap_or_default();
    s.codex_api = api[0].clone();
    s.claude_api = api[1].clone();
    apply(s, startup);
    unsafe {
        let _ = DestroyWindow(h);
    }
}
fn blend(background: COLORREF, ink: COLORREF, coverage: f32) -> COLORREF {
    let channel = |shift:u32| {
        let v = |c:COLORREF| ((c.0 >> shift) & 255) as f32;
        (v(background)*(1.-coverage)+v(ink)*coverage) as u8
    };
    rgb(channel(0),channel(8),channel(16))
}

// The same cyan-to-violet quota ring as the card, drawn at the window DPI.
unsafe fn draw_ring(dc: HDC, left: i32, top: i32, size: i32) {
    let r = size as f32 / 2.;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - r;
            let dy = y as f32 + 0.5 - r;
            let d = dx.hypot(dy);
            let angle = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU);
            let outer = angle < 5.98 && angle > 0.08;
            let inner = angle > 0.35 && angle < 5.4;
            let (radius, thickness, color) = if d > 0.70 * r && outer {
                let k = (dy / r + 1.) / 2.;
                (0.86*r,0.112*r,rgb((68.+67.*k) as u8,(229.-121.*k) as u8,234))
            } else if inner {
                (0.55*r,0.065*r,MUTED)
            } else {continue};
            let coverage = (thickness + 0.5 - (d-radius).abs()).clamp(0.,1.);
            if coverage > 0. {
                let _=SetPixelV(dc,left+x,top+y,blend(BACKGROUND,color,coverage));
            }
        }
    }
}

unsafe fn rounded(dc:HDC, r:RECT, radius:i32, fill:COLORREF, stroke:COLORREF) {
    let brush=SelectObject(dc,GetStockObject(DC_BRUSH));
    let pen=SelectObject(dc,GetStockObject(DC_PEN));
    SetDCBrushColor(dc,fill);
    SetDCPenColor(dc,stroke);
    let _=RoundRect(dc,r.left,r.top,r.right,r.bottom,radius,radius);
    SelectObject(dc,pen);
    SelectObject(dc,brush);
}

unsafe fn dialog_background(h: HWND, dc: HDC) {
    let (dpi,page,offset)=lock().as_ref().map(|s|(s.dpi,s.page,s.offset)).unwrap_or((96,0,0));
    let mut rect = RECT::default();
    let _ = GetClientRect(h, &mut rect);
    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
    SetDCBrushColor(dc, BACKGROUND);
    FillRect(dc, &rect, brush);
    let px=|n|scale(n,dpi);
    let x=|n|px(n)*rect.right.min(px(WIDTH-16))/px(WIDTH-16);
    let bounds=|l,t,r,b|RECT{left:x(l),top:px(t),right:x(r),bottom:px(b)};
    draw_ring(dc,x(20),px(12),px(29));
    rounded(dc,bounds(20,47,460,84),px(16),CARD,CARD);
    let footer=rect.bottom-px(FOOTER);
    SetDCBrushColor(dc,BORDER);
    FillRect(dc,&RECT{left:x(20),right:x(460),top:footer,bottom:footer+1},brush);
    let saved=SaveDC(dc);
    let _=IntersectClipRect(dc,0,px(CONTENT_TOP),rect.right,footer);
    let mut card=if page==0 {bounds(20,97,460,197)} else {bounds(20,122,460,if page==1 {INFO_CARD_BOTTOM}else{210})};
    let scroll=if page==PAGE_ACCOUNTS{0}else{offset};
    card.top-=scroll;
    card.bottom-=scroll;
    rounded(dc,card,px(22),CARD,CARD);
    SetDCBrushColor(dc,rgb(62,69,103));
    if page==0 {
        FillRect(dc,&RECT{left:x(240),right:x(240)+1,top:px(109)-scroll,bottom:px(185)-scroll},brush);
        let mut views = bounds(124, 206, 460, 243);
        views.top -= scroll;
        views.bottom -= scroll;
        rounded(dc, views, px(16), CARD, CARD);
    } else {
        for i in 0..if page==1 {4}else{1} {
            let y=px(if page==1 {123+(i+1)*INFO_ROW_STEP}else{166})-scroll;
            FillRect(dc,&RECT{left:x(34),right:x(446),top:y,bottom:y+1},brush);
        }
    }
    let _=RestoreDC(dc,saved);
}

unsafe fn paint_button(h: HWND, item: &DRAWITEMSTRUCT, dpi: u32) {
    let id = item.CtlID as u16;
    let account = account_button(id);
    let active = lock().as_ref().is_some_and(|s| {
        id == NAV + s.page as u16
            || id == VIEW + u16::from(s.settings.widget_view)
            || account.is_some_and(|(index, source)| s.sources[index] == source)
    });
    let focus = item.itemState.0 & ODS_FOCUS.0 != 0 && item.itemState.0 & 0x200 == 0;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let tab=(NAV..=NAV+2).contains(&id);
    let view = (VIEW..=VIEW_END).contains(&id);
    let segment = tab || view || account.is_some();
    let (fill, ink) = if id==SAVE {
        (if pressed {rgb(154,244,242)}else{ACCENT},ACCENT_INK)
    } else if active || pressed { (SELECTED, if tab {TEXT}else{ACCENT}) }
    else if tab || view { (CARD,MUTED) }
    else if id==CANCEL { (BACKGROUND,MUTED) }
    else { (SURFACE,if id==SYNC && !crate::pc_sync::enabled(){ACCENT}else{TEXT}) };
    let edge=if focus {ACCENT} else if id==CANCEL {BORDER} else {fill};
    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
    SetDCBrushColor(item.hDC, if segment { CARD } else { BACKGROUND });
    FillRect(item.hDC, &item.rcItem, brush);
    let r=item.rcItem;
    rounded(item.hDC,r,scale(14,dpi),fill,edge);
    let title = match account {
        Some((_, Source::Subscription)) => "Oficial".to_owned(),
        Some((_, Source::ExternalApi)) => "API".to_owned(),
        None => text(h, id),
    };
    let mut label = wide(&title);
    let mut bounds = RECT { left: r.left + 4, right: r.right - 4, ..r };
    SetBkMode(item.hDC, TRANSPARENT);
    SetTextColor(item.hDC, ink);
    DrawTextW(
        item.hDC,
        &mut label,
        &mut bounds,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

}

unsafe fn paint_combo(item: &DRAWITEMSTRUCT, dpi: u32) {
    let highlighted = item.itemState.0 & ODS_SELECTED.0 != 0
        && item.itemState.0 & ODS_COMBOBOXEDIT.0 == 0;
    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
    SetDCBrushColor(item.hDC, if highlighted { SELECTED } else { SURFACE });
    FillRect(item.hDC, &item.rcItem, brush);
    if item.itemID == u32::MAX {
        return;
    }
    let index = WPARAM(item.itemID as usize);
    let len = SendMessageW(item.hwndItem, CB_GETLBTEXTLEN, index, LPARAM(0)).0;
    if len < 0 {
        return;
    }
    let mut label = vec![0u16; len as usize + 1];
    SendMessageW(item.hwndItem, CB_GETLBTEXT, index, LPARAM(label.as_mut_ptr() as isize));
    let padding = scale(8, dpi);
    let mut bounds = RECT {
        left: item.rcItem.left + padding,
        right: item.rcItem.right - padding / 2,
        ..item.rcItem
    };
    SetBkMode(item.hDC, TRANSPARENT);
    SetTextColor(item.hDC, if highlighted { ACCENT } else { TEXT });
    DrawTextW(
        item.hDC,
        &mut label,
        &mut bounds,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    if item.itemState.0 & ODS_FOCUS.0 != 0 {
        let _ = DrawFocusRect(item.hDC, &item.rcItem);
    }
}

unsafe fn apply_dpi(h: HWND, dpi: u32, bounds: &RECT) {
    let (controls, previous, current) = {
        let mut guard = lock();
        let Some(s) = guard.as_mut() else { return };
        if dpi == s.dpi {
            return;
        }
        s.offset = (s.offset * dpi as i32) / s.dpi as i32;
        s.dpi = dpi;
        let updated = fonts(dpi);
        (s.controls.clone(), std::mem::replace(&mut s.fonts, updated), updated)
    };
    for c in controls {
        SendMessageW(c.hwnd, WM_SETFONT, WPARAM(current[c.font_index].0 as usize), LPARAM(1));
        if c.kind == 3 {
            let height = LPARAM(scale(19, dpi) as isize);
            SendMessageW(c.hwnd, CB_SETITEMHEIGHT, WPARAM(0), height);
            SendMessageW(c.hwnd, CB_SETITEMHEIGHT, WPARAM(usize::MAX), LPARAM(scale(if c.page == 0 { 22 } else { 18 }, dpi) as isize));
        }
    }
    for font in previous {
        let _ = DeleteObject(font);
    }
    let mut work = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = MonitorFromRect(bounds, MONITOR_DEFAULTTONEAREST);
    let mut bounds = *bounds;
    if GetMonitorInfoW(monitor, &mut work).as_bool() {
        let area = work.rcWork;
        let w = (bounds.right - bounds.left).min(area.right - area.left);
        let h = (bounds.bottom - bounds.top).min(area.bottom - area.top);
        bounds.left = bounds.left.clamp(area.left, area.right - w);
        bounds.top = bounds.top.clamp(area.top, area.bottom - h);
        bounds.right = bounds.left + w;
        bounds.bottom = bounds.top + h;
    }
    let _ = SetWindowPos(
        h, None, bounds.left, bounds.top, bounds.right - bounds.left,
        bounds.bottom - bounds.top, SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn api_help(h: HWND) {
    let body = wide(
        "Informe uma URL HTTPS que devolve o consumo com GET. Use os caminhos JSON fornecidos pelo serviço para localizar uso e limite, como /quota/used.\n\nA chave fica protegida pelo Windows e vinculada a esta URL. Deixe-a vazia para manter uma chave já salva.",
    );
    let title = wide("Configurar API externa");
    MessageBoxW(h, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
}

unsafe extern "system" fn proc(h: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        DM_GETDEFID => LRESULT(((DC_HASDEFID << 16) | (SAVE as u32)) as isize),
        WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
            if let Some(s) = lock().as_mut() {
                s.moving = message == WM_ENTERSIZEMOVE;
            }
            if message == WM_EXITSIZEMOVE {
                avoid_widget();
            }
            DefWindowProcW(h, message, w, l)
        }
        WM_DISPLAYCHANGE => {
            avoid_widget();
            DefWindowProcW(h, message, w, l)
        }
        WM_TIMER if w.0 == SYNC_TIMER => {
            avoid_widget();
            refresh_login(h);
            refresh_sync(h);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xffff) as u16;
            match id {
                SAVE => save(h),
                CANCEL => {
                    let _ = DestroyWindow(h);
                }
                SYNC => {
                    let action = lock().as_ref().map(|s| s.action);
                    if let Some(action) = action {
                        action(crate::app::IDM_TAILSCALE.into(), h);
                        refresh_sync(h);
                    }
                }
                UPDATE => {
                    let action = lock().as_ref().map(|s| s.action);
                    if let Some(action) = action {
                        action(42, h);
                        refresh_sync(h);
                    }
                }
                ACCOUNT_BASE..=ACCOUNT_END => {
                    if let Some((index, source)) = account_button(id) {
                        choose_source(h, index, source);
                    } else if (id - ACCOUNT_BASE) % ACCOUNT_STRIDE == API_HELP {
                        api_help(h);
                    } else if (id - ACCOUNT_BASE) % ACCOUNT_STRIDE == LOGIN {
                        let index = usize::from((id - ACCOUNT_BASE) / ACCOUNT_STRIDE);
                        let official = lock().as_ref().is_some_and(|s|
                            s.page == PAGE_ACCOUNTS && s.sources[index] == Source::Subscription);
                        if official && !crate::login::running(index == 1) {
                            if let Err(message) = crate::login::start(index == 1) {
                                error(h, &message);
                            }
                            refresh_login(h);
                        }
                    }
                }
                VIEW..=VIEW_END => {
                    preview_format((id - VIEW) as u8);
                }
                NAV..=1002 => {
                    if let Some(s) = lock().as_mut() {
                        s.page = (id - NAV) as i32;
                        s.offset = 0;
                    }
                    resize_for_page(h);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SIZE => {
            layout(h);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 >> 16) & 0xffff) as u16 as i16;
            if let Some(s) = lock().as_mut() {
                s.offset += scale(if delta < 0 { 48 } else { -48 }, s.dpi);
            }
            layout(h);
            LRESULT(0)
        }
        WM_VSCROLL => {
            let mut info = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_ALL,
                ..Default::default()
            };
            let _ = GetScrollInfo(h, SB_VERT, &mut info);
            if let Some(s) = lock().as_mut() {
                s.offset = match w.0 & 0xffff {
                    0 => s.offset - scale(32, s.dpi),
                    1 => s.offset + scale(32, s.dpi),
                    2 => s.offset - 200,
                    3 => s.offset + 200,
                    4 | 5 => info.nTrackPos,
                    6 => 0,
                    7 => info.nMax,
                    _ => s.offset,
                };
            }
            layout(h);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            apply_dpi(h, (w.0 & 0xffff) as u32, &*(l.0 as *const RECT));
            avoid_widget();
            LRESULT(0)
        }
        WM_ERASEBKGND | WM_PRINTCLIENT => {
            dialog_background(h, HDC(w.0 as *mut _));
            LRESULT(1)
        }
        WM_MEASUREITEM => {
            let item = &mut *(l.0 as *mut MEASUREITEMSTRUCT);
            if item.CtlType == ODT_COMBOBOX {
                let dpi = lock().as_ref().map(|s| s.dpi).unwrap_or(96);
                item.itemHeight = scale(19, dpi) as u32;
                return LRESULT(1);
            }
            DefWindowProcW(h, message, w, l)
        }
        WM_DRAWITEM => {
            let item = &*(l.0 as *const DRAWITEMSTRUCT);
            let dpi = lock().as_ref().map(|s| s.dpi).unwrap_or(96);
            match item.CtlType {
                ODT_BUTTON => paint_button(h, item, dpi),
                ODT_COMBOBOX => paint_combo(item, dpi),
                _ => return DefWindowProcW(h, message, w, l),
            }
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = HDC(w.0 as *mut _);
            let control = HWND(l.0 as *mut _);
            let surface = matches!(message, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX);
            let (fill, ink) = if surface { (SURFACE, TEXT) } else {
                let guard=lock();
                let c=guard.as_ref().and_then(|s|s.controls.iter().find(|c| c.hwnd==control));
                let id=GetDlgCtrlID(control) as u16;
                if c.is_some_and(|c| c.page==PAGE_ACCOUNTS && c.y>=122) { (CARD,TEXT) }
                else if id==SYNC_INFO && crate::pc_sync::enabled(){ (BACKGROUND,ACCENT) }
                else if c.is_some_and(|c|c.font_index>0) { (BACKGROUND,TEXT) }
                else { (BACKGROUND,MUTED) }
            };
            SetBkMode(dc, OPAQUE);
            SetBkColor(dc, fill);
            SetDCBrushColor(dc, fill);
            SetTextColor(dc, ink);
            LRESULT(GetStockObject(DC_BRUSH).0 as isize)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let closing = lock().take();
            if let Some(s) = closing {
                (s.action)(crate::app::END_FORMAT_PREVIEW, h);
                for f in s.fonts {
                    let _ = DeleteObject(f);
                }
            }
            DefWindowProcW(h, message, w, l)
        }
        _ => DefWindowProcW(h, message, w, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static APPLIED: AtomicUsize = AtomicUsize::new(0);
    static TEST_DIALOG: Mutex<()> = Mutex::new(());
    fn apply(s: Settings, _: bool) {
        APPLIED.store(usize::from(s.visible_sections) + 100, Ordering::SeqCst);
    }
    fn action(_: u32, _: HWND) {}
    #[test]
    fn general_sync_button_dispatches_tailscale_without_saving() {
        static CLICK: AtomicUsize = AtomicUsize::new(0);
        let _serial = TEST_DIALOG.lock().unwrap();
        let h = create(Settings::default(), false, apply, |id, _| {
            CLICK.store(id as usize, Ordering::SeqCst);
        }).unwrap();
        command(h, SYNC);
        assert_eq!(CLICK.load(Ordering::SeqCst), crate::app::IDM_TAILSCALE as usize);
        assert!(control_shown(h, SYNC));
        command(h, CANCEL);
    }
    #[test]
    fn switches_and_dropdowns_keep_native_input() {
        let _serial = TEST_DIALOG.lock().unwrap();
        let h = create(Settings::default(), false, apply, action).unwrap();
        let initial = checked(h, 113);
        unsafe {
            let button = get(h,113);
            SendMessageW(button, BM_CLICK, WPARAM(0), LPARAM(0));
            assert_ne!(checked(h,113), initial);
            SendMessageW(button, WM_KEYDOWN, WPARAM(32), LPARAM(0));
            SendMessageW(button, WM_KEYUP, WPARAM(32), LPARAM(0));
            assert_eq!(checked(h,113), initial);
            select(h,160,0);
            SendMessageW(get(h,160), WM_KEYDOWN, WPARAM(40), LPARAM(0));
            assert_eq!(selected(h,160), 1);
            for dpi in [96,120,144] {
                let size = RECT {left:0,top:0,right:scale(WIDTH,dpi),bottom:scale(HEIGHT,dpi).min(690)};
                apply_dpi(h,dpi,&size);
                layout(h);
                for id in [110,115,VIEW,VIEW+1,VIEW_END,160,161,162,UPDATE,SYNC,SYNC_INFO,SAVE,CANCEL] {
                    assert!(control_shown(h,id), "control {id} at {dpi} DPI");
                }
                let mut bottom = RECT::default();
                let mut footer = RECT::default();
                GetWindowRect(get(h,SYNC_INFO),&mut bottom).unwrap();
                GetWindowRect(get(h,SAVE),&mut footer).unwrap();
                assert!(bottom.bottom <= footer.top);
            }
        }
        command(h,CANCEL);
    }

    #[test]
    fn token_metric_is_visible_on_information_and_applies_only_on_save() {
        static SAVED: Mutex<Option<TokenMetric>> = Mutex::new(None);
        let _serial = TEST_DIALOG.lock().unwrap();
        let open = |token_metric| {
            let s = Settings { token_metric, ..Settings::default() };
            let h = create(s, false, |s, _| {
                *SAVED.lock().unwrap() = Some(s.token_metric);
            }, action).unwrap();
            assert!(!control_shown(h, TOKEN_METRIC));
            command(h, NAV + 1);
            assert!(control_shown(h, TOKEN_METRIC));
            h
        };
        let h = open(TokenMetric::Weighted);
        select(h, TOKEN_METRIC, 3);
        command(h, CANCEL);
        assert_eq!(*SAVED.lock().unwrap(), None);
        for (index, (metric, _)) in TOKEN_METRICS.into_iter().enumerate() {
            let h = open(metric);
            assert_eq!(selected(h, TOKEN_METRIC), index);
            let next = (index + 1) % TOKEN_METRICS.len();
            select(h, TOKEN_METRIC, next);
            command(h, NAV);
            command(h, SAVE);
            assert_eq!(*SAVED.lock().unwrap(), Some(TOKEN_METRICS[next].0));
        }
    }

    #[test]
    fn widget_view_stays_in_draft_until_save() {
        static SAVED: AtomicUsize = AtomicUsize::new(usize::MAX);
        static EVENT: AtomicUsize = AtomicUsize::new(0);
        let _serial = TEST_DIALOG.lock().unwrap();
        let open = || create(Settings::default(), false, |s, _| {
            SAVED.store(s.widget_view.into(), Ordering::SeqCst);
        }, |id, _| { EVENT.store(id as usize, Ordering::SeqCst); }).unwrap();
        let h = open();
        command(h, VIEW_END);
        assert_eq!(EVENT.load(Ordering::SeqCst), (crate::app::PREVIEW_FORMAT + 2) as usize);
        command(h, CANCEL);
        assert_eq!(EVENT.load(Ordering::SeqCst), crate::app::END_FORMAT_PREVIEW as usize);
        assert_eq!(SAVED.load(Ordering::SeqCst), usize::MAX);
        for id in VIEW..=VIEW_END {
            let h = open();
            unsafe { SendMessageW(get(h, id), BM_CLICK, WPARAM(0), LPARAM(0)); }
            command(h, NAV + 1);
            command(h, NAV);
            assert_eq!(lock().as_ref().unwrap().settings.widget_view, (id - VIEW) as u8);
            command(h, SAVE);
            assert_eq!(SAVED.load(Ordering::SeqCst), usize::from(id - VIEW));
        }
    }

    #[test]
    fn native_drafts_save_and_cancel_are_distinct() {
        let _serial = TEST_DIALOG.lock().unwrap();
        let h = create(Settings::default(), false, apply, action).unwrap();
        unsafe {
            SendMessageW(get(h, 120), BM_SETCHECK, WPARAM(0), LPARAM(0));
            SendMessageW(h, WM_COMMAND, WPARAM(CANCEL as usize), LPARAM(0));
        }
        assert_eq!(APPLIED.load(Ordering::SeqCst), 0);
        let h = create(Settings::default(), false, apply, action).unwrap();
        unsafe {
            SendMessageW(get(h, 120), BM_SETCHECK, WPARAM(0), LPARAM(0));
            SendMessageW(h, WM_COMMAND, WPARAM(SAVE as usize), LPARAM(0));
        }
        assert_eq!(APPLIED.load(Ordering::SeqCst), 130);
        assert!(lock().is_none());
    }

    fn command(h: HWND, id: u16) {
        unsafe { SendMessageW(h, WM_COMMAND, WPARAM(id as usize), LPARAM(0)); }
    }

    fn control_shown(h: HWND, id: u16) -> bool {
        let style = unsafe { GetWindowLongW(get(h, id), GWL_STYLE) } as u32;
        style & WS_VISIBLE.0 != 0
    }

    #[test]
    fn both_account_selectors_stay_visible_and_api_drafts_belong_to_each_account() {
        let _serial = TEST_DIALOG.lock().unwrap();
        let mut settings = Settings::default();
        settings.codex_api.source = Source::Subscription;
        settings.claude_api.source = Source::Subscription;
        let h = create(settings, false, apply, action).unwrap();

        assert!(control_shown(h, SYNC));
        assert!(control_shown(h, SYNC_INFO));
        assert!(text(h, SYNC).contains("Tailscale"));
        assert_eq!(text(h, VERSION), concat!("v", env!("CARGO_PKG_VERSION")));
        capture_preview(h, "widget-compacto-geral.png");
        command(h, NAV + 1);
        assert!(!control_shown(h, SYNC));
        capture_preview(h, "widget-compacto-informacoes.png");
        command(h, NAV + PAGE_ACCOUNTS as u16);
        let codex = |item| account_id(0, item);
        let claude = |item| account_id(1, item);
        for id in [codex(OFFICIAL), codex(API_MODE), claude(OFFICIAL), claude(API_MODE)] {
            assert!(control_shown(h, id));
        }
        assert!(!control_shown(h, codex(URL)));
        assert!(!control_shown(h, claude(URL)));
        for item in [LOGIN, LOGIN_STATUS] {
            assert!(control_shown(h, codex(item)));
            assert!(control_shown(h, claude(item)));
        }
        capture_preview(h, "widget-compacto-contas-oficiais.png");

        command(h, codex(API_MODE));
        assert!(!control_shown(h, codex(LOGIN)));
        assert!(control_shown(h, claude(LOGIN)));
        assert!(control_shown(h, codex(URL)));
        assert!(!control_shown(h, claude(URL)));
        let codex_url = "https://codex-uso.exemplo.test/limites";
        let claude_url = "https://claude-uso.exemplo.test/limites";
        set_text(h, codex(URL), codex_url);
        set_text(h, codex(USED), "/uso");
        set_text(h, codex(LIMIT), "/limite");
        capture_preview(h, "widget-compacto-contas-api.png");

        command(h, claude(API_MODE));
        assert!(!control_shown(h, claude(LOGIN)));
        assert!(control_shown(h, claude(URL)));
        assert!(!control_shown(h, codex(URL)));
        assert!(control_shown(h, codex(OFFICIAL)));
        assert!(control_shown(h, claude(OFFICIAL)));
        assert!(text(h, claude(URL)).is_empty());
        set_text(h, claude(URL), claude_url);
        capture_preview(h, "widget-compacto-duas-apis.png");
        assert_eq!(text(h, codex(URL)), codex_url);
        assert_eq!(text(h, codex(USED)), "/uso");
        assert_eq!(text(h, codex(LIMIT)), "/limite");

        let next = reveal_hidden_tab_target(h, get(h, claude(API_MODE)), false);
        assert_eq!(next, Some(get(h, codex(API_HELP))));
        assert!(control_shown(h, codex(API_HELP)));
        assert!(control_shown(h, claude(API_MODE)));
        assert!(control_shown(h, SAVE));
        assert!(control_shown(h, CANCEL));

        command(h, codex(OFFICIAL));
        assert!(!control_shown(h, codex(URL)));
        assert!(control_shown(h, claude(URL)));
        assert_eq!(text(h, claude(URL)), claude_url);
        capture_preview(h, "widget-compacto-claude-api.png");
        command(h, claude(OFFICIAL));
        assert!(!control_shown(h, claude(KEY)));
        command(h, CANCEL);
        assert!(lock().is_none());
    }

    fn capture_preview(h: HWND, name: &str) {
        let Some(dir) = std::env::var_os("CODEX_WIDGET_PREFERENCES_PREVIEW_DIR") else {
            return;
        };
        let path = std::path::PathBuf::from(dir).join(name);
        unsafe {
            let mut size = RECT::default();
            GetClientRect(h, &mut size).unwrap();
            let (width, height) = (size.right - size.left, size.bottom - size.top);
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
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let previous = SelectObject(dc, bitmap);
            if !IsWindowVisible(h).as_bool() {
                let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            let _ = RedrawWindow(
                h, None, None, RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
            let _ = DwmFlush();
            let displayed = GetDC(h);
            BitBlt(dc, 0, 0, width, height, displayed, 0, 0, SRCCOPY).unwrap();
            ReleaseDC(h, displayed);
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
            let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32).unwrap();
            for (pixel, rgba) in pixels.chunks_exact(4).zip(pixmap.data_mut().chunks_exact_mut(4)) {
                rgba.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
            SelectObject(dc, previous);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            pixmap.save_png(path).unwrap();
        }
    }
}
