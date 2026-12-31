//! Placement of preview windows in signed, physical screen coordinates.
use super::*;

pub(super) unsafe fn initial_bounds(
    origin: HWND,
    dpi: u32,
    sizing: Sizing,
) -> (i32, i32, i32, i32) {
    let mut cursor = POINT::default();
    // SAFETY: cursor is writable and the monitor functions accept these coordinates
    // or a window handle. In the absence of a monitor, let the OS pick a position.
    let monitor = unsafe {
        if origin.is_null() {
            GetCursorPos(&mut cursor);
            MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(origin, MONITOR_DEFAULTTONEAREST)
        }
    };
    let width = scaled(710, dpi);
    let height = scaled(470, dpi);
    // SAFETY: monitor is obtained immediately above and the helper handles errors.
    let Some(info) = (unsafe { monitor_info(monitor) }) else {
        return (CW_USEDEFAULT, CW_USEDEFAULT, width, height);
    };
    let bounds = preferred(info.rcWork, dpi, sizing);
    (
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
    )
}

#[derive(Clone, Copy, Debug)]
pub enum Sizing {
    Standard,
    Document,
    Wide,
}

pub(super) fn preferred(work: RECT, dpi: u32, policy: Sizing) -> RECT {
    let (x, y, max_w, max_h) = match policy {
        Sizing::Standard => (74, 86, 1440, 1180),
        Sizing::Document => (65, 92, 1140, 1450),
        Sizing::Wide => (85, 86, 1720, 1180),
    };
    let w = (work.right - work.left).max(1);
    let h = (work.bottom - work.top).max(1);
    let width = (w * x / 100)
        .clamp(scaled(710, dpi), scaled(max_w, dpi))
        .min(w);
    let height = (h * y / 100)
        .clamp(scaled(470, dpi), scaled(max_h, dpi))
        .min(h);
    let left = work.left + (w - width) / 2;
    let top = work.top + (h - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub(super) fn constrain(rect: RECT, work: RECT) -> RECT {
    let width = (rect.right - rect.left).max(1).min(work.right - work.left);
    let height = (rect.bottom - rect.top).max(1).min(work.bottom - work.top);
    let left = rect.left.clamp(work.left, work.right - width);
    let top = rect.top.clamp(work.top, work.bottom - height);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// An input window can be system-DPI aware or absent (command-line activation).
/// Reconcile the initial policy once, before showing the per-monitor-aware preview.
/// Later monitor transitions must keep the user's size or Windows' suggested size.
pub(super) unsafe fn finish_initial_placement(hwnd: HWND, state: &WindowState, initial_dpi: u32) {
    // SAFETY: this is the newly created preview on its owner thread.
    unsafe {
        let actual_dpi = dpi_for_window(hwnd);
        state.dpi.set(actual_dpi);
        if actual_dpi != initial_dpi
            && let Some(m) = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
        {
            position_rect(
                hwnd,
                preferred(m.rcWork, actual_dpi, state.options.get().sizing),
                0,
            );
        }
    }
}

pub(super) unsafe fn refit(hwnd: HWND, state: &WindowState, suggested: Option<RECT>) {
    // SAFETY: the caller owns the preview and supplies a copied DPI suggestion.
    unsafe {
        if IsIconic(hwnd) != 0 {
            return;
        }
        let mut rect = RECT::default();
        if let Some(next) = suggested {
            rect = next
        } else if GetWindowRect(hwnd, &mut rect) == 0 {
            return;
        }
        let Some(m) = monitor_info(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST)) else {
            return;
        };
        // A DPI transition changes the physical bounds of every child and divider.
        let flags = if suggested.is_some() {
            SWP_NOCOPYBITS
        } else {
            0
        };
        if state.restore_window.get().is_some() {
            position_rect(hwnd, m.rcMonitor, flags)
        } else if IsZoomed(hwnd) == 0 {
            position_rect(hwnd, constrain(rect, m.rcWork), flags)
        }
    }
}

pub(super) unsafe fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info has the required size and writable storage for monitor bounds.
    // Ignore transient invalid work areas while monitor topology settles.
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0
        && info.rcWork.right > info.rcWork.left
        && info.rcWork.bottom > info.rcWork.top)
        .then_some(info)
}

pub(super) unsafe fn position_rect(hwnd: HWND, rect: RECT, flags: SET_WINDOW_POS_FLAGS) {
    // SAFETY: caller owns the live window and supplies a screen-space rectangle.
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE | flags,
        );
    }
}

pub(super) unsafe fn dpi_for_window(hwnd: HWND) -> u32 {
    // SAFETY: the API takes a handle value, returning zero when invalid. The
    // system DPI remains a valid fallback while the window is being created.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            GetDpiForSystem().max(96)
        } else {
            dpi
        }
    }
}

pub(super) fn scaled(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi) + 48) / 96) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::EnumDisplayMonitors;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };

    fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    fn edges(r: RECT) -> [i32; 4] {
        [r.left, r.top, r.right, r.bottom]
    }

    #[test]
    fn scaled_work_areas_preserve_logical_extents_and_undock_inside_taskbars() {
        let landscape = rect(0, 48, 1920, 1032);
        let portrait = rect(-1700, -250, 1620, 2808);
        let compact = rect(80, 0, 600, 440);
        for sizing in [Sizing::Standard, Sizing::Wide, Sizing::Document] {
            let origin = preferred(landscape, 96, sizing);
            for dpi in [120, 144, 168, 192, 240] {
                let second = rect(
                    -scaled(1920, dpi),
                    -300,
                    scaled(1920, dpi),
                    scaled(1032, dpi),
                );
                let target = preferred(second, dpi, sizing);
                assert!(
                    (target.right - target.left - scaled(origin.right - origin.left, dpi)).abs()
                        <= 2
                );
                assert!(
                    (target.bottom - target.top - scaled(origin.bottom - origin.top, dpi)).abs()
                        <= 2
                );
                let moved = constrain(target, portrait);
                assert_eq!(edges(constrain(moved, portrait)), edges(moved));
                assert_eq!(edges(constrain(moved, compact)), edges(compact));
                let restored = constrain(moved, landscape);
                assert!(restored.left >= 0 && restored.top >= 48);
                assert!(restored.right <= 1920 && restored.bottom <= 1080);
            }
        }
        let manual = rect(95, 120, 860, 530);
        assert_eq!(edges(constrain(manual, landscape)), edges(manual));
    }

    struct DpiGuard(DPI_AWARENESS_CONTEXT);
    impl Drop for DpiGuard {
        fn drop(&mut self) {
            // SAFETY: reset this thread's previous context after its windows are gone.
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }

    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, ptr: LPARAM) -> i32 {
        // SAFETY: EnumDisplayMonitors synchronously borrows this Vec on this thread.
        unsafe {
            (*(ptr as *mut Vec<HMONITOR>)).push(m);
        }
        1
    }

    #[test]
    #[ignore = "requires an interactive display session"]
    fn preview_on_each_attached_monitor_survives_dpi_and_display_messages() {
        let mut monitors = Vec::<HMONITOR>::new();
        // SAFETY: the test owns all hidden windows and sends synchronous messages
        // only to those windows. No desktop settings or system DPI are changed.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            assert!(!previous.is_null());
            let _guard = DpiGuard(previous);
            assert_ne!(
                EnumDisplayMonitors(
                    null_mut(),
                    null(),
                    Some(collect),
                    (&raw mut monitors) as LPARAM
                ),
                0
            );
            assert!(!monitors.is_empty());
            let (sender, _events) = std::sync::mpsc::channel();
            let owner =
                PreviewWindow::create(0, 10, sender.clone(), PreviewOptions::default()).unwrap();
            for monitor in monitors {
                let work = monitor_info(monitor).unwrap().rcWork;
                position_rect(
                    owner.state.hwnd.get(),
                    preferred(work, 96, Sizing::Standard),
                    0,
                );
                assert_eq!(
                    owner.state.dpi.get(),
                    dpi_for_window(owner.state.hwnd.get())
                );
                assert_eq!(
                    MonitorFromWindow(owner.state.hwnd.get(), MONITOR_DEFAULTTONEAREST),
                    monitor
                );
                let options = PreviewOptions {
                    sizing: Sizing::Document,
                    ..PreviewOptions::default()
                };
                let preview =
                    PreviewWindow::create(owner.hwnd(), 11, sender.clone(), options).unwrap();
                let hwnd = preview.state.hwnd.get();
                let actual = || {
                    let mut r = RECT::default();
                    assert_ne!(GetWindowRect(hwnd, &mut r), 0);
                    r
                };
                assert_eq!(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), monitor);
                let dpi = dpi_for_window(hwnd);
                let expected = preferred(work, dpi, Sizing::Document);
                eprintln!(
                    "work={:?}, dpi={dpi}, window={:?}",
                    edges(work),
                    edges(actual())
                );
                assert_eq!(edges(actual()), edges(expected));
                position_rect(hwnd, preferred(work, dpi, Sizing::Wide), 0);
                finish_initial_placement(hwnd, &preview.state, dpi + 24);
                assert_eq!(edges(actual()), edges(expected));
                let manual = rect(
                    work.left + 10,
                    work.top + 15,
                    (work.right - work.left - 20).min(760),
                    (work.bottom - work.top - 30).min(540),
                );
                position_rect(hwnd, manual, 0);
                SendMessageW(hwnd, WM_DISPLAYCHANGE, 32, 0);
                assert_eq!(edges(actual()), edges(manual));
                let displaced = rect(
                    work.left - 30,
                    work.top - 25,
                    manual.right - manual.left,
                    manual.bottom - manual.top,
                );
                position_rect(hwnd, displaced, 0);
                SendMessageW(hwnd, WM_SETTINGCHANGE, SPI_SETWORKAREA as WPARAM, 0);
                assert_eq!(edges(actual()), edges(constrain(displaced, work)));
                for next in [144, 192, 120, dpi] {
                    let suggested = preferred(work, next, Sizing::Document);
                    SendMessageW(
                        hwnd,
                        WM_DPICHANGED,
                        (next | (next << 16)) as _,
                        (&raw const suggested) as _,
                    );
                    assert_eq!(preview.state.dpi.get(), next);
                    assert_eq!(edges(actual()), edges(suggested));
                    for child in [
                        preview.state.controls.get().pin,
                        preview.state.controls.get().more,
                        preview.state.controls.get().maximize,
                    ] {
                        let mut button = RECT::default();
                        assert_ne!(GetWindowRect(child, &mut button), 0);
                        assert!(
                            button.left >= work.left
                                && button.right <= work.right
                                && button.top >= work.top
                                && button.bottom <= work.bottom
                        );
                        assert!(button.right - button.left >= scaled(26, next));
                        assert!(button.bottom - button.top >= scaled(24, next));
                        if child == preview.state.controls.get().maximize {
                            let x = (button.right + button.left) / 2;
                            let y = (button.top + button.bottom) / 2;
                            let coords = x as u16 as u32 | ((y as u16 as u32) << 16);
                            if next == dpi {
                                eprintln!(
                                    "native maximize target ({x},{y}), {} × {} px",
                                    button.right - button.left,
                                    button.bottom - button.top
                                );
                            }
                            assert_eq!(
                                SendMessageW(hwnd, WM_NCHITTEST, 0, coords as LPARAM),
                                HTMAXBUTTON as isize,
                                "DPI {next}, ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }
}
