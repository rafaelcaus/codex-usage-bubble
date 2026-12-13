//! Keep the native checkbox semantics, including keyboard input and accessibility.
use super::*;
use windows::Win32::UI::Controls::BST_CHECKED;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

pub(super) fn install(hwnd: HWND) {
    unsafe {
        if !SetWindowSubclass(hwnd, Some(toggle_proc), 1, 0).as_bool() {
            log::warn!("Could not install toggle renderer, keeping native checkbox");
        }
    }
}

unsafe extern "system" fn toggle_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(toggle_proc), id);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(hwnd, dc);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_PRINTCLIENT => {
            paint(hwnd, HDC(wp.0 as _));
            return LRESULT(0);
        }
        BM_SETCHECK | BM_SETSTATE | WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | WM_ENABLE
        | WM_SETTEXT | WM_SETFONT => {
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            let _ = InvalidateRect(hwnd, None, false);
            return result;
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe fn paint(hwnd: HWND, dc: HDC) {
    let mut bounds = RECT::default();
    if GetClientRect(hwnd, &mut bounds).is_err() {
        return;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let px = |n| scale(n, dpi);
    let query = |msg| SendMessageW(hwnd, msg, WPARAM(0), LPARAM(0)).0;
    let checked = query(BM_GETCHECK) as u32 == BST_CHECKED.0;
    let enabled = IsWindowEnabled(hwnd).as_bool();
    let focus = GetFocus() == hwnd && query(WM_QUERYUISTATE) as u32 & UISF_HIDEFOCUS == 0;

    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, CARD);
    FillRect(dc, &bounds, HBRUSH(brush.0));

    let h = px(16);
    let top = (bounds.bottom - h) / 2;
    let right = bounds.right - px(3);
    let left = right - px(30);
    let track = |pad, color| {
        SetDCBrushColor(dc, color);
        let d = h + 2 * pad;
        let _ = RoundRect(dc, left - pad, top - pad, right + pad, top + h + pad, d, d);
    };
    if focus {
        track(px(3), MUTED);
        track(px(2), CARD);
    }
    let radius = h as f32 / 2.;
    let first = left as f32 + radius;
    let last = right as f32 - radius;
    let thumb = if checked { last } else { first };
    let tint = if checked { ACCENT } else { rgb(99, 112, 151) };
    let knob = if checked { ACCENT_INK } else { TEXT };
    // Antialias the two caps and knob at fractional display scales.
    for y in top..top + h {
        let dy = (y - top) as f32 + 0.5 - radius;
        for x in left..right {
            let u = x as f32 + 0.5;
            let cover = |d: f32| (radius + 0.5 - d).clamp(0., 1.);
            let body = cover((u - u.clamp(first, last)).hypot(dy));
            let dot = cover((u - thumb).hypot(dy) + px(2) as f32);
            let _ = SetPixelV(dc, x, y, blend(blend(CARD, tint, body), knob, dot));
        }
    }

    let font = query(WM_GETFONT);
    if font != 0 {
        SelectObject(dc, HGDIOBJ(font as _));
    }
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, if enabled { TEXT } else { MUTED });
    let mut label = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut label) as usize;
    bounds.right = left - px(7);
    DrawTextW(
        dc,
        &mut label[..len],
        &mut bounds,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    let _ = RestoreDC(dc, saved);
}
