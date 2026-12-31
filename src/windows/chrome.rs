//! The preview keeps its normal resizable Win32 frame style, but the client
//! owns one caption row. Native window commands still handle move/size and Snap.
use super::*;
use windows_sys::Win32::{
    Foundation::SIZE,
    Graphics::{
        Dwm::*,
        Gdi::{
            CreatePen, DC_PEN, GetDC, GetTextExtentPoint32W, LineTo, MapWindowPoints, MoveToEx,
            NULL_BRUSH, PS_SOLID, ReleaseDC, RoundRect, SetDCPenColor,
        },
    },
    UI::{
        Controls::{
            MARGINS, NMHDR, NMTTDISPINFOW, TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS,
            TTM_ADDTOOLW, TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOANIMATE, TTS_NOFADE, TTS_NOPREFIX,
            TTTOOLINFOW, WM_MOUSELEAVE,
        },
        Input::KeyboardAndMouse::{
            GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
            TrackMouseEvent,
        },
        Shell::{DefSubclassProc, SetWindowSubclass},
    },
};

#[derive(Default)]
pub(super) struct Chrome {
    hot: Cell<HWND>,
    tracking: Cell<bool>,
    pressed: Cell<bool>,
    tooltip: Cell<HWND>,
    caption_width: Cell<i32>,
    restore: Cell<Option<(bool, bool)>>,
}

pub(super) fn height(s: &WindowState) -> i32 {
    scaled(HEADER_HEIGHT, s.dpi.get()).max(scaled(22, s.ui_dpi()))
}

fn controls(c: Controls) -> [HWND; 7] {
    [
        c.topmost, c.pin, c.open, c.more, c.minimize, c.maximize, c.close,
    ]
}

pub(super) fn install(hwnd: HWND, s: &WindowState) {
    // SAFETY: children and subclass lifetime are bound to the same owner.
    unsafe {
        for child in controls(s.controls.get()) {
            SetWindowSubclass(child, Some(button_proc), 1, 0);
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

// Create the tooltip only after pointer interaction, and take the label from
// the native button on demand so Pin, Unpin and topmost state never diverge.
fn tooltips(s: &WindowState) {
    if !s.chrome.tooltip.get().is_null() {
        return;
    }
    // SAFETY: the owned tooltip is automatically released with the preview.
    unsafe {
        let parent = s.hwnd.get();
        let tip = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            TOOLTIPS_CLASSW,
            null(),
            WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX | TTS_NOFADE | TTS_NOANIMATE,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            null_mut(),
            null(),
        );
        if tip.is_null() {
            return;
        }
        s.chrome.tooltip.set(tip);
        for child in controls(s.controls.get()) {
            let info = TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                hwnd: parent,
                uId: child as usize,
                lpszText: usize::MAX as *mut u16,
                ..Default::default()
            };
            SendMessageW(tip, TTM_ADDTOOLW, 0, (&raw const info) as isize);
        }
    }
}

fn hot(s: &WindowState, child: HWND) {
    let old = s.chrome.hot.replace(child);
    if old != child {
        for h in [old, child] {
            if !h.is_null() {
                // SAFETY: siblings are owned by this preview.
                unsafe {
                    InvalidateRect(h, null(), 0);
                }
            }
        }
    }
}
fn track(hwnd: HWND, nc: bool) {
    // SAFETY: initialized structure borrows a live window handle.
    unsafe {
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | if nc { TME_NONCLIENT } else { 0 },
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        TrackMouseEvent(&mut t);
    }
}

unsafe extern "system" fn button_proc(
    child: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _: usize,
    _: usize,
) -> isize {
    // SAFETY: this subclass is installed on this preview's native buttons only.
    unsafe {
        let parent = GetParent(child);
        if let Some(s) = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *const WindowState).as_ref() {
            let c = s.controls.get();
            if msg == WM_NCHITTEST {
                // Route maximize and resize borders to the parent for Win11 Snap.
                if (child == c.maximize && s.restore_window.get().is_none())
                    || is_border(hit_test(parent, s, l))
                {
                    return HTTRANSPARENT as isize;
                }
            } else if msg == WM_MOUSEMOVE && s.chrome.hot.get() != child {
                tooltips(s);
                track(child, false);
                hot(s, child);
            } else if msg == WM_MOUSELEAVE && s.chrome.hot.get() == child {
                hot(s, null_mut());
            }
        }
        DefSubclassProc(child, msg, w, l)
    }
}

fn local_point(hwnd: HWND, l: isize) -> POINT {
    // Packed desktop coordinates are signed on monitors above/left of primary.
    let mut p = POINT {
        x: l as i16 as i32,
        y: (l >> 16) as i16 as i32,
    };
    // SAFETY: p is a single writable point.
    unsafe {
        MapWindowPoints(null_mut(), hwnd, &mut p, 1);
    }
    p
}

fn border(x: i32, y: i32, w: i32, h: i32, b: i32) -> Option<u32> {
    let left = x < b;
    let right = x >= w - b;
    if y < b {
        return Some(if left {
            HTTOPLEFT
        } else if right {
            HTTOPRIGHT
        } else {
            HTTOP
        });
    }
    if y >= h - b {
        return Some(if left {
            HTBOTTOMLEFT
        } else if right {
            HTBOTTOMRIGHT
        } else {
            HTBOTTOM
        });
    }
    if left {
        Some(HTLEFT)
    } else if right {
        Some(HTRIGHT)
    } else {
        None
    }
}
fn is_border(code: u32) -> bool {
    (HTLEFT..=HTBOTTOMRIGHT).contains(&code)
}
fn hit_test(hwnd: HWND, s: &WindowState, l: isize) -> u32 {
    let p = local_point(hwnd, l);
    // SAFETY: rectangle is writable and hit tests refer to our client.
    unsafe {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        if s.restore_window.get().is_none()
            && IsZoomed(hwnd) == 0
            && let Some(edge) = border(p.x, p.y, rect.right, rect.bottom, scaled(5, s.dpi.get()))
        {
            return edge;
        }
        if p.y < height(s) {
            let child = ChildWindowFromPointEx(hwnd, p, CWP_SKIPINVISIBLE);
            if child == s.controls.get().maximize && !child.is_null() {
                return if s.restore_window.get().is_none() {
                    HTMAXBUTTON
                } else {
                    HTCLIENT
                };
            }
            if child == hwnd || child.is_null() {
                return HTCAPTION;
            }
        }
        HTCLIENT
    }
}

pub(super) fn message(hwnd: HWND, s: &WindowState, msg: u32, w: usize, l: isize) -> Option<isize> {
    // SAFETY: this is called by window_proc after validating its owner state.
    // The first rectangle is the proposed window rect for either WM_NCCALCSIZE form.
    unsafe {
        match msg {
            WM_NCCALCSIZE if l != 0 => {
                if IsZoomed(hwnd) != 0 && s.restore_window.get().is_none() {
                    let rect = &mut *(l as *mut RECT);
                    if let Some(info) =
                        monitor_info(MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST))
                    {
                        *rect = info.rcWork;
                    }
                }
                return Some(0);
            }
            WM_NCHITTEST => return Some(hit_test(hwnd, s, l) as isize),
            WM_NCACTIVATE => return Some(DefWindowProcW(hwnd, msg, w, -1)),
            WM_NCMOUSEMOVE => {
                let over = w == HTMAXBUTTON as usize;
                if over && !s.chrome.tracking.replace(true) {
                    track(hwnd, true);
                }
                if over || s.chrome.tracking.get() {
                    hot(
                        s,
                        if over {
                            s.controls.get().maximize
                        } else {
                            null_mut()
                        },
                    );
                }
                // DefWindowProc must see hover over HTMAXBUTTON for Snap Layouts.
            }
            WM_NCMOUSELEAVE => {
                s.chrome.tracking.set(false);
                if s.chrome.hot.get() == s.controls.get().maximize {
                    hot(s, null_mut());
                }
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if w == HTMAXBUTTON as usize => {
                SetCapture(hwnd);
                s.chrome.pressed.set(GetCapture() == hwnd);
                InvalidateRect(s.controls.get().maximize, null(), 0);
                return Some(0);
            }
            WM_MOUSEMOVE | WM_LBUTTONUP if s.chrome.pressed.get() => {
                let p = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                let max = s.controls.get().maximize;
                let over = ChildWindowFromPointEx(hwnd, p, CWP_SKIPINVISIBLE) == max;
                hot(s, if over { max } else { null_mut() });
                if msg == WM_LBUTTONUP {
                    ReleaseCapture();
                    if over {
                        run_command(hwnd, s, MAXIMIZE);
                    }
                }
                return Some(0);
            }
            WM_CAPTURECHANGED if s.chrome.pressed.replace(false) => {
                hot(s, null_mut());
                InvalidateRect(s.controls.get().maximize, null(), 0);
            }
            WM_NOTIFY if l != 0 && !s.chrome.tooltip.get().is_null() => {
                let header = &*(l as *const NMHDR);
                if header.hwndFrom == s.chrome.tooltip.get() && header.code == TTN_GETDISPINFOW {
                    let info = &mut *(l as *mut NMTTDISPINFOW);
                    GetWindowTextW(
                        info.hdr.idFrom as HWND,
                        info.szText.as_mut_ptr(),
                        info.szText.len() as i32,
                    );
                    return Some(0);
                }
            }
            _ => {}
        }
    }
    None
}

// Keep system material confined to the frame. A solid palette remains available
// when DWM or transparency is disabled, as well as under high contrast.
pub(super) fn backdrop(hwnd: HWND, s: &WindowState) {
    let material = if s.palette.get().is_some() {
        DWMSBT_MAINWINDOW
    } else {
        DWMSBT_NONE
    };
    // SAFETY: DWM reads the attribute data during these calls.
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&raw const material).cast(),
            size_of::<i32>() as u32,
        ) >= 0
        {
            let edge = i32::from(s.palette.get().is_some() && s.restore_window.get().is_none());
            DwmExtendFrameIntoClientArea(
                hwnd,
                &MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: edge,
                    cyBottomHeight: 0,
                },
            );
        }
    }
}

#[derive(Debug)]
struct Metrics {
    inset: i32,
    step: i32,
    system: i32,
    open: i32,
    minimize: i32,
    title_left: i32,
    title_width: i32,
}

fn metrics(width: i32, dpi: u32, minimize: bool, title: i32) -> Metrics {
    let compact = width < scaled(500, dpi);
    let px = |n| scaled(n, dpi);
    let inset = px(if compact { 6 } else { 12 });
    let step = px(if compact { 30 } else { 36 });
    let system = px(if compact { 34 } else { 44 });
    let min = width - system * (2 + i32::from(minimize));
    let open = min - px(8) - 2 * step;
    let start = inset + 2 * step + px(13);
    let end = open - px(10);
    let title_width = title.min((end - start).max(0));
    let title_left = ((width - title_width) / 2).clamp(start, (end - title_width).max(start));
    Metrics {
        inset,
        step,
        system,
        open,
        minimize: min,
        title_left,
        title_width,
    }
}

pub(super) fn title_changed(hwnd: HWND, s: &WindowState) {
    let child = s.controls.get().heading;
    if child.is_null() {
        return;
    }
    // Size the file drag target to its actual title. Empty caption space moves
    // the window rather than starting a file transfer.
    unsafe {
        let mut text = [0; 512];
        let n = GetWindowTextW(child, text.as_mut_ptr(), text.len() as i32);
        let mut extent = SIZE::default();
        let dc = GetDC(child);
        if !dc.is_null() {
            let old = SelectObject(dc, s.heading_font.get());
            GetTextExtentPoint32W(dc, text.as_ptr(), n, &mut extent);
            SelectObject(dc, old);
            ReleaseDC(child, dc);
        }
        s.chrome.caption_width.set(if extent.cx > 0 {
            extent.cx + scaled(12, s.dpi.get())
        } else {
            i32::MAX
        });
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let dpi = s.dpi.get();
        let m = metrics(
            r.right,
            dpi,
            s.options.get().show_in_taskbar && s.restore_window.get().is_none(),
            s.chrome.caption_width.get(),
        );
        let pad = scaled(5, dpi);
        MoveWindow(
            child,
            m.title_left,
            pad,
            m.title_width,
            height(s) - 2 * pad,
            1,
        );
    }
}
pub(super) fn layout(hwnd: HWND, s: &WindowState, width: i32) {
    let c = s.controls.get();
    if c.heading.is_null() || width <= 0 {
        return;
    }
    let dpi = s.dpi.get();
    let h = height(s);
    let fullscreen = s.restore_window.get().is_some();
    let minimize = s.options.get().show_in_taskbar && !fullscreen;
    let m = metrics(width, dpi, minimize, s.chrome.caption_width.get());
    let pad = scaled(5, dpi);
    // SAFETY: each HWND belongs to this live parent.
    unsafe {
        for (child, x) in [
            (c.topmost, m.inset),
            (c.pin, m.inset + m.step),
            (c.open, m.open),
            (c.more, m.open + m.step),
        ] {
            MoveWindow(child, x, pad, m.step - scaled(3, dpi), h - 2 * pad, 1);
        }
        MoveWindow(c.heading, m.title_left, pad, m.title_width, h - 2 * pad, 1);
        position_child(c.minimize, m.minimize, 0, m.system, h - 1, minimize);
        MoveWindow(c.maximize, width - m.system * 2, 0, m.system, h - 1, 1);
        MoveWindow(c.close, width - m.system, 0, m.system, h - 1, 1);
        let maximized = IsZoomed(hwnd) != 0;
        let key = (fullscreen, maximized);
        if s.chrome.restore.replace(Some(key)) != Some(key) {
            let caption = if fullscreen {
                s.labels.exit_fullscreen
            } else if maximized {
                s.labels.restore
            } else {
                s.labels.maximize
            };
            SetWindowTextW(c.maximize, wide(caption, false).as_ptr());
            announce(c.maximize);
            InvalidateRect(c.maximize, null(), 0);
        }
    }
}

pub(super) fn dividers(s: &WindowState, dc: HDC, width: i32) {
    let Some(palette) = s.palette.get() else {
        return;
    };
    let dpi = s.dpi.get();
    let m = metrics(
        width,
        dpi,
        s.options.get().show_in_taskbar && s.restore_window.get().is_none(),
        0,
    );
    // SAFETY: the caller owns the DC, restore its stock brush color.
    unsafe {
        let prev = SetDCBrushColor(dc, palette.rule);
        for x in [
            m.inset + 2 * m.step + scaled(5, dpi),
            m.minimize - scaled(4, dpi),
        ] {
            let r = RECT {
                left: x,
                right: x + scaled(1, dpi),
                top: height(s) / 2 - scaled(9, dpi),
                bottom: height(s) / 2 + scaled(9, dpi),
            };
            FillRect(dc, &r, GetStockObject(DC_BRUSH));
        }
        SetDCBrushColor(dc, prev);
    }
}

pub(super) unsafe fn paint(s: &WindowState, item: &DRAWITEMSTRUCT) {
    let id = item.CtlID as usize;
    let system = matches!(id, MINIMIZE | MAXIMIZE | CLOSE);
    let active = match id {
        TOPMOST => s.topmost.get(),
        PIN => s.pinned.get(),
        _ => false,
    };
    let hot = item.hwndItem == s.chrome.hot.get() || item.itemState & ODS_HOTLIGHT != 0;
    let down =
        item.itemState & ODS_SELECTED != 0 || (id == MAXIMIZE && s.chrome.pressed.get() && hot);
    let dc = item.hDC;
    let dpi = s.dpi.get();
    let px = |v| scaled(v, dpi);
    let r = item.rcItem;
    // SAFETY: the owner-draw DC is borrowed for this message. Restore all its
    // drawing objects and delete the temporary high-DPI pen after deselection.
    unsafe {
        let (base, bg, fg) = if let Some(p) = s.palette.get() {
            let (bg, fg) = match () {
                _ if id == CLOSE && (hot || down) => (rgb(197, 32, 46), 0xffffff),
                _ if down => (p.pressed, p.text),
                _ if active => (p.active, p.active_text),
                _ if hot => (p.hover, p.text),
                _ => (p.header, p.text),
            };
            (p.header, bg, fg)
        } else {
            let face = GetSysColor(COLOR_WINDOW);
            if active || down || hot {
                (
                    face,
                    GetSysColor(COLOR_HIGHLIGHT),
                    GetSysColor(COLOR_HIGHLIGHTTEXT),
                )
            } else {
                (face, face, GetSysColor(COLOR_WINDOWTEXT))
            }
        };
        let brush = GetStockObject(DC_BRUSH);
        let original = SetDCBrushColor(dc, if system { bg } else { base });
        FillRect(dc, &r, brush);
        let old_brush = SelectObject(dc, brush);
        let dcpen = GetStockObject(DC_PEN);
        let old_pen = SelectObject(dc, dcpen);
        let old_color = SetDCPenColor(dc, bg);
        if !system && bg != base {
            SetDCBrushColor(dc, bg);
            RoundRect(dc, r.left, r.top, r.right, r.bottom, px(10), px(10));
        }
        SelectObject(dc, GetStockObject(NULL_BRUSH));
        let pen = if px(1) > 1 {
            CreatePen(PS_SOLID, px(1), fg)
        } else {
            null_mut()
        };
        if !pen.is_null() {
            SelectObject(dc, pen);
        }
        SetDCPenColor(dc, fg);
        let x = |n: i32| r.right / 2 + n.signum() * px(n.abs());
        let y = |n: i32| r.bottom / 2 + n.signum() * px(n.abs());
        let line = |points: &[(i32, i32)]| {
            MoveToEx(dc, x(points[0].0), y(points[0].1), null_mut());
            for &(a, b) in &points[1..] {
                LineTo(dc, x(a), y(b));
            }
        };
        let rect = |l, t, a, b| {
            RoundRect(dc, x(l), y(t), x(a) + 1, y(b) + 1, px(3), px(3));
        };
        if matches!(id, 63 | 64) {
            let mut text = [0; 32];
            let len = GetWindowTextW(item.hwndItem, text.as_mut_ptr(), text.len() as i32);
            let old = SelectObject(dc, s.font.get());
            let mode = SetBkMode(dc, TRANSPARENT as i32);
            let color = SetTextColor(dc, fg);
            let mut bounds = r;
            DrawTextW(
                dc,
                text.as_mut_ptr(),
                len,
                &mut bounds,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SetTextColor(dc, color);
            SetBkMode(dc, mode);
            SelectObject(dc, old);
        }
        match id {
            TOPMOST => {
                rect(-8, -5, 8, 7);
                line(&[(-7, -8), (8, -8)]);
                line(&[(-4, 1), (0, -3), (4, 1)]);
                line(&[(0, -3), (0, 5)]);
            }
            PIN => {
                line(&[(-1, -7), (8, 2)]);
                line(&[(0, -6), (-4, -1), (-7, 0), (0, 7), (1, 4), (6, 0)]);
                line(&[(-4, 4), (-8, 8)]);
            }
            OPEN => {
                line(&[(-1, -6), (-7, -6), (-7, 7), (6, 7), (6, 1)]);
                line(&[(-2, 2), (7, -7)]);
                line(&[(1, -7), (7, -7), (7, -1)]);
            }
            MORE => {
                SetDCBrushColor(dc, fg);
                SelectObject(dc, brush);
                for offset in [-6, 0, 6] {
                    RoundRect(
                        dc,
                        x(offset - 1),
                        y(-1),
                        x(offset + 1) + 1,
                        y(1) + 1,
                        px(3),
                        px(3),
                    );
                }
            }
            MINIMIZE => line(&[(-5, 0), (6, 0)]),
            MAXIMIZE if s.restore_window.get().is_some() || IsZoomed(s.hwnd.get()) != 0 => {
                line(&[(-3, -3), (-3, -6), (6, -6), (6, 3), (3, 3)]);
                rect(-6, -3, 3, 6);
            }
            MAXIMIZE => rect(-5, -5, 5, 5),
            CLOSE => {
                line(&[(-5, -5), (6, 6)]);
                line(&[(-5, 5), (6, -6)]);
            }
            _ => {}
        }
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        SetDCPenColor(dc, old_color);
        SetDCBrushColor(dc, original);
        if !pen.is_null() {
            DeleteObject(pen);
        }
        if item.itemState & ODS_FOCUS != 0 {
            focus_ring(dc, s, r, px(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn title_and_window_controls_do_not_overlap() {
        for dpi in [96, 120, 144, 192, 240] {
            for minimize in [false, true] {
                for width in [376, 420, 500, 710, 1080, 1460] {
                    let w = scaled(width, dpi);
                    for title in [scaled(104, dpi), scaled(2400, dpi)] {
                        let m = metrics(w, dpi, minimize, title);
                        assert!(m.inset + 2 * m.step < m.title_left);
                        assert!(m.title_width >= scaled(85, dpi));
                        assert!(m.title_left + m.title_width < m.open);
                        assert!(m.open + 2 * m.step < m.minimize);
                        assert_eq!(m.minimize + (2 + i32::from(minimize)) * m.system, w);
                    }
                    let b = scaled(5, dpi);
                    assert_eq!(border(0, 0, w, w, b), Some(HTTOPLEFT));
                    assert_eq!(border(w - 1, w - 1, w, w, b), Some(HTBOTTOMRIGHT));
                    assert_eq!(border(w / 2, w / 2, w, w, b), None);
                }
            }
        }
    }

    #[test]
    fn caption_drawing_supports_system_color_fallback() {
        use windows_sys::Win32::Graphics::Gdi::{
            CreateBitmap, CreateCompatibleDC, DeleteDC, GetPixel,
        };
        let (tx, _) = std::sync::mpsc::channel();
        let ui = PreviewWindow::create(0, 85, tx, PreviewOptions::default()).unwrap();
        let state = &ui.state;
        // SAFETY: the dedicated memory surface is local to the test thread and
        // uses the same draw path as a real native owner-draw notification.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(120, 100, 1, 32, null());
            assert!(!dc.is_null() && !bitmap.is_null());
            let old = SelectObject(dc, bitmap);
            for dpi in [96, 144, 192] {
                state.dpi.set(dpi);
                for p in [Some(LIGHT), Some(DARK), None] {
                    state.palette.set(p);
                    let mut item = DRAWITEMSTRUCT {
                        CtlID: PIN as u32,
                        hwndItem: state.controls.get().pin,
                        hDC: dc,
                        rcItem: RECT {
                            left: 0,
                            top: 0,
                            right: scaled(32, dpi),
                            bottom: scaled(30, dpi),
                        },
                        ..Default::default()
                    };
                    paint(state, &item);
                    assert_eq!(
                        GetPixel(dc, 0, 0),
                        p.map_or_else(|| GetSysColor(COLOR_WINDOW), |palette| palette.header)
                    );
                    item.itemState = ODS_FOCUS;
                    paint(state, &item);
                    assert_ne!(
                        GetPixel(dc, 0, 0),
                        p.map_or_else(|| GetSysColor(COLOR_WINDOW), |palette| palette.header)
                    );
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }
}
