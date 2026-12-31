//! Native PDF controls. The bar reserves its row even while hidden to keep
//! page scale, pan and the pointer target stable during auto-hide.
use super::*;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Graphics::Gdi::{
        COLOR_GRAYTEXT, CreatePen, LineTo, MoveToEx, PS_SOLID, PtInRect, RoundRect, ScreenToClient,
    },
    UI::{
        Controls::ODS_DISABLED,
        Input::KeyboardAndMouse::{EnableWindow, GetFocus},
    },
};

const PREV: usize = 81;
const PAGE: usize = 82;
const NEXT: usize = 83;
const MINUS: usize = 84;
const ZOOM: usize = 85;
const PLUS: usize = 86;
const RESET: usize = 87;
const TIMER: usize = 0x50444642;
const TIMEOUT: Duration = Duration::from_millis(2200);

#[derive(Default)]
pub(super) struct Bar {
    children: Cell<Option<[HWND; 7]>>,
    area: Cell<RECT>,
    visible: Cell<bool>,
    last_input: Cell<Option<Instant>>,
}

fn create(state: &WindowState) -> Option<[HWND; 7]> {
    let mut controls = [null_mut(); 7];
    let labels = [
        "Previous page",
        "Page",
        "Next page",
        "Zoom out",
        "Zoom",
        "Zoom in",
        "Fit page",
    ];
    // SAFETY: the UI owner creates native child controls. Failed creation
    // releases any earlier children before returning to the More menu fallback.
    unsafe {
        for (i, name) in labels.into_iter().enumerate() {
            let id = PREV + i;
            let (class, style) = if matches!(id, PAGE | ZOOM) {
                (w!("STATIC"), SS_OWNERDRAW)
            } else {
                (w!("BUTTON"), WS_TABSTOP | BS_OWNERDRAW as u32)
            };
            controls[i] = CreateWindowExW(
                0,
                class,
                wide(name, false).as_ptr(),
                WS_CHILD | style,
                0,
                0,
                0,
                0,
                state.hwnd.get(),
                id as HMENU,
                null_mut(),
                null(),
            );
            if !controls[i].is_null() && !matches!(id, PAGE | ZOOM) {
                windows_sys::Win32::UI::Shell::SetWindowSubclass(controls[i], Some(pointer), 1, 0);
            }
            if controls[i].is_null() {
                for child in &controls[..i] {
                    DestroyWindow(*child);
                }
                return None;
            }
        }
    }
    Some(controls)
}

// A pointer click gives a native button focus. Return that focus to the
// page on actual mouse-up so the idle timer can hide the bar. Keyboard users
// keep their target, including when BM_CLICK synthesizes a mouse sequence.
unsafe extern "system" fn pointer(
    child: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _: usize,
    _: usize,
) -> isize {
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    // SAFETY: this subclass runs on the window's owning UI thread.
    unsafe {
        let parent = GetParent(child);
        let clicked = msg == WM_LBUTTONUP && l != 0 && GetFocus() == child;
        let result = DefSubclassProc(child, msg, w, l);
        if clicked && GetFocus() == child && GetParent(child) == parent {
            SetFocus(parent);
        }
        result
    }
}

fn clear(state: &WindowState) {
    let bar = &state.pdf_bar;
    let Some(children) = bar.children.take() else {
        return;
    };
    // SAFETY: detached from state before any synchronous callbacks.
    unsafe {
        if bar.last_input.take().is_some() {
            KillTimer(state.hwnd.get(), TIMER);
        }
        bar.visible.set(false);
        for h in children {
            DestroyWindow(h);
        }
        InvalidateRect(state.hwnd.get(), &bar.area.take(), 1);
    }
}

pub(super) fn focused(state: &WindowState) -> bool {
    // SAFETY: thread-local keyboard focus, compared with live children only.
    state
        .pdf_bar
        .children
        .get()
        .is_some_and(|controls| controls.contains(&unsafe { GetFocus() }))
}

fn show(state: &WindowState, visible: bool) {
    let bar = &state.pdf_bar;
    let Some(children) = bar.children.get() else {
        return;
    };
    if bar.visible.replace(visible) == visible {
        return;
    }
    // SAFETY: toggling this preview's own native controls never activates another window.
    unsafe {
        for h in children {
            ShowWindow(h, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        InvalidateRect(state.hwnd.get(), &bar.area.get(), 1);
    }
}

fn arm(state: &WindowState, wait: Duration) {
    // SAFETY: per-window timer with no callback. WM_TIMER is handled on the UI thread.
    if unsafe {
        SetTimer(
            state.hwnd.get(),
            TIMER,
            wait.as_millis().max(10) as u32,
            None,
        )
    } == 0
    {
        state.pdf_bar.last_input.set(None);
    }
}

pub(super) fn wake(state: &WindowState) {
    let bar = &state.pdf_bar;
    if bar.children.get().is_none() {
        return;
    }
    show(state, true);
    // Mouse moves update only a timestamp. Avoid repeated kernel timer resets.
    if bar.last_input.replace(Some(Instant::now())).is_none() {
        arm(state, TIMEOUT);
    }
}

pub(super) fn timeout(state: &WindowState, id: usize) -> bool {
    if id != TIMER {
        return false;
    }
    let bar = &state.pdf_bar;
    // SAFETY: the parent HWND owns this timer and the coordinate space of area.
    unsafe {
        KillTimer(state.hwnd.get(), TIMER);
        let Some(last) = bar.last_input.get() else {
            return true;
        };
        if let Some(remaining) = TIMEOUT.checked_sub(last.elapsed()) {
            arm(state, remaining);
        } else {
            bar.last_input.set(None);
            let mut pt = POINT::default();
            let hovering = GetCursorPos(&mut pt) != 0
                && ScreenToClient(state.hwnd.get(), &mut pt) != 0
                && PtInRect(&bar.area.get(), pt) != 0;
            if !focused(state) && !hovering {
                show(state, false);
            }
        }
    }
    true
}

pub(super) fn sync_zoom(state: &WindowState) {
    let Some(children) = state.pdf_bar.children.get() else {
        return;
    };
    let Some(zoom) = state.picture.borrow().as_ref().map(|p| p.zoom) else {
        return;
    };
    let caption = format!("{}%", (zoom * 100.0).round() as u32);
    // SAFETY: these are live HWNDs on their owning thread.
    unsafe {
        let label = children[ZOOM - PREV];
        SetWindowTextW(label, wide(&caption, false).as_ptr());
        EnableWindow(children[MINUS - PREV], (zoom > 0.125).into());
        EnableWindow(children[PLUS - PREV], (zoom < 8.0).into());
        InvalidateRect(label, null(), 0);
    }
    wake(state);
}

pub(super) fn update_page(state: &WindowState, current: u32, total: u32) {
    let Some(controls) = state.pdf_bar.children.get() else {
        return;
    };
    let caption = if total >= 1000 {
        format!("{current}/{total}")
    } else {
        format!("{current}  /  {total}")
    };
    // SAFETY: controls are UI-thread owned and survive this synchronous update.
    unsafe {
        SetWindowTextW(controls[PAGE - PREV], wide(&caption, false).as_ptr());
        EnableWindow(controls[0], (current > 1).into());
        EnableWindow(controls[NEXT - PREV], (current < total).into());
        InvalidateRect(controls[PAGE - PREV], null(), 0);
    }
}
pub(super) fn position(state: &WindowState, x: i32, y: i32, w: i32, h: i32) -> i32 {
    let bar = &state.pdf_bar;
    let Some((current, total)) = state.page.get().filter(|_| picture::full(state)) else {
        clear(state);
        return h;
    };
    // Compress the gaps first, then reduce the icon size on very narrow displays.
    let dpi = state.ui_dpi().min((w.max(0) as u32 * 96 / 294).max(72));
    let px = |v| scaled(v, dpi);
    let height = px(44);
    let width = w.min(px(378));
    let row = height + px(12);
    if h < row + px(44) || width < px(250) {
        clear(state);
        return h;
    }
    let controls = match bar.children.get() {
        Some(c) => c,
        None => {
            let Some(c) = create(state) else {
                return h;
            };
            bar.children.set(Some(c));
            c
        }
    };
    let left = x + (w - width) / 2;
    let bottom = y + h;
    let top = bottom - height;
    let area = RECT {
        left,
        top,
        right: left + width,
        bottom,
    };
    let old = bar.area.replace(area);
    update_page(state, current, total);
    let centers = [24, 85, 146, 193, 247, 302, 352];
    // SAFETY: the parent and children are UI-thread owned. Keep the caption
    // strings available as native names even when drawn as compact symbols.
    unsafe {
        for (i, hwnd) in controls.into_iter().enumerate() {
            let center = left + width * centers[i] / 378;
            let span = match PREV + i {
                PAGE => 92,
                ZOOM => 72,
                _ => 28,
            };
            let cw = width * span / 378;
            MoveWindow(
                hwnd,
                center - cw / 2,
                top + px(6),
                cw,
                height - 2 * px(6),
                1,
            );
            InvalidateRect(hwnd, null(), 0);
        }
        InvalidateRect(state.hwnd.get(), &old, 1);
        InvalidateRect(state.hwnd.get(), &area, 1);
    }
    sync_zoom(state);
    h - row
}

pub(super) fn command(state: &WindowState, id: usize) {
    let Some((n, total)) = state.page.get() else {
        return;
    };
    match id {
        PREV if n > 1 => {
            turn_page(state, true);
        }
        NEXT if n < total => {
            turn_page(state, false);
        }
        MINUS => picture::command(state, ZOOM_OUT),
        PLUS => picture::command(state, ZOOM_IN),
        RESET => picture::command(state, FIT),
        _ => return,
    }
    wake(state);
}

fn colors(state: &WindowState) -> (u32, u32, u32) {
    if let Some(p) = state.palette.get() {
        (p.header, p.text, p.rule)
    } else {
        // SAFETY: system colors are value queries.
        unsafe {
            (
                GetSysColor(COLOR_BTNFACE),
                GetSysColor(COLOR_BTNTEXT),
                GetSysColor(COLOR_BTNTEXT),
            )
        }
    }
}

pub(super) fn surface(state: &WindowState, dc: HDC) {
    if !state.pdf_bar.visible.get() {
        return;
    }
    let r = state.pdf_bar.area.get();
    let (bg, _, edge) = colors(state);
    let width = r.right - r.left;
    let height = r.bottom - r.top;
    let diameter = height * 26 / 44;
    // SAFETY: parent erase DC is live for this call. Restore selected GDI
    // objects before deleting the temporary pen.
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, edge);
        let old = SelectObject(dc, pen);
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let prev = SetDCBrushColor(dc, bg);
        RoundRect(dc, r.left, r.top, r.right, r.bottom, diameter, diameter);
        for offset in [175, 326] {
            let x = r.left + width * offset / 378;
            MoveToEx(dc, x, r.top + height / 3, null_mut());
            LineTo(dc, x, r.bottom - height / 3);
        }
        SetDCBrushColor(dc, prev);
        SelectObject(dc, brush);
        SelectObject(dc, old);
        DeleteObject(pen);
    }
}

pub(super) fn paint(state: &WindowState, item: &DRAWITEMSTRUCT) -> bool {
    let id = item.CtlID as usize;
    if !(PREV..=RESET).contains(&id) {
        return false;
    }
    let dc = item.hDC;
    let r = item.rcItem;
    let width = r.right - r.left;
    let height = r.bottom - r.top;
    let (mut bg, mut fg, _) = colors(state);
    // SAFETY: WM_DRAWITEM supplies the borrowed child DC. Saved objects and
    // colors are restored before returning to the system.
    unsafe {
        if item.itemState & ODS_DISABLED != 0 {
            fg = GetSysColor(COLOR_GRAYTEXT);
        }
        if item.itemState & ODS_SELECTED != 0 {
            bg = state
                .palette
                .get()
                .map_or_else(|| GetSysColor(COLOR_HIGHLIGHT), |p| p.pressed);
            if state.palette.get().is_none() {
                fg = GetSysColor(COLOR_HIGHLIGHTTEXT);
            }
        }
        let prev = SetDCBrushColor(dc, bg);
        FillRect(dc, &r, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, prev);
        if matches!(id, PAGE | ZOOM) {
            let mut buf = [0; 32];
            let len = GetWindowTextW(item.hwndItem, buf.as_mut_ptr(), buf.len() as _);
            let font = state.font.get();
            let old = SelectObject(
                dc,
                if font.is_null() {
                    GetStockObject(DEFAULT_GUI_FONT)
                } else {
                    font
                },
            );
            // A narrow work area can leave less space than the preferred
            // accessibility font requires. Only create a fitted font if needed.
            let mut measured = RECT::default();
            DrawTextW(
                dc,
                buf.as_mut_ptr(),
                len,
                &mut measured,
                windows_sys::Win32::Graphics::Gdi::DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            let fitted = if measured.right > width || measured.bottom > height {
                let preferred = scaled(13, state.ui_dpi());
                let cap = (preferred * width / measured.right.max(1))
                    .min(preferred * height / measured.bottom.max(1));
                let font = create_font(cap.max(7), FW_NORMAL);
                if !font.is_null() {
                    SelectObject(dc, font);
                }
                font
            } else {
                null_mut()
            };
            let old_fg = SetTextColor(dc, fg);
            let mode = SetBkMode(dc, TRANSPARENT as i32);
            let mut area = r;
            DrawTextW(
                dc,
                buf.as_mut_ptr(),
                len,
                &mut area,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SetBkMode(dc, mode);
            SetTextColor(dc, old_fg);
            SelectObject(dc, old);
            if !fitted.is_null() {
                DeleteObject(fitted);
            }
        } else {
            let pen = CreatePen(PS_SOLID, (height / 18).max(1), fg);
            let old = SelectObject(dc, pen);
            let cx = r.left + width / 2;
            let cy = r.top + height / 2;
            let unit = (height / 6).min(width / 4).max(2);
            let stroke = |x, y, a, b| {
                MoveToEx(dc, cx + x, cy + y, null_mut());
                LineTo(dc, cx + a, cy + b);
            };
            match id {
                PREV | NEXT => {
                    let dx = if id == PREV { unit / 2 } else { -unit / 2 };
                    stroke(dx, -unit, -dx, 0);
                    stroke(-dx, 0, dx, unit + 1);
                }
                MINUS | PLUS => {
                    stroke(-unit, 0, unit + 1, 0);
                    if id == PLUS {
                        stroke(0, -unit, 0, unit + 1);
                    }
                }
                RESET => {
                    for i in [-1, 1] {
                        for j in [-1, 1] {
                            let (x, y) = (i * (unit + 1), j * (unit + 1));
                            stroke(x, y, x - i * unit, y);
                            stroke(x, y, x, y - j * unit);
                        }
                    }
                }
                _ => {}
            }
            SelectObject(dc, old);
            DeleteObject(pen);
            if item.itemState & ODS_FOCUS != 0 {
                focus_ring(dc, state, r, scaled(2, state.dpi.get()));
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::{design::Image, pdf};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    fn page() -> Image {
        Image {
            frames: vec![(
                0,
                Bitmap {
                    width: 4,
                    height: 6,
                    thumbnail: true,
                    bgra: vec![255; 96],
                },
            )],
            loops: 0,
            opaque: true,
            metadata: String::new(),
        }
    }

    #[test]
    fn only_pdf_pages_own_controls_and_timer() {
        let (tx, rx) = std::sync::mpsc::channel();
        let window = PreviewWindow::create(0, 44, tx, PreviewOptions::default()).unwrap();
        let s = &window.state;
        window.set_picture(None, false, Some(page()));
        assert!(s.pdf_bar.children.get().is_none());
        let request = RequestId {
            window: 44,
            generation: 8,
        };
        window.set_actions(request, pdf::actions(1, 3));
        window.set_page(Some((1, 3)));
        window.set_picture(None, false, Some(page()));
        let controls = s.pdf_bar.children.get().unwrap();
        let text = |id: usize| {
            let mut buf = [0; 64];
            // SAFETY: all handles were created synchronously on this test thread.
            let n =
                unsafe { GetWindowTextW(controls[id - PREV], buf.as_mut_ptr(), buf.len() as _) };
            String::from_utf16_lossy(&buf[..n as usize])
        };
        assert_eq!(text(PAGE), "1  /  3");
        assert_eq!(text(ZOOM), "100%");
        assert!(s.pdf_bar.visible.get());
        assert!(s.pdf_bar.last_input.get().is_some());
        // SAFETY: the hidden test window owns the buttons and dispatches on this thread.
        unsafe {
            assert_eq!(IsWindowEnabled(controls[0]), 0);
            assert_ne!(IsWindowEnabled(controls[2]), 0);
            SendMessageW(controls[5], BM_CLICK, 0, 0);
            assert_eq!(text(ZOOM), "125%");
            SendMessageW(controls[6], BM_CLICK, 0, 0);
            assert_eq!(text(ZOOM), "100%");
            SendMessageW(controls[2], BM_CLICK, 0, 0);
        }
        assert_eq!(
            rx.try_recv(),
            Ok(PreviewEvent::Viewer(
                request,
                Action::Navigate {
                    target: sdk::NavigationTarget::Page { number: 2 }
                }
            ))
        );
        let mut old = RECT::default();
        // SAFETY: the test accesses only its own preview's controls.
        unsafe {
            GetClientRect(s.controls.get().art, &mut old);
            show(s, false);
            assert!(!s.pdf_bar.visible.get());
            SendMessageW(s.controls.get().art, WM_MOUSEMOVE, 0, 1);
            assert!(s.pdf_bar.visible.get());
            let mut new = RECT::default();
            GetClientRect(s.controls.get().art, &mut new);
            assert_eq!((old.right, old.bottom), (new.right, new.bottom));
        }
        window.set_page(None);
        window.set_picture(None, false, None);
        assert!(s.pdf_bar.children.get().is_none());
        assert!(s.pdf_bar.last_input.get().is_none());
        assert!(timeout(s, TIMER));
        assert!(!s.pdf_bar.visible.get());
    }
}
