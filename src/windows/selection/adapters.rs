use super::*;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::UI::Accessibility::*;
use windows_sys::Win32::{
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Provider {
    Dialog,
    Opus,
    MultiCommander,
    Idm,
    Pilot,
    DeskBox,
    Everything,
}

fn vendor(exe: &str, class: &[u16]) -> Option<Provider> {
    match exe.to_ascii_lowercase().as_str() {
        "dopus.exe" if class_matches(class, &["dopus.lister"]) => Some(Provider::Opus),
        "multicommander.exe" if class_matches(class, &["MultiCommander MainWnd"]) => {
            Some(Provider::MultiCommander)
        }
        "idman.exe" if class_matches(class, &["#32770"]) => Some(Provider::Idm),
        "fpilot.exe" | "filepilot.exe" => Some(Provider::Pilot),
        "deskbox.exe" => Some(Provider::DeskBox),
        "everything.exe" | "everything64.exe"
            if class_matches(class, &["EVERYTHING", "EVERYTHING_(1.5a)"]) =>
        {
            Some(Provider::Everything)
        }
        _ => None,
    }
}

fn process(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess returns a fresh handle or null.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
    }
}

fn elevated(pid: u32) -> Option<bool> {
    let owner = process(pid)?;
    // SAFETY: the queried handle stays alive, and the output has exactly TOKEN_ELEVATION size.
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(owner.as_raw_handle(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0;
        (GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            ptr::addr_of_mut!(info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0)
            .then_some(info.TokenIsElevated != 0)
    }
}

pub(super) fn probe(root: HWND, focus: HWND, pid: u32, class: &[u16]) -> Option<Provider> {
    if pid == std::process::id()
        || focus.0.is_null()
        || (focus != root && !unsafe { IsChild(root, focus) }.as_bool())
    {
        return None;
    }
    if is_native_file_dialog_candidate(root.0 as isize) {
        return has_class(focus, &["DirectUIHWND", "SysListView32"]).then_some(Provider::Dialog);
    }
    let owner = process(pid)?;
    let mut name = [0u16; 1024];
    let mut size = name.len() as u32;
    // SAFETY: size is the capacity in UTF-16 units and the process handle is owned.
    if unsafe { QueryFullProcessImageNameW(owner.as_raw_handle(), 0, name.as_mut_ptr(), &mut size) }
        == 0
    {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&name[..size as usize]));
    vendor(path.file_name()?.to_str()?, class)
}

// The breadcrumb toolbar exposes a localized address label. Never infer a folder
// from a window title, search result, virtual library or a filename edit.
fn address(label: &[u16]) -> Option<PathBuf> {
    let start = label.windows(3).position(|s| {
        (s[0] as u8).is_ascii_alphabetic() && s[0] < 128 && s[1..] == [58, 92] || s[..2] == [92, 92]
    })?;
    if start > 0 && label[start - 1] != 32 {
        return None;
    }
    let path = existing_filesystem_path(&label[start..])?;
    path.is_dir().then_some(path)
}

fn folder(root: HWND, uia: &IUIAutomation) -> Option<PathBuf> {
    let mut found = None;
    let mut pending = vec![root];
    for _ in 0..256 {
        let Some(parent) = pending.pop() else {
            return found;
        };
        let mut after = None;
        while let Some(child) = child_window(parent, after, PCWSTR::null()) {
            if pending.len() >= 256 || after == Some(child) {
                return None;
            }
            after = Some(child);
            if !unsafe { IsWindowVisible(child) }.as_bool() {
                continue;
            }
            if has_class(child, &["ToolbarWindow32"]) && has_class(parent, &["Breadcrumb Parent"]) {
                // SAFETY: borrowed child HWND, all UIA calls remain on this apartment.
                let label = unsafe { uia.ElementFromHandle(child).ok()?.CurrentName().ok()? };
                if let Some(path) = address(&label)
                    && found.replace(path).is_some()
                {
                    return None;
                }
            }
            pending.push(child);
        }
    }
    None
}

fn single_leaf(name: &[u16]) -> bool {
    !name.is_empty()
        && !name.iter().any(|c| matches!(c, 0 | 47 | 58 | 92))
        && !matches!(name, [46] | [46, 46])
}

fn read(
    uia: &IUIAutomation,
    item: &IUIAutomationElement,
    origin: ShellOrigin,
    provider: Provider,
) -> Option<PathBuf> {
    // SAFETY: use only the focused process's selected item, never a text editor.
    unsafe {
        if item.CurrentProcessId().ok()? as u32 != origin.process_id
            || !item.CurrentHasKeyboardFocus().ok()?.as_bool()
        {
            return None;
        }
        let ty = item.CurrentControlType().ok()?;
        if ![
            UIA_ListItemControlTypeId,
            UIA_DataItemControlTypeId,
            UIA_TreeItemControlTypeId,
        ]
        .contains(&ty)
        {
            return None;
        }
        let selection: IUIAutomationSelectionItemPattern =
            item.GetCurrentPatternAs(UIA_SelectionItemPatternId).ok()?;
        if !selection.CurrentIsSelected().ok()?.as_bool() {
            return None;
        }
        let name = item.CurrentName().ok()?;
        if let Some(path) = existing_filesystem_path(&name) {
            return Some(path);
        }
        if !single_leaf(&name) {
            return None;
        }
        if let Ok(value) = item.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            && let Some(path) = existing_filesystem_path(&value.CurrentValue().ok()?)
            && path.file_name()? == OsString::from_wide(&name)
        {
            return Some(path);
        }
        // Some native file managers expose the path through MSAA only.
        if provider != Provider::Dialog
            && let Ok(legacy) = item.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                UIA_LegacyIAccessiblePatternId,
            )
            && let Ok(value) = legacy.CurrentValue()
            && let Some(path) = existing_filesystem_path(&value)
            && path.file_name()? == OsString::from_wide(&name)
        {
            return Some(path);
        }
        if provider != Provider::Dialog || ty != UIA_ListItemControlTypeId {
            return None;
        }
        let path = folder(HWND(origin.hwnd as _), uia)?.join(OsString::from_wide(&name));
        path.exists().then_some(path)
    }
}

pub(super) fn resolve(origin: ShellOrigin, provider: Provider) -> Option<PathBuf> {
    if elevated(origin.process_id)? != elevated(std::process::id())? {
        return None;
    }
    // SAFETY: the selector owns the COM apartment and drops every interface here.
    unsafe {
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let first = uia.GetFocusedElement().ok()?;
        let path = read(&uia, &first, origin, provider)?;
        let last = uia.GetFocusedElement().ok()?;
        if !uia.CompareElements(&first, &last).ok()?.as_bool()
            || read(&uia, &last, origin, provider)? != path
        {
            return None;
        }
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vendor_identity_and_edit_guards() {
        for (exe, class, expected) in [
            ("DOpus.exe", "dopus.lister", Provider::Opus),
            (
                "MultiCommander.exe",
                "MultiCommander MainWnd",
                Provider::MultiCommander,
            ),
            ("IDMan.exe", "#32770", Provider::Idm),
            ("FPilot.exe", "", Provider::Pilot),
            ("DeskBox.exe", "", Provider::DeskBox),
            ("Everything.exe", "EVERYTHING", Provider::Everything),
        ] {
            let class: Vec<_> = class.encode_utf16().collect();
            assert_eq!(vendor(exe, &class), Some(expected));
            assert_eq!(vendor("unrelated.exe", &class), None);
        }
        assert_eq!(vendor("DOpus.exe", &[]), None);
        for leaf in ["", "..", r"..\x", "a:b", "/a", "a\0b"] {
            assert!(!single_leaf(&leaf.encode_utf16().collect::<Vec<_>>()))
        }
        assert!(elevated(std::process::id()).is_some());
    }
}
