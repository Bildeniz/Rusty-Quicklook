use super::*;
use crate::windows::table::Table;
use windows_sys::Win32::UI::{Controls::*, Input::KeyboardAndMouse::*};
type Pos = (usize, usize);

// Stable spreadsheet coordinates preserve the first record in both headered
// and headerless tables, with no type inference or hidden rows.
fn column_label(mut column: usize) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        column -= 1;
        letters.push((b'A' + (column % 26) as u8) as char);
        column /= 26;
    }
    letters.into_iter().rev().collect()
}
#[test]
fn spreadsheet_coordinates_keep_the_first_record() {
    assert_eq!(
        [1, 26, 27, 52, 703].map(column_label),
        ["A", "Z", "AA", "AZ", "AAA"]
    );
}

pub(super) struct Grid {
    table: Table,
    controls: [HWND; 7],
    colors: Cell<Option<(u32, u32)>>,
    start: Cell<Pos>,
    end: Cell<Pos>,
}
impl PreviewWindow {
    pub fn owns_enter(&self) -> bool {
        self.prompt_active()
            || self.state.grid.borrow().is_some()
            || self.state.web.borrow().is_some()
    }
    pub fn typing(&self) -> bool {
        // SAFETY: local focus query only.
        self.prompt_active()
            || self
                .state
                .grid
                .borrow()
                .as_ref()
                .is_some_and(|g| unsafe { g.controls[1..=4].contains(&GetFocus()) })
            || self.state.web.borrow().is_some()
    }
    pub fn set_table(&self, title: &str, table: Table) {
        let suffix = if table.clipped {
            " · Further data omitted"
        } else {
            ""
        };
        self.set_content(&format!("{title} · {} rows{suffix}", table.rows.len()), "");
        let state = &self.state;
        let hwnd = state.hwnd.get();
        if table.rows.is_empty() {
            self.set_content(title, "No complete rows within the preview limits.");
            return;
        }
        // SAFETY: all controls are owned by the preview on this thread.
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as _,
                dwICC: ICC_LISTVIEW_CLASSES,
            });
            let mut children = [null_mut(); 7];
            for (i, (class, label, style)) in [0usize, 6, 1, 2, 3, 4, 5].into_iter().zip([
                (
                    WC_LISTVIEWW,
                    w!("Table"),
                    LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_NOSORTHEADER,
                ),
                (w!("STATIC"), w!("Find"), SS_CENTERIMAGE | SS_NOPREFIX),
                (w!("EDIT"), w!(""), WS_BORDER | ES_AUTOHSCROLL as u32),
                (w!("BUTTON"), w!("Match case"), BS_AUTOCHECKBOX as u32),
                (w!("BUTTON"), w!("Previous"), BS_OWNERDRAW as u32),
                (w!("BUTTON"), w!("Next"), BS_OWNERDRAW as u32),
                (w!("STATIC"), w!(""), 0),
            ]) {
                children[i] = CreateWindowExW(
                    0,
                    class,
                    label,
                    WS_CHILD | if i >= 5 { 0 } else { WS_TABSTOP } | style,
                    0,
                    0,
                    1,
                    1,
                    hwnd,
                    (60 + i) as _,
                    null_mut(),
                    null(),
                );
                if children[i].is_null() {
                    for h in children.iter().filter(|h| !h.is_null()) {
                        DestroyWindow(*h);
                    }
                    self.set_content(title, "Table unavailable.");
                    return;
                }
            }
            let list = children[0];
            SendMessageW(
                children[1],
                EM_SETCUEBANNER,
                1,
                if table.clipped {
                    w!("Find (Ctrl+F) · Further data omitted")
                } else {
                    w!("Find in table (Ctrl+F)")
                } as _,
            );
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT) as _,
            );
            for i in 0..=table.width {
                let mut label = wide(
                    &if i == 0 {
                        "#".to_owned()
                    } else {
                        column_label(i)
                    },
                    false,
                );
                let col = LVCOLUMNW {
                    mask: LVCF_WIDTH | LVCF_TEXT,
                    cx: scaled(if i == 0 { 64 } else { 155 }, state.ui_dpi()),
                    pszText: label.as_mut_ptr(),
                    ..Default::default()
                };
                SendMessageW(list, LVM_INSERTCOLUMNW, i, (&raw const col) as _);
            }
            theme_list_header(list);
            let count = table.rows.len();
            let status = wide(
                &format!("{count} rows · {} columns{suffix}", table.width),
                false,
            );
            SetWindowTextW(children[5], status.as_ptr());
            state.grid.replace(Some(Grid {
                table,
                controls: children,
                colors: Cell::new(None),
                start: Cell::default(),
                end: Cell::default(),
            }));
            ShowWindow(state.controls.get().content, SW_HIDE);
            layout(hwnd, state);
            SendMessageW(list, LVM_SETITEMCOUNT, count, 0);
            SendMessageW(list, LVM_ENSUREVISIBLE, 0, 0);
            for h in children {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            if GetForegroundWindow() == hwnd && !self.toolbar_focus() {
                SetFocus(list);
            }
        }
    }
}
pub(super) fn focus_list(s: &WindowState) {
    let list = s.grid.borrow().as_ref().map(|g| g.controls[0]);
    if let Some(list) = list {
        // SAFETY: the grid child is owned by this preview on the focus thread.
        unsafe {
            SetFocus(list);
        }
    }
}
pub(super) fn close(s: &WindowState) {
    let g = s.grid.take();
    if let Some(g) = g {
        // SAFETY: restore the standard body on the owning UI thread.
        unsafe {
            ShowWindow(s.controls.get().content, SW_SHOWNOACTIVATE);
        }
        for h in g.controls {
            // SAFETY: removed from the state before synchronous destruction.
            unsafe {
                DestroyWindow(h);
            }
        }
    }
}
pub(super) fn position(s: &WindowState, r: RECT) {
    let Some(c) = s.grid.borrow().as_ref().map(|g| g.controls) else {
        return;
    };
    let w = r.right - r.left;
    let h = scaled(30, s.ui_dpi());
    let label_width = scaled(38, s.ui_dpi()).min(w / 6);
    let b = (w / 5).min(scaled(100, s.ui_dpi()));
    // SAFETY: controls belong to the current preview.
    unsafe {
        for (i, hwnd) in c.into_iter().enumerate() {
            SendMessageW(hwnd, WM_SETFONT, s.content_font.get() as _, 0);
            if i == 0 {
                MoveWindow(
                    hwnd,
                    r.left,
                    r.top + h,
                    w,
                    (r.bottom - r.top - 2 * h).max(1),
                    1,
                );
            } else if i == 5 {
                MoveWindow(hwnd, r.left, r.bottom - h + 3, w, h - 3, 1);
            } else if i == 6 {
                MoveWindow(hwnd, r.left, r.top, label_width, h, 1);
            } else if i == 1 {
                let pad = scaled(3, s.dpi.get());
                MoveWindow(
                    hwnd,
                    r.left + pad + label_width,
                    r.top + pad,
                    (w - 3 * b - 2 * pad - label_width).max(1),
                    h - 2 * pad,
                    1,
                );
            } else {
                MoveWindow(hwnd, r.right - (5 - i as i32) * b, r.top, b, h, 1);
            }
        }
        let (bg, fg) = s.palette.get().map_or_else(
            || (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT)),
            |p| (p.canvas, p.text),
        );
        let changed = s
            .grid
            .borrow()
            .as_ref()
            .is_some_and(|grid| grid.colors.replace(Some((bg, fg))) != Some((bg, fg)));
        if changed {
            // Native themed checkbox labels can remain black against a dark canvas.
            // Delegate to the system again immediately for high contrast.
            let dark = s.palette.get() == Some(DARK);
            SetWindowTheme(
                c[2],
                if dark { w!("") } else { null() },
                if dark { w!("") } else { null() },
            );
            for (msg, color) in [
                (LVM_SETBKCOLOR, bg),
                (LVM_SETTEXTBKCOLOR, bg),
                (LVM_SETTEXTCOLOR, fg),
            ] {
                SendMessageW(c[0], msg, 0, color as _);
            }
        }
    }
}
fn shift() -> bool {
    // SAFETY: thread input state.
    unsafe { GetKeyState(VK_SHIFT as i32) < 0 }
}
impl Grid {
    fn select(&self, p: Pos, extend: bool) {
        if !extend {
            self.start.set(p)
        }
        self.end.set(p);
        let h = self.controls[0];
        // SAFETY: synchronous messages use stack-owned rectangles.
        unsafe {
            SendMessageW(h, LVM_ENSUREVISIBLE, p.0, 0);
            let mut r = RECT {
                top: p.1 as i32 + 1,
                ..Default::default()
            };
            let mut client = RECT::default();
            if SendMessageW(h, LVM_GETSUBITEMRECT, p.0, (&raw mut r) as _) != 0 {
                GetClientRect(h, &mut client);
                let dx = if r.left < 0 {
                    r.left
                } else {
                    (r.right - client.right).max(0).min(r.left)
                };
                if dx != 0 {
                    SendMessageW(h, LVM_SCROLL, dx as _, 0);
                }
            }
            InvalidateRect(h, null(), 0);
        }
    }
}
pub(super) fn find(s: &WindowState, back: bool) {
    let guard = s.grid.borrow();
    let Some(g) = guard.as_ref() else { return };
    let mut buf = [0u16; 512];
    // SAFETY: bounded edit read and live checkbox.
    let (n, exact) = unsafe {
        (
            GetWindowTextW(g.controls[1], buf.as_mut_ptr(), 512),
            SendMessageW(g.controls[2], BM_GETCHECK, 0, 0) != 0,
        )
    };
    if n <= 0 {
        return;
    }
    let norm = |s: &str| {
        if exact {
            s.to_owned()
        } else {
            s.to_lowercase()
        }
    };
    let q = norm(&String::from_utf16_lossy(&buf[..n as usize]));
    let (row, col) = g.end.get();
    let len = g.table.rows.len();
    for i in 0..=len {
        let x = if back {
            (row + len - i) % len
        } else {
            (row + i) % len
        };
        let r = &g.table.rows[x];
        for j in 0..r.len() {
            let y = if back { r.len() - 1 - j } else { j };
            if i == 0 && (if back { y >= col } else { y <= col }) {
                continue;
            }
            if norm(&r[y]).contains(&q) {
                g.select((x, y), false);
                return;
            }
        }
    }
}
pub(super) fn shortcut(m: &MSG) -> bool {
    // SAFETY: validate the preview class before reading its private pointer.
    unsafe {
        let root = GetAncestor(m.hwnd, GA_ROOT);
        let mut name = [0; 64];
        let n = GetClassNameW(root, name.as_mut_ptr(), 64);
        if !name[..n.max(0) as usize]
            .iter()
            .copied()
            .eq(CLASS_NAME.encode_utf16())
        {
            return false;
        }
        let Some(s) = (GetWindowLongPtrW(root, GWLP_USERDATA) as *const WindowState).as_ref()
        else {
            return false;
        };
        if m.wParam == VK_RETURN as usize && s.prompt.get().is_some() {
            if m.lParam & (1 << 30) == 0 {
                password::submit(s);
            }
            return true;
        }
        if matches!(m.wParam as u16, VK_PRIOR | VK_NEXT)
            && turn_page(s, m.wParam == VK_PRIOR as usize)
        {
            return true;
        }
        let guard = s.grid.borrow();
        let Some(g) = guard.as_ref() else {
            return false;
        };
        let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
        let key = m.wParam as u16;
        if key == VK_RETURN && g.controls[2..=4].contains(&m.hwnd) {
            if m.lParam & (1 << 30) == 0 {
                PostMessageW(m.hwnd, BM_CLICK, 0, 0);
            }
            return true;
        }
        if ctrl && key == VK_F {
            SetFocus(g.controls[1]);
            return true;
        }
        if key == VK_F3 || key == VK_RETURN && m.hwnd == g.controls[1] {
            find(s, shift());
            return true;
        }
        if m.hwnd != g.controls[0] {
            return false;
        }
        let (r, c) = g.end.get();
        let rows = g.table.rows.len();
        let cols = g.table.width;
        match key {
            VK_A if ctrl => {
                g.start.set((0, 0));
                g.select((rows - 1, cols - 1), true);
            }
            VK_C if ctrl => {
                if let Some(text) = g.table.copy(g.start.get(), g.end.get()) {
                    use windows_sys::Win32::System::{DataExchange::*, Memory::*};
                    let data = wide(&text, false);
                    let h = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
                    let ptr = GlobalLock(h);
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast(), data.len());
                        GlobalUnlock(h);
                        if OpenClipboard(root) != 0 {
                            let ok = EmptyClipboard() != 0 && !SetClipboardData(13, h).is_null();
                            CloseClipboard();
                            if ok {
                                return true;
                            }
                        }
                    }
                    windows_sys::Win32::Foundation::GlobalFree(h);
                }
            }
            VK_LEFT => g.select((r, c.saturating_sub(1)), shift()),
            VK_RIGHT => g.select((r, (c + 1).min(cols - 1)), shift()),
            VK_UP => g.select((r.saturating_sub(1), c), shift()),
            VK_DOWN => g.select(((r + 1).min(rows - 1), c), shift()),
            _ => return false,
        }
        true
    }
}
pub(super) fn notify(s: &WindowState, l: isize) -> isize {
    let guard = s.grid.borrow();
    let Some(g) = guard.as_ref() else { return 0 };
    // SAFETY: WM_NOTIFY from our child has the layout indicated by its code.
    unsafe {
        let hdr = &*(l as *const NMHDR);
        if hdr.hwndFrom != g.controls[0] {
            return 0;
        }
        match hdr.code {
            LVN_GETDISPINFOW => {
                let item = &mut (*(l as *mut NMLVDISPINFOW)).item;
                if item.mask & LVIF_TEXT != 0 && !item.pszText.is_null() && item.cchTextMax > 0 {
                    let num = (item.iItem + 1).to_string();
                    let val = if item.iSubItem == 0 {
                        &num
                    } else {
                        g.table
                            .rows
                            .get(item.iItem as usize)
                            .and_then(|r| r.get(item.iSubItem as usize - 1))
                            .unwrap_or("")
                    };
                    let mut n = 0;
                    for u in val.encode_utf16().take(item.cchTextMax as usize - 1) {
                        item.pszText.add(n).write(u);
                        n += 1;
                    }
                    item.pszText.add(n).write(0);
                }
            }
            NM_CLICK => {
                let hit = &*(l as *const NMITEMACTIVATE);
                if hit.iItem >= 0 && hit.iSubItem >= 0 {
                    let row = hit.iItem as usize;
                    g.select((row, (hit.iSubItem - 1).max(0) as usize), shift());
                    if hit.iSubItem == 0 {
                        g.select((row, g.table.width - 1), true);
                    }
                }
            }
            NM_CUSTOMDRAW => {
                let d = &mut *(l as *mut NMLVCUSTOMDRAW);
                match d.nmcd.dwDrawStage {
                    CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as _,
                    CDDS_ITEMPREPAINT => return CDRF_NOTIFYSUBITEMDRAW as _,
                    stage if stage == CDDS_ITEMPREPAINT | CDDS_SUBITEM => {
                        d.nmcd.uItemState &= !CDIS_SELECTED;
                        d.clrTextBk = s
                            .palette
                            .get()
                            .map_or_else(|| GetSysColor(COLOR_WINDOW), |p| p.canvas);
                        d.clrText = s
                            .palette
                            .get()
                            .map_or_else(|| GetSysColor(COLOR_WINDOWTEXT), |p| p.text);
                        let (a, b) = g.start.get();
                        let (x, y) = g.end.get();
                        if (a.min(x)..=a.max(x)).contains(&d.nmcd.dwItemSpec)
                            && (b.min(y) + 1..=b.max(y) + 1).contains(&(d.iSubItem as usize))
                        {
                            d.clrTextBk = GetSysColor(COLOR_HIGHLIGHT);
                            d.clrText = GetSysColor(COLOR_HIGHLIGHTTEXT);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    0
}

#[test]
fn csv_toolbar_focus_survives_loading_and_returns_to_the_grid() {
    let table = crate::windows::table::parse(
        "one,two\nthree,four",
        "csv",
        false,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let ui = PreviewWindow::create(0, 23, tx, PreviewOptions::default()).unwrap();
    // SAFETY: test controls and focus are local to this thread's hidden window.
    unsafe {
        let pin = ui.state.controls.get().pin;
        SetFocus(pin);
        assert!(ui.toolbar_focus());
        ui.set_table("Table", table);
        assert_eq!(GetFocus(), pin);
        let controls = ui.state.grid.borrow().as_ref().unwrap().controls;
        let f6 = |hwnd| MSG {
            hwnd,
            message: WM_KEYDOWN,
            wParam: VK_F6 as usize,
            ..Default::default()
        };
        assert!(translate_dialog_message(&f6(pin)));
        assert_eq!(GetFocus(), controls[0]);
        assert!(translate_dialog_message(&f6(controls[0])));
        assert_eq!(GetFocus(), pin);
        // Render into a memory bitmap so this also works on a locked desktop.
        use windows_sys::Win32::Graphics::Gdi::{
            CreateBitmap, CreateCompatibleDC, DeleteDC, GetPixel, MapWindowPoints,
        };
        let parent = ui.state.hwnd.get();
        let mut r = RECT::default();
        GetWindowRect(controls[1], &mut r);
        MapWindowPoints(null_mut(), parent, (&raw mut r).cast(), 2);
        let (x, y) = (r.left + 8, r.top - 1);
        assert!(x > 0 && y > 0);
        let dc = CreateCompatibleDC(null_mut());
        let bitmap = CreateBitmap(x + 5, y + 5, 1, 32, null());
        assert!(!dc.is_null() && !bitmap.is_null());
        let old = SelectObject(dc, bitmap);
        let sample = |child| {
            SetFocus(child);
            paint_surfaces(parent, &ui.state, dc);
            GetPixel(dc, x, y)
        };
        let plain = sample(controls[0]);
        let focused = sample(controls[1]);
        let restored = sample(pin);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        assert_ne!(plain, focused);
        assert_eq!(plain, restored);
        for child in &controls[1..=4] {
            SetFocus(*child);
            assert!(ui.typing());
        }
        let check = controls[2];
        SetFocus(check);
        let enter = MSG {
            hwnd: check,
            message: WM_KEYDOWN,
            wParam: VK_RETURN as usize,
            ..Default::default()
        };
        assert!(translate_dialog_message(&enter));
        let mut click = MSG::default();
        assert_ne!(
            PeekMessageW(&mut click, check, BM_CLICK, BM_CLICK, PM_REMOVE),
            0
        );
        DispatchMessageW(&click);
        assert_ne!(SendMessageW(check, BM_GETCHECK, 0, 0), 0);
    }
}

#[test]
fn native_selection_search_and_release() {
    let table = crate::windows::table::parse(
        "one,two\nONE,three",
        "csv",
        false,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let ui = PreviewWindow::create(0, 22, tx, PreviewOptions::default()).unwrap();
    ui.set_table("Table", table);
    {
        let s = &ui.state;
        let guard = s.grid.borrow();
        let g = guard.as_ref().unwrap();
        // SAFETY: test owns controls.
        unsafe {
            SetWindowTextW(g.controls[1], w!("one"));
        }
        find(s, false);
        assert_eq!(g.end.get(), (1, 0));
        unsafe {
            SendMessageW(g.controls[2], BM_SETCHECK, 1, 0);
        }
        find(s, true);
        assert_eq!(g.end.get(), (0, 0));
        g.select((1, 1), true);
        assert_eq!(
            g.table.copy(g.start.get(), g.end.get()).unwrap(),
            "one\ttwo\r\nONE\tthree\r\n"
        );
    }
    ui.set_content("Test", "");
    assert!(ui.state.grid.borrow().is_none());
}

// Retain a native header for column sizing, scrolling and accessibility.
// Only override the dark surface. The system paints high-contrast headers.
pub(super) fn theme_list_header(list: HWND) {
    // SAFETY: this list is a direct child of the preview on the UI thread.
    unsafe {
        let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        if !header.is_null() {
            windows_sys::Win32::UI::Shell::SetWindowSubclass(header, Some(header_paint), 1, 0);
        }
    }
}
unsafe extern "system" fn header_paint(
    header: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _: usize,
    _: usize,
) -> isize {
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetClipBox, PAINTSTRUCT};
    // SAFETY: the native header belongs to a direct child list. The supplied
    // print DC is borrowed; BeginPaint is always balanced for regular drawing.
    unsafe {
        if matches!(msg, WM_PAINT | WM_PRINTCLIENT | WM_PRINT)
            && let Some(s) = (GetWindowLongPtrW(GetParent(GetParent(header)), GWLP_USERDATA)
                as *const WindowState)
                .as_ref()
            && s.palette.get() == Some(DARK)
        {
            let mut paint = PAINTSTRUCT::default();
            let dc = if msg == WM_PAINT {
                BeginPaint(header, &mut paint)
            } else {
                w as HDC
            };
            let mut bounds = RECT::default();
            if !dc.is_null() && GetClipBox(dc, &mut bounds) > 0 {
                let mut client = RECT::default();
                GetClientRect(header, &mut client);
                bounds.left = bounds.left.max(0);
                bounds.right = bounds.right.min(client.right);
                bounds.top = bounds.top.max(0);
                bounds.bottom = bounds.bottom.min(client.bottom);
                let brush = GetStockObject(DC_BRUSH);
                let bg = SetDCBrushColor(dc, DARK.header);
                FillRect(dc, &bounds, brush);
                SetDCBrushColor(dc, DARK.rule);
                let fg = SetTextColor(dc, DARK.text);
                let mode = SetBkMode(dc, TRANSPARENT as i32);
                let old = SelectObject(dc, s.font.get());
                let mut buf = [0u16; 64];
                let mut item = HDITEMW {
                    mask: HDI_TEXT,
                    pszText: buf.as_mut_ptr(),
                    cchTextMax: buf.len() as _,
                    ..Default::default()
                };
                let count = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0).clamp(0, 513);
                for col in 0..count {
                    let mut r = RECT::default();
                    if SendMessageW(header, HDM_GETITEMRECT, col as usize, (&raw mut r) as _) == 0
                        || r.left >= bounds.right
                    {
                        break;
                    }
                    if r.right <= bounds.left {
                        continue;
                    }
                    if SendMessageW(header, HDM_GETITEMW, col as usize, (&raw mut item) as _) == 0 {
                        continue;
                    }
                    FillRect(
                        dc,
                        &RECT {
                            left: r.right - 1,
                            ..r
                        },
                        brush,
                    );
                    r.left += scaled(6, s.dpi.get());
                    DrawTextW(
                        dc,
                        buf.as_mut_ptr(),
                        -1,
                        &mut r,
                        DT_VCENTER
                            | DT_SINGLELINE
                            | DT_NOPREFIX
                            | windows_sys::Win32::Graphics::Gdi::DT_END_ELLIPSIS,
                    );
                }
                SelectObject(dc, old);
                SetTextColor(dc, fg);
                SetBkMode(dc, mode);
                SetDCBrushColor(dc, bg);
            }
            if msg == WM_PAINT {
                EndPaint(header, &paint);
            }
            return 0;
        }
        windows_sys::Win32::UI::Shell::DefSubclassProc(header, msg, w, l)
    }
}
