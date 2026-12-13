//! Paint only the closed face. Windows still owns the selection, popup and input.
use super::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

pub(super) fn install(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(combo_proc), 1, 0);
    }
}

unsafe extern "system" fn combo_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(combo_proc), id);
            DefSubclassProc(hwnd, msg, w, l)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PRINTCLIENT => {
            paint(hwnd, HDC(w.0 as *mut _));
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(hwnd, dc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE | WM_KEYDOWN | WM_CHAR | WM_MOUSEWHEEL
        | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED | CB_SHOWDROPDOWN | CB_SETCURSEL
        | CB_SELECTSTRING | WM_COMMAND => {
            // The native combo can draw directly when focus or selection changes.
            let result = DefSubclassProc(hwnd, msg, w, l);
            let _ = InvalidateRect(hwnd, None, false);
            result
        }
        _ => DefSubclassProc(hwnd, msg, w, l),
    }
}

unsafe fn paint(hwnd: HWND, dc: HDC) {
    let mut r = RECT::default();
    if GetClientRect(hwnd, &mut r).is_err() {
        return;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let enabled = IsWindowEnabled(hwnd).as_bool();
    let focused =
        GetFocus() == hwnd || SendMessageW(hwnd, CB_GETDROPPEDSTATE, WPARAM(0), LPARAM(0)).0 != 0;
    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SelectObject(dc, GetStockObject(DC_PEN));
    SetDCBrushColor(dc, BACKGROUND);
    FillRect(dc, &r, HBRUSH(brush.0));
    SetDCBrushColor(dc, SURFACE);
    SetDCPenColor(dc, if enabled && focused { ACCENT } else { BORDER });
    let diameter = scale(10, dpi);
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, diameter, diameter);

    let mut label = vec![0u16; GetWindowTextLengthW(hwnd) as usize + 1];
    let len = GetWindowTextW(hwnd, &mut label);
    let font = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0));
    SelectObject(dc, HFONT(font.0 as *mut _));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, if enabled { TEXT } else { MUTED });
    let mut bounds = RECT {
        left: scale(8, dpi),
        right: r.right - scale(21, dpi),
        ..r
    };
    DrawTextW(
        dc,
        &mut label[..len as usize],
        &mut bounds,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    let x = r.right - scale(12, dpi);
    let y = r.bottom / 2;
    let half = scale(4, dpi);
    let pen = CreatePen(
        PS_SOLID,
        scale(1, dpi),
        if enabled { ACCENT } else { MUTED },
    );
    SelectObject(dc, pen);
    let _ = Polyline(
        dc,
        &[
            POINT {
                x: x - half,
                y: y - half / 2,
            },
            POINT { x, y: y + half / 2 },
            POINT {
                x: x + half,
                y: y - half / 2,
            },
        ],
    );
    let _ = RestoreDC(dc, saved);
    let _ = DeleteObject(pen);
}
