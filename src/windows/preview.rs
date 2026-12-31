use super::{shell_art::Bitmap, viewers::MenuAction};
use rusty_quicklook::{
    controller::RequestId,
    sdk::{self, Action},
};
use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{OnceLock, mpsc::Sender};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, CreateFontW, CreateSolidBrush, DC_BRUSH, DEFAULT_CHARSET, DEFAULT_GUI_FONT,
    DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, FW_NORMAL,
    FW_SEMIBOLD, FillRect, FrameRect, GetMonitorInfoW, GetStockObject, GetSysColor,
    GetSysColorBrush, HBRUSH, HDC, HFONT, HMONITOR, InflateRect, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, SelectObject,
    SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::SystemServices::{
    SS_CENTER, SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX, SS_NOTIFY, SS_OWNERDRAW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_LINEINDEX, EM_SCROLLCARET, EM_SETMARGINS, EM_SETSEL, ODS_FOCUS,
    ODS_HOTLIGHT, ODS_SELECTED, ODT_BUTTON,
};
use windows_sys::Win32::UI::Controls::{EM_GETLINECOUNT, ShowScrollBar};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_TAB};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::w;

#[path = "archive_list.rs"]
mod archive_list;
#[path = "chrome.rs"]
mod chrome;
#[path = "grid.rs"]
mod grid;
#[path = "locale.rs"]
mod locale;
#[cfg(test)]
#[path = "ownership_tests.rs"]
mod ownership_tests;
#[path = "password.rs"]
mod password;
#[path = "pdf_bar.rs"]
mod pdf_bar;
#[path = "picture.rs"]
mod picture;
#[path = "text.rs"]
mod text;
pub(crate) use text::simple_markdown;
#[path = "web.rs"]
mod web;
use locale::Labels;
use rusty_quicklook::settings::TextSettings;

const CLASS_NAME: &str = "RustyQuicklook.NativePreview";
const CLASS_NAME_WIDE: *const u16 = w!("RustyQuicklook.NativePreview");
const HEADER_HEIGHT: i32 = 40;
const MINIMIZE: usize = 22;

#[derive(Clone, Copy, PartialEq)]
struct Palette {
    header: u32,
    canvas: u32,
    text: u32,
    rule: u32,
    hover: u32,
    pressed: u32,
    active: u32,
    active_text: u32,
}

const LIGHT: Palette = Palette {
    header: rgb(250, 251, 252),
    canvas: rgb(255, 255, 255),
    text: rgb(34, 43, 57),
    rule: rgb(216, 222, 231),
    hover: rgb(231, 237, 245),
    pressed: rgb(218, 227, 239),
    active: rgb(220, 235, 255),
    active_text: rgb(24, 65, 126),
};

const DARK: Palette = Palette {
    header: rgb(37, 41, 47),
    canvas: rgb(25, 28, 32),
    text: rgb(230, 236, 245),
    rule: rgb(56, 63, 72),
    hover: rgb(48, 60, 77),
    pressed: rgb(60, 74, 95),
    active: rgb(33, 72, 104),
    active_text: rgb(131, 206, 255),
};

const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    red as u32 | (green as u32) << 8 | (blue as u32) << 16
}

const OPEN: usize = 1;
const PIN: usize = 2;
const MORE: usize = 3;
const OPEN_WITH: usize = 4;
const COPY_PATH: usize = 5;
const SHARE: usize = 6;
const RELOAD: usize = 7;
const TOPMOST: usize = 8;
const MAXIMIZE: usize = 9;
const FULLSCREEN: usize = 10;
const CLOSE: usize = 11;
const ART: usize = 12;
const HYDRATE: usize = 13;
const ZOOM_IN: usize = 14;
const ZOOM_OUT: usize = 15;
const FIT: usize = 16;
const INVERT: usize = 17;
const COPY_IMAGE: usize = 18;
const SAVE_IMAGE: usize = 19;
const FIRST_VIEWER_ACTION: usize = 100;
const CHECK_FOCUS: u32 = WM_APP + 21;
const FOCUS_PASSWORD: u32 = WM_APP + 22;

pub type WindowId = u64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewEvent {
    Unlock(RequestId),
    Playback(RequestId, &'static str),
    MediaStatus(RequestId, bool),
    External(RequestId, String),
    WebReady(RequestId),
    TextOptions(RequestId, TextSettings),
    Close(WindowId),
    Pin(WindowId),
    Viewer(RequestId, Action),
    Share(RequestId),
    DragFile(RequestId),
    Hydrate(RequestId),
    Fullscreen(WindowId),
    Closed(WindowId),
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewOptions {
    pub sizing: Sizing,
    pub tray_owner: isize,
    pub topmost: bool,
    pub focus_on_open: bool,
    pub show_in_taskbar: bool,
    pub close_on_lost_focus: bool,
    pub show_transition: bool,
    pub show_reload: bool,
    pub theme: rusty_quicklook::settings::Theme,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            sizing: Sizing::Standard,
            tray_owner: 0,
            topmost: true,
            focus_on_open: false,
            show_in_taskbar: false,
            close_on_lost_focus: false,
            show_transition: true,
            show_reload: false,
            theme: rusty_quicklook::settings::Theme::System,
        }
    }
}

pub struct PreviewWindow {
    // The callback borrows this allocation until WM_NCDESTROY. Rc keeps the window
    // owner on the thread that created it and the allocation at a stable address.
    state: Rc<WindowState>,
}

#[derive(Clone, Copy, Default)]
struct Controls {
    open: HWND,
    pin: HWND,
    topmost: HWND,
    more: HWND,
    minimize: HWND,
    maximize: HWND,
    close: HWND,
    heading: HWND,
    item_name: HWND,
    art: HWND,
    content: HWND,
}

#[derive(Clone, Copy)]
struct RestoreWindow {
    style: i32,
    placement: WINDOWPLACEMENT,
}

struct WindowState {
    id: WindowId,
    request: Cell<RequestId>,
    actions: RefCell<Vec<MenuAction>>,
    page: Cell<Option<(u32, u32)>>,
    pdf_bar: pdf_bar::Bar,
    chrome: chrome::Chrome,
    animation: Cell<usize>,
    picture: RefCell<Option<picture::Picture>>,
    online: Cell<bool>,
    thread_id: u32,
    sink: Sender<PreviewEvent>,
    options: Cell<PreviewOptions>,
    labels: &'static Labels,
    hwnd: Cell<HWND>,
    web: RefCell<Option<Rc<web::Session>>>,
    prompt: Cell<Option<[HWND; 3]>>,
    secret: RefCell<Option<super::pdf::Password>>,
    grid: RefCell<Option<grid::Grid>>,
    browser: RefCell<Option<archive_list::Browser>>,
    reader: RefCell<Option<text::Reader>>,
    controls: Cell<Controls>,
    font: Cell<HFONT>,
    heading_font: Cell<HFONT>,
    content_font: Cell<HFONT>,
    name_font: Cell<HFONT>,
    palette: Cell<Option<Palette>>,
    surface: Cell<HBRUSH>,
    content_surface: Cell<HBRUSH>,
    dpi: Cell<u32>,
    text_scale: Cell<u32>,
    topmost: Cell<bool>,
    pinned: Cell<bool>,
    ready: Cell<bool>,
    active: Cell<bool>,
    restore_window: Cell<Option<RestoreWindow>>,
}

impl WindowState {
    fn ui_dpi(&self) -> u32 {
        self.dpi.get() * self.text_scale.get() / 100
    }
    fn pdf_background(&self) -> Option<u32> {
        (self.page.get().is_some() && self.palette.get() == Some(LIGHT))
            .then_some(rgb(230, 234, 237))
    }

    fn announce_topmost(&self) {
        let button = self.controls.get().topmost;
        let caption = if self.topmost.get() {
            self.labels.topmost_on
        } else {
            self.labels.topmost_off
        };
        // SAFETY: the controls are native buttons on the owner thread.
        unsafe {
            SetWindowTextW(button, wide(caption, false).as_ptr());
            announce(button);
        }
    }
}
fn announce(hwnd: HWND) {
    // SAFETY: sends an accessibility notification for the control itself.
    unsafe {
        windows_sys::Win32::UI::Accessibility::NotifyWinEvent(
            EVENT_OBJECT_NAMECHANGE,
            hwnd,
            OBJID_CLIENT,
            0,
        )
    }
}
fn text_scale() -> u32 {
    let mut value = 100u32;
    let mut size = 4;
    // SAFETY: request a DWORD into a DWORD-sized buffer.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Accessibility"),
            w!("TextScaleFactor"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        );
    }
    value.clamp(100, 225)
}
fn motion_allowed() -> bool {
    let mut enabled = 0i32;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes a BOOL.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) != 0
            && enabled != 0
    }
}
fn update_motion(hwnd: HWND, state: &WindowState) {
    let motion = motion_allowed();
    let disable = i32::from(!motion || !state.options.get().show_transition);
    // SAFETY: DWM copies the BOOL during this call.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&raw const disable).cast(),
            size_of::<i32>() as u32,
        );
    }
    if !motion
        && let Ok(mut picture) = state.picture.try_borrow_mut()
        && let Some(p) = picture.as_mut()
    {
        p.playing = false;
        let id = state.animation.get();
        if id != 0 {
            unsafe {
                KillTimer(hwnd, id);
            }
        }
    }
}

impl PreviewWindow {
    pub fn toolbar_focus(&self) -> bool {
        let controls = self.state.controls.get();
        let focus = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        !focus.is_null()
            && ([
                controls.open,
                controls.more,
                controls.topmost,
                controls.pin,
                controls.maximize,
                controls.minimize,
                controls.close,
            ]
            .contains(&focus)
                || pdf_bar::focused(&self.state))
    }
    pub fn invoke_focused_button(&self) {
        if self.toolbar_focus() {
            unsafe {
                let focus = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus();
                PostMessageW(focus, BM_CLICK, 0, 0);
            }
        }
    }
    pub fn create(
        origin: isize,
        id: WindowId,
        sink: Sender<PreviewEvent>,
        options: PreviewOptions,
    ) -> io::Result<Self> {
        // SAFETY: the process module handle is borrowed for the lifetime of the program.
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        ensure_class(instance)?;

        // SAFETY: Win32 accepts a null or invalid HWND and returns a zero DPI for it.
        let dpi = unsafe { dpi_for_window(origin as HWND) };
        let state = Rc::new(WindowState {
            id,
            request: Cell::new(RequestId {
                window: id,
                generation: 0,
            }),
            actions: RefCell::default(),
            page: Cell::new(None),
            pdf_bar: Default::default(),
            chrome: Default::default(),
            animation: Cell::new(0),
            picture: RefCell::default(),
            online: Cell::new(false),
            // SAFETY: the owner of the preview is the calling thread.
            thread_id: unsafe { GetCurrentThreadId() },
            sink,
            options: Cell::new(options),
            labels: Labels::current(),
            hwnd: Cell::new(null_mut()),
            web: RefCell::new(None),
            prompt: Cell::new(None),
            secret: RefCell::new(None),
            grid: RefCell::new(None),
            browser: RefCell::new(None),
            reader: RefCell::new(None),
            controls: Cell::new(Controls::default()),
            font: Cell::new(null_mut()),
            heading_font: Cell::new(null_mut()),
            content_font: Cell::new(null_mut()),
            name_font: Cell::new(null_mut()),
            palette: Cell::new(None),
            surface: Cell::new(null_mut()),
            content_surface: Cell::new(null_mut()),
            dpi: Cell::new(dpi),
            text_scale: Cell::new(text_scale()),
            topmost: Cell::new(options.topmost),
            pinned: Cell::new(false),
            ready: Cell::new(false),
            active: Cell::new(false),
            restore_window: Cell::new(None),
        });

        // A tool window loses the native maximize button and Snap hit testing.
        // Use the hidden tray owner to omit a taskbar entry while keeping a
        // normal caption. Without a taskbar button there is no minimize target.
        let (owner, taskbar_style, style) = if options.show_in_taskbar {
            (null_mut(), WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW)
        } else {
            (
                options.tray_owner as HWND,
                0,
                WS_OVERLAPPEDWINDOW & !WS_MINIMIZEBOX,
            )
        };
        let mut ex_style = WS_EX_CONTROLPARENT | taskbar_style;
        if options.topmost {
            ex_style |= WS_EX_TOPMOST;
        }

        // SAFETY: class, title, and state pointer stay valid through CreateWindowExW.
        // On success the returned owner retains the state until DestroyWindow returns.
        let hwnd = unsafe {
            let (x, y, width, height) = initial_bounds(origin as HWND, dpi, options.sizing);
            CreateWindowExW(
                ex_style,
                CLASS_NAME_WIDE,
                w!("Rusty Quicklook"),
                style | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                owner,
                null_mut(),
                instance,
                Rc::as_ptr(&state).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }

        let window = Self { state };
        // SAFETY: this thread owns hwnd and all of the child controls created here.
        unsafe {
            window
                .state
                .controls
                .set(create_controls(hwnd, instance, window.state.labels)?);
            windows_sys::Win32::UI::Shell::SetWindowSubclass(
                window.state.controls.get().art,
                Some(picture::mouse),
                1,
                0,
            );
            for child in [
                window.state.controls.get().heading,
                window.state.controls.get().item_name,
            ] {
                windows_sys::Win32::UI::Shell::SetWindowSubclass(child, Some(file_mouse), 1, 0);
            }
            finish_initial_placement(hwnd, &window.state, dpi);
            chrome::install(hwnd, &window.state);
            apply_theme(hwnd, &window.state);
            window.state.announce_topmost();
            update_motion(hwnd, &window.state);
            update_fonts(&window.state);
            layout(hwnd, &window.state);
        }
        window.state.ready.set(true);
        Ok(window)
    }

    pub fn activate_interactive(&self, origin: isize) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        // SAFETY: only the UI owner activates this live preview. Never take
        // focus from a window that replaced the original foreground.
        unsafe {
            let previous = GetForegroundWindow();
            if previous != hwnd && previous as isize == origin && !previous.is_null() {
                SetForegroundWindow(hwnd);
                // The shell can still own keyboard input after asynchronous loading.
                // Share its input queue only for activation, never while waiting for input.
                if GetForegroundWindow() == previous {
                    use windows_sys::Win32::System::Threading::AttachThreadInput;
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
                    let other = GetWindowThreadProcessId(previous, null_mut());
                    let current = GetCurrentThreadId();
                    if other != 0 && other != current && AttachThreadInput(current, other, 1) != 0 {
                        if GetForegroundWindow() == previous {
                            SetForegroundWindow(hwnd);
                            SetActiveWindow(hwnd);
                        }
                        AttachThreadInput(current, other, 0);
                    }
                }
            }
        }
    }

    pub fn hwnd(&self) -> isize {
        self.state.hwnd.get() as isize
    }

    pub fn flush_paint(&self) -> bool {
        // SAFETY: only called on the UI thread for a live preview during profiling.
        unsafe {
            IsWindowVisible(self.hwnd() as HWND) != 0
                && RedrawWindow(
                    self.hwnd() as HWND,
                    null(),
                    null_mut(),
                    RDW_ALLCHILDREN | RDW_UPDATENOW,
                ) != 0
        }
    }
    pub fn show(&self) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        // SAFETY: the state owns hwnd and these operations stay on the owner thread.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                let show = if self.state.options.get().focus_on_open {
                    SW_SHOWNORMAL
                } else {
                    SW_SHOWNOACTIVATE
                };
                ShowWindow(hwnd, show);
            }
            if self.state.options.get().focus_on_open {
                SetForegroundWindow(hwnd);
                if GetForegroundWindow() == hwnd {
                    SetFocus(self.state.controls.get().content);
                }
            }
        }
    }

    pub fn confirm_link(&self, u: String) {
        web::confirm(self.state.hwnd.get(), u)
    }
    pub fn has_page(&self, n: u32) -> bool {
        self.state.actions.borrow().iter().any(|a|matches!(a.action,Action::Navigate{target:sdk::NavigationTarget::Page{number}} if n==number))
    }
    pub fn set_actions(&self, request: RequestId, actions: Vec<MenuAction>) {
        debug_assert_eq!(self.state.id, request.window);
        self.state.request.set(request);
        self.state.actions.replace(actions);
    }

    pub fn is_online_only(&self) -> bool {
        self.state.online.get()
    }

    // Page turns retain the native window, zoom and focus. Only replace the
    // pixels and status, avoiding relayout and synchronous redraws of 16 HWNDs.
    pub fn turn_to(&self, title: &str, page: (u32, u32), image: super::design::Image) -> bool {
        let s = &self.state;
        let Some(mut next) = picture::Picture::image(image) else {
            return false;
        };
        if let Some(old) = s.picture.borrow().as_ref() {
            next.zoom = old.zoom;
            next.light = old.light;
        }
        s.picture.replace(Some(next));
        s.page.set(Some(page));
        let (current, total) = page;
        pdf_bar::update_page(s, current, total);
        pdf_bar::wake(s);
        let caption = wide(&format!("Page {current} of {total}  ·  {title}"), false);
        // SAFETY: the controller accepted this generation on the UI thread.
        unsafe {
            InvalidateRect(s.controls.get().art, null(), 0);
            SetWindowTextW(s.hwnd.get(), caption.as_ptr());
        }
        true
    }
    pub fn set_page(&self, page: Option<(u32, u32)>) {
        self.state.page.set(page);
    }
    pub fn showing_pdf(&self) -> bool {
        self.state.page.get().is_some()
    }

    pub fn set_picture(
        &self,
        bitmap: Option<Bitmap>,
        online: bool,
        image: Option<super::design::Image>,
    ) {
        self.state.online.set(online);
        let previous = self.state.picture.replace(
            image
                .and_then(picture::Picture::image)
                .or_else(|| bitmap.and_then(picture::Picture::new)),
        );
        picture::schedule(&self.state);
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() && (previous.is_some() || self.state.picture.borrow().is_some()) {
            // SAFETY: both children and their parent are owned by this UI thread.
            unsafe {
                layout(hwnd, &self.state);
                InvalidateRect(hwnd, null(), 1);
            }
        }
    }

    pub fn set_progress(&self, text: &str) {
        let text = wide(text, true);
        if !self.state.hwnd.get().is_null() {
            // SAFETY: the live HWND owns this edit and the buffer is terminated.
            unsafe { SetWindowTextW(self.state.controls.get().content, text.as_ptr()) };
        }
    }

    pub fn go_to_line(&self, number: u32) -> bool {
        let Some(index) = number.checked_sub(1) else {
            return false;
        };
        let content = self.state.controls.get().content;
        // SAFETY: the control is owned by this thread. An invalid line returns -1.
        unsafe {
            let start = SendMessageW(content, EM_LINEINDEX, index as usize, 0);
            if start >= 0 {
                SendMessageW(content, EM_SETSEL, start as usize, start);
                SendMessageW(content, EM_SCROLLCARET, 0, 0);
                return true;
            }
        }
        false
    }

    pub fn set_text(&self, title: &str, body: String, settings: TextSettings) {
        self.set_content(title, "");
        if !text::open(&self.state, title, body, settings, false) {
            self.set_content(title, "Text viewer unavailable.");
        }
    }

    pub fn set_content(&self, title: &str, text: &str) {
        if self.state.web.take().is_some() {
            // SAFETY: restore the fallback before handing the window to another viewer.
            unsafe {
                ShowWindow(self.state.controls.get().content, SW_SHOWNOACTIVATE);
            }
        }
        password::close(&self.state);
        grid::close(&self.state);
        archive_list::close(&self.state);
        text::close(&self.state);
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let controls = self.state.controls.get();
        let has_picture = self.state.picture.borrow().is_some();
        let text = if has_picture {
            text.strip_prefix(title)
                .and_then(|s| s.strip_prefix("\r\n\r\n"))
                .unwrap_or(text)
        } else {
            text
        };
        let title = wide(
            if title.is_empty() {
                self.state.labels.heading
            } else {
                title
            },
            false,
        );
        let caption = self.state.page.get().map(|(n, total)| {
            wide(
                &format!(
                    "Page {n} of {total}  ·  {}",
                    String::from_utf16_lossy(&title[..title.len() - 1])
                ),
                false,
            )
        });
        let text = wide(text, true);
        // SAFETY: child controls and the strings live through these synchronous calls.
        unsafe {
            SetWindowTextW(hwnd, caption.as_ref().unwrap_or(&title).as_ptr());
            SetWindowTextW(controls.heading, title.as_ptr());
            chrome::title_changed(hwnd, &self.state);
            if has_picture {
                SetWindowTextW(controls.item_name, title.as_ptr());
            }
            SetWindowTextW(controls.content, text.as_ptr());
            if has_picture {
                update_information_scroll(&self.state);
            }
        }
    }

    pub fn set_pinned(&self, pinned: bool) {
        self.state.pinned.set(pinned);
        let pin = self.state.controls.get().pin;
        if self.state.hwnd.get().is_null() || pin.is_null() {
            return;
        }
        let label = wide(
            if pinned {
                self.state.labels.unpin
            } else {
                self.state.labels.pin
            },
            false,
        );
        // SAFETY: the control is owned by this live window and label is NUL terminated.
        unsafe {
            SetWindowTextW(pin, label.as_ptr());
            announce(pin);
            RedrawWindow(pin, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
        }
    }

    pub fn set_topmost(&self, topmost: bool) {
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() {
            self.state.topmost.set(topmost);
            self.state.announce_topmost();
            // SAFETY: the preview HWND is live on its owning thread.
            unsafe {
                SetWindowPos(
                    hwnd,
                    if topmost {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                InvalidateRect(self.state.controls.get().topmost, null(), 0);
            }
        }
    }

    pub fn set_live_preferences(
        &self,
        topmost: bool,
        close_on_lost_focus: bool,
        show_reload: bool,
        show_transition: bool,
        theme: rusty_quicklook::settings::Theme,
    ) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let previous = self.state.options.get();
        self.state.options.set(PreviewOptions {
            topmost,
            close_on_lost_focus,
            show_reload,
            show_transition,
            theme,
            ..previous
        });
        if previous.topmost != topmost {
            self.set_topmost(topmost);
        }
        update_motion(hwnd, &self.state);
        unsafe {
            apply_theme(hwnd, &self.state);
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    pub fn toggle_fullscreen(&self) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        // SAFETY: the window is live on the current thread. Placement is initialized
        // to the structure size required by GetWindowPlacement/SetWindowPlacement.
        unsafe {
            if let Some(saved) = self.state.restore_window.take() {
                SetWindowLongW(hwnd, GWL_STYLE, saved.style);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                SetWindowPlacement(hwnd, &saved.placement);
                layout(hwnd, &self.state);
                return;
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let Some(monitor) = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
            else {
                return;
            };
            if GetWindowPlacement(hwnd, &mut placement) == 0 {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            self.state
                .restore_window
                .set(Some(RestoreWindow { style, placement }));
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                (style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE) as i32)) | WS_POPUP as i32,
            );
            position_rect(hwnd, monitor.rcMonitor, SWP_FRAMECHANGED);
            layout(hwnd, &self.state);
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        self.state.web.take();
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() {
            // SAFETY: Rc makes this type thread-local. The state outlives the synchronous
            // destruction messages and WM_NCDESTROY clears its stored HWND.
            unsafe { DestroyWindow(hwnd) };
        }
    }
}

fn turn_page(s: &WindowState, back: bool) -> bool {
    let items = s.actions.borrow();
    let mut pdf = s.page.get().is_some();
    for entry in items.iter() {
        match entry.action {
            Action::Navigate {
                target: sdk::NavigationTarget::Page { .. },
            } if entry
                .label
                .starts_with(if back { "Previous page" } else { "Next page" }) =>
            {
                emit(s, |_| {
                    PreviewEvent::Viewer(s.request.get(), entry.action.clone())
                });
                return true;
            }
            Action::Reopen { ref viewer }
                if viewer == "builtin.pdf" && entry.label.starts_with("Full PDF") =>
            {
                pdf = true
            }
            _ => {}
        }
    }
    pdf
}
/// Handle text shortcuts only inside the focused reader, then standard Tab navigation.
pub fn translate_dialog_message(message: &MSG) -> bool {
    if message.hwnd.is_null() || message.message != WM_KEYDOWN {
        return false;
    }
    // SAFETY: MSG was obtained from the current thread's Win32 queue. The class
    // check confines IsDialogMessageW to windows that use this layout.
    unsafe {
        let toolbar =
            message.wParam == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F6 as usize;
        if !toolbar && message.wParam != VK_TAB as usize {
            return grid::shortcut(message) || text::shortcut(message);
        }
        let root = GetAncestor(message.hwnd, GA_ROOT);
        let mut name = [0u16; 64];
        let len = GetClassNameW(root, name.as_mut_ptr(), name.len() as i32).max(0) as usize;
        if !name[..len].iter().copied().eq(CLASS_NAME.encode_utf16()) {
            return false;
        }
        if toolbar {
            if message.lParam & (1 << 30) == 0 {
                let pin = GetDlgItem(root, PIN as i32);
                let list = GetDlgItem(root, 60);
                if !list.is_null()
                    && [PIN, TOPMOST, OPEN, MORE].contains(&(GetDlgCtrlID(message.hwnd) as usize))
                {
                    SetFocus(list);
                } else {
                    SetFocus(pin);
                }
            }
            return true;
        }
        if let Some(state) = (GetWindowLongPtrW(root, GWLP_USERDATA) as *const WindowState).as_ref()
        {
            pdf_bar::wake(state);
        }
        IsDialogMessageW(root, message) != 0
    }
}

fn ensure_class(instance: HINSTANCE) -> io::Result<()> {
    static CLASS: OnceLock<Result<(), i32>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            // SAFETY: the module handle, static class name, and callback are valid for
            // the lifetime of the registered class.
            let window_class = unsafe {
                WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    hIcon: super::app_icon(),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    lpszClassName: CLASS_NAME_WIDE,
                    ..Default::default()
                }
            };
            // SAFETY: registration copies the initialized class descriptor.
            if unsafe { RegisterClassW(&window_class) } == 0 {
                Err(io::Error::last_os_error().raw_os_error().unwrap_or(1))
            } else {
                Ok(())
            }
        })
        .map_err(io::Error::from_raw_os_error)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 supplies the message parameters. The installed pointer is
    // borrowed only from this window and is kept alive by the creating owner.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            let state = create.lpCreateParams.cast::<WindowState>();
            if state.is_null() {
                return 0;
            }
            (*state).hwnd.set(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        let Some(state) = state.as_ref() else {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        };

        if let Some(result) = chrome::message(hwnd, state, message, wparam, lparam) {
            return result;
        }
        match message {
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                state.hwnd.set(null_mut());
                for object in [
                    state.font.replace(null_mut()),
                    state.heading_font.replace(null_mut()),
                    state.content_font.replace(null_mut()),
                    state.name_font.replace(null_mut()),
                    state.surface.replace(null_mut()),
                    state.content_surface.replace(null_mut()),
                ] {
                    if !object.is_null() {
                        DeleteObject(object);
                    }
                }
                if state.ready.replace(false) {
                    emit(state, PreviewEvent::Closed);
                }
            }
            WM_CLOSE => {
                emit(state, PreviewEvent::Close);
                return 0;
            }
            WM_SETFOCUS if state.grid.borrow().is_some() => {
                grid::focus_list(state);
                return 0;
            }
            WM_SETFOCUS if state.prompt.get().is_some() => {
                if let Some([_, input, _]) = state.prompt.get() {
                    SetFocus(input);
                }
                return 0;
            }
            FOCUS_PASSWORD => {
                // Activation can complete after the prompt has been laid out.
                // Never redirect a queued request to a replacement control.
                if let Some([_, input, button]) = state.prompt.get()
                    && input as usize == wparam
                    && GetForegroundWindow() == hwnd
                    && windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() != button
                {
                    SetFocus(input);
                }
                return 0;
            }
            WM_ACTIVATE => {
                let active = wparam & 0xffff != WA_INACTIVE as usize;
                let was_active = state.active.replace(active);
                if was_active
                    && !active
                    && state.options.get().close_on_lost_focus
                    && !state.pinned.get()
                {
                    PostMessageW(hwnd, CHECK_FOCUS, 0, 0);
                }
            }
            CHECK_FOCUS => {
                if !state.active.get()
                    && state.options.get().close_on_lost_focus
                    && !state.pinned.get()
                    && !contains_owned_window(hwnd, GetForegroundWindow())
                {
                    emit(state, PreviewEvent::Close);
                }
                return 0;
            }
            WM_DISPLAYCHANGE => {
                refit(hwnd, state, None);
            }
            WM_SIZE => {
                layout(hwnd, state);
                // The parent paints the separators between moving caption controls.
                let mut header = RECT::default();
                if GetClientRect(hwnd, &mut header) != 0 {
                    header.bottom = header.bottom.min(chrome::height(state));
                    InvalidateRect(hwnd, &header, 1);
                }
                return 0;
            }
            WM_GETMINMAXINFO => {
                let sizes = &mut *(lparam as *mut MINMAXINFO);
                let dpi = state.dpi.get();
                sizes.ptMinTrackSize.x = scaled(376, dpi);
                sizes.ptMinTrackSize.y = scaled(235, dpi);
                return 0;
            }
            WM_DPICHANGED => {
                let dpi = wparam as u32 & 0xffff;
                if dpi != 0 {
                    state.dpi.set(dpi);
                }
                update_fonts(state);
                chrome::title_changed(hwnd, state);
                refit(hwnd, state, Some(*(lparam as *const RECT)));
                layout(hwnd, state);
                // Repaint the final layout even when Windows keeps the window maximized.
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                );
                return 0;
            }
            WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
                if message == WM_SETTINGCHANGE && wparam == SPI_SETWORKAREA as usize {
                    refit(hwnd, state, None);
                }
                if message == WM_SETTINGCHANGE {
                    update_motion(hwnd, state);
                    let scale = text_scale();
                    if state.text_scale.replace(scale) != scale {
                        update_fonts(state);
                        chrome::title_changed(hwnd, state);
                        layout(hwnd, state);
                    }
                }
                apply_theme(hwnd, state);
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                );
            }
            WM_ERASEBKGND => {
                paint_surfaces(hwnd, state, wparam as HDC);
                pdf_bar::surface(state, wparam as HDC);
                return 1;
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = wparam as HDC;
                let controls = state.controls.get();
                if lparam as HWND == controls.heading || GetDlgCtrlID(lparam as HWND) == 61 {
                    let text = state
                        .palette
                        .get()
                        .map_or_else(|| GetSysColor(COLOR_WINDOWTEXT), |palette| palette.text);
                    if message == WM_CTLCOLOREDIT {
                        SetBkColor(
                            dc,
                            state
                                .palette
                                .get()
                                .map_or_else(|| GetSysColor(COLOR_WINDOW), |p| p.header),
                        );
                    } else {
                        SetBkMode(dc, TRANSPARENT as i32);
                    }
                    SetTextColor(dc, text);
                    let brush = state.surface.get();
                    return (if brush.is_null() {
                        GetSysColorBrush(COLOR_WINDOW)
                    } else {
                        brush
                    }) as LRESULT;
                }
                if (lparam as HWND == controls.content
                    || lparam as HWND == controls.item_name
                    || state.prompt.get().is_some_and(|[label, input, _]| {
                        lparam as HWND == label || lparam as HWND == input
                    })
                    || matches!(GetDlgCtrlID(lparam as HWND), 62 | 65 | 66))
                    && let Some(palette) = state.palette.get()
                {
                    SetBkColor(dc, palette.canvas);
                    SetTextColor(dc, palette.text);
                    let brush = state.content_surface.get();
                    if !brush.is_null() {
                        return brush as LRESULT;
                    }
                }
            }
            WM_NOTIFY if lparam != 0 && wparam == 60 => return grid::notify(state, lparam),
            WM_NOTIFY if lparam != 0 && archive_list::notify(state, lparam) => return 0,
            WM_DRAWITEM if lparam != 0 => {
                let item = &*(lparam as *const DRAWITEMSTRUCT);
                if pdf_bar::paint(state, item) {
                    return 1;
                }
                if item.CtlID == ART as u32 {
                    picture::paint(state, item);
                    return 1;
                }
                if item.CtlType == ODT_BUTTON {
                    paint_button(state, item);
                    return 1;
                }
            }
            WM_MOUSEMOVE => pdf_bar::wake(state),
            WM_TIMER => {
                if pdf_bar::timeout(state, wparam) {
                    return 0;
                }
                picture::tick(state, wparam);
                return 0;
            }
            WM_MOUSEWHEEL if picture::has_thumbnail(state) => {
                let delta = (wparam >> 16) as i16;
                if delta != 0 && wparam & 8 == 0 && turn_page(state, delta > 0) {
                    return 0;
                }
                if delta != 0 {
                    picture::command(state, if delta > 0 { ZOOM_IN } else { ZOOM_OUT });
                }
                return 0;
            }
            WM_COMMAND
                if wparam & 0xffff == 61
                    && matches!((wparam >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) =>
            {
                InvalidateRect(hwnd, null(), 1);
                return 0;
            }
            WM_COMMAND if lparam != 0 && wparam >> 16 == BN_CLICKED as usize => {
                let command = wparam & 0xffff;
                if command == password::UNLOCK {
                    password::submit(state);
                    return 0;
                }
                if command == 63 || command == 64 {
                    grid::find(state, command == 63);
                    return 0;
                }
                if command == MORE {
                    let request = state.request.get();
                    let choice = more_menu(hwnd, state);
                    if state.request.get() == request {
                        run_command(hwnd, state, choice);
                    }
                } else {
                    run_command(hwnd, state, command);
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn emit(state: &WindowState, event: impl FnOnce(WindowId) -> PreviewEvent) {
    if state.sink.send(event(state.id)).is_ok() {
        // A synchronous button notification can run inside GetMessageW. Post a
        // queued message so the loop wakes even when no other input arrives.
        unsafe { PostThreadMessageW(state.thread_id, super::WAKE, 0, 0) };
    }
}

// Only filename controls initiate file operations. Keep text selection and
// viewer pan gestures independent, and let Windows own the native caption.
unsafe extern "system" fn file_mouse(
    hwnd: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _id: usize,
    _data: usize,
) -> isize {
    use windows_sys::Win32::UI::{Input::KeyboardAndMouse::DragDetect, Shell::DefSubclassProc};
    // SAFETY: subclassed children live inside the parent lifetime. Reacquire
    // the state after DragDetect, which pumps messages.
    unsafe {
        if msg == WM_NCHITTEST {
            return HTCLIENT as isize;
        }
        if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
            let parent = GetParent(hwnd);
            let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const WindowState;
            if ptr.is_null() {
                return 0;
            }
            let request = (*ptr).request.get();
            if msg == WM_LBUTTONDBLCLK {
                emit(&*ptr, |_| PreviewEvent::Viewer(request, Action::Open));
            } else {
                let mut point = POINT::default();
                if GetCursorPos(&mut point) != 0
                    && DragDetect(hwnd, point) != 0
                    && GetWindowLongPtrW(parent, GWLP_USERDATA) == ptr as isize
                {
                    emit(&*ptr, |_| PreviewEvent::DragFile(request));
                }
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

unsafe fn run_command(hwnd: HWND, state: &WindowState, command: usize) {
    let request = state.request.get();
    let dispatch = |action| emit(state, |_| PreviewEvent::Viewer(request, action));
    match command {
        81..=87 => pdf_bar::command(state, command),
        MINIMIZE if state.options.get().show_in_taskbar => unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        },
        MAXIMIZE if state.restore_window.get().is_some() => emit(state, PreviewEvent::Fullscreen),
        OPEN => dispatch(Action::Open),
        PIN => emit(state, PreviewEvent::Pin),
        OPEN_WITH => dispatch(Action::OpenWith),
        COPY_PATH => dispatch(Action::CopyPath),
        SHARE => emit(state, |_| PreviewEvent::Share(request)),
        RELOAD => dispatch(Action::Reload),
        HYDRATE if state.online.get() => emit(state, |_| PreviewEvent::Hydrate(request)),
        ZOOM_IN..=21 => picture::command(state, command),
        30..=41 => text::command(state, command),
        archive_list::UP..=archive_list::ENTER => archive_list::command(state, command),
        FIRST_VIEWER_ACTION.. => {
            if let Some(entry) = state.actions.borrow().get(command - FIRST_VIEWER_ACTION) {
                dispatch(entry.action.clone());
            }
        }
        FULLSCREEN => emit(state, PreviewEvent::Fullscreen),
        CLOSE => emit(state, PreviewEvent::Close),
        TOPMOST => {
            let topmost = !state.topmost.get();
            let order = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            // SAFETY: hwnd is the live callback window. Only its Z order changes.
            if unsafe {
                SetWindowPos(
                    hwnd,
                    order,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            } != 0
            {
                state.topmost.set(topmost);
                state.announce_topmost();
                unsafe { InvalidateRect(state.controls.get().topmost, null(), 0) };
            }
        }
        MAXIMIZE if state.restore_window.get().is_none() => {
            // SAFETY: this is the live, same-thread callback window.
            unsafe {
                ShowWindow(
                    hwnd,
                    if IsZoomed(hwnd) != 0 {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            }
        }
        _ => {}
    }
}

unsafe fn more_menu(hwnd: HWND, state: &WindowState) -> usize {
    // SAFETY: the menu is local to this call and destroyed after the nested menu
    // loop returns. Win32 copies each NUL-terminated label.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }

        let labels = state.labels;
        let append = |flags, command, text: &str| {
            let label = wide(text, false);
            AppendMenuW(menu, flags | MF_STRING, command, label.as_ptr());
        };
        if state.browser.borrow().is_some() {
            append(0, archive_list::ENTER, "Open selected folder");
            append(0, archive_list::UP, "Up one level");
            append(0, archive_list::ROOT, "Archive root");
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        text::menu(state, &append);
        append(0, OPEN_WITH, labels.open_with);
        append(0, COPY_PATH, labels.copy_path);
        append(0, SHARE, labels.share);
        if state.online.get() {
            append(0, HYDRATE, "Download and preview");
        }
        if picture::has_thumbnail(state) {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            if picture::full(state) && state.page.get().is_none() {
                let mut metadata = [0u16; 256];
                let count =
                    GetWindowTextW(state.controls.get().content, metadata.as_mut_ptr(), 256);
                if count > 0 {
                    append(
                        MF_GRAYED,
                        0,
                        &String::from_utf16_lossy(&metadata[..count as usize]),
                    );
                }
            }
            append(0, ZOOM_IN, "Zoom in");
            append(0, ZOOM_OUT, "Zoom out");
            append(0, FIT, "Fit to window");
            let image = state.picture.borrow();
            let p = image.as_ref().unwrap();
            if picture::full(state) {
                append(if p.light { MF_CHECKED } else { 0 }, 21, "White background");
            }
            if p.animated() {
                append(
                    0,
                    20,
                    if p.playing {
                        "Pause animation"
                    } else {
                        "Play animation"
                    },
                );
            } else {
                let inverted = p.inverted;
                append(
                    if inverted { MF_CHECKED } else { 0 },
                    INVERT,
                    "Invert colors",
                );
            }
            append(0, COPY_IMAGE, "Copy image");
            append(0, SAVE_IMAGE, "Save as PNG…");
        }
        let show_reload = state.options.get().show_reload;
        if show_reload {
            append(0, RELOAD, labels.reload);
        }
        let mut first = true;
        for (index, entry) in state.actions.borrow().iter().enumerate() {
            if show_reload && entry.action == Action::Reload {
                continue;
            }
            if first {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                first = false;
            }
            append(0, FIRST_VIEWER_ACTION + index, &entry.label);
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let checked = if state.topmost.get() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        append(checked, TOPMOST, labels.topmost);
        let fullscreen = state.restore_window.get().is_some();
        if !fullscreen {
            let caption = if IsZoomed(hwnd) != 0 {
                labels.restore
            } else {
                labels.maximize
            };
            append(0, MAXIMIZE, caption);
        }
        let caption = if fullscreen {
            labels.exit_fullscreen
        } else {
            labels.fullscreen
        };
        append(0, FULLSCREEN, caption);
        append(0, CLOSE, labels.close);

        let mut bounds = RECT::default();
        GetWindowRect(state.controls.get().more, &mut bounds);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            bounds.right,
            bounds.bottom,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        command as usize
    }
}

unsafe fn create_controls(
    hwnd: HWND,
    instance: HINSTANCE,
    labels: &Labels,
) -> io::Result<Controls> {
    let child = |class, title, extra, id| {
        let title = wide(title, false);
        // SAFETY: caller owns the live parent and uses static Win32 class names.
        // Win32 copies the title and the parent destroys all children on failure.
        let handle = unsafe {
            CreateWindowExW(
                0,
                class,
                title.as_ptr(),
                WS_CHILD | extra,
                0,
                0,
                0,
                0,
                hwnd,
                id as HMENU,
                instance,
                null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    };
    let button = WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32;
    let topmost = child(w!("BUTTON"), labels.topmost, button, TOPMOST)?;
    let pin = child(w!("BUTTON"), labels.pin, button, PIN)?;
    let open = child(w!("BUTTON"), labels.open, button, OPEN)?;
    let more = child(w!("BUTTON"), labels.more, button, MORE)?;
    let minimize = child(w!("BUTTON"), labels.minimize, button, MINIMIZE)?;
    let maximize = child(w!("BUTTON"), labels.maximize, button, MAXIMIZE)?;
    let close = child(w!("BUTTON"), labels.close, button, CLOSE)?;
    let heading = child(
        w!("STATIC"),
        labels.heading,
        WS_VISIBLE | SS_CENTER | SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX | SS_NOTIFY,
        0,
    )?;
    let item_name = child(
        w!("STATIC"),
        "",
        SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX | SS_NOTIFY,
        0,
    )?;
    // The static label immediately precedes the edit in Win32 control order.
    // The native accessibility provider uses its text for the read-only edit's name.
    child(w!("STATIC"), labels.content, SS_NOPREFIX, usize::MAX)?;
    Ok(Controls {
        open,
        pin,
        topmost,
        more,
        minimize,
        maximize,
        close,
        heading,
        item_name,
        art: child(
            w!("STATIC"),
            "Preview artwork",
            SS_OWNERDRAW | WS_CLIPSIBLINGS,
            ART,
        )?,
        content: child(
            w!("EDIT"),
            "",
            WS_VISIBLE
                | WS_TABSTOP
                | WS_VSCROLL
                | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
            0,
        )?,
    })
}

unsafe fn layout(hwnd: HWND, state: &WindowState) {
    let controls = state.controls.get();
    if controls.content.is_null() {
        return;
    }
    let px = |value| scaled(value, state.ui_dpi());
    let mut bounds = RECT::default();
    // SAFETY: hwnd is the live parent and bounds is writable for GetClientRect.
    if unsafe { GetClientRect(hwnd, &mut bounds) } == 0 {
        return;
    }
    let margin = scaled(9, state.dpi.get());
    let body_top = chrome::height(state) + margin;
    let body_width = (bounds.right - 2 * margin).max(0);
    let body_height = (bounds.bottom - body_top - margin).max(0);

    // SAFETY: all controls are direct children of the layout window.
    unsafe {
        chrome::layout(hwnd, state, bounds.right);
        let (art, mut text) = picture::bounds(state, margin, body_top, body_width, body_height);
        position_child(
            controls.art,
            art.left,
            art.top,
            art.right - art.left,
            art.bottom - art.top,
            art.right > art.left,
        );
        let has_art = art.right > art.left;
        let heading_height = px(32).min((text.bottom - text.top).max(0));
        position_child(
            controls.item_name,
            text.left + px(5),
            text.top,
            (text.right - text.left - px(10)).max(0),
            heading_height,
            has_art && !picture::full(state),
        );
        if has_art {
            text.top = (text.top + heading_height + px(8)).min(text.bottom);
        }
        MoveWindow(
            controls.content,
            text.left,
            text.top,
            text.right - text.left,
            text.bottom - text.top,
            1,
        );
        web::position(state, text);
        password::position(state, text);
        grid::position(state, text);
        archive_list::position(state, text);
        text::position(state, text);
        update_information_scroll(state);
        if has_art {
            // Both the scale and the center depend on the whole client area.
            // Repaint after all siblings have moved, including the pixels Windows
            // preserved from the previous size. The owner draw fills its own background.
            InvalidateRect(controls.art, null(), 0);
        }
    }
}

unsafe fn update_information_scroll(state: &WindowState) {
    let edit = state.controls.get().content;
    let mut rect = RECT::default();
    // SAFETY: the native edit belongs to this preview. Re-evaluate wrapping
    // after a resize so a short summary does not show a disabled scroll bar.
    unsafe {
        let show = state.picture.borrow().is_none()
            || GetClientRect(edit, &mut rect) == 0
            || SendMessageW(edit, EM_GETLINECOUNT, 0, 0) as i32 * scaled(21, state.dpi.get())
                > rect.bottom;
        if (GetWindowLongW(edit, GWL_STYLE) as u32 & WS_VSCROLL != 0) != show {
            ShowScrollBar(edit, SB_VERT, i32::from(show));
        }
    }
}

unsafe fn position_child(child: HWND, x: i32, y: i32, width: i32, height: i32, visible: bool) {
    let visibility = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    // SAFETY: caller owns the child control.
    unsafe {
        SetWindowPos(
            child,
            null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | visibility,
        );
    }
}

unsafe fn update_fonts(state: &WindowState) {
    let controls = state.controls.get();
    if controls.content.is_null() {
        return;
    }
    let dpi = state.ui_dpi();
    // SAFETY: font handles are selected into live child controls before the old
    // font is destroyed. A stock fallback font is never stored for deletion.
    unsafe {
        let base = create_font(scaled(13, dpi), FW_NORMAL);
        let heading = create_font(scaled(14, dpi), FW_SEMIBOLD);
        let content = create_font(scaled(15, dpi), FW_NORMAL);
        let name = create_font(scaled(21, dpi), FW_SEMIBOLD);
        let stock = GetStockObject(DEFAULT_GUI_FONT);
        for (control, font) in [
            (controls.topmost, base),
            (controls.open, base),
            (controls.pin, base),
            (controls.more, base),
            (controls.heading, heading),
            (controls.item_name, name),
            (controls.content, content),
        ] {
            SendMessageW(
                control,
                WM_SETFONT,
                if font.is_null() { stock } else { font } as usize,
                1,
            );
        }
        let inset = scaled(5, dpi) as isize;
        SendMessageW(
            controls.content,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
            inset | (inset << 16),
        );
        for old in [
            state.font.replace(base),
            state.heading_font.replace(heading),
            state.content_font.replace(content),
            state.name_font.replace(name),
        ] {
            if !old.is_null() {
                DeleteObject(old);
            }
        }
    }
}

unsafe fn create_font(height: i32, weight: u32) -> HFONT {
    // SAFETY: the face name is NUL terminated, and other values specify a default
    // font mapping with our requested height and weight.
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            0,
            0,
            w!("Segoe UI"),
        )
    }
}

fn contains_owned_window(owner: HWND, mut candidate: HWND) -> bool {
    while !candidate.is_null() {
        if candidate == owner || unsafe { IsChild(owner, candidate) } != 0 {
            return true;
        }
        // SAFETY: GetWindow borrows the handle and returns its owner or NULL.
        candidate = unsafe { GetWindow(candidate, GW_OWNER) };
    }
    false
}

unsafe fn paint_surfaces(hwnd: HWND, state: &WindowState, dc: HDC) {
    let mut bounds = RECT::default();
    // SAFETY: the HWND and DC come from the current paint message on their owner.
    unsafe {
        GetClientRect(hwnd, &mut bounds);
        let stock = GetSysColorBrush(COLOR_WINDOW);
        let fill = |rect: &RECT, brush: HBRUSH| {
            FillRect(dc, rect, if brush.is_null() { stock } else { brush });
        };
        let split = bounds.bottom.min(chrome::height(state));
        fill(
            &RECT {
                bottom: split,
                ..bounds
            },
            state.surface.get(),
        );
        let body = RECT {
            top: split,
            ..bounds
        };
        if let Some(color) = state.pdf_background() {
            let previous = SetDCBrushColor(dc, color);
            fill(&body, GetStockObject(DC_BRUSH));
            SetDCBrushColor(dc, previous);
        } else {
            fill(&body, state.content_surface.get());
        }
        let focus = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus();
        if !focus.is_null() && GetParent(focus) == hwnd && GetDlgCtrlID(focus) == 61 {
            let mut rect = RECT::default();
            if GetWindowRect(focus, &mut rect) != 0 {
                windows_sys::Win32::Graphics::Gdi::MapWindowPoints(
                    null_mut(),
                    hwnd,
                    (&raw mut rect).cast(),
                    2,
                );
                let width = scaled(3, state.dpi.get());
                InflateRect(&mut rect, width, width);
                focus_ring(dc, state, rect, width);
            }
        }
        chrome::dividers(state, dc, bounds.right);
        if let Some(palette) = state.palette.get()
            && split > 0
        {
            let divider = RECT {
                top: split - 1,
                bottom: split,
                ..bounds
            };
            let previous = SetDCBrushColor(dc, palette.rule);
            FillRect(dc, &divider, GetStockObject(DC_BRUSH));
            SetDCBrushColor(dc, previous);
        }
    }
}

unsafe fn focus_ring(dc: HDC, state: &WindowState, mut rect: RECT, width: i32) {
    // SAFETY: the paint handler owns the DC and restores its previous brush color.
    unsafe {
        let color = state.palette.get().map_or_else(
            || GetSysColor(COLOR_HIGHLIGHT),
            |p| {
                if p.canvas == DARK.canvas {
                    rgb(98, 197, 255)
                } else {
                    rgb(0, 90, 190)
                }
            },
        );
        let previous = SetDCBrushColor(dc, color);
        for _ in 0..width {
            FrameRect(dc, &rect, GetStockObject(DC_BRUSH));
            InflateRect(&mut rect, -1, -1);
        }
        SetDCBrushColor(dc, previous);
    }
}

unsafe fn paint_button(state: &WindowState, item: &DRAWITEMSTRUCT) {
    // SAFETY: draw request belongs to a live child of this window.
    unsafe {
        chrome::paint(state, item);
    }
}

unsafe fn apply_theme(hwnd: HWND, state: &WindowState) {
    // SAFETY: Win32 queries use writable, correctly sized buffers, and this
    // function runs on the same thread that paints and releases these brushes.
    unsafe {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: 0,
            lpszDefaultScheme: null_mut(),
        };
        let high_contrast = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
        let mut apps_use_light_theme: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        let system_dark = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut apps_use_light_theme).cast(),
            &mut size,
        ) == 0
            && apps_use_light_theme == 0;
        use rusty_quicklook::settings::Theme;
        let themed_dark = !high_contrast
            && match state.options.get().theme {
                Theme::System => system_dark,
                Theme::Light => false,
                Theme::Dark => true,
            };

        let palette = (!high_contrast).then_some(if themed_dark { DARK } else { LIGHT });
        if state.palette.replace(palette) != palette {
            let new_surface =
                palette.map_or(null_mut(), |palette| CreateSolidBrush(palette.header));
            let new_content =
                palette.map_or(null_mut(), |palette| CreateSolidBrush(palette.canvas));
            for old in [
                state.surface.replace(new_surface),
                state.content_surface.replace(new_content),
            ] {
                if !old.is_null() {
                    DeleteObject(old);
                }
            }
        }
        chrome::backdrop(hwnd, state);
        text::refresh(state);
        if state.browser.borrow().is_some() || state.grid.borrow().is_some() {
            layout(hwnd, state);
        }
        let dark = i32::from(themed_dark);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        );
        for (attribute, color) in [
            (DWMWA_CAPTION_COLOR, palette.map(|palette| palette.header)),
            (DWMWA_TEXT_COLOR, palette.map(|palette| palette.text)),
        ] {
            let color = color.unwrap_or(DWMWA_COLOR_DEFAULT);
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&raw const color).cast(),
                size_of::<u32>() as u32,
            );
        }
        InvalidateRect(hwnd, null(), 1);
    }
}

#[path = "placement.rs"]
mod placement;
pub use placement::Sizing;
#[cfg(test)]
use placement::{constrain, preferred};
use placement::{
    dpi_for_window, finish_initial_placement, initial_bounds, monitor_info, position_rect, refit,
    scaled,
};

fn wide(text: &str, multiline: bool) -> Vec<u16> {
    let mut result = Vec::with_capacity(text.len() + 1);
    let mut previous_cr = false;
    for unit in text.encode_utf16() {
        match unit {
            0 => result.push(u16::from(b' ')),
            13 if multiline => result.extend([13, 10]),
            10 if multiline && !previous_cr => result.extend([13, 10]),
            10 if multiline => {}
            _ => result.push(unit),
        }
        previous_cr = unit == 13;
    }
    result.push(0);
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn work_area_layout_handles_portrait_negative_origins_and_docking() {
        let work = RECT {
            left: -1080,
            top: -100,
            right: 0,
            bottom: 1770,
        };
        for dpi in [96, 144, 192, 240] {
            for policy in [Sizing::Document, Sizing::Standard, Sizing::Wide] {
                let r = preferred(work, dpi, policy);
                assert!(
                    r.left >= work.left
                        && r.right <= 0
                        && r.top >= work.top
                        && r.bottom <= work.bottom
                );
                assert!(((r.left - work.left) - (work.right - r.right)).abs() <= 1);
            }
        }
        let old = RECT {
            left: 100,
            top: 200,
            right: 1750,
            bottom: 790,
        };
        let r = constrain(old, work);
        assert_eq!((r.left, r.top, r.right, r.bottom), (-1080, 200, 0, 790));
    }
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn commands_follow_their_originating_window_and_generation() {
        let (sink, events) = channel();
        let first = PreviewWindow::create(0, 1, sink.clone(), PreviewOptions::default()).unwrap();
        let second = PreviewWindow::create(0, 2, sink, PreviewOptions::default()).unwrap();
        let pinned = RequestId {
            window: 1,
            generation: 3,
        };
        let active = RequestId {
            window: 2,
            generation: 1,
        };
        let action = Action::Reopen {
            viewer: "builtin.info".into(),
        };
        first.set_actions(
            pinned,
            vec![MenuAction {
                label: "Reopen as File information".into(),
                action: action.clone(),
            }],
        );
        first.set_pinned(true);
        second.set_actions(active, vec![]);
        // SAFETY: both live windows were created on the test thread.
        unsafe {
            run_command(first.state.hwnd.get(), &first.state, FIRST_VIEWER_ACTION);
            run_command(second.state.hwnd.get(), &second.state, COPY_PATH);
            run_command(first.state.hwnd.get(), &first.state, OPEN_WITH);
            run_command(first.state.hwnd.get(), &first.state, SHARE);
            run_command(second.state.hwnd.get(), &second.state, SHARE);
            SendMessageW(second.state.controls.get().heading, WM_LBUTTONDBLCLK, 0, 0);
        }
        first.set_actions(
            RequestId {
                generation: 4,
                ..pinned
            },
            vec![],
        );
        assert_eq!(events.try_recv(), Ok(PreviewEvent::Viewer(pinned, action)));
        assert_eq!(
            events.try_recv(),
            Ok(PreviewEvent::Viewer(active, Action::CopyPath))
        );
        assert_eq!(
            events.try_recv(),
            Ok(PreviewEvent::Viewer(pinned, Action::OpenWith))
        );
        assert_eq!(events.try_recv(), Ok(PreviewEvent::Share(pinned)));
        assert_eq!(events.try_recv(), Ok(PreviewEvent::Share(active)));
        assert_eq!(
            events.try_recv(),
            Ok(PreviewEvent::Viewer(active, Action::Open))
        );
        // SAFETY: a stale menu index no longer has a corresponding action.
        unsafe { run_command(first.state.hwnd.get(), &first.state, FIRST_VIEWER_ACTION) };
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn content_edit_accepts_the_full_bounded_preview() {
        let (sink, _events) = channel();
        let window = PreviewWindow::create(0, 1, sink, PreviewOptions::default()).unwrap();
        let text = "The quick brown fox jumps over the lazy dog 0123456789.\r\n".repeat(4_500);
        window.set_content("big.txt", &text);
        // SAFETY: the test owns the live window and its content control.
        let length = unsafe { GetWindowTextLengthW(window.state.controls.get().content) };
        assert_eq!(length as usize, text.len());
    }

    #[test]
    fn native_pin_button_wakes_the_owner_and_shows_the_current_action() {
        let (sink, events) = channel();
        let window = PreviewWindow::create(0, 1, sink, PreviewOptions::default()).unwrap();
        // SAFETY: the test owns the live window and button on its current thread.
        unsafe {
            let button = GetDlgItem(window.hwnd() as HWND, PIN as i32);
            assert!(!button.is_null());
            let read_caption = || {
                let mut text = [0; 16];
                let len = GetWindowTextW(button, text.as_mut_ptr(), text.len() as i32);
                String::from_utf16(&text[..len as usize]).unwrap()
            };
            assert_eq!(read_caption(), "Pin");
            for (pinned, caption) in [(true, "Unpin"), (false, "Pin")] {
                SendMessageW(button, BM_CLICK, 0, 0);
                assert_eq!(events.try_recv(), Ok(PreviewEvent::Pin(1)));
                let mut message = MSG::default();
                assert_ne!(
                    PeekMessageW(
                        &mut message,
                        null_mut(),
                        super::super::WAKE,
                        super::super::WAKE,
                        PM_REMOVE
                    ),
                    0,
                );
                window.set_pinned(pinned);
                assert_eq!(read_caption(), caption);
            }
        }
    }
}
