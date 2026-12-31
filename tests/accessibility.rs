#![cfg(windows)]
use std::{process::Command, thread::sleep, time::Duration};
use windows::Win32::{Foundation::HWND, System::Com::*, UI::Accessibility::*};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[test]
#[ignore = "requires interactive desktop"]
fn expanded_toolbar_is_accessible() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("check.csv");
    std::fs::write(&file, "a,b\n1,2").unwrap();
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rusty-quicklook"));
        c.env("QUICKLOOK_WRUST_DATA_DIR", dir.path())
            .env("RUSTY_QUICKLOOK_PSEUDO", "1");
        c
    };
    let mut proc = command().arg("--invoke").arg(&file).spawn().unwrap();
    let result = std::panic::catch_unwind(|| {
        // SAFETY: fresh test thread owns the apartment and only queries our isolated child.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let mut root = std::ptr::null_mut();
            let mut cursor = std::ptr::null_mut();
            for _ in 0..100 {
                sleep(Duration::from_millis(50));
                root = FindWindowExW(
                    std::ptr::null_mut(),
                    cursor,
                    windows_sys::w!("RustyQuicklook.NativePreview"),
                    std::ptr::null(),
                );
                cursor = root;
                let mut pid = 0;
                GetWindowThreadProcessId(root, &mut pid);
                if pid == proc.id() && IsWindowVisible(root) != 0 {
                    break;
                }
                root = std::ptr::null_mut();
            }
            assert!(!root.is_null());
            let button = |id| uia.ElementFromHandle(HWND(GetDlgItem(root, id))).unwrap();
            for (id, label) in [
                (2, "Pin"),
                (8, "Always on top: On"),
                (3, "More"),
                (1, "Open"),
            ] {
                let item = button(id);
                assert_eq!(
                    item.CurrentName().unwrap().to_string(),
                    format!("[!! {label} !!]")
                );
                assert_eq!(item.CurrentControlType().unwrap(), UIA_ButtonControlTypeId);
                assert!(item.CurrentIsKeyboardFocusable().unwrap().as_bool());
            }
            for (id, expected) in [
                (2, "Unpin"),
                (2, "Pin"),
                (8, "Always on top: Off"),
                (8, "Always on top: On"),
            ] {
                let item = button(id);
                let invoke: IUIAutomationInvokePattern =
                    item.GetCurrentPatternAs(UIA_InvokePatternId).unwrap();
                invoke.Invoke().unwrap();
                let name = format!("[!! {expected} !!]");
                for _ in 0..40 {
                    sleep(Duration::from_millis(50));
                    if item.CurrentName().unwrap() == name.as_str() {
                        break;
                    }
                }
                assert_eq!(item.CurrentName().unwrap().to_string(), name);
                if id == 8 {
                    assert_eq!(
                        GetWindowLongW(root, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0,
                        expected.ends_with("On")
                    );
                }
            }
            drop(uia);
            CoUninitialize();
        }
    });
    if proc.try_wait().unwrap().is_none() {
        command().arg("--quit").status().unwrap();
        proc.wait().unwrap();
    }
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
