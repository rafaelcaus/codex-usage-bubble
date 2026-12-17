//! Owner drawing for the single flat popup tracked by the widget's UI thread.
use std::cell::RefCell;
use windows::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::*, WindowsAndMessaging::*},
    },
};

const fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | g << 8 | b << 16)
}
const BASE: COLORREF = rgb(20, 30, 52);
const FOCUS: COLORREF = rgb(35, 47, 78);
const TEAL: COLORREF = rgb(69, 224, 200);
const TEXT: COLORREF = rgb(247, 247, 255);
const MUTED: COLORREF = rgb(182, 197, 226);
const LINE: COLORREF = rgb(54, 69, 104);

struct Theme {
    dpi: u32,
    background: HBRUSH,
    font: HFONT,
    icons: HFONT,
    labels: Vec<Vec<u16>>,
}
impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.background);
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.icons);
        }
    }
}

fn px(n: i32, dpi: u32) -> i32 {
    (n * dpi as i32 + 48) / 96
}
thread_local! { static THEME: RefCell<Option<Theme>> = const { RefCell::new(None) }; }
const TAG: usize = 0x4D420000;

// The previous popup has already been destroyed when another is built.
// Keep Win32 strings and check states intact; itemData is a tagged row index.
pub fn style(menu: HMENU, dpi: u32) {
    let dpi = dpi.clamp(96, 768);
    unsafe {
        let mut theme = Theme {
            dpi,
            background: CreateSolidBrush(BASE),
            font: CreateFontW(
                -px(15, dpi),
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                w!("Segoe UI"),
            ),
            icons: CreateFontW(
                -px(15, dpi),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                w!("Segoe MDL2 Assets"),
            ),
            labels: Vec::new(),
        };
        if theme.background.is_invalid() || theme.font.is_invalid() || theme.icons.is_invalid() {
            return;
        }
        let info = MENUINFO {
            cbSize: std::mem::size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: theme.background,
            ..Default::default()
        };
        if SetMenuInfo(menu, &info).is_err() {
            return;
        }
        for pos in 0..GetMenuItemCount(menu) {
            let mut buf = [0u16; 256];
            let n = GetMenuStringW(menu, pos as u32, Some(&mut buf), MF_BYPOSITION);
            theme.labels.push(buf[..n.max(0) as usize].to_vec());
            let mut item = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_DATA,
                fType: MFT_OWNERDRAW,
                dwItemData: TAG + pos as usize,
                ..Default::default()
            };
            // Disabled custom rows preserve separator behavior during keyboard navigation.
            if n == 0 {
                item.fMask |= MIIM_STATE;
                item.fState = MFS_DISABLED;
            }
            let _ = SetMenuItemInfoW(menu, pos as u32, true, &item);
        }
        THEME.with(|slot| slot.replace(Some(theme)));
    }
}

// Estimate the themed rows, check gutter and frame before Windows creates the popup.
pub fn bounds(dpi: u32) -> (i32, i32) {
    THEME.with(|slot| {
        let theme = slot.borrow();
        let Some(theme) = theme.as_ref() else { return (px(264, dpi), px(364, dpi)) };
        let mut width = 0;
        let mut height = 0;
        for label in &theme.labels {
            let mut row = MEASUREITEMSTRUCT::default();
            unsafe { theme.measure(&mut row, label); }
            width = width.max(row.itemWidth as i32);
            height += row.itemHeight as i32;
        }
        (width + px(28, dpi), height + px(10, dpi))
    })
}

fn glyph(id: u32) -> u16 {
    match id {
        1 => 0xE72C,
        2 => 0xE8BB,
        37 => 0xE8F2,
        38 => 0xE7B3,
        40 => 0xE73F,
        41 => 0xE9D2,
        42 => 0xE896,
        43 => 0xE713,
        50 => 0xE921,
        _ => 0xE712,
    }
}

unsafe fn fill(dc: HDC, r: RECT, color: COLORREF) {
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, color);
    FillRect(dc, &r, HBRUSH(brush.0));
}

impl Theme {
    unsafe fn measure(&self, m: &mut MEASUREITEMSTRUCT, label: &[u16]) {
        let p = |n| px(n, self.dpi);
        m.itemHeight = p(if label.is_empty() { 9 } else { 35 }) as u32;
        m.itemWidth = p(234) as u32;
        if label.is_empty() {
            return;
        }
        let dc = GetDC(HWND::default());
        if dc.is_invalid() {
            return;
        }
        let old = SelectObject(dc, self.font);
        let mut size = SIZE::default();
        if GetTextExtentPoint32W(dc, label, &mut size).as_bool() {
            m.itemWidth = m.itemWidth.max((size.cx + p(82)) as u32);
        }
        SelectObject(dc, old);
        ReleaseDC(HWND::default(), dc);
    }

    unsafe fn draw(&self, d: &DRAWITEMSTRUCT, label: &[u16]) {
        let p = |n| px(n, self.dpi);
        let dc = d.hDC;
        let mut r = d.rcItem;
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        fill(dc, r, BASE);
        if label.is_empty() {
            r.left += p(13);
            r.right -= p(13);
            r.top = (r.top + r.bottom) / 2;
            r.bottom = r.top + p(1);
            fill(dc, r, LINE);
        } else {
            let disabled = d.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0;
            let selected = !disabled && d.itemState.0 & ODS_SELECTED.0 != 0;
            let checked = d.itemState.0 & ODS_CHECKED.0 != 0;
            if selected {
                r.left += p(4);
                r.right -= p(4);
                fill(dc, r, FOCUS);
                fill(
                    dc,
                    RECT {
                        right: r.left + p(2),
                        ..r
                    },
                    TEAL,
                );
                r = d.rcItem;
            }
            SetBkMode(dc, TRANSPARENT);
            let flags = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
            SelectObject(dc, self.icons);
            SetTextColor(dc, if checked || selected { TEAL } else { MUTED });
            let mut icon = RECT {
                left: r.left + p(9),
                right: r.left + p(37),
                ..r
            };
            DrawTextW(dc, &mut [glyph(d.itemID)], &mut icon, flags | DT_CENTER);
            if checked {
                let mut mark = RECT {
                    left: r.right - p(36),
                    right: r.right - p(8),
                    ..r
                };
                DrawTextW(dc, &mut [0xE73E], &mut mark, flags | DT_CENTER);
            }
            SelectObject(dc, self.font);
            SetTextColor(dc, if disabled { MUTED } else if selected { TEAL } else { TEXT });
            r.left += p(43);
            r.right -= p(37);
            DrawTextW(dc, &mut label.to_vec(), &mut r, flags | DT_END_ELLIPSIS);
        }
        let _ = RestoreDC(dc, saved);
    }
}

pub fn handle(msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if w.0 != 0 || l.0 == 0 || !matches!(msg, WM_MEASUREITEM | WM_DRAWITEM) {
        return None;
    }
    THEME.with(|slot| unsafe {
        let state = slot.borrow();
        let theme = state.as_ref()?;
        let label = |data: usize| theme.labels.get(data.checked_sub(TAG)?);
        if msg == WM_MEASUREITEM {
            let m = &mut *(l.0 as *mut MEASUREITEMSTRUCT);
            if m.CtlType != ODT_MENU {
                return None;
            }
            theme.measure(m, label(m.itemData)?);
        } else {
            let d = &*(l.0 as *const DRAWITEMSTRUCT);
            if d.CtlType != ODT_MENU {
                return None;
            }
            theme.draw(d, label(d.itemData)?);
        }
        Some(LRESULT(1))
    })
}
