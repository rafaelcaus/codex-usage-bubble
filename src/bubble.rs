// Floating rounded-card bubble window.
//
// Top-level window with WS_POPUP + WS_EX_LAYERED + WS_EX_TOPMOST + WS_EX_NOACTIVATE.
// Slightly rounded card (corner_radius = 10% of width) so wide captions are
// never pinched by curves. Top holds the progress ring (PRIMARY window =
// weekly quota on Pro) with "RESTA" + big remaining-% glyph. Below it, a
// single countdown caption: precise time left to the weekly reset.
//
// Painting is hybrid: tiny-skia renders the shape (AA fills + AA stroked arc)
// into a Pixmap; the Pixmap is copied byte-for-byte into a 32bpp BI_RGB DIB;
// GDI then overlays ClearType text on top; UpdateLayeredWindow blits the result
// to the screen with per-pixel alpha. Client mouse events distinguish
// immediate clicks from pointer-captured dragging; no caption move loop.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use tiny_skia::{
    FillRule, GradientStop, LineCap, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect,
    SpreadMode, Stroke, Transform,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{
    ExtractIconExW, SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETTASKBARPOS,
    APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::os::dpi::scale as scale_to_dpi;
use crate::os::{to_utf16_nul as wide_str, Rgb as Color};

pub(crate) mod visual;
mod views;

const TIMER_FULLSCREEN_CHECK: usize = 5;
const TIMER_PULSE: usize = 6;
const TIMER_BALANCE: usize = 7;
const PULSE_INTERVAL_MS: u32 = 80;
const BALANCE_INTERVAL_MS: u32 = 20;
const BALANCE_TRANSITION: Duration = Duration::from_millis(180);

struct BalanceTransition {
    provider: ProviderId,
    started: std::time::Instant,
    primary: Option<f64>,
    secondary: Option<f64>,
}

fn blend_balance(from: Option<f64>, to: Option<f64>, elapsed: Duration) -> Option<f64> {
    let t = (elapsed.as_secs_f64() / BALANCE_TRANSITION.as_secs_f64()).min(1.);
    match (from, to) {
        (Some(a), Some(b)) if t < 1. => Some(b + (a - b) * (1. - t).powi(2)),
        _ => to,
    }
}

#[test]
fn remaining_rings_use_quota_and_transition_finishes_exactly() {
    assert_eq!(sweep(49.), 0.51);
    assert_eq!(sweep(27.), 0.73);
    assert_eq!(sweep(100.), 0.);
    assert_eq!(blend_balance(Some(90.), Some(100.), BALANCE_TRANSITION), Some(100.));
    assert_eq!(blend_balance(Some(90.), None, Duration::ZERO), None);
    assert_eq!(blend_balance(None, Some(20.), Duration::ZERO), Some(20.));
}
use crate::usage::ProviderId;

// ---------- Public types & API ----------

// Width clamps in logical pixels. Height is derived per width (see
// `bubble_height_logical`) — aspect tapers from 3:1 at the small end toward
// 2.6:1 at the large end so the bars look proportionally chunkier as the
// bubble grows.
pub const MIN_BUBBLE_SIZE: i32 = 50;
pub const MAX_BUBBLE_SIZE: i32 = 360;
pub const DEFAULT_BUBBLE_SIZE: i32 = 50;
pub const RESIZE_STEP_LOGICAL: i32 = 20;
const SNAP_ZONE_LOGICAL: i32 = 12;
const CORNER_SNAP_ZONE_LOGICAL: i32 = 32;
const CORNER_INSET_LOGICAL: i32 = 12;
const TASKBAR_GAP_LOGICAL: i32 = 4;
const PEER_ALIGN_TOLERANCE_LOGICAL: i32 = 8;
// Fork: soft drop shadow around the card so it lifts off light backgrounds.
const SHADOW_MARGIN_LOGICAL: i32 = 12;
const SHADOW_PEAK_ALPHA: f32 = 44.0;
const CLASS_NAME: &str = "ClaudeCodeUsageBubble";
const FULLSCREEN_POLL_MS: u32 = 350;
const FULLSCREEN_EDGE_TOLERANCE_PX: i32 = 2;

pub struct BubbleConfig {
    pub model: ProviderId,
    pub size_logical: i32,
    pub position: Option<(i32, i32)>,
    pub session_pct: Option<f64>,
    pub session_text: String,
    pub session_resets_at: Option<SystemTime>,
    pub weekly_pct: Option<f64>,
    pub weekly_text: String,
    pub weekly_resets_at: Option<SystemTime>,
    pub today_text: String,
    pub today_title: String,
    pub credits_title: String,
    pub credits_text: String,
    pub quota_label: String,
    pub secondary_label: String,
    pub quota_duration_secs: Option<u64>,
    pub is_dark: bool,
    pub compact: bool,
}

/// Fork (Rafael): minimal vertical card — ring + ONE countdown caption.
/// Height is computed from the exact same content math as the layout below
/// (in logical units), so the window always fits its content at any DPI.
fn bubble_height_logical(width_logical: i32, dual: bool, model: ProviderId, compact: bool, mask: u8) -> i32 {
    content_height(width_logical, dual, model, compact, mask) + 2 * SHADOW_MARGIN_LOGICAL
}

static VISIBLE_SECTIONS: AtomicU8 = AtomicU8::new(31);
// Per-card layout flag, separate from persisted section preferences.
const CYCLE_ROW: u8 = 32;

fn card_sections(today: &str) -> u8 {
    let visible = VISIBLE_SECTIONS.load(Ordering::Relaxed);
    if today.lines().nth(1).is_some_and(|line| !line.is_empty()) {
        visible | CYCLE_ROW
    } else {
        visible
    }
}

pub fn set_visible_sections(mask: u8) {
    VISIBLE_SECTIONS.store(mask & 31, Ordering::Relaxed);
    let windows: Vec<_> = lock_bubbles()
        .iter()
        .map(|(h, b)| (HWND(*h as *mut _), b.compact))
        .collect();
    for (hwnd, compact) in windows {
        set_compact(hwnd, compact);
    }
}
fn header_height(width: i32) -> i32 {
    (width * 14 / 100).max(12) + 4 + if width < 90 { 22 } else { 0 }
}

fn content_height(width_logical: i32, dual: bool, model: ProviderId, compact: bool, mask: u8) -> i32 {
    let pad = width_logical * 6 / 100;
    let ring = width_logical - 2 * pad;
    let big = (ring * 24 / 100).max(4);
    let small = ((big * 40) / 100).max(3);
    let g1 = (ring * 8 / 100).max(2);
    // Renewal, optional second quota, local activity and resets.
    let th = small + 2;
    let vh = small + 5;
    let header = header_height(width_logical);
    if compact {
        return header + pad + ring + g1 + 22 + pad + 4;
    }
    let rows = i32::from(mask & 1 != 0)
        + i32::from(dual && mask & 2 != 0)
        + i32::from(ProviderId::LIVE_USAGE.contains(&model) && mask & 4 != 0)
        + i32::from(model == ProviderId::ChatGpt && mask & 16 != 0);
    let cycle_height = if ProviderId::LIVE_USAGE.contains(&model)
        && mask & 4 != 0 && mask & CYCLE_ROW != 0 {
        vh + 2
    } else {
        0
    };
    header + pad + ring + g1 + rows * (th + 2 + vh + 4) + cycle_height + pad + 4 + 22
}

/// Owner-supplied event callbacks. The bubble window proc is a leaf — it
/// doesn't know about `app`. The owner installs these once at startup so the
/// proc can dispatch UI events back without an upward `crate::app::` reach.
pub struct Callbacks {
    pub on_click: fn(HWND, ProviderId, POINT),
    pub on_right_click: fn(HWND, ProviderId, POINT),
    pub on_moved: fn(ProviderId, (i32, i32)),
    pub on_resized: fn(ProviderId, i32),
    pub on_menu_command: fn(u32, HWND),
    pub on_settings_changed: fn(),
}

static CALLBACKS: OnceLock<Callbacks> = OnceLock::new();

/// Install the owner's callbacks. Called once by `app::run` before any
/// bubble is created. Subsequent calls are silently ignored.
pub fn install_callbacks(cb: Callbacks) {
    let _ = CALLBACKS.set(cb);
}

fn dispatch<F: FnOnce(&Callbacks)>(f: F) {
    if let Some(cb) = CALLBACKS.get() {
        f(cb);
    } else {
        log::warn!("bubble event dispatched before install_callbacks; event dropped");
    }
}

/// Register the bubble window class. Idempotent; safe to call before the first
/// `create()` from the UI thread.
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
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_SIZEALL).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: PCWSTR::from_raw(class_w.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            log::error!("bubble RegisterClassExW returned 0");
        }
    });
}

/// Create a bubble window. Returns the HWND. The caller (app::run) owns the
/// message-loop dispatch.
pub fn create(config: BubbleConfig) -> HWND {
    create_inner(config, true)
}

fn create_inner(config: BubbleConfig, visible: bool) -> HWND {
    register_class();
    let initial_size_logical = config.size_logical.clamp(MIN_BUBBLE_SIZE, MAX_BUBBLE_SIZE);
    let dpi_for_create = crate::os::dpi::for_system();
    let width_px = scale_to_dpi(initial_size_logical, dpi_for_create)
        + 2 * scale_to_dpi(SHADOW_MARGIN_LOGICAL, dpi_for_create);
    let height_px = scale_to_dpi(
        bubble_height_logical(
            initial_size_logical,
            config.weekly_pct.is_some(),
            config.model,
            config.compact,
            card_sections(&config.today_text),
        ),
        dpi_for_create,
    );
    let (x, y) = config
        .position
        .unwrap_or_else(|| default_position(width_px, height_px, config.model));
    let hwnd = unsafe {
        let class_w = wide_str(CLASS_NAME);
        let title_w = wide_str("WIDGET CLAUDE CODEX");
        let hinstance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            PCWSTR::from_raw(class_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_POPUP,
            x,
            y,
            width_px,
            height_px,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .unwrap_or_default()
    };

    if hwnd == HWND::default() {
        log::error!("bubble CreateWindowExW failed");
        return hwnd;
    }

    // Embed app icon in window non-client (mostly cosmetic; toolwindows
    // don't show captions but the icon helps in dev tooling). The HICONs
    // are extracted once at process startup and reused across every bubble
    // create() so we don't leak a pair per toggle cycle.
    let (large_icon, small_icon) = app_icons();
    unsafe {
        if !large_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(large_icon.0 as isize),
            );
        }
        if !small_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(small_icon.0 as isize),
            );
        }
    }

    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    lock_bubbles().insert(
        hwnd.0 as isize,
        BubbleState {
            model: config.model,
            size_logical: initial_size_logical,
            dpi,
            view: 0,
            menu_model: config.model,
            items: vec![PaintInputs {
                model: config.model,
                compact: config.compact,
                pulse_phase: 0,
                is_dark: true,
                session_pct: config.session_pct,
                session_text: config.session_text,
                session_resets_at: config.session_resets_at,
                weekly_pct: config.weekly_pct,
                weekly_text: config.weekly_text,
                weekly_resets_at: config.weekly_resets_at,
                today_text: config.today_text,
                today_title: config.today_title,
                credits_title: config.credits_title,
                credits_text: config.credits_text,
                quota_label: config.quota_label,
                secondary_label: config.secondary_label,
                quota_duration_secs: config.quota_duration_secs,
            }],
            is_dark: config.is_dark,
            compact: config.compact,
            pointer: None,
            format_hover: false,
            hidden_by_fullscreen: false,
            user_hidden: false,
            hidden_by_focus: false,
            focus_miss_count: 0,
            last_foreground: 0,
            pulse_phase: 0,
            pulse_timer_armed: false,
            transitions: Vec::new(),
            balance_timer_armed: false,
        },
    );

    log::info!(
        "bubble create model={:?} pos=({x},{y}) size={width_px}x{height_px} dpi={dpi}",
        config.model
    );

    // Defense in depth: settings::load already validates positions against
    // currently-connected monitors, but a monitor unplug between load and
    // create (or a partially-off-screen saved position) is still possible.
    clamp_into_work_area(hwnd);

    if visible {
        render(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetTimer(hwnd, TIMER_FULLSCREEN_CHECK, FULLSCREEN_POLL_MS, None);
        }
    }
    hwnd
}

pub fn destroy(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(hwnd, TIMER_FULLSCREEN_CHECK);
        let _ = KillTimer(hwnd, TIMER_PULSE);
        let _ = KillTimer(hwnd, TIMER_BALANCE);
        let _ = DestroyWindow(hwnd);
    }
}

/// Extract the EXE's own icon pair once per process. Stored as raw pointer
/// values because `HICON` is `!Send`/`!Sync`; reconstituted for each caller.
/// The pair is intentionally never destroyed — Windows tears them down on
/// process exit, and one pair per process is bounded leak rather than the
/// O(bubble-toggles) leak we'd get from extracting per `create()`.
fn app_icons() -> (HICON, HICON) {
    static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
    let (big, small) = *ICONS.get_or_init(|| unsafe {
        let mut large = HICON::default();
        let mut small = HICON::default();
        let mut exe = [0u16; 260];
        GetModuleFileNameW(HMODULE::default(), &mut exe);
        let _ = ExtractIconExW(
            PCWSTR::from_raw(exe.as_ptr()),
            0,
            Some(&mut large),
            Some(&mut small),
            1,
        );
        if large.is_invalid() && small.is_invalid() {
            log::warn!("ExtractIconExW yielded null handles; bubbles will be iconless");
        }
        (large.0 as isize, small.0 as isize)
    });
    (HICON(big as *mut _), HICON(small as *mut _))
}

pub fn is_compact(hwnd: HWND) -> bool {
    lock_bubbles()
        .get(&(hwnd.0 as isize))
        .is_some_and(|b| b.compact)
}
pub fn set_compact(hwnd: HWND, compact: bool) {
    {
        let mut bubbles = lock_bubbles();
        let Some(b) = bubbles.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        b.compact = compact;
        for item in &mut b.items {
            item.compact = compact;
        }
    }
    render(hwnd);
}

pub fn set_presentation(hwnd: HWND, view: u8, both: bool) {
    {
        let mut windows = lock_bubbles();
        let Some(b) = windows.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        let providers = if both {
            vec![ProviderId::ChatGpt, ProviderId::Claude]
        } else {
            vec![b.model]
        };
        b.items = providers
            .into_iter()
            .map(|id| {
                b.items
                    .iter()
                    .find(|i| i.model == id)
                    .cloned()
                    .unwrap_or_else(|| PaintInputs::waiting(id, b.compact))
            })
            .collect();
        b.menu_model = b.model;
    }
    sync_pulse_timer(hwnd);
    sync_balance_timer(hwnd);
    set_format(hwnd, view);
}

pub fn format(hwnd: HWND) -> Option<u8> {
    lock_bubbles().get(&(hwnd.0 as isize)).map(|b| b.view)
}

pub fn set_format(hwnd: HWND, view: u8) {
    if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
        b.view = view.min(2);
    }
    render_with_anchor(hwnd, true);
}

fn format_button_rect(dpi: u32) -> RECT {
    let px = |n| scale_to_dpi(n, dpi);
    let edge = px(SHADOW_MARGIN_LOGICAL) + px(5);
    RECT { left: edge, top: edge, right: edge + px(17), bottom: edge + px(17) }
}

pub fn is_format_point(hwnd: HWND, point: POINT) -> bool {
    lock_bubbles().get(&(hwnd.0 as isize)).is_some_and(|b| {
        let r = format_button_rect(b.dpi);
        (r.left..r.right).contains(&point.x) && (r.top..r.bottom).contains(&point.y)
    })
}

fn set_format_hover(hwnd: HWND, hover: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE};
    {
        let mut windows = lock_bubbles();
        let Some(b) = windows.get_mut(&(hwnd.0 as isize)) else { return };
        if b.format_hover == hover { return; }
        b.format_hover = hover;
    }
    if hover {
        let mut event = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
        };
        unsafe { let _ = TrackMouseEvent(&mut event); }
    }
    render(hwnd);
}

pub fn menu_model(hwnd: HWND) -> Option<ProviderId> {
    lock_bubbles().get(&(hwnd.0 as isize)).map(|b| b.menu_model)
}

fn slot(view: u8, count: usize, width: i32, height: i32, point: POINT) -> usize {
    usize::from(
        count == 2
            && if view == 1 {
                point.y >= height / 2
            } else {
                point.x >= width / 2
            },
    )
}

fn provider_at(hwnd: HWND, point: POINT, menu: bool) -> Option<ProviderId> {
    let mut client = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut client).ok()?;
    }
    let mut windows = lock_bubbles();
    let b = windows.get_mut(&(hwnd.0 as isize))?;
    let provider = b.items[slot(b.view, b.items.len(), client.right, client.bottom, point)].model;
    if menu {
        b.menu_model = provider;
    }
    Some(provider)
}

fn gesture_is_drag(start: Option<(i32, i32)>, end: (i32, i32)) -> bool {
    start.is_some_and(|(x, y)| (end.0 - x).abs() >= 8 || (end.1 - y).abs() >= 8)
}
fn toggle_hit(layout: &BubbleLayout, point: POINT) -> bool {
    let dx = point.x as f32 - layout.ring_cx;
    let dy = point.y as f32 - layout.ring_cy;
    let radius = layout.ring_radius + layout.ring_stroke_w;
    let rect = &layout.toggle_rect;
    dx * dx + dy * dy <= radius * radius
        || (point.x >= rect.left
            && point.x < rect.right
            && point.y >= rect.top
            && point.y < rect.bottom)
}
pub fn is_toggle_point(hwnd: HWND, point: POINT) -> bool {
    let bubbles = lock_bubbles();
    let Some(b) = bubbles.get(&(hwnd.0 as isize)) else {
        return false;
    };
    if b.view != 0 {
        return false;
    }
    let frame = Frame::new(0, b.size_logical, b.dpi, &b.items);
    if b.items.len() == 1 {
        return toggle_hit(&frame.rings[0], point);
    }
    // With both services, a click on either gauge opens that provider.
    let r = frame.rings[0].toggle_rect;
    point.y >= r.top && point.y < r.bottom && point.x >= r.left && point.x < r.right
}

#[derive(Clone, Copy)]
struct PointerGesture {
    start: POINT,
    origin: (i32, i32),
    dragged: bool,
}
impl PointerGesture {
    fn advance(&mut self, cursor: POINT) -> Option<(i32, i32)> {
        self.dragged |= gesture_is_drag(Some((self.start.x, self.start.y)), (cursor.x, cursor.y));
        self.dragged.then_some((
            self.origin.0 + cursor.x - self.start.x,
            self.origin.1 + cursor.y - self.start.y,
        ))
    }
}
fn client_cursor(hwnd: HWND, lparam: LPARAM) -> Option<(POINT, POINT)> {
    let local = lparam_to_point(lparam);
    let mut screen = local;
    unsafe {
        ClientToScreen(hwnd, &mut screen)
            .as_bool()
            .then_some((local, screen))
    }
}
fn move_pointer_window(hwnd: HWND, position: Option<(i32, i32)>) {
    if let Some((x, y)) = position {
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() && rect.left == x && rect.top == y {
                return;
            }
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn update_data(
    hwnd: HWND,
    provider: ProviderId,
    session_pct: Option<f64>,
    session_text: String,
    session_resets_at: Option<SystemTime>,
    weekly_pct: Option<f64>,
    weekly_text: String,
    weekly_resets_at: Option<SystemTime>,
    today_text: String,
    today_title: String,
    quota_label: String,
    secondary_label: String,
    quota_duration_secs: Option<u64>,
    credits_title: String,
    credits_text: String,
) {
    {
        let mut windows = lock_bubbles();
        let Some(b) = windows.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        let Some(item) = b.items.iter_mut().find(|i| i.model == provider) else {
            return;
        };
        if item.session_pct != session_pct || item.weekly_pct != weekly_pct
            || item.quota_label != quota_label || item.secondary_label != secondary_label
        {
            b.transitions.retain(|t| t.provider != provider);
            if item.quota_label == quota_label && item.secondary_label == secondary_label
                && (item.session_pct.zip(session_pct).is_some_and(|(a,b)| a != b)
                    || item.weekly_pct.zip(weekly_pct).is_some_and(|(a,b)| a != b))
            {
                b.transitions.push(BalanceTransition {
                    provider,
                    started: std::time::Instant::now(),
                    primary: item.session_pct,
                    secondary: item.weekly_pct,
                });
            }
        }
        *item = PaintInputs {
            model: provider,
            session_pct,
            session_text,
            session_resets_at,
            weekly_pct,
            weekly_text,
            weekly_resets_at,
            today_text,
            today_title,
            quota_label,
            secondary_label,
            quota_duration_secs,
            credits_title,
            credits_text,
            is_dark: true,
            compact: b.compact,
            pulse_phase: b.pulse_phase,
        };
    }
}

/// Redraw once after all enabled providers have supplied this tick's data.
pub fn present(hwnd: HWND) {
    sync_pulse_timer(hwnd);
    sync_balance_timer(hwnd);
    render(hwnd);
}

fn any_pct_in_alarm(b: &BubbleState) -> bool {
    b.items.iter().any(|i| {
        i.session_pct.is_some_and(|p| p >= 95.0) || i.weekly_pct.is_some_and(|p| p >= 95.0)
    })
}

fn sync_pulse_timer(hwnd: HWND) {
    let (should_be_armed, currently_armed) = {
        let bubbles = lock_bubbles();
        let Some(b) = bubbles.get(&(hwnd.0 as isize)) else {
            return;
        };
        (any_pct_in_alarm(b), b.pulse_timer_armed)
    };
    if should_be_armed == currently_armed {
        return;
    }
    unsafe {
        if should_be_armed {
            SetTimer(hwnd, TIMER_PULSE, PULSE_INTERVAL_MS, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_PULSE);
        }
    }
    if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
        b.pulse_timer_armed = should_be_armed;
        if !should_be_armed {
            b.pulse_phase = 0;
        }
    }
}

fn sync_balance_timer(hwnd: HWND) {
    let (should_be_armed, currently_armed) = {
        let bubbles = lock_bubbles();
        let Some(b) = bubbles.get(&(hwnd.0 as isize)) else {
            return;
        };
        (
            b.transitions.iter().any(|t| t.started.elapsed() < BALANCE_TRANSITION),
            b.balance_timer_armed,
        )
    };
    if should_be_armed == currently_armed {
        return;
    }
    unsafe {
        if should_be_armed {
            SetTimer(hwnd, TIMER_BALANCE, BALANCE_INTERVAL_MS, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_BALANCE);
        }
    }
    if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
        b.balance_timer_armed = should_be_armed;
    }
}

pub fn update_dark_mode(hwnd: HWND, is_dark: bool) {
    {
        let mut bubbles = lock_bubbles();
        let Some(b) = bubbles.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        b.is_dark = is_dark;
    }
    render(hwnd);
}

pub fn set_user_visible(hwnd: HWND, visible: bool) {
    {
        let mut bubbles = lock_bubbles();
        let Some(b) = bubbles.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        b.user_hidden = !visible;
    }
    unsafe {
        let cmd = if visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
        let _ = ShowWindow(hwnd, cmd);
    }
    // A layered window's composited surface is dropped while hidden, so
    // ShowWindow(SW_SHOWNOACTIVATE) on its own renders blank until the next
    // UpdateLayeredWindow. The cached BubbleState (pcts + texts) hasn't gone
    // anywhere, so just re-paint from it so the bubble pops back with the
    // last good data instead of empty placeholders.
    if visible {
        render(hwnd);
    }
}

pub fn position(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err() {
            return None;
        }
    }
    Some((r.left, r.top))
}

pub fn model(hwnd: HWND) -> Option<ProviderId> {
    lock_bubbles().get(&(hwnd.0 as isize)).map(|b| b.model)
}

pub fn size_logical(hwnd: HWND) -> Option<i32> {
    lock_bubbles()
        .get(&(hwnd.0 as isize))
        .map(|b| b.size_logical)
}

// ---------- State ----------

struct BubbleState {
    model: ProviderId,
    size_logical: i32,
    dpi: u32,
    view: u8,
    menu_model: ProviderId,
    items: Vec<PaintInputs>,
    is_dark: bool,
    compact: bool,
    pointer: Option<PointerGesture>,
    format_hover: bool,
    hidden_by_fullscreen: bool,
    user_hidden: bool,
    /// The foreground rule hid the widget while another app was active.
    hidden_by_focus: bool,
    /// Consecutive ticks on unrelated windows. Two misses prevent flicker
    /// during quick focus changes.
    focus_miss_count: u8,
    last_foreground: isize,
    /// Frame counter for the ≥95% pulse animation. Increments on each
    /// TIMER_PULSE tick when at least one bar is in the alarm band.
    pulse_phase: u32,
    /// Whether TIMER_PULSE is currently armed for this bubble.
    pulse_timer_armed: bool,
    transitions: Vec<BalanceTransition>,
    balance_timer_armed: bool,
}

fn bubbles() -> &'static Mutex<HashMap<isize, BubbleState>> {
    static BUBBLES: OnceLock<Mutex<HashMap<isize, BubbleState>>> = OnceLock::new();
    BUBBLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_bubbles() -> MutexGuard<'static, HashMap<isize, BubbleState>> {
    bubbles().lock().expect("bubble state mutex poisoned")
}

// ---------- Window proc ----------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DRAWITEM | WM_MEASUREITEM => crate::menu_theme::handle(msg, wparam, lparam)
            .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam)),
        WM_NCHITTEST => hit_test(hwnd, lparam),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if let Some((_, screen)) = client_cursor(hwnd, lparam) {
                let mut rect = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rect);
                if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
                    b.pointer = Some(PointerGesture {
                        start: screen,
                        origin: (rect.left, rect.top),
                        dragged: false,
                    });
                }
                // Hidden-window regression tests inject messages directly;
                // they must not take capture away from the user's desktop.
                if IsWindowVisible(hwnd).as_bool() {
                    SetCapture(hwnd);
                }
            }
            LRESULT(0)
        }
        windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            set_format_hover(hwnd, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some((local, screen)) = client_cursor(hwnd, lparam) {
                set_format_hover(hwnd, is_format_point(hwnd, local));
                let target = lock_bubbles()
                    .get_mut(&(hwnd.0 as isize))
                    .and_then(|b| b.pointer.as_mut())
                    .and_then(|p| p.advance(screen));
                move_pointer_window(hwnd, target);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let cursor = client_cursor(hwnd, lparam);
            let gesture = lock_bubbles()
                .get_mut(&(hwnd.0 as isize))
                .and_then(|b| b.pointer.take());
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            if let (Some((local, screen)), Some(mut gesture)) = (cursor, gesture) {
                move_pointer_window(hwnd, gesture.advance(screen));
                if gesture.dragged {
                    snap_to_edge(hwnd);
                    if let Some(model) = model(hwnd) {
                        if let Some(pos) = position(hwnd) {
                            dispatch(|cb| (cb.on_moved)(model, pos));
                        }
                    }
                } else if hit_test_point(hwnd, screen).0 == HTCLIENT as isize {
                    if let Some(model) = provider_at(hwnd, local, false) {
                        dispatch(|cb| (cb.on_click)(hwnd, model, local));
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
                b.pointer = None;
            }
            if msg == WM_CANCELMODE && GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some((local, screen)) = client_cursor(hwnd, lparam) {
                if let Some(model) = provider_at(hwnd,local,true) {
                    dispatch(|cb| (cb.on_right_click)(hwnd, model, screen));
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let modifiers = (wparam.0 & 0xFFFF) as u32;
            const MK_CONTROL: u32 = 0x0008;
            if modifiers & MK_CONTROL != 0 {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let step = if delta > 0 {
                    RESIZE_STEP_LOGICAL
                } else {
                    -RESIZE_STEP_LOGICAL
                };
                resize_step(hwnd, step);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
                b.dpi = new_dpi;
            }
            let rect_ptr = lparam.0 as *const RECT;
            if !rect_ptr.is_null() {
                let r = *rect_ptr;
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            render(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                w if w == TIMER_FULLSCREEN_CHECK => check_fullscreen(hwnd),
                w if w == TIMER_PULSE => {
                    if let Some(b) = lock_bubbles().get_mut(&(hwnd.0 as isize)) {
                        b.pulse_phase = b.pulse_phase.wrapping_add(1);
                    }
                    render(hwnd);
                }
                w if w == TIMER_BALANCE => {
                    sync_balance_timer(hwnd);
                    render(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            dispatch(|cb| (cb.on_menu_command)(wparam.0 as u32, hwnd));
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // Taskbar move / auto-hide toggle / DPI change / theme toggle
            // all post this. Re-clamp into the new work area (bubble must
            // not end up hidden behind the new taskbar position) and ask
            // the app to re-read the light/dark setting — Windows fires
            // this message when the user flips the OS theme in Settings.
            clamp_into_work_area(hwnd);
            dispatch(|cb| (cb.on_settings_changed)());
            LRESULT(0)
        }
        WM_DESTROY => {
            lock_bubbles().remove(&(hwnd.0 as isize));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn hit_test(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    hit_test_point(hwnd, lparam_to_point(lparam))
}
fn hit_test_point(hwnd: HWND, pt: POINT) -> LRESULT {
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err() {
            return LRESULT(HTNOWHERE as isize);
        }
    }
    if is_format_point(hwnd, POINT { x: pt.x-r.left, y: pt.y-r.top }) {
        return LRESULT(HTCLIENT as isize);
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    // Fork: the transparent shadow margin is click-through; test the card
    // box inside it so clicks pass to windows underneath around the card.
    let (m, radius) = lock_bubbles()
        .get(&(hwnd.0 as isize))
        .map(|b| {
            (
                scale_to_dpi(SHADOW_MARGIN_LOGICAL, b.dpi),
                (scale_to_dpi(b.size_logical, b.dpi) * 10 / 100).max(1),
            )
        })
        .unwrap_or((0, 8));
    // Local coordinates relative to top-left of the card (inside margin).
    let lx = pt.x - r.left - m;
    let ly = pt.y - r.top - m;
    if point_in_rounded_rect(lx, ly, w - 2 * m, h - 2 * m, radius) {
        LRESULT(HTCLIENT as isize)
    } else {
        LRESULT(HTTRANSPARENT as isize)
    }
}

fn point_in_rounded_rect(x: i32, y: i32, w: i32, h: i32, r: i32) -> bool {
    if x < 0 || y < 0 || x >= w || y >= h {
        return false;
    }
    // The straight horizontal and vertical strips are always inside; only the
    // four corner squares need the circular falloff check.
    let in_x_strip = x >= r && x < w - r;
    let in_y_strip = y >= r && y < h - r;
    if in_x_strip || in_y_strip {
        return true;
    }
    let cx = if x < r { r } else { w - 1 - r };
    let cy = if y < r { r } else { h - 1 - r };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

fn lparam_to_point(lparam: LPARAM) -> POINT {
    let lo = (lparam.0 & 0xFFFF) as i16 as i32;
    let hi = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    POINT { x: lo, y: hi }
}

// ---------- Resize / snap ----------

fn resize_step(hwnd: HWND, delta: i32) {
    let Some(current) = size_logical(hwnd) else {
        return;
    };
    set_size_logical(hwnd, current + delta);
}

pub fn set_size_logical(hwnd: HWND, size_logical: i32) {
    let (new_logical, width_px, height_px) = {
        let mut bubbles = lock_bubbles();
        let Some(b) = bubbles.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        let new_logical = size_logical.clamp(MIN_BUBBLE_SIZE, MAX_BUBBLE_SIZE);
        if new_logical == b.size_logical {
            return;
        }
        b.size_logical = new_logical;
        let frame = Frame::new(b.view,new_logical,b.dpi,&b.items);
        (new_logical, frame.w, frame.h)
    };
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
        // Resize centered on existing center.
        let cx = (r.left + r.right) / 2;
        let cy = (r.top + r.bottom) / 2;
        let new_x = cx - width_px / 2;
        let new_y = cy - height_px / 2;
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            new_x,
            new_y,
            width_px,
            height_px,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    render(hwnd);
    if let Some(m) = model(hwnd) {
        dispatch(|cb| (cb.on_resized)(m, new_logical));
    }
}

fn snap_to_edge(hwnd: HWND) {
    let dpi = lock_bubbles()
        .get(&(hwnd.0 as isize))
        .map(|b| b.dpi)
        .unwrap_or(96);
    let edge_zone = scale_to_dpi(SNAP_ZONE_LOGICAL, dpi);
    let corner_zone = scale_to_dpi(CORNER_SNAP_ZONE_LOGICAL, dpi);
    let corner_inset = scale_to_dpi(CORNER_INSET_LOGICAL, dpi);
    let taskbar_gap = scale_to_dpi(TASKBAR_GAP_LOGICAL, dpi);
    let peer_tolerance = scale_to_dpi(PEER_ALIGN_TOLERANCE_LOGICAL, dpi);

    let mut r = RECT::default();
    let monitor;
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err() {
            return;
        }
        monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    }
    if monitor.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }
    }
    let wa = info.rcWork;
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let mut nx = r.left;
    let mut ny = r.top;

    // 1. Corner snap — if the bubble's nearest-corner distance is under the
    //    32-px corner zone, slam it into the corner with the 12-px inset.
    let snapped_to_corner = try_corner_snap(&mut nx, &mut ny, &wa, w, h, corner_zone, corner_inset);

    if !snapped_to_corner {
        // 2. Edge snap (existing behavior) — also handles taskbar-adjacency
        //    when the taskbar steals from the work area on the same edge.
        let taskbar = read_taskbar();
        snap_to_work_area_edges(&mut nx, &mut ny, &wa, w, h, edge_zone);
        if let Some(tb) = taskbar {
            snap_alongside_taskbar(&mut nx, &mut ny, &tb, &wa, w, h, edge_zone, taskbar_gap);
        }

        // 3. Peer vertical alignment — when the other bubble is within ±8 px
        //    on Y, snap the dragged bubble to share its baseline.
        align_with_peer(hwnd, &mut ny, peer_tolerance);
    }

    // Clamp into the work area in any case (so the bubble can't be lost off-screen).
    nx = nx.clamp(wa.left, (wa.right - w).max(wa.left));
    ny = ny.clamp(wa.top, (wa.bottom - h).max(wa.top));

    if nx != r.left || ny != r.top {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                nx,
                ny,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn try_corner_snap(
    nx: &mut i32,
    ny: &mut i32,
    wa: &RECT,
    w: i32,
    h: i32,
    zone: i32,
    inset: i32,
) -> bool {
    // Distance from each work-area corner to the bubble's nearest corner.
    let tl = (*nx - wa.left).abs() + (*ny - wa.top).abs();
    let tr = (wa.right - (*nx + w)).abs() + (*ny - wa.top).abs();
    let bl = (*nx - wa.left).abs() + (wa.bottom - (*ny + h)).abs();
    let br = (wa.right - (*nx + w)).abs() + (wa.bottom - (*ny + h)).abs();
    let min = tl.min(tr).min(bl).min(br);
    if min > zone * 2 {
        return false;
    }
    if min == tl {
        *nx = wa.left + inset;
        *ny = wa.top + inset;
    } else if min == tr {
        *nx = wa.right - inset - w;
        *ny = wa.top + inset;
    } else if min == bl {
        *nx = wa.left + inset;
        *ny = wa.bottom - inset - h;
    } else {
        *nx = wa.right - inset - w;
        *ny = wa.bottom - inset - h;
    }
    true
}

fn snap_to_work_area_edges(nx: &mut i32, ny: &mut i32, wa: &RECT, w: i32, h: i32, zone: i32) {
    if (*nx - wa.left).abs() < zone {
        *nx = wa.left;
    } else if (wa.right - (*nx + w)).abs() < zone {
        *nx = wa.right - w;
    }
    if (*ny - wa.top).abs() < zone {
        *ny = wa.top;
    } else if (wa.bottom - (*ny + h)).abs() < zone {
        *ny = wa.bottom - h;
    }
}

struct Taskbar {
    rect: RECT,
    edge: u32,
}

fn read_taskbar() -> Option<Taskbar> {
    let mut abd = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    let res = unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut abd) };
    if res == 0 {
        return None;
    }
    Some(Taskbar {
        rect: abd.rc,
        edge: abd.uEdge,
    })
}

fn snap_alongside_taskbar(
    nx: &mut i32,
    ny: &mut i32,
    tb: &Taskbar,
    wa: &RECT,
    w: i32,
    h: i32,
    zone: i32,
    gap: i32,
) {
    // Only snap on the taskbar's docked edge. The bubble docks against the
    // inner face of the taskbar with a 4-px gap so it visually leans on it.
    match tb.edge {
        e if e == ABE_BOTTOM => {
            let target = tb.rect.top - gap - h;
            if (*ny - target).abs() < zone {
                *ny = target.max(wa.top);
            }
        }
        e if e == ABE_TOP => {
            let target = tb.rect.bottom + gap;
            if (*ny - target).abs() < zone {
                *ny = target.min(wa.bottom - h);
            }
        }
        e if e == ABE_LEFT => {
            let target = tb.rect.right + gap;
            if (*nx - target).abs() < zone {
                *nx = target.min(wa.right - w);
            }
        }
        e if e == ABE_RIGHT => {
            let target = tb.rect.left - gap - w;
            if (*nx - target).abs() < zone {
                *nx = target.max(wa.left);
            }
        }
        _ => {}
    }
}

fn clamp_into_work_area(hwnd: HWND) {
    let mut r = RECT::default();
    let monitor;
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err() {
            return;
        }
        monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    }
    if monitor.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }
    }
    let wa = info.rcWork;
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let nx = r.left.clamp(wa.left, (wa.right - w).max(wa.left));
    let ny = r.top.clamp(wa.top, (wa.bottom - h).max(wa.top));
    if nx != r.left || ny != r.top {
        log::warn!(
            "clamp_into_work_area moved bubble from ({}, {}) to ({nx}, {ny})",
            r.left,
            r.top
        );
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                nx,
                ny,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn align_with_peer(this_hwnd: HWND, ny: &mut i32, tolerance: i32) {
    let bubbles = lock_bubbles();
    for (id, _) in bubbles.iter() {
        if *id == this_hwnd.0 as isize {
            continue;
        }
        let peer_hwnd = HWND(*id as *mut c_void);
        let mut pr = RECT::default();
        unsafe {
            if GetWindowRect(peer_hwnd, &mut pr).is_err() {
                continue;
            }
        }
        if (*ny - pr.top).abs() <= tolerance {
            *ny = pr.top;
            return;
        }
    }
}

// ---------- Fullscreen detection ----------

fn check_fullscreen(bubble_hwnd: HWND) {
    let fg = unsafe { GetForegroundWindow() };
    let evaluation = evaluate_foreground_fullscreen(fg, bubble_hwnd);

    let follow = ONLY_OVER_CHATGPT.load(Ordering::Relaxed);
    let supported = follow && foreground_is_supported_or_own(bubble_hwnd, fg);
    let (visible, raise, fs_changed, focus_changed, user_hidden) = {
        let mut bubbles = lock_bubbles();
        let Some(b) = bubbles.get_mut(&(bubble_hwnd.0 as isize)) else {
            return;
        };
        let fs_changed = b.hidden_by_fullscreen != evaluation.is_fullscreen;
        let (hidden, misses) = next_focus_state(
            b.hidden_by_focus || b.hidden_by_fullscreen,
            b.focus_miss_count,
            !follow || supported,
        );
        let focus_changed = hidden != b.hidden_by_focus;
        let raise = supported && b.last_foreground != fg.0 as isize;
        b.last_foreground = fg.0 as isize;
        b.hidden_by_focus = hidden;
        b.focus_miss_count = misses;
        b.hidden_by_fullscreen = evaluation.is_fullscreen;
        (
            !hidden && !evaluation.is_fullscreen && !b.user_hidden,
            raise,
            fs_changed,
            focus_changed,
            b.user_hidden,
        )
    };

    // Apply both rules together so leaving fullscreen cannot reveal the
    // bubble over an unrelated app. Never call ShowWindow under the lock.
    let was_visible = unsafe { IsWindowVisible(bubble_hwnd).as_bool() };
    if visible != was_visible {
        unsafe {
            let cmd = if visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
            let _ = ShowWindow(bubble_hwnd, cmd);
        }
        if visible {
            render(bubble_hwnd);
        }
    }
    if visible && (raise || !was_visible) {
        unsafe {
            let _ = SetWindowPos(
                bubble_hwnd, HWND_TOPMOST, 0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    let action = if visible { "show" } else { "hide" };
    if fs_changed {
        log_fullscreen_decision(action, &evaluation, user_hidden);
    }
    if focus_changed {
        log::info!("focus-follow: {action} (foreground: {})", describe_foreground(fg));
    }
}

fn next_focus_state(hidden: bool, misses: u8, allowed: bool) -> (bool, u8) {
    if allowed {
        return (false, 0);
    }
    // Ignore a single transient focus steal, but never unhide on a miss.
    let misses = misses.saturating_add(1);
    (hidden || misses >= 2, misses)
}

// ---------- Fork (Rafael): focus-follow ("Só no Codex e Claude") ----------

/// Master switch, pushed from `app` (settings + Settings-menu toggle).
static ONLY_OVER_CHATGPT: AtomicBool = AtomicBool::new(true);

pub fn set_only_over_chatgpt(enabled: bool) {
    ONLY_OVER_CHATGPT.store(enabled, Ordering::Relaxed);
}

fn is_supported_desktop_executable(path: &str) -> bool {
    let mut parts = path.rsplit(['\\', '/']);
    let name = parts.next().unwrap_or_default();
    if name.eq_ignore_ascii_case("Codex.exe") || name.eq_ignore_ascii_case("Claude.exe") {
        return true;
    }
    // Codex and standalone ChatGPT can share a binary name on Windows.
    name.eq_ignore_ascii_case("ChatGPT.exe")
        && parts.next().is_some_and(|s| s.eq_ignore_ascii_case("app"))
        && parts.next().is_some_and(|s| s.to_ascii_lowercase().starts_with("openai.codex_"))
        && parts.next().is_some_and(|s| s.eq_ignore_ascii_case("WindowsApps"))
}

fn foreground_is_supported_or_own(bubble_hwnd: HWND, fg: HWND) -> bool {
    if fg == bubble_hwnd {
        return true;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    pid == unsafe { GetCurrentProcessId() }
        || (pid != 0 && foreground_image_path(pid).is_some_and(|p| is_supported_desktop_executable(&p)))
}

/// Short foreground description for focus-follow log lines, e.g.
/// `ChatGPT.exe`, `chrome.exe`, `own-ui` or `unknown(pid=1234)`.
fn describe_foreground(fg: HWND) -> String {
    if fg == HWND::default() {
        return String::from("none");
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid as *mut u32)) };
    if pid == 0 {
        return String::from("unknown(pid=0)");
    }
    if pid == unsafe { GetCurrentProcessId() } {
        return String::from("own-ui");
    }
    match foreground_image_path(pid) {
        Some(path) => path.rsplit(['\\', '/']).next().unwrap_or_default().to_owned(),
        None => format!("unidentified(pid={pid})"),
    }
}

fn foreground_image_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len: u32 = 512;
        let mut buf = vec![0u16; len as usize];
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Some(full)
    }
}

struct FullscreenEvaluation {
    is_fullscreen: bool,
    hwnd: HWND,
    class_name: String,
    bounds: Option<RECT>,
    bounds_source: &'static str,
    monitor: Option<RECT>,
    reason: &'static str,
}

fn evaluate_foreground_fullscreen(fg: HWND, bubble_hwnd: HWND) -> FullscreenEvaluation {
    let mut evaluation = FullscreenEvaluation {
        is_fullscreen: false,
        hwnd: fg,
        class_name: String::new(),
        bounds: None,
        bounds_source: "none",
        monitor: None,
        reason: "not evaluated",
    };

    if fg == HWND::default() {
        evaluation.reason = "no foreground window";
        return evaluation;
    }

    evaluation.class_name = window_class_name(fg);
    if fg == bubble_hwnd || is_ignored_fullscreen_class(&evaluation.class_name) {
        evaluation.reason = "ignored foreground class";
        return evaluation;
    }
    if unsafe { !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() } {
        evaluation.reason = "foreground invisible or minimized";
        return evaluation;
    }
    if is_dwm_cloaked(fg) {
        evaluation.reason = "foreground cloaked";
        return evaluation;
    }

    let Some((bounds, source)) = visible_window_bounds(fg) else {
        evaluation.reason = "foreground bounds unavailable";
        return evaluation;
    };
    evaluation.bounds = Some(bounds);
    evaluation.bounds_source = source;

    let monitor = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        evaluation.reason = "foreground monitor unavailable";
        return evaluation;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { !GetMonitorInfoW(monitor, &mut info).as_bool() } {
        evaluation.reason = "foreground monitor info unavailable";
        return evaluation;
    }
    evaluation.monitor = Some(info.rcMonitor);

    if !rect_covers_monitor(&bounds, &info.rcMonitor) {
        evaluation.reason = "visible bounds do not cover monitor";
        return evaluation;
    }

    if !window_style_allows_fullscreen(fg) {
        evaluation.reason = "standard framed window";
        return evaluation;
    }

    evaluation.is_fullscreen = true;
    evaluation.reason = "visible bounds cover monitor";
    evaluation
}

fn visible_window_bounds(hwnd: HWND) -> Option<(RECT, &'static str)> {
    let mut rect = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut _ as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if dwm_ok && !rect_is_empty(&rect) {
        return Some((rect, "dwm-extended-frame"));
    }

    unsafe {
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
    }
    if rect_is_empty(&rect) {
        None
    } else {
        Some((rect, "window-rect"))
    }
}

fn is_dwm_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn is_ignored_fullscreen_class(class_name: &str) -> bool {
    ["Progman", "WorkerW", "Shell_TrayWnd", CLASS_NAME]
        .iter()
        .any(|ignored| class_name.eq_ignore_ascii_case(ignored))
}

fn window_style_allows_fullscreen(hwnd: HWND) -> bool {
    unsafe {
        SetLastError(WIN32_ERROR(0));
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    if style == 0 && unsafe { GetLastError() } != WIN32_ERROR(0) {
        return false;
    }
    window_style_bits_allow_fullscreen(style as u32)
}

fn window_style_bits_allow_fullscreen(style: u32) -> bool {
    let has_child = style & WS_CHILD.0 != 0;
    let has_popup = style & WS_POPUP.0 != 0;
    let has_caption = style & WS_CAPTION.0 != 0;
    let has_resize_frame = style & WS_THICKFRAME.0 != 0;

    style & WS_MAXIMIZE.0 == 0 && !has_child && (has_popup || (!has_caption && !has_resize_frame))
}

fn rect_covers_monitor(rect: &RECT, bounds: &RECT) -> bool {
    rect.left <= bounds.left + FULLSCREEN_EDGE_TOLERANCE_PX
        && rect.top <= bounds.top + FULLSCREEN_EDGE_TOLERANCE_PX
        && rect.right >= bounds.right - FULLSCREEN_EDGE_TOLERANCE_PX
        && rect.bottom >= bounds.bottom - FULLSCREEN_EDGE_TOLERANCE_PX
}

fn rect_is_empty(rect: &RECT) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

fn log_fullscreen_decision(action: &str, evaluation: &FullscreenEvaluation, user_hidden: bool) {
    log::info!(
        "bubble fullscreen {action} fg=0x{:X} class={} reason={} bounds_source={} bounds={} monitor={} user_hidden={}",
        evaluation.hwnd.0 as usize,
        if evaluation.class_name.is_empty() {
            "<unknown>"
        } else {
            evaluation.class_name.as_str()
        },
        evaluation.reason,
        evaluation.bounds_source,
        format_rect(evaluation.bounds.as_ref()),
        format_rect(evaluation.monitor.as_ref()),
        user_hidden
    );
}

fn format_rect(rect: Option<&RECT>) -> String {
    match rect {
        Some(r) => format!(
            "({},{} {}x{})",
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top
        ),
        None => String::from("<none>"),
    }
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;

    #[test]
    fn focus_follow_recognizes_codex_and_claude_desktop() {
        for executable in ["CODEX.EXE", "claude.exe"] {
            assert!(is_supported_desktop_executable(executable));
        }
        for executable in ["ChatGPT.exe", "chrome.exe", "explorer.exe", "MyClaude.exe"] {
            assert!(!is_supported_desktop_executable(executable));
        }
    }

    #[test]
    fn codex_store_package_is_distinct_from_standalone_chatgpt() {
        assert!(is_supported_desktop_executable(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1209.5187.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
        ));
        assert!(!is_supported_desktop_executable(
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT_1\app\ChatGPT.exe"
        ));
        assert!(!is_supported_desktop_executable(
            r"C:\Other\OpenAI.Codex_1\app\ChatGPT.exe"
        ));
    }

    #[test]
    fn transient_focus_loss_does_not_flash_or_reveal_the_bubble() {
        assert_eq!(next_focus_state(false, 0, false), (false, 1));
        assert_eq!(next_focus_state(false, 1, true), (false, 0));
        assert_eq!(next_focus_state(false, 1, false), (true, 2));
        assert_eq!(next_focus_state(true, 0, false), (true, 1));
        assert_eq!(next_focus_state(true, 2, true), (false, 0));
    }

    #[test]
    fn style_bits_allow_popup_or_borderless_windows_only() {
        assert!(!window_style_bits_allow_fullscreen(WS_MAXIMIZE.0 | WS_POPUP.0));
        assert!(window_style_bits_allow_fullscreen(WS_POPUP.0));
        assert!(window_style_bits_allow_fullscreen(0));
        assert!(!window_style_bits_allow_fullscreen(
            WS_CAPTION.0 | WS_THICKFRAME.0
        ));
        assert!(!window_style_bits_allow_fullscreen(WS_CHILD.0 | WS_POPUP.0));
    }

    #[test]
    fn rect_cover_check_allows_small_edge_differences() {
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let almost_exact = RECT {
            left: 1,
            top: 2,
            right: 1919,
            bottom: 1078,
        };
        let inset = RECT {
            left: 8,
            top: 0,
            right: 1920,
            bottom: 1080,
        };

        assert!(rect_covers_monitor(&almost_exact, &monitor));
        assert!(!rect_covers_monitor(&inset, &monitor));
    }
}

// ---------- Painting ----------

// Sized for the widest English countdown text the bubble renders.
const COUNTDOWN_TEMPLATE: &str = "999d";

/// Geometry for the fork's vertical minimalist card, in DPI-scaled pixels.
///
/// The outline is a vertical pill (`corner_radius = canvas_w / 2`). Top holds
/// the 5h progress ring with the "RESTA" label + big remaining-% glyph.
/// Below: primary caption line, weekly usage bar, weekly caption line.
struct BubbleLayout {
    canvas_w: i32,
    canvas_h: i32,
    corner_radius: i32,
    shadow_margin: i32,
    ring_cx: f32,
    ring_cy: f32,
    ring_radius: f32,
    ring_stroke_w: f32,
    secondary_ring_radius: f32,
    secondary_ring_stroke_w: f32,
    provider_rect: RECT,
    resta_label_rect: RECT,
    pct_rect: RECT,
    reset_title_rect: RECT,
    countdown_rect: RECT,
    secondary_title_rect: RECT,
    secondary_value_rect: RECT,
    today_title_rect: RECT,
    today_value_rect: RECT,
    cycle_value_rect: RECT,
    credits_title_rect: RECT,
    credits_value_rect: RECT,
    toggle_rect: RECT,
    toggle_font_px: i32,
    big_font_px: i32,
    small_font_px: i32,
    main_font_px: i32,
}

#[cfg(test)]
fn compute_bubble_layout(
    size_logical: i32,
    dpi: u32,
    mem_dc: HDC,
    dual: bool,
    model: ProviderId,
    compact: bool,
) -> BubbleLayout {
    layout_with_sections(
        size_logical,
        dpi,
        mem_dc,
        dual,
        model,
        compact,
        VISIBLE_SECTIONS.load(Ordering::Relaxed),
    )
}
fn layout_with_sections(
    size_logical: i32,
    dpi: u32,
    mem_dc: HDC,
    dual: bool,
    model: ProviderId,
    compact: bool,
    mask: u8,
) -> BubbleLayout {
    // Content box (the visible card). The canvas adds a shadow margin all
    // around so the soft drop shadow never clips at the window edge.
    let width_px = scale_to_dpi(size_logical, dpi);
    let height_px = scale_to_dpi(
        content_height(size_logical, dual, model, compact, mask),
        dpi,
    );
    let margin_px = scale_to_dpi(SHADOW_MARGIN_LOGICAL, dpi);
    let canvas_w = width_px + 2 * margin_px;
    let canvas_h = height_px + 2 * margin_px;
    let header_px = scale_to_dpi(header_height(size_logical), dpi);
    let (ox, oy) = (margin_px, margin_px + header_px);
    let pad = (width_px * 6 / 100).max(1);
    let ring_d = width_px - 2 * pad;

    let ring_stroke_w = (ring_d as f32 * 0.033).max(1.5);
    let ring_cx = (ox + width_px / 2) as f32;
    let ring_cy = (oy + pad + ring_d / 2) as f32;
    // Ring centerline: midway between outer and inner edge, then keep stroke
    // inside the padding. ring_radius is the centerline radius.
    let ring_outer = (ring_d as f32) / 2.0 - ring_stroke_w / 2.0 - 1.0;
    let ring_radius = (ring_outer - ring_stroke_w / 2.0).max(1.0);
    // Inner ring renders the secondary quota, proportional to the ring.
    let secondary_ring_stroke_w = (ring_stroke_w * 0.75).max(1.0);
    let time_gap = (ring_d as f32 * 0.048).max(2.0);
    let secondary_ring_radius = (ring_radius - ring_stroke_w - time_gap).max(secondary_ring_stroke_w);

    let big_font_px = (ring_d * 24 / 100).max(4);
    let small_font_px = ((big_font_px * 40) / 100).max(3);
    let main_font_px = small_font_px;

    // Ring texts, vertically centered inside the ring.
    let label_h = small_font_px + scale_to_dpi(2, dpi);
    let pct_h = big_font_px + scale_to_dpi(2, dpi);
    let label_pct_gap = (big_font_px * 12 / 100).max(1);
    let ring_text_h = label_h + label_pct_gap + pct_h;
    let ring_text_top = oy + pad + (ring_d - ring_text_h) / 2;
    let resta_label_rect = RECT {
        left: ox + pad,
        top: ring_text_top,
        right: ox + width_px - pad,
        bottom: ring_text_top + label_h,
    };
    let pct_rect = RECT {
        left: ox + pad,
        top: ring_text_top + label_h + label_pct_gap,
        right: ox + width_px - pad,
        bottom: ring_text_top + ring_text_h,
    };

    // Optional title/value pairs below the ring use shrink-to-fit fonts.
    let title_h = small_font_px + scale_to_dpi(2, dpi);
    let value_h = main_font_px + scale_to_dpi(5, dpi);
    let ring_gap = (ring_d * 8 / 100).max(2);
    let pair_gap = scale_to_dpi(4, dpi);
    let line_gap = scale_to_dpi(2, dpi);
    let row = RECT {
        left: ox + pad,
        right: ox + width_px - pad,
        ..RECT::default()
    };
    let mut reset_title_rect = row;
    let mut countdown_rect = row;
    let mut today_title_rect = row;
    let mut today_value_rect = row;
    let mut cycle_value_rect = RECT::default();
    let mut secondary_title_rect = row;
    let mut secondary_value_rect = row;
    let mut credits_title_rect = row;
    let mut credits_value_rect = row;
    let mut packed_y = oy + pad + ring_d + ring_gap;
    for (visible, title, value, cycle) in [
        (mask & 1 != 0, &mut reset_title_rect, &mut countdown_rect, false),
        (
            dual && mask & 2 != 0,
            &mut secondary_title_rect,
            &mut secondary_value_rect,
            false,
        ),
        (
            model == ProviderId::ChatGpt && mask & 16 != 0,
            &mut credits_title_rect,
            &mut credits_value_rect,
            false,
        ),
        (
            ProviderId::LIVE_USAGE.contains(&model) && mask & 4 != 0,
            &mut today_title_rect,
            &mut today_value_rect,
            mask & CYCLE_ROW != 0,
        ),
    ] {
        if visible {
            title.top = packed_y;
            title.bottom = packed_y + title_h;
            value.top = title.bottom + line_gap;
            value.bottom = value.top + value_h;
            packed_y = value.bottom + pair_gap;
            if cycle && !compact {
                cycle_value_rect = RECT {
                    top: value.bottom + line_gap,
                    bottom: value.bottom + line_gap + value_h,
                    ..row
                };
                packed_y = cycle_value_rect.bottom + pair_gap;
            }
        } else {
            *title = RECT::default();
            *value = RECT::default();
        }
    }
    let toggle_top = if compact {
        oy + pad + ring_d + ring_gap
    } else {
        packed_y
    };
    let toggle_rect = RECT {
        left: ox + pad,
        top: toggle_top,
        right: ox + width_px - pad,
        bottom: toggle_top + scale_to_dpi(22, dpi),
    };
    let _ = mem_dc;

    BubbleLayout {
        canvas_w,
        canvas_h,
        corner_radius: (width_px * 10 / 100).max(1),
        shadow_margin: margin_px,
        ring_cx,
        ring_cy,
        ring_radius,
        ring_stroke_w,
        secondary_ring_radius,
        secondary_ring_stroke_w,
        provider_rect: RECT {
            left: margin_px,
            top: margin_px + scale_to_dpi(if size_logical < 90 { 23 } else { 2 }, dpi),
            right: canvas_w - margin_px,
            bottom: margin_px + header_px,
        },
        resta_label_rect,
        pct_rect,
        reset_title_rect,
        countdown_rect,
        secondary_title_rect,
        secondary_value_rect,
        today_title_rect,
        today_value_rect,
        cycle_value_rect,
        credits_title_rect,
        credits_value_rect,
        toggle_rect,
        toggle_font_px: scale_to_dpi(10, dpi),
        big_font_px,
        small_font_px,
        main_font_px,
    }
}

/// Fill an axis-aligned rounded rect (correct for any radius, unlike the old
/// two-circle stadium shortcut which only fits full pills).
fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    let mut paint = Paint::default();
    paint.set_color(rgb_to_skia(color));
    paint.anti_alias = true;
    fill_rounded_surface(pixmap, x, y, w, h, r, &paint);
}

fn fill_rounded_surface(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, paint: &Paint<'_>) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = r.max(0.0).min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.push_circle(x + r, y + r, r);
    pb.push_circle(x + w - r, y + r, r);
    pb.push_circle(x + r, y + h - r, r);
    pb.push_circle(x + w - r, y + h - r, r);
    if let Some(p) = pb.finish() {
        pixmap.fill_path(&p, paint, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(rect) = Rect::from_xywh(x, y + r, w, (h - 2.0 * r).max(0.0)) {
        pixmap.fill_rect(rect, paint, Transform::identity(), None);
    }
    if let Some(rect) = Rect::from_xywh(x + r, y, (w - 2.0 * r).max(0.0), h) {
        pixmap.fill_rect(rect, paint, Transform::identity(), None);
    }
}

// Shared surface for all three widget formats.
fn paint_widget_shell(pixmap: &mut Pixmap, width: i32, height: i32, margin: i32, radius: i32) {
    paint_drop_shadow(pixmap, width, height, margin, radius);
    let x = margin as f32;
    let w = (width - 2 * margin) as f32;
    let h = (height - 2 * margin) as f32;
    let radius = radius as f32;
    let mut paint = Paint::default();
    paint.anti_alias = true;
    for (inset, start, end) in [
        (0., "#344861", "#383956"),
        (1., "#19253D", "#171D32"),
    ] {
        let start = rgb_to_skia(Color::from_hex(start));
        let end = rgb_to_skia(Color::from_hex(end));
        paint.set_color(end);
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(x, x),
            Point::from_xy(x + w, x + h),
            vec![GradientStop::new(0., start), GradientStop::new(1., end)],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = shader;
        }
        fill_rounded_surface(
            pixmap, x + inset, x + inset, w - 2. * inset, h - 2. * inset,
            (radius - inset).max(0.), &paint,
        );
    }
}

/// The card has a narrow caption; keep the full metric name for the detail view.
pub(crate) const DAILY_TITLE: &str = "Tokens de hoje sem leitura de cache";

pub(crate) const WEIGHTED_TITLE: &str = "Hoje · ponderado estimado";
pub(crate) const GROSS_TITLE: &str = "Hoje · bruto com cache";
pub(crate) const USD_TITLE: &str = "Hoje · custo estimado de API (US$)";

fn daily_metric<'a>(title: &'a str, text: &'a str) -> (&'a str, &'a str) {
    let caption = match title {
        DAILY_TITLE => "Hoje · sem leitura",
        WEIGHTED_TITLE => "Hoje · ponderado",
        GROSS_TITLE => "Hoje · bruto",
        USD_TITLE => "Hoje · API",
        other => other.trim_end_matches(':'),
    };
    let value = match text.lines().next().map(str::trim) {
        None | Some("" | "-" | "—") => "Indisponível",
        Some(value) => value,
    };
    let value = if title == WEIGHTED_TITLE { value.strip_suffix(" equiv.").unwrap_or(value) } else if title == DAILY_TITLE || title == GROSS_TITLE {
        value.strip_suffix(" tokens").or_else(|| value.strip_suffix(" token")).unwrap_or(value)
    } else { value };
    (caption, value)
}

/// Soft drop shadow painted directly into the (premultiplied) pixmap BEFORE
/// the card background. Signed-distance falloff over the shadow margin:
/// alpha peaks at the card edge and fades quadratically outward.
fn paint_drop_shadow(
    pixmap: &mut Pixmap,
    canvas_w: i32,
    canvas_h: i32,
    margin: i32,
    corner_r: i32,
) {
    if margin <= 0 || canvas_w <= 0 || canvas_h <= 0 {
        return;
    }
    let x0 = margin as f32;
    let y0 = margin as f32;
    let x1 = (canvas_w - margin) as f32;
    let y1 = (canvas_h - margin) as f32;
    let cx = (x0 + x1) / 2.0;
    let cy = (y0 + y1) / 2.0;
    let hw = (x1 - x0) / 2.0;
    let hh = (y1 - y0) / 2.0;
    let r = corner_r as f32;
    let m = margin as f32;
    let data = pixmap.data_mut();
    for py in 0..canvas_h {
        let fy = py as f32 + 0.5;
        for px in 0..canvas_w {
            let fx = px as f32 + 0.5;
            let qx = (fx - cx).abs() - (hw - r);
            let qy = (fy - cy).abs() - (hh - r);
            let ax = qx.max(0.0);
            let ay = qy.max(0.0);
            let d = (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r;
            if d > 0.0 && d < m {
                let t = 1.0 - d / m;
                let a = (SHADOW_PEAK_ALPHA * t * t) as u8;
                let idx = ((py * canvas_w + px) * 4) as usize;
                if a > data[idx + 3] {
                    data[idx + 3] = a;
                }
            }
        }
    }
}

fn secondary_balance(i: &PaintInputs) -> Option<f64> {
    i.weekly_pct.filter(|_| card_sections(&i.today_text) & 2 != 0)
}

fn sweep(used: f64) -> f32 {
    ((100.0 - used).clamp(0., 100.) / 100.) as f32
}

/// Both tracks start at noon and represent remaining quota, never elapsed time.
fn paint_ring(pixmap: &mut Pixmap, l: &BubbleLayout, i: &PaintInputs) {
    let mut draw = |r: f32, width: f32, used: Option<f64>| {
        let mut paint = Paint::default();
        paint.set_color(rgb_to_skia(Color::from_hex("#2A3853")));
        let mut stroke = Stroke { width, ..Default::default() };
        let mut pb = PathBuilder::new();
        pb.push_circle(l.ring_cx, l.ring_cy, r);
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if let Some(pct) = used.filter(|p| sweep(*p) > 0.) {
            paint.set_color(rgb_to_skia(visual::saldo(pct)));
            if sweep(pct) < 0.96 {
                stroke.line_cap = LineCap::Round;
            }
            if let Some(path) = build_arc(l.ring_cx, l.ring_cy, r, sweep(pct)) {
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
    };
    if let Some(secondary) = secondary_balance(i) {
        draw(l.ring_radius, l.ring_stroke_w, i.session_pct);
        draw(l.secondary_ring_radius, l.secondary_ring_stroke_w, Some(secondary));
    } else {
        draw(l.ring_radius - l.ring_stroke_w * 0.2, l.ring_stroke_w * 1.4, i.session_pct);
    }
}

/// Fill a horizontal pill at `(x, y, w, h)` with circular end caps of radius
/// `cap`. Used for both track and fill segments in the tail bars.
fn paint_pill(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, cap: f32, color: Color) {
    let mut paint = Paint::default();
    paint.set_color(rgb_to_skia(color));
    paint.anti_alias = true;
    let mut pb = PathBuilder::new();
    pb.push_circle(x + cap, y + h * 0.5, cap);
    pb.push_circle(x + w - cap, y + h * 0.5, cap);
    if let Some(p) = pb.finish() {
        pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(rect) = Rect::from_xywh(x + cap, y, (w - 2.0 * cap).max(0.0), h) {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn rgb_to_skia(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, 0xFF)
}

/// Build a clockwise arc path starting at 12 o'clock, sweeping `sweep_fraction`
/// of a full turn. Sampled — tiny-skia 0.11 lacks a direct arc primitive.
fn build_arc(cx: f32, cy: f32, radius: f32, sweep_fraction: f32) -> Option<tiny_skia::Path> {
    let segments = ((sweep_fraction * 64.0).ceil() as usize).max(1);
    let mut pb = PathBuilder::new();
    let start_angle: f32 = -std::f32::consts::FRAC_PI_2;
    let total = sweep_fraction * std::f32::consts::TAU;
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let a = start_angle + t * total;
        let x = cx + a.cos() * radius;
        let y = cy + a.sin() * radius;
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.finish()
}

/// Copy a premultiplied-RGBA `Pixmap` into the 32bpp BI_RGB DIB the bubble
/// uses for `UpdateLayeredWindow`. The DIB stores BGRA bytes (little-endian
/// `0xAARRGGBB` when read as u32); tiny-skia's premultiplied alpha is exactly
/// the format `AC_SRC_ALPHA` expects.
fn copy_pixmap_to_dib(pixmap: &Pixmap, dst: &mut [u32]) {
    let src = pixmap.data();
    let pixel_count = (pixmap.width() * pixmap.height()) as usize;
    for i in 0..pixel_count {
        let r = src[i * 4];
        let g = src[i * 4 + 1];
        let b = src[i * 4 + 2];
        let a = src[i * 4 + 3];
        dst[i] = ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
    }
}

/// Re-stamp the alpha byte of every DIB pixel from the source `Pixmap`. Used
/// after GDI text rendering, which writes RGB but leaves the BI_RGB DIB's
/// "reserved" alpha byte at zero — making glyph pixels appear transparent
/// when `UpdateLayeredWindow` composites with `AC_SRC_ALPHA`.
fn restore_alpha_from_pixmap(pixmap: &Pixmap, dst: &mut [u32]) {
    let src = pixmap.data();
    let pixel_count = (pixmap.width() * pixmap.height()) as usize;
    for i in 0..pixel_count {
        let a = src[i * 4 + 3] as u32;
        dst[i] = (dst[i] & 0x00FF_FFFF) | (a << 24);
    }
}

fn widget_face() -> &'static str {
    static FACE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FACE.get_or_init(|| {
        if std::env::var_os("WINDIR").is_some_and(|dir|
            std::path::PathBuf::from(dir).join("Fonts/SegUIVar.ttf").is_file()) {
            "Segoe UI Variable Text"
        } else {
            "Segoe UI"
        }
    })
}

fn measure_text_w(hdc: HDC, text: &str, font_height_px: i32, weight: i32) -> i32 {
    use windows::Win32::Foundation::SIZE;
    let font_name = wide_str(widget_face());
    let mut w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let font = create_font(font_height_px, &font_name, weight);
        let old = SelectObject(hdc, font);
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &mut w, &mut size);
        SelectObject(hdc, old);
        let _ = DeleteObject(font);
        size.cx
    }
}

#[derive(Clone)]
struct PaintInputs {
    model: ProviderId,
    session_pct: Option<f64>,
    session_text: String,
    session_resets_at: Option<SystemTime>,
    weekly_pct: Option<f64>,
    weekly_text: String,
    weekly_resets_at: Option<SystemTime>,
    today_text: String,
    today_title: String,
    credits_title: String,
    credits_text: String,
    quota_label: String,
    secondary_label: String,
    quota_duration_secs: Option<u64>,
    is_dark: bool,
    compact: bool,
    pulse_phase: u32,
}

impl PaintInputs {
    fn waiting(model: ProviderId, compact: bool) -> Self {
        Self {
            model,
            compact,
            is_dark: true,
            pulse_phase: 0,
            session_pct: None,
            weekly_pct: None,
            session_resets_at: None,
            weekly_resets_at: None,
            quota_duration_secs: None,
            session_text: "…".into(),
            weekly_text: String::new(),
            today_text: String::new(),
            today_title: String::new(),
            credits_title: String::new(),
            credits_text: String::new(),
            quota_label: "Cota".into(),
            secondary_label: String::new(),
        }
    }
}

struct Frame {
    view: u8,
    width: i32,
    dpi: u32,
    w: i32,
    h: i32,
    rings: Vec<BubbleLayout>,
}
impl Frame {
    fn new(view: u8, width: i32, dpi: u32, items: &[PaintInputs]) -> Self {
        if view != 0 {
            let (w, h) = views::size(view, width, dpi, items);
            return Self {
                view,
                width,
                dpi,
                w,
                h,
                rings: Vec::new(),
            };
        }
        let mut rings: Vec<_> = items
            .iter()
            .map(|i| {
                layout_with_sections(
                    width,
                    dpi,
                    HDC::default(),
                    i.weekly_pct.is_some(),
                    i.model,
                    i.compact,
                    if i.credits_title.is_empty() || i.credits_text == "Nenhum disponível" {
                        card_sections(&i.today_text) & !16
                    } else {
                        card_sections(&i.today_text)
                    },
                )
            })
            .collect();
        // Keep the heading centered over its ring, independent of the format button.
        if width >= 90 {
            let inset = format_button_rect(dpi).right + scale_to_dpi(2, dpi) - rings[0].shadow_margin;
            for r in &mut rings {
                r.provider_rect.left += inset;
                r.provider_rect.right -= inset;
            }
        }
        let column = scale_to_dpi(width, dpi);
        let w = column * items.len() as i32 + 2 * rings[0].shadow_margin;

        if rings.len() == 2 {
            // Keep both daily totals on the same baseline, even with different quotas.
            let daily_top = rings.iter().map(|r| r.today_title_rect.top).max().unwrap();
            for r in &mut rings {
                let shift = daily_top - r.today_title_rect.top;
                if shift > 0 && r.today_title_rect.top > 0 && !items[0].compact {
                    for cell in [&mut r.today_title_rect, &mut r.today_value_rect,
                        &mut r.cycle_value_rect, &mut r.toggle_rect] {
                        if cell.bottom > cell.top { cell.top += shift; cell.bottom += shift; }
                    }
                    r.canvas_h += shift;
                }
            }
            // One shared disclosure button under the taller column.
            let toggle = rings
                .iter()
                .max_by_key(|r| r.toggle_rect.top)
                .unwrap()
                .toggle_rect;
            rings[0].toggle_rect = RECT {
                right: w - toggle.left,
                ..toggle
            };
            rings[1].toggle_rect = RECT::default();
            let right = &mut rings[1];
            right.ring_cx += column as f32;
            for rect in [
                &mut right.provider_rect,
                &mut right.resta_label_rect,
                &mut right.pct_rect,
                &mut right.reset_title_rect,
                &mut right.countdown_rect,
                &mut right.secondary_title_rect,
                &mut right.secondary_value_rect,
                &mut right.today_title_rect,
                &mut right.today_value_rect,
                &mut right.cycle_value_rect,
                &mut right.credits_title_rect,
                &mut right.credits_value_rect,
            ] {
                if rect.right > rect.left {
                    rect.left += column;
                    rect.right += column;
                }
            }
        }
        let h = rings.iter().map(|r| r.canvas_h).max().unwrap();
        Self {
            view,
            width,
            dpi,
            w,
            h,
            rings,
        }
    }
    fn background(&self, items: &[PaintInputs]) -> Option<Pixmap> {
        if self.view != 0 {
            return views::background(self.view, self.width, self.dpi, items);
        }
        let mut canvas = Pixmap::new(self.w as u32, self.h as u32)?;
        let l = &self.rings[0];
        let m = l.shadow_margin;
        paint_widget_shell(&mut canvas, self.w, self.h, m, l.corner_radius);
        if items.len() == 2 {
            let top = m + scale_to_dpi(10, self.dpi);
            fill_rounded_rect(
                &mut canvas,
                (self.w / 2) as f32,
                top as f32,
                scale_to_dpi(1, self.dpi).max(1) as f32,
                (l.toggle_rect.top - top).max(1) as f32,
                0.5,
                Color::from_hex("#252F48"),
            );
        }
        for (l, item) in self.rings.iter().zip(items) {
            paint_ring(&mut canvas, l, item);
        }
        Some(canvas)
    }
    fn text(&self, dc: HDC, items: &[PaintInputs], hover: bool) {
        if self.view != 0 {
            views::text(dc, self.view, self.width, self.dpi, items);
        } else {
            for (l, item) in self.rings.iter().zip(items) {
                paint_bubble_text(dc, l, item);
            }
        }
        let r = format_button_rect(self.dpi);
        unsafe {
            let saved = SaveDC(dc);
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(NULL_PEN));
            if hover {
                SetDCBrushColor(dc, COLORREF(Color::from_hex("#324565").into_colorref()));
                let radius = scale_to_dpi(6, self.dpi);
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
            }
            let font = create_font(scale_to_dpi(14, self.dpi), &wide_str("Segoe UI Symbol"), 600);
            SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(Color::from_hex(if hover { "#63E8DA" } else { "#98ABC7" }).into_colorref()));
            draw_text_in_rect(dc, &r, "↻", DT_CENTER);
            let _ = RestoreDC(dc, saved);
            let _ = DeleteObject(font);
        }
    }
}

fn render(hwnd: HWND) {
    render_with_anchor(hwnd, false);
}

fn render_with_anchor(hwnd: HWND, keep_origin: bool) {
    let (size_logical, dpi, view, items, hover) = {
        let windows = lock_bubbles();
        let Some(b) = windows.get(&(hwnd.0 as isize)) else {
            return;
        };
        let mut items = b.items.clone();
        for i in &mut items {
            i.pulse_phase = b.pulse_phase;
            if let Some(t) = b.transitions.iter().find(|t| t.provider == i.model) {
                let dt = t.started.elapsed();
                i.session_pct = blend_balance(t.primary, i.session_pct, dt);
                i.weekly_pct = blend_balance(t.secondary, i.weekly_pct, dt);
            }
        }
        (b.size_logical, b.dpi, b.view, items, b.format_hover)
    };
    let frame = Frame::new(view, size_logical, dpi, &items);
    unsafe {
        let screen_dc = GetDC(hwnd);
        if screen_dc.is_invalid() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            ReleaseDC(hwnd, screen_dc);
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: frame.w,
                biHeight: -frame.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(hwnd, screen_dc);
            return;
        }
        let old_bmp = SelectObject(mem_dc, dib);

        let pixel_count = (frame.w * frame.h) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count);

        // Paint shape via tiny-skia (AA), then copy into the DIB. GDI text
        // overlays on top of the resulting bitmap.
        let pixmap_opt = frame.background(&items);
        if let Some(ref pixmap) = pixmap_opt {
            copy_pixmap_to_dib(pixmap, pixels);
        } else {
            pixels.fill(0);
        }
        frame.text(mem_dc, &items, hover);
        let _ = GdiFlush();
        // GDI text writes RGB into the 32bpp BI_RGB DIB but does not preserve
        // the alpha byte (per the BITMAPINFOHEADER contract: byte 3 is
        // "reserved/0" for BI_RGB). UpdateLayeredWindow with AC_SRC_ALPHA then
        // reads those zeroed alpha bytes and paints the glyph pixels as fully
        // transparent — desktop bleeds through. Fix: re-stamp the alpha
        // channel from the tiny-skia Pixmap we still have in scope. This
        // preserves the AA alpha on the stadium's curved perimeter and forces
        // glyph pixels back to the opacity tiny-skia computed for that
        // location (255 in the interior, 0 outside).
        if let Some(ref pixmap) = pixmap_opt {
            restore_alpha_from_pixmap(pixmap, pixels);
        }

        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wr);
        let pt_dst = POINT {
            x: wr.left,
            y: wr.top,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let sz = SIZE {
            cx: frame.w,
            cy: frame.h,
        };
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1, // AC_SRC_ALPHA
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst),
            Some(&sz),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let resized = wr.right - wr.left != frame.w || wr.bottom - wr.top != frame.h;
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(hwnd, screen_dc);
        if resized && !keep_origin {
            clamp_into_work_area(hwnd);
        }
    }
}

/// Triangle wave in [0, 1] with period 24 ticks. 0 at phase=0,12; 1 at phase=6,18.
fn pulse_triangle(phase: u32) -> f64 {
    let p = (phase % 24) as i32;
    let dist = (p - 12).abs(); // 0..12
    1.0 - (dist as f64 / 12.0)
}

/// Linearly brighten `c` toward white by `t` in [0, 1].
fn brighten(c: Color, t: f64) -> Color {
    // Map t to a smaller brightness delta — the pulse should be a subtle nudge.
    let t = t.clamp(0.0, 1.0) * 0.30;
    Color::new(
        ((c.r as f64) + (255.0 - c.r as f64) * t).round() as u8,
        ((c.g as f64) + (255.0 - c.g as f64) * t).round() as u8,
        ((c.b as f64) + (255.0 - c.b as f64) * t).round() as u8,
    )
}

/// Title line: small semibold muted, centered. Skips empty text.
#[allow(clippy::too_many_arguments)]
fn draw_title_line(
    hdc: HDC,
    _font_name: &[u16],
    font: HFONT,
    color: Color,
    rect: &RECT,
    text: &str,
) {
    if text.is_empty() || rect.bottom <= rect.top || rect.right <= rect.left {
        return;
    }
    unsafe {
        let previous = SelectObject(hdc, font);
        SetTextColor(hdc, COLORREF(color.into_colorref()));
        draw_tail_text_in_rect(hdc, rect, text, DT_CENTER | DT_NOPREFIX);
        SelectObject(hdc, previous);
    }
}

/// Value line: semibold full-contrast, base size with shrink-to-fit so long
/// texts never clip at small bubble sizes.
fn value_font_size(hdc: HDC, text: &str, mut px: i32, available: i32) -> i32 {
    while px > 4 && measure_text_w(hdc, text, px, FW_SEMIBOLD.0 as i32) > available.saturating_sub(2) {
        px -= 1;
    }
    px
}

fn draw_value_line(
    hdc: HDC,
    font_name: &[u16],
    base_px: i32,
    color: COLORREF,
    rect: &RECT,
    text: &str,
) {
    if text.is_empty() || rect.bottom <= rect.top || rect.right <= rect.left {
        return;
    }
    let avail = (rect.right - rect.left).max(0);
    let px = value_font_size(hdc, text, base_px, avail);
    let font = create_font(px, font_name, FW_SEMIBOLD.0 as i32);
    unsafe {
        let previous = SelectObject(hdc, font);
        SetTextColor(hdc, color);
        draw_text_in_rect(hdc, rect, text, DT_CENTER);
        SelectObject(hdc, previous);
        let _ = DeleteObject(font);
    }
}
fn paint_bubble_text(hdc: HDC, layout: &BubbleLayout, inputs: &PaintInputs) {
    let text_color = if inputs.is_dark {
        Color::from_hex("#F5F7FF")
    } else {
        Color::from_hex("#1F1F1F")
    };
    let muted_color = if inputs.is_dark {
        Color::from_hex("#ABBBD6")
    } else {
        Color::from_hex("#5E5E5E")
    };

    let font_name = wide_str(widget_face());
    unsafe {
        let small_font = create_font(layout.small_font_px, &font_name, FW_NORMAL.0 as i32);
        SetBkMode(hdc, TRANSPARENT);

        let prev_font = SelectObject(hdc, small_font);

        let provider = match inputs.model {
            ProviderId::ChatGpt => {
                if crate::external_usage::is_external(ProviderId::ChatGpt) {
                    "CODEX · API"
                } else {
                    "CODEX"
                }
            }
            ProviderId::Claude => {
                if crate::external_usage::is_external(ProviderId::Claude) {
                    "CLAUDE · API"
                } else {
                    "CLAUDE"
                }
            }
            ProviderId::OpenCodeGo => "OPENCODE",
        };
        let original_spacing = SetTextCharacterExtra(hdc, (layout.small_font_px / 10).min(1));
        draw_value_line(
            hdc, &font_name, layout.small_font_px + 1,
            COLORREF(text_color.into_colorref()), &layout.provider_rect, provider,
        );
        SetTextCharacterExtra(hdc, original_spacing);
        let color = inputs.session_pct.map(visual::saldo).unwrap_or(muted_color);
        let pct = inputs.session_pct.map(visual::pct).unwrap_or_else(|| "—".into());
        let secondary = secondary_balance(inputs);
        let shift = if secondary.is_some() { layout.small_font_px * 2 / 3 } else { 0 };
        let mut label = layout.resta_label_rect;
        let mut value = layout.pct_rect;
        label.top -= shift;
        label.bottom -= shift;
        value.top -= shift;
        value.bottom -= shift;
        let caption = if inputs.session_pct.is_some() {
            format!("Saldo {}", inputs.quota_label)
        } else {
            inputs.quota_label.clone()
        };
        draw_title_line(hdc, &font_name, small_font, muted_color, &label, &caption);
        draw_value_line(hdc, &font_name, layout.big_font_px, COLORREF(color.into_colorref()), &value, &pct);
        if let Some(used) = secondary {
            let h = layout.small_font_px + 3;
            let width = (layout.secondary_ring_radius * 0.67) as i32;
            let row = RECT {
                top: value.bottom, bottom: value.bottom + h,
                left: layout.ring_cx as i32 - width, right: layout.ring_cx as i32 + width,
            };
            let text = format!("{} · {}", inputs.secondary_label, visual::pct(used));
            draw_value_line(hdc, &font_name, layout.small_font_px + 1,
                COLORREF(visual::saldo(used).into_colorref()), &row, &text);
        }

        if !inputs.compact {
            // Reset title + precise value.
            draw_title_line(
                hdc,
                &font_name,
                small_font,
                muted_color,
                &layout.reset_title_rect,
                &if inputs.session_pct.is_none() { "Estado da cota".into() }
                else if secondary.is_some() { format!("{} · Renova em", inputs.quota_label) }
                else { "Renova em".into() },
            );
            draw_value_line(
                hdc,
                &font_name,
                layout.main_font_px + 3,
                COLORREF(Color::from_hex("#DDE6F5").into_colorref()),
                &layout.countdown_rect,
                &visual::brief(&inputs.session_text),
            );
            let (caption, today) = daily_metric(&inputs.today_title, &inputs.today_text);
            let cycle = inputs.today_text.lines().nth(1).unwrap_or_default();
            let area = &layout.today_title_rect;
            let short_caption = match inputs.today_title.as_str() {
                DAILY_TITLE => "Sem leitura",
                GROSS_TITLE => "Bruto",
                WEIGHTED_TITLE => "Ponderado",
                USD_TITLE => "API",
                _ => caption,
            };
            let caption = if measure_text_w(hdc, caption, layout.small_font_px, FW_SEMIBOLD.0 as i32)
                > area.right - area.left - 1
            {
                short_caption
            } else {
                caption
            };
            draw_title_line(hdc, &font_name, small_font, muted_color, area, caption);
            draw_value_line(
                hdc,
                &font_name,
                layout.main_font_px + 3,
                COLORREF(text_color.into_colorref()),
                &layout.today_value_rect,
                today,
            );
            draw_value_line(
                hdc,
                &font_name,
                layout.main_font_px + 1,
                COLORREF(text_color.into_colorref()),
                &layout.cycle_value_rect,
                cycle,
            );
            if secondary.is_some() {
                draw_title_line(
                    hdc,
                    &font_name,
                    small_font,
                    muted_color,
                    &layout.secondary_title_rect,
                    &format!("{} · Renova em", inputs.secondary_label),
                );
                let renewal = if inputs.weekly_text.is_empty() {
                    "Sem previsão".into()
                } else {
                    visual::brief(&inputs.weekly_text)
                };
                draw_value_line(
                    hdc,
                    &font_name,
                    layout.main_font_px + 3,
                    COLORREF(Color::from_hex("#DDE6F5").into_colorref()),
                    &layout.secondary_value_rect,
                    &renewal,
                );
            }
            if inputs.model == ProviderId::ChatGpt {
                draw_title_line(
                    hdc,
                    &font_name,
                    small_font,
                    muted_color,
                    &layout.credits_title_rect,
                    &if inputs.credits_text == "Nenhum disponível" {
                        "Sem resets".into()
                    } else {
                        inputs.credits_title.replace("Resets: ", "Resets · ").replace("Reset: ", "Reset · ")
                    },
                );
                draw_title_line(
                    hdc,
                    &font_name,
                    small_font,
                    muted_color,
                    &layout.credits_value_rect,
                    if inputs.credits_text == "Nenhum disponível" { "" } else { &inputs.credits_text },
                );
            }
        }
        // One visible affordance in both modes; ring clicks use the same action.
        if layout.toggle_rect.right > layout.toggle_rect.left {
        let label = if inputs.compact { "\u{E70D}" } else { "\u{E70E}" };
        let toggle_font = create_font(layout.toggle_font_px.max(9), &wide_str("Segoe MDL2 Assets"), 400);
        let before_toggle = SelectObject(hdc, toggle_font);
        SetTextColor(hdc, COLORREF(Color::from_hex("#A8A8B8").into_colorref()));
        draw_text_in_rect(hdc, &layout.toggle_rect, label, DT_CENTER);
        SelectObject(hdc, before_toggle);
        let _ = DeleteObject(toggle_font);
        }
        SelectObject(hdc, prev_font);

        let _ = DeleteObject(small_font);
    }
}

/// Draw `text` into `rect` with the given horizontal alignment flag, vertically
/// centered. The DT_NOCLIP flag preserves ascenders/descenders that would
/// otherwise be clipped by tight rects.
fn draw_text_in_rect(hdc: HDC, rect: &RECT, text: &str, halign: DRAW_TEXT_FORMAT) {
    let mut buf = wide_str(text);
    let len_no_nul = buf.len().saturating_sub(1);
    let mut r = *rect;
    unsafe {
        let _ = DrawTextW(
            hdc,
            &mut buf[..len_no_nul],
            &mut r,
            halign | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
        );
    }
}

fn draw_tail_text_in_rect(hdc: HDC, rect: &RECT, text: &str, halign: DRAW_TEXT_FORMAT) {
    if rect.right <= rect.left {
        return;
    }
    let mut buf = wide_str(text);
    let len_no_nul = buf.len().saturating_sub(1);
    let mut r = *rect;
    unsafe {
        let _ = DrawTextW(
            hdc,
            &mut buf[..len_no_nul],
            &mut r,
            halign | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
}

fn create_font(height_px: i32, name_w: &[u16], weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            if height_px <= 7 && weight == 600 { 700 } else { weight },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_ONLY_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (FF_SWISS.0 | DEFAULT_PITCH.0) as u32,
            PCWSTR::from_raw(name_w.as_ptr()),
        )
    }
}

// ---------- Helpers ----------

#[cfg(test)]
mod metric_layout_tests {
    use super::*;
    #[test]
    fn native_press_release_toggles_once_without_a_caption_move_loop() {
        use std::sync::atomic::AtomicUsize;
        static CLICKS: AtomicUsize = AtomicUsize::new(0);
        static MOVES: AtomicUsize = AtomicUsize::new(0);
        static LAST_PROVIDER: AtomicUsize = AtomicUsize::new(0);
        fn clicked(hwnd: HWND, model: ProviderId, point: POINT) {
            LAST_PROVIDER.store(if model==ProviderId::ChatGpt{1}else{2},Ordering::SeqCst);
            if is_toggle_point(hwnd, point) {
                CLICKS.fetch_add(1, Ordering::SeqCst);
                set_compact(hwnd, !is_compact(hwnd));
            }
        }
        install_callbacks(Callbacks {
            on_click: clicked,
            on_right_click: |_, _, _| {},
            on_moved: |_, _| {
                MOVES.fetch_add(1, Ordering::SeqCst);
            },
            on_resized: |_, _| {},
            on_menu_command: |_, _| {},
            on_settings_changed: || {},
        });
        let hwnd = create_inner(
            BubbleConfig {
                model: ProviderId::ChatGpt,
                size_logical: 120,
                position: Some((100, 100)),
                session_pct: Some(70.0),
                session_text: "6 dias".into(),
                session_resets_at: None,
                weekly_pct: None,
                weekly_text: String::new(),
                weekly_resets_at: None,
                today_text: String::new(),
                today_title: String::new(),
                credits_title: String::new(),
                credits_text: String::new(),
                quota_label: "7d".into(),
                secondary_label: String::new(),
                quota_duration_secs: Some(604800),
                is_dark: true,
                compact: true,
            },
            false,
        );
        assert_ne!(hwnd, HWND::default());
        fn point(hwnd: HWND, button: bool) -> POINT {
            let guard = lock_bubbles();
            let b = guard.get(&(hwnd.0 as isize)).unwrap();
            // Use the actual packed frame, including hidden zero-credit rows.
            let frame = Frame::new(b.view, b.size_logical, b.dpi, &b.items);
            let l = &frame.rings[0];
            if button {
                POINT {
                    x: (l.toggle_rect.left + l.toggle_rect.right) / 2,
                    y: (l.toggle_rect.top + l.toggle_rect.bottom) / 2,
                }
            } else {
                POINT {
                    x: l.ring_cx as i32,
                    y: l.ring_cy as i32,
                }
            }
        }
        fn param(p: POINT) -> LPARAM {
            LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
        }
        unsafe {
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0,
                MA_NOACTIVATE as isize
            );
            for button in [false, false, true, true] {
                let before = is_compact(hwnd);
                let p = point(hwnd, button);
                let mut screen = p;
                let _ = ClientToScreen(hwnd, &mut screen);
                assert_eq!(
                    SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), param(screen)).0,
                    HTCLIENT as isize
                );
                SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), param(p));
                assert_eq!(is_compact(hwnd), before);
                // No wait, move, hold, WM_ENTERSIZEMOVE or WM_EXITSIZEMOVE.
                SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), param(p));
                assert_eq!(is_compact(hwnd), !before);
            }
            assert_eq!(CLICKS.load(Ordering::SeqCst), 4);
            let p = point(hwnd, false);
            SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), param(p));
            SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                WPARAM(1),
                param(POINT {
                    x: p.x + 20,
                    y: p.y,
                }),
            );
            SendMessageW(
                hwnd,
                WM_LBUTTONUP,
                WPARAM(0),
                param(POINT {
                    x: p.x - 20,
                    y: p.y,
                }),
            );
            assert_eq!(CLICKS.load(Ordering::SeqCst), 4);
            assert_eq!(MOVES.load(Ordering::SeqCst), 1);
            let p = point(hwnd, false);
            SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), param(p));
            SendMessageW(hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0));
            SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), param(p));
            assert_eq!(CLICKS.load(Ordering::SeqCst), 4);
            assert!(!IsWindowVisible(hwnd).as_bool());
        }
        // A real hidden layered window must route both halves, including after resizing.
        for compact in [true,false] {
            set_compact(hwnd,compact);
            for view in 0..=2 {
                set_presentation(hwnd,view,true);
                let mut client=RECT::default();
                unsafe {GetClientRect(hwnd,&mut client).unwrap();}
                let (w,h)=(client.right,client.bottom);
                let frame={
                    let windows=lock_bubbles();
                    let b=&windows[&(hwnd.0 as isize)];
                    assert_eq!(b.items.len(),2);
                    Frame::new(view,b.size_logical,b.dpi,&b.items)
                };
                assert_eq!((w,h),(frame.w,frame.h));
                for i in [0,1] {
                    let p=if view==1 { POINT{x:w/2,y:h*(1+i*2)/4} }
                        else { POINT{x:w*(1+i*2)/4,y:h/2} };
                    let id=if i==0 {ProviderId::ChatGpt} else {ProviderId::Claude};
                    assert_eq!(provider_at(hwnd,p,true),Some(id));
                    assert_eq!(menu_model(hwnd),Some(id));
                    assert!(!is_toggle_point(hwnd,p));
                    unsafe{
                        SendMessageW(hwnd,WM_LBUTTONDOWN,WPARAM(1),param(p));
                        SendMessageW(hwnd,WM_LBUTTONUP,WPARAM(0),param(p));
                    }
                    assert_eq!(LAST_PROVIDER.load(Ordering::SeqCst),i as usize+1);
                }
                if view==0 {
                    let r=frame.rings[0].toggle_rect;
                    assert!(is_toggle_point(hwnd,POINT{x:w/2,y:(r.top+r.bottom)/2}));
                }
                set_presentation(hwnd,view,false);
                assert_eq!(provider_at(hwnd,POINT{x:w-1,y:h-1},false),Some(ProviderId::ChatGpt));
            }
        }
        unsafe {
            let _ = SetWindowPos(hwnd, HWND::default(), 850, 570, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let anchor = position(hwnd).unwrap();
        let button = {
            let windows = lock_bubbles();
            format_button_rect(windows[&(hwnd.0 as isize)].dpi)
        };
        let p = POINT { x:button.left+3, y:button.top+3 };
        for view in [1,2,0,1,2,0] {
            set_format(hwnd, view);
            assert_eq!(position(hwnd), Some(anchor));
            assert!(is_format_point(hwnd,p));
            assert_eq!(hit_test_point(hwnd, POINT{x:anchor.0+p.x,y:anchor.1+p.y}).0, HTCLIENT as isize);
        }
        destroy(hwnd);
    }
    #[test]
    fn shared_frame_fits_each_provider_at_all_scales() {
        for dpi in [96,120,144,192] {
            for width in [50,80,130,240,360] {
                for compact in [true,false] {
                    let mut data=[PaintInputs::waiting(ProviderId::ChatGpt,compact), PaintInputs::waiting(ProviderId::Claude,compact)];
                    data[0].weekly_pct=Some(30.);
                    data[0].credits_title="Resets".into();
                    data[1].today_text="100 tokens".into();
                    for view in 0..=2 {
                        let f=Frame::new(view,width,dpi,&data);
                        for item in &data {
                            let single=Frame::new(view,width,dpi,std::slice::from_ref(item));
                            assert!(f.w>=single.w && f.h>=single.h);
                        }
                        if view==0 {
                            let button = format_button_rect(dpi);
                            for r in &f.rings {
                                let title = r.provider_rect;
                                assert!(((title.left + title.right) as f32 * 0.5 - r.ring_cx).abs() <= 0.5);
                                assert!(title.left >= button.right || title.top >= button.bottom);
                            }
                            if !compact {
                                assert_eq!(f.rings[0].today_value_rect.top, f.rings[1].today_value_rect.top);
                            }
                            assert!(f.rings[0].ring_cx < (f.w/2) as f32);
                            assert!(f.rings[1].ring_cx > (f.w/2) as f32);
                            assert!(f.rings[0].toggle_rect.bottom<=f.h-f.rings[0].shadow_margin);
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn compact_has_only_ring_and_button_geometry_at_all_dpis() {
        for width in [50, 80, 120, 240] {
            for dpi in [96, 120, 144, 192] {
                let compact =
                    compute_bubble_layout(width, dpi, HDC::default(), true, ProviderId::ChatGpt, true);
                let expanded =
                    compute_bubble_layout(width, dpi, HDC::default(), true, ProviderId::ChatGpt, false);
                assert!(compact.canvas_h < expanded.canvas_h);
                assert_eq!(compact.ring_cy, expanded.ring_cy);
                assert!(compact.toggle_rect.top as f32 > compact.ring_cy + compact.ring_radius);
                assert!(compact.toggle_rect.bottom <= compact.canvas_h - compact.shadow_margin);
                assert!(toggle_hit(
                    &compact,
                    POINT {
                        x: compact.ring_cx as i32,
                        y: compact.ring_cy as i32
                    }
                ));
                assert!(toggle_hit(
                    &compact,
                    POINT {
                        x: compact.toggle_rect.left + 1,
                        y: compact.toggle_rect.top + 1
                    }
                ));
                assert!(!toggle_hit(&compact, POINT { x: 0, y: 0 }));
                assert!(!toggle_hit(
                    &expanded,
                    POINT {
                        x: expanded.today_value_rect.left + 1,
                        y: expanded.today_value_rect.top + 1
                    }
                ));
            }
        }
    }
    #[test]
    fn optional_sections_pack_without_overlap_at_all_dpis() {
        for mask in 0..32 {
            for width in [50, 130, 240] {
                for dpi in [96, 144, 192] {
                    for model in ProviderId::ALL {
                        let l = layout_with_sections(
                            width, dpi, HDC::default(), true, model, false, mask,
                        );
                        let pairs = [
                            (mask & 1 != 0, &l.reset_title_rect, &l.countdown_rect),
                            (mask & 2 != 0, &l.secondary_title_rect, &l.secondary_value_rect),
                            (
                                mask & 16 != 0 && model == ProviderId::ChatGpt,
                                &l.credits_title_rect,
                                &l.credits_value_rect,
                            ),
                            (
                                mask & 4 != 0 && model != ProviderId::OpenCodeGo,
                                &l.today_title_rect,
                                &l.today_value_rect,
                            ),
                        ];
                        let mut previous = 0;
                        for (visible, title, value) in pairs {
                            if visible {
                                assert!(title.top > previous);
                                assert!(value.top >= title.bottom);
                                previous = value.bottom;
                            } else {
                                assert_eq!(title.bottom, 0);
                                assert_eq!(value.bottom, 0);
                            }
                        }
                        assert!(l.toggle_rect.top > previous);
                        assert_eq!(
                            content_height(width, true, model, false, mask),
                            content_height(width, true, model, false, mask & !8),
                        );
                        assert!(
                            l.toggle_rect.bottom <= l.canvas_h - l.shadow_margin,
                            "mask={mask} width={width} dpi={dpi} model={model:?}"
                        );
                        assert!(l.provider_rect.bottom < l.resta_label_rect.top);
                    }
                }
            }
        }
    }
    #[test]
    fn dragging_does_not_become_a_compact_toggle() {
        assert!(!gesture_is_drag(Some((100, 100)), (103, 102)));
        assert!(gesture_is_drag(Some((100, 100)), (108, 100)));
        assert!(gesture_is_drag(Some((100, 100)), (100, 90)));
    }
    #[test]
    fn metrics_fit_at_supported_sizes_and_dpis() {
        for width in [50, 80, 120, 180, 240] {
            for dpi in [96, 120, 144, 192] {
                for dual in [false, true] {
                    let layout = compute_bubble_layout(
                        width, dpi, HDC::default(), dual, ProviderId::ChatGpt, false,
                    );
                    assert!(layout.credits_value_rect.bottom < layout.today_title_rect.top);
                    assert!(
                        layout.toggle_rect.bottom <= layout.canvas_h - layout.shadow_margin,
                        "width={width} dpi={dpi}"
                    );
                    if dual {
                        assert!(layout.secondary_value_rect.bottom < layout.today_title_rect.top);
                    }
                }
            }
        }
    }

    #[test]
    fn shared_rows_align_when_only_claude_reports_a_second_quota() {
        for dpi in [96, 120, 144, 192] {
            let codex = layout_with_sections(
                160, dpi, HDC::default(), false, ProviderId::ChatGpt, false, 31,
            );
            let claude = layout_with_sections(
                160, dpi, HDC::default(), true, ProviderId::Claude, false, 31,
            );
            assert_eq!(codex.reset_title_rect.top, claude.reset_title_rect.top);
            assert_eq!(codex.countdown_rect.top, claude.countdown_rect.top);
            assert_eq!(codex.today_title_rect.top, claude.today_title_rect.top);
            assert_eq!(codex.today_value_rect.top, claude.today_value_rect.top);
            assert!(claude.secondary_value_rect.bottom < claude.today_title_rect.top);
            assert!(codex.credits_value_rect.bottom < codex.today_title_rect.top);
        }
    }

    #[test]
    fn daily_metric_uses_one_unit_and_separates_missing_and_api_readings() {
        assert_eq!(
            daily_metric(DAILY_TITLE, "356.507 tokens\n7d · estimativa"),
            ("Hoje · sem leitura", "356.507")
        );
        assert_eq!(daily_metric("Consumo da API:", "18 min"), ("Consumo da API", "18 min"));
        assert_eq!(daily_metric(USD_TITLE, "≈ US$ 1.234,56\n7d · estimativa"), ("Hoje · API", "≈ US$ 1.234,56"));
        assert_eq!(daily_metric(USD_TITLE, "≈ US$ 0,00").1, "≈ US$ 0,00");
        assert_eq!(daily_metric(USD_TITLE, "—").1, "Indisponível");
        assert_eq!(daily_metric(DAILY_TITLE, "0 tokens").1, "0");
        for missing in ["", "-", "—", "\n7d · estimativa"] {
            assert_eq!(daily_metric(DAILY_TITLE, missing).1, "Indisponível");
        }
    }

    #[test]
    fn billion_token_values_fit_at_native_semibold_width() {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let font_name = wide_str(widget_face());
            for dpi in [96, 120, 144, 192] {
                for width in [50, 80, 120, 180, 240] {
                    let layout = layout_with_sections(width, dpi, dc, true, ProviderId::Claude, false, 31 | CYCLE_ROW);
                    for (rect, text, base) in [
                        (layout.today_value_rect, "1.943.201.348", layout.main_font_px + 3),
                        (layout.today_value_rect, "≈ US$ 1.234,56", layout.main_font_px + 3),
                        (layout.today_value_rect, "≈ 1.234.567.890 equiv.", layout.main_font_px + 3),
                        (layout.cycle_value_rect, "7d · 1.234.567.890 equiv.", layout.main_font_px + 1),
                    ] {
                        let avail = rect.right - rect.left;
                        let px = value_font_size(dc, text, base, avail);
                        let font = create_font(px, &font_name, FW_SEMIBOLD.0 as i32);
                        let previous = SelectObject(dc, font);
                        let mut size = windows::Win32::Foundation::SIZE::default();
                        let chars: Vec<u16> = text.encode_utf16().collect();
                        let _ = GetTextExtentPoint32W(dc, &chars, &mut size);
                        SelectObject(dc, previous);
                        let _ = DeleteObject(font);
                        assert!(size.cx <= avail, "{width} @ {dpi}: {text} needs {}, available {avail}", size.cx);
                    }
                }
            }
            let _ = DeleteDC(dc);
        }
    }


    #[test]
    fn estimated_cycle_fits_both_cards_and_respects_toggles() {
        let single = card_sections("≈ 1.000 equiv.");
        let two = card_sections("≈ 1.000 equiv.\n7d · 10.000 equiv.");
        assert_eq!(single | CYCLE_ROW, two);
        for model in ProviderId::LIVE_USAGE {
            for dpi in [96, 120, 144, 192] {
                for width in [50, 80, 120, 180, 240] {
                    for dual in [false, true] {
                        let layout = |mask, compact| {
                            layout_with_sections(width, dpi, HDC::default(), dual, model, compact, mask)
                        };
                        let l = layout(two, false);
                        assert!(l.canvas_h > layout(single, false).canvas_h);
                        assert!(l.today_value_rect.bottom < l.cycle_value_rect.top);
                        assert!(l.cycle_value_rect.bottom < l.toggle_rect.top);
                        assert!(l.secondary_value_rect.bottom < l.today_title_rect.top);
                        assert!(l.credits_value_rect.bottom < l.today_title_rect.top);
                        assert!(l.toggle_rect.bottom <= l.canvas_h - l.shadow_margin,
                            "width={width} dpi={dpi} dual={dual} model={model:?}");
                        assert_eq!(layout(two, true).canvas_h, layout(single, true).canvas_h);
                        assert_eq!(layout(two & !4, false).canvas_h, layout(single & !4, false).canvas_h);
                    }
                }
            }
        }
    }

    #[test]
    fn render_native_metrics_preview_when_requested() {
        let Ok(path) = std::env::var("CODEX_WIDGET_PREVIEW_PATH") else {
            return;
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let dual = std::env::var("CODEX_WIDGET_PREVIEW_MODE").as_deref() != Ok("single");
            let compact = std::env::var("CODEX_WIDGET_PREVIEW_COMPACT").as_deref() == Ok("1");
            let mask = std::env::var("CODEX_WIDGET_PREVIEW_SECTIONS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(31);
            let model = if std::env::var("CODEX_WIDGET_PREVIEW_PROVIDER").as_deref() == Ok("claude") {
                ProviderId::Claude
            } else {
                ProviderId::ChatGpt
            };
            let preview_text = std::env::var("CODEX_WIDGET_PREVIEW_TODAY").ok();
            let mask = mask | (card_sections(preview_text.as_deref().unwrap_or_default()) & CYCLE_ROW);
            set_visible_sections(mask);
            let inputs = PaintInputs {
                model,
                session_pct: Some(64.0),
                session_text: if dual {
                    "2 horas e 30 minutos"
                } else {
                    "6 dias e 2 horas"
                }
                .into(),
                session_resets_at: None,
                weekly_pct: if dual { Some(20.0) } else { None },
                weekly_text: "6 dias e 2 horas".into(),
                weekly_resets_at: None,
                today_text: preview_text.unwrap_or_else(|| if model == ProviderId::Claude {
                    "5.300.000 tokens"
                } else {
                    "12.345.678 tokens"
                }
                .into()),
                today_title: DAILY_TITLE.into(),
                credits_title: "Resets: 2 disponíveis".into(),
                credits_text: "Vence 04/11 18:00".into(),
                quota_label: if dual { "5h" } else { "7d" }.into(),
                secondary_label: "7d".into(),
                quota_duration_secs: Some(if dual { 18000 } else { 604800 }),
                is_dark: true,
                compact,
                pulse_phase: 0,
            };
            let mut items=vec![inputs];
            if std::env::var_os("CODEX_WIDGET_PREVIEW_BOTH").is_some(){
                let mut other=items[0].clone();
                other.model=ProviderId::Claude;
                other.session_pct=Some(27.);
                other.quota_label="5h".into();
                other.weekly_pct=Some(30.);
                other.session_text="2 horas e 30 minutos".into();
                other.today_text="2.309.587 tokens".into();
                items.push(other);
            }
            if std::env::var("CODEX_WIDGET_PREVIEW_REAL").as_deref() == Ok("1") {
                for i in &mut items {
                    let claude = i.model == ProviderId::Claude;
                    i.credits_title.clear();
                    i.credits_text.clear();
                    i.session_pct = Some(if claude { 49. } else { 100. });
                    i.quota_label = if claude { "5h" } else { "7d" }.into();
                    i.weekly_pct = claude.then_some(27.);
                    i.session_text = if claude { "51 minutos e 6 segundos" } else { "3 dias e 20 horas" }.into();
                    i.weekly_text = "1 dia e 12 horas".into();
                    i.today_text = if claude { "9.381.966 tokens" } else { "1.335.488 tokens" }.into();
                }
            }
            let view=std::env::var("CODEX_WIDGET_PREVIEW_VIEW").ok().and_then(|n|n.parse().ok()).unwrap_or(0);
            let dpi = std::env::var("CODEX_WIDGET_PREVIEW_DPI").ok().and_then(|value| value.parse().ok()).unwrap_or(144);
            let width = std::env::var("CODEX_WIDGET_PREVIEW_WIDTH").ok().and_then(|value| value.parse().ok()).unwrap_or(130);
            let frame=Frame::new(view,width,dpi,&items);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.w,
                    biHeight: -frame.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let previous = SelectObject(dc, bitmap);
            let pixels = std::slice::from_raw_parts_mut(
                bits as *mut u32,
                (frame.w * frame.h) as usize,
            );
            let mut pixmap = frame.background(&items).unwrap();
            copy_pixmap_to_dib(&pixmap, pixels);
            frame.text(dc,&items,false);
            let _ = GdiFlush();
            restore_alpha_from_pixmap(&pixmap, pixels);
            for (pixel, rgba) in pixels.iter().zip(pixmap.data_mut().chunks_exact_mut(4)) {
                rgba.copy_from_slice(&[
                    (*pixel >> 16) as u8,
                    (*pixel >> 8) as u8,
                    *pixel as u8,
                    (*pixel >> 24) as u8,
                ]);
            }
            pixmap.save_png(path).unwrap();
            SelectObject(dc, previous);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
        }
    }
}

fn default_position(width_px: i32, height_px: i32, _model: ProviderId) -> (i32, i32) {
    // Bottom-right of primary work area, with a 24-pixel gap from the edges.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let wa = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let gap = 24;
        let x = wa.right - width_px - gap;
        let y = wa.bottom - height_px - gap;
        (x, y)
    }
}
