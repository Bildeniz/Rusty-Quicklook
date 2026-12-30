use std::ffi::OsString;
use std::io;
use std::mem::{ManuallyDrop, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree, IDataObject,
    IDispatch, IPersistFile, IServiceProvider, STGM_READ,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Shell::{
    IFolderView2, IShellBrowser, IShellItem, IShellItemArray, IShellLinkW, IShellView,
    IShellWindows, SHCreateShellItemArrayFromDataObject, SID_STopLevelBrowser, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SVGIO_SELECTION, SWC_DESKTOP,
    SWFO_NEEDDISPATCH, ShellLink, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GUITHREADINFO, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowTextW, GetWindowThreadProcessId, IsChild, IsWindowVisible, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW,
};
use windows::core::{Interface, PCWSTR, Result as WindowsResult, w};
use windows_sys::Win32::UI::Controls::{
    LVIS_FOCUSED, LVIS_SELECTED, LVM_GETITEMSTATE, LVM_GETNEXTITEM, LVNI_FOCUSED, LVNI_SELECTED,
};

mod adapters;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShellKind {
    Accessible {
        provider: adapters::Provider,
        focus: isize,
    },
    Desktop,
    Explorer {
        tab: Option<isize>,
    },
    Everything {
        list: isize,
        caption: isize,
    },
}

/// The foreground shell provider and active view captured before queuing selection work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellOrigin {
    hwnd: isize,
    thread_id: u32,
    process_id: u32,
    kind: ShellKind,
}

/// Classifies the foreground window without invoking Shell COM or touching the clipboard.
pub fn is_shell_context(origin: isize) -> bool {
    capture_origin(origin).is_some()
}

pub fn capture_origin(origin: isize) -> Option<ShellOrigin> {
    let hwnd = HWND(origin as _);

    // HWNDs are borrowed from the desktop. All these calls are synchronous queries and do not
    // retain the handles or attach this thread to Explorer's input queue.
    unsafe {
        if origin == 0 || GetForegroundWindow() != hwnd {
            return None;
        }

        let mut class = [0; 256];
        let class = window_class(hwnd, &mut class);
        let is_explorer = class_matches(class, &["CabinetWClass", "ExploreWClass"]);
        let is_desktop = class_matches(class, &["WorkerW", "Progman"]);
        let is_everything = class_matches(class, &["EVERYTHING", "EVERYTHING_(1.5a)"]);

        let mut process_id = 0;
        let thread_id = GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        if thread_id == 0 {
            return None;
        }

        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread_id, &mut info).ok()?;

        if is_editing(&info, process_id) {
            return None;
        }

        let kind = if is_explorer {
            let tab = explorer_tab(hwnd, info.hwndFocus).ok()?;
            ShellKind::Explorer {
                tab: tab.map(|hwnd| hwnd.0 as isize),
            }
        } else if is_desktop {
            child_window(hwnd, None, w!("SHELLDLL_DefView"))?;
            ShellKind::Desktop
        } else if class_matches(class, &["SysListView32"]) && {
            use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
            let root = GetAncestor(hwnd, GA_ROOT);
            has_class(root, &["Progman", "WorkerW"])
                && local_child_window(root, w!("SHELLDLL_DefView"), process_id)
                    .and_then(|view| local_child_window(view, w!("SysListView32"), process_id))
                    == Some(hwnd)
        } {
            ShellKind::Desktop
        } else if is_everything
            && let Some(caption) = everything_caption(hwnd, info.hwndFocus, process_id)
        {
            ShellKind::Everything {
                list: info.hwndFocus.0 as isize,
                caption: caption.0 as isize,
            }
        } else {
            let provider = adapters::probe(hwnd, info.hwndFocus, process_id, class)?;
            ShellKind::Accessible {
                provider,
                focus: info.hwndFocus.0 as isize,
            }
        };

        (GetForegroundWindow() == hwnd).then_some(ShellOrigin {
            hwnd: origin,
            thread_id,
            process_id,
            kind,
        })
    }
}

/// Detects the native file-dialog signature before probing for a focused list item.
pub fn is_native_file_dialog_candidate(origin: isize) -> bool {
    let hwnd = HWND(origin as _);
    // Both HWNDs must belong to the foreground dialog during this read-only capability check.
    unsafe {
        if origin == 0 || GetForegroundWindow() != hwnd || !has_class(hwnd, &["#32770"]) {
            return false;
        }

        let mut process_id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut process_id)) != 0
            && local_child_window(hwnd, w!("DUIViewWndClassName"), process_id).is_some()
            && GetForegroundWindow() == hwnd
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum SelectedItem {
    File(PathBuf),
    Folder(PathBuf),
    Namespace(PathBuf),
    Unavailable(PathBuf),
}

impl SelectedItem {
    fn classify(path: PathBuf) -> Self {
        if super::is_virtual(&path) {
            return Self::Namespace(path);
        }
        // Rust supplies extended-length syntax when necessary. Do not read file contents.
        match path.symlink_metadata() {
            Err(_) => Self::Unavailable(path),
            Ok(meta) if meta.is_dir() => Self::Folder(path),
            Ok(_) => Self::File(path),
        }
    }
    pub fn into_path(self) -> PathBuf {
        match self {
            Self::File(p) | Self::Folder(p) | Self::Namespace(p) | Self::Unavailable(p) => p,
        }
    }
}

/// Resolves the first selected item in a previously captured view on a COM STA.
/// Discard superseded results without toggling an existing preview.
pub fn resolve_captured(
    origin: ShellOrigin,
    lifetime: &std::sync::Weak<()>,
) -> io::Result<Option<SelectedItem>> {
    if capture_origin(origin.hwnd) != Some(origin) {
        return Err(io::Error::other("selection origin changed"));
    }

    // Probe only on the resolver STA. Do not start more Shell COM work on
    // a blocked Explorer window. The UI owner backs off background polling.
    if matches!(origin.kind, ShellKind::Explorer { .. } | ShellKind::Desktop)
        && unsafe {
            SendMessageTimeoutW(
                HWND(origin.hwnd as _),
                0,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                100,
                None,
            )
        }
        .0 == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Shell not responding",
        ));
    }
    let selection = match origin.kind {
        ShellKind::Accessible { provider, .. } => Ok(Some(SelectedItem::classify(
            adapters::resolve(origin, provider)
                .ok_or_else(|| io::Error::other("unverified provider selection"))?,
        ))),
        ShellKind::Everything { list, caption } => {
            Ok(everything_path(HWND(list as _), HWND(caption as _)).map(SelectedItem::classify))
        }
        ShellKind::Desktop => resolve_view(lifetime, |shell| desktop_view(shell).map(Some)),
        ShellKind::Explorer { tab } => {
            resolve_view(lifetime, |shell| explorer_view(shell, origin.hwnd, tab))
        }
    };
    let item = selection.map_err(io::Error::other)?;
    if capture_origin(origin.hwnd) != Some(origin) {
        return Err(io::Error::other("selection origin changed"));
    }
    Ok(item)
}

fn resolve_view(
    lifetime: &std::sync::Weak<()>,
    find_view: impl FnOnce(&IShellWindows) -> WindowsResult<Option<IShellView>>,
) -> WindowsResult<Option<SelectedItem>> {
    // The caller owns the apartment. All interface pointers are used and released on it.
    unsafe {
        let shell: IShellWindows = CoCreateInstance(
            &ShellWindows,
            None,
            CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER,
        )?;
        let Some(view) = find_view(&shell)? else {
            return Ok(None);
        };
        let selected = || {
            // Closing or replacing the preview invalidates the weak token.
            // Never hold a strong reference across a blocking shell call.
            if lifetime.strong_count() == 0 {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_ABORT,
                ));
            }
            match view.cast::<IFolderView2>() {
                Ok(view) => view.GetSelection(false),
                Err(_) => {
                    let selection: IDataObject = view.GetItemObject(SVGIO_SELECTION)?;
                    SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(&selection)
                }
            }
        };

        let items = selected()?;
        if items.GetCount()? == 0 {
            return Ok(None);
        }

        // Upstream takes the first item on multi-select. Resolve paths only for this item.
        let item = items.GetItemAt(0)?;
        let path = if let Ok(Some(path)) = item_name(&item, SIGDN_FILESYSPATH) {
            Some(follow_shortcut(&path).unwrap_or(path))
        } else {
            let name = item_name(&item, SIGDN_DESKTOPABSOLUTEPARSING)?;
            name.filter(|name| {
                name.as_os_str()
                    .encode_wide()
                    .take(3)
                    .eq("::{".encode_utf16())
            })
        };
        let path = path.map(SelectedItem::classify);
        // A tab can keep the same HWND while the first selected item changes.
        let latest = selected()?;
        if latest.GetCount()? == 0
            || item.Compare(
                &latest.GetItemAt(0)?,
                windows::Win32::UI::Shell::SICHINT_CANONICAL.0 as u32,
            )? != 0
        {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_ABORT,
            ));
        }
        Ok(path)
    }
}

fn desktop_view(shell: &IShellWindows) -> WindowsResult<IShellView> {
    let empty = VARIANT::default();
    let mut desktop_hwnd = 0;
    // The Desktop location is identified by SWC_DESKTOP under the ShellWindows collection.
    unsafe {
        let dispatch = shell.FindWindowSW(
            &empty,
            &empty,
            SWC_DESKTOP,
            &mut desktop_hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        browser(&dispatch)?.QueryActiveShellView()
    }
}

fn explorer_view(
    shell: &IShellWindows,
    root: isize,
    tab: Option<isize>,
) -> WindowsResult<Option<IShellView>> {
    let root = HWND(root as _);
    let tab = tab.map(|tab| HWND(tab as _));
    let expected = tab.unwrap_or(root);

    unsafe {
        for index in 0..shell.Count()? {
            let Ok(dispatch) = shell.Item(&integer_variant(index)) else {
                continue;
            };
            let Ok(browser) = browser(&dispatch) else {
                continue;
            };
            let Ok(hwnd) = browser.GetWindow() else {
                continue;
            };
            if hwnd != expected && hwnd != root {
                continue;
            }
            let Ok(view) = browser.QueryActiveShellView() else {
                continue;
            };

            // Distinct Explorer windows can share a process, and Explorer tabs can share a
            // top-level HWND. Match the captured tab or positively identify the view below it.
            if hwnd == expected
                || tab.is_some_and(|tab| {
                    view.GetWindow().is_ok_and(|view_hwnd| {
                        view_hwnd == tab || IsChild(tab, view_hwnd).as_bool()
                    })
                })
            {
                return Ok(Some(view));
            }
        }
    }

    Ok(None)
}

fn browser(dispatch: &IDispatch) -> WindowsResult<IShellBrowser> {
    let provider: IServiceProvider = dispatch.cast()?;
    // Explorer's per-tab service uses IID_IShellBrowser as its service identifier. Desktop and
    // classic Explorer also expose the documented top-level browser service.
    unsafe {
        provider
            .QueryService(&IShellBrowser::IID)
            .or_else(|_| provider.QueryService(&SID_STopLevelBrowser))
    }
}

fn integer_variant(value: i32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: value },
                ..Default::default()
            }),
        },
    }
}

fn item_name(item: &IShellItem, form: SIGDN) -> WindowsResult<Option<PathBuf>> {
    // GetDisplayName allocates a UTF-16 string with the COM task allocator.
    unsafe {
        let name = item.GetDisplayName(form)?;
        if name.is_null() {
            return Ok(None);
        }
        let value = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        Ok((!value.is_empty()).then(|| PathBuf::from(value)))
    }
}

fn follow_shortcut(path: &Path) -> Option<PathBuf> {
    if !path.extension()?.eq_ignore_ascii_case("lnk") {
        return None;
    }

    use std::os::windows::fs::MetadataExt;
    if super::work::online_only(path.symlink_metadata().ok()?.file_attributes()) {
        return None;
    }
    let filename: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Read the stored target. Do not resolve, open or run the shortcut.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(PCWSTR(filename.as_ptr()), STGM_READ).ok()?;
        let mut target = vec![0; 32_768];
        link.GetPath(&mut target, ptr::null_mut(), 0).ok()?;
        let end = target.iter().position(|&unit| unit == 0)?;
        (end > 0).then(|| PathBuf::from(OsString::from_wide(&target[..end])))
    }
}

fn everything_caption(root: HWND, focus: HWND, process_id: u32) -> Option<HWND> {
    // The vendor reports the focused result, so only activate while its result list owns focus.
    if !has_class(focus, &["SysListView32"]) || !unsafe { IsChild(root, focus) }.as_bool() {
        return None;
    }

    local_child_window(root, w!("EVERYTHING_RESULT_LIST_FOCUS"), process_id)
}

fn everything_path(list: HWND, caption: HWND) -> Option<PathBuf> {
    // Everything 1.5 exposes the focused path as this hidden child window's caption.
    let index = selected_focused_index(list)?;
    let mut text = vec![0; 32_769];
    let path = existing_filesystem_path(caption_text(caption, &mut text)?)?;
    if selected_focused_index(list)? != index {
        return None;
    }
    let latest = caption_text(caption, &mut text)?;
    path.as_os_str()
        .encode_wide()
        .eq(latest.iter().copied())
        .then_some(path)
}

fn selected_focused_index(list: HWND) -> Option<usize> {
    let flags = (LVNI_SELECTED | LVNI_FOCUSED) as isize;
    let index = query_list(list, LVM_GETNEXTITEM, usize::MAX, flags)? as i32;
    let index = usize::try_from(index).ok()?;
    let flags = (LVIS_SELECTED | LVIS_FOCUSED) as usize;
    let state = query_list(list, LVM_GETITEMSTATE, index, flags as isize)?;
    (state & flags == flags).then_some(index)
}

fn query_list(list: HWND, message: u32, item: usize, flags: isize) -> Option<usize> {
    let mut result = 0;
    // These list-view queries take scalar inputs and do not modify the selection.
    let delivered = unsafe {
        SendMessageTimeoutW(
            list,
            message,
            WPARAM(item),
            LPARAM(flags),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            50,
            Some(&mut result),
        )
    };
    (delivered.0 != 0).then_some(result)
}

fn caption_text(hwnd: HWND, buffer: &mut [u16]) -> Option<&[u16]> {
    // No input is sent. The caller supplies a validated HWND and an initialized buffer.
    let len = unsafe { GetWindowTextW(hwnd, buffer) } as usize;
    (0 < len && len < buffer.len() - 1).then(|| &buffer[..len])
}

fn existing_filesystem_path(text: &[u16]) -> Option<PathBuf> {
    let path = PathBuf::from(OsString::from_wide(text));
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    if !path.is_absolute()
        || !matches!(
            prefix.kind(),
            Prefix::Disk(_)
                | Prefix::UNC(_, _)
                | Prefix::VerbatimDisk(_)
                | Prefix::VerbatimUNC(_, _)
        )
    {
        return None;
    }

    path.metadata()
        .ok()
        .filter(|metadata| metadata.is_file() || metadata.is_dir())
        .map(|_| path)
}

fn is_editing(info: &GUITHREADINFO, process_id: u32) -> bool {
    // A visible caret owned by the active process is useful even if the control uses a custom class.
    unsafe {
        if info.flags.0 != 0 {
            return true;
        }
        if !info.hwndCaret.0.is_null() && IsWindowVisible(info.hwndCaret).as_bool() {
            let mut caret_process = 0;
            GetWindowThreadProcessId(info.hwndCaret, Some(&mut caret_process));
            if caret_process == process_id {
                return true;
            }
        }
    }

    has_class(
        info.hwndFocus,
        &[
            "Edit",
            "RichEdit20W",
            "RICHEDIT50W",
            "ComboBox",
            "ComboBoxEx32",
            "Windows.UI.Core.CoreWindow",
        ],
    )
}

fn explorer_tab(root: HWND, focus: HWND) -> Result<Option<HWND>, ()> {
    let mut current = child_window(root, None, w!("ShellTabWindowClass"));
    if current.is_none() {
        return Ok(None);
    }

    let mut visible_tab = None;
    let mut multiple_visible = false;
    while let Some(tab) = current {
        unsafe {
            if IsWindowVisible(tab).as_bool() {
                if focus == tab || IsChild(tab, focus).as_bool() {
                    return Ok(Some(tab));
                }
                multiple_visible |= visible_tab.is_some();
                visible_tab = Some(tab);
            }
        }
        current = child_window(root, Some(tab), w!("ShellTabWindowClass"));
    }

    // During a tab change the old and new child may both be visible. With no focus match the
    // caller should retry on the next selection event instead of choosing a different view.
    if !multiple_visible && visible_tab.is_some() {
        Ok(visible_tab)
    } else {
        Err(())
    }
}

fn child_window(root: HWND, after: Option<HWND>, class: PCWSTR) -> Option<HWND> {
    unsafe { FindWindowExW(Some(root), after, class, PCWSTR::null()).ok() }
}

fn local_child_window(root: HWND, class: PCWSTR, process_id: u32) -> Option<HWND> {
    let child = child_window(root, None, class)?;
    let mut child_process = 0;
    // Window handles can only be used on the desktop from which they were observed.
    unsafe { GetWindowThreadProcessId(child, Some(&mut child_process)) };
    (child_process == process_id).then_some(child)
}

fn has_class(hwnd: HWND, names: &[&str]) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut class = [0; 256];
    class_matches(window_class(hwnd, &mut class), names)
}

fn window_class(hwnd: HWND, buffer: &mut [u16]) -> &[u16] {
    let len = unsafe { GetClassNameW(hwnd, buffer) } as usize;
    &buffer[..len]
}

fn class_matches(class: &[u16], names: &[&str]) -> bool {
    names
        .iter()
        .any(|name| class.iter().copied().eq(name.encode_utf16()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_window_has_no_selector_or_dialog_candidate() {
        assert!(!is_shell_context(0));
        assert!(!is_native_file_dialog_candidate(0));
    }

    #[test]
    fn focused_result_must_be_an_existing_absolute_filesystem_path() {
        let existing = std::env::current_exe().unwrap();
        let text = existing.as_os_str().encode_wide().collect::<Vec<_>>();
        assert_eq!(existing_filesystem_path(&text), Some(existing));

        for text in ["", "file.txt", "C:file.txt", r"\file.txt", r"\\.\NUL"] {
            assert!(existing_filesystem_path(&text.encode_utf16().collect::<Vec<_>>()).is_none());
        }

        let missing = std::env::current_exe().unwrap().join("missing.txt");
        assert!(
            existing_filesystem_path(&missing.as_os_str().encode_wide().collect::<Vec<_>>())
                .is_none()
        );
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;
    #[test]
    fn long_zero_byte_renamed_and_deleted_items() {
        let root = std::env::temp_dir().join(format!("rql-long-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("a".repeat(145)).join("b".repeat(145));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("empty.txt");
        std::fs::write(&file, []).unwrap();
        assert_eq!(
            SelectedItem::classify(dir.clone()),
            SelectedItem::Folder(dir.clone())
        );
        assert_eq!(
            SelectedItem::classify(file.clone()),
            SelectedItem::File(file.clone())
        );
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        let new = dir.join("renamed.txt");
        std::fs::rename(&file, &new).unwrap();
        assert_eq!(
            SelectedItem::classify(file.clone()),
            SelectedItem::Unavailable(file)
        );
        std::fs::remove_file(&new).unwrap();
        assert_eq!(
            SelectedItem::classify(new.clone()),
            SelectedItem::Unavailable(new)
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn namespace_unc_and_verbatim_paths_preserve_identity() {
        let name = PathBuf::from("::{645FF040-5081-101B-9F08-00AA002F954E}");
        assert_eq!(
            SelectedItem::classify(name.clone()),
            SelectedItem::Namespace(name)
        );
        for name in [
            r"\\server\share\item",
            r"\\?\UNC\server\share\item",
            r"\\?\D:\test",
        ] {
            assert_eq!(
                super::super::safe_path(Path::new(name)).unwrap(),
                Path::new(name)
            );
        }
    }
}
