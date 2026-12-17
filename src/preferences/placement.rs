use super::*;

// The four strips exhaust all possible placements of a rectangle that
// doesn't intersect the widget. Prefer full size, then the shortest move.
pub(super) fn fit(area: RECT, desired: RECT, widget: Option<RECT>, gap: i32) -> RECT {
    let clamp = |r: RECT| {
        let w = (desired.right - desired.left).min(r.right - r.left);
        let h = (desired.bottom - desired.top).min(r.bottom - r.top);
        let left = desired.left.clamp(r.left, r.right - w);
        let top = desired.top.clamp(r.top, r.bottom - h);
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    };
    let base = clamp(area);
    let Some(b) = widget else { return base };
    if b.right <= area.left || b.left >= area.right || b.bottom <= area.top || b.top >= area.bottom
    {
        return base;
    }
    [gap, 0]
        .into_iter()
        .flat_map(|g| {
            [
                RECT {
                    right: b.left - g,
                    ..area
                },
                RECT {
                    left: b.right + g,
                    ..area
                },
                RECT {
                    bottom: b.top - g,
                    ..area
                },
                RECT {
                    top: b.bottom + g,
                    ..area
                },
            ]
        })
        .filter(|r| r.left < r.right && r.top < r.bottom)
        .map(clamp)
        .max_by_key(|r| {
            let dx = i64::from(r.left - desired.left);
            let dy = i64::from(r.top - desired.top);
            let clearance = r.right <= b.left - gap
                || r.left >= b.right + gap
                || r.bottom <= b.top - gap
                || r.top >= b.bottom + gap;
            (
                (r.right - r.left) * (r.bottom - r.top),
                clearance,
                -dx * dx - dy * dy,
            )
        })
        .unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    #[test]
    fn corners_center_and_secondary_monitor() {
        for dpi in [96, 144, 192] {
            let area = rect(-1600, -100, 1600, 900);
            for x in [-1600, -920, -240] {
                for y in [-100, 290, 680] {
                    let b = rect(x, y, 240, 120);
                    let r = fit(
                        area,
                        rect(x, y, scale(WIDTH, dpi), scale(HEIGHT, dpi)),
                        Some(b),
                        scale(12, dpi),
                    );
                    assert!(
                        r.left >= area.left
                            && r.top >= area.top
                            && r.right <= area.right
                            && r.bottom <= area.bottom
                    );
                    assert!(
                        r.right <= b.left
                            || r.left >= b.right
                            || r.bottom <= b.top
                            || r.top >= b.bottom
                    );
                    assert!(r.right > r.left && r.bottom > r.top);
                    assert_eq!(fit(area, r, Some(b), scale(12, dpi)), r);
                }
            }
        }
    }

    #[test]
    fn keeps_manual_position_and_uses_exact_fit_when_needed() {
        let area = rect(0, 0, 800, 600);
        let desired = rect(12, 32, 496, 468);
        assert_eq!(
            fit(area, desired, Some(rect(600, 100, 200, 200)), 12),
            desired
        );
        assert_eq!(
            fit(area, desired, Some(rect(496, 100, 304, 380)), 12),
            rect(0, 32, 496, 468)
        );
        assert_eq!(fit(area, desired, None, 12), desired);
    }
}
