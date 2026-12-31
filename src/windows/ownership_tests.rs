use super::*;

/// Exercise the exact owner-chain test used after WM_ACTIVATE. Hidden windows
/// allow the negative cases to run without stealing desktop focus.
#[test]
fn nested_dialog_belongs_only_to_its_preview() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let one = PreviewWindow::create(0, 1, tx.clone(), PreviewOptions::default()).unwrap();
    let two = PreviewWindow::create(0, 2, tx, PreviewOptions::default()).unwrap();
    let owner = one.hwnd() as HWND;
    let other = two.hwnd() as HWND;
    // SAFETY: the test creates all windows on this thread. The preview
    // owns both popups and destroys them when it leaves scope.
    unsafe {
        let popup = |hwnd| {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!("Owned dialog"),
                WS_POPUP,
                0,
                0,
                48,
                48,
                hwnd,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        let dialog = popup(owner);
        assert!(!dialog.is_null());
        let nested = popup(dialog);
        assert!(!nested.is_null());
        for hwnd in [owner, dialog, nested, GetDlgItem(owner, PIN as i32)] {
            assert!(contains_owned_window(owner, hwnd));
            assert!(!contains_owned_window(other, hwnd));
        }
        assert!(!contains_owned_window(owner, other));
        assert!(!contains_owned_window(owner, null_mut()));
        drop(one);
        assert_eq!(IsWindow(nested), 0);
        assert_eq!(IsWindow(dialog), 0);
        assert_ne!(IsWindow(other), 0);
    }
}

#[test]
fn repeated_enter_on_open_button_dispatches_once_to_its_generation() {
    use rusty_quicklook::input::{Action as KeyAction, Key, KeyEvent, Keyboard};

    let (tx, rx) = std::sync::mpsc::channel();
    let window = PreviewWindow::create(0, 3, tx, PreviewOptions::default()).unwrap();
    let request = RequestId {
        window: 3,
        generation: 11,
    };
    window.set_actions(request, Vec::new());
    let mut keyboard = Keyboard::default();
    // SAFETY: the test only directs focus and messages to its hidden preview.
    // Capture the command at the controller boundary without launching a registered app.
    unsafe {
        let open = GetDlgItem(window.hwnd() as HWND, OPEN as i32);
        // Supply a non-empty native button rectangle even for a hidden window.
        MoveWindow(open, 0, 0, 32, 28, 0);
        SetFocus(open);
        assert!(window.toolbar_focus());
        for (i, down) in [true, true, true, false].into_iter().enumerate() {
            let event = KeyEvent {
                key: Key::Enter,
                down,
                modified: false,
                own_replay: false,
                origin: window.hwnd(),
                tick: 100 + i as u32,
            };
            if keyboard.observe_ordered(1 + i as u64, event, true) == Some(KeyAction::Open) {
                window.invoke_focused_button();
            }
        }
        let mut message = MSG::default();
        while PeekMessageW(&mut message, open, BM_CLICK, BM_CLICK, PM_REMOVE) != 0 {
            DispatchMessageW(&message);
        }
    }
    assert_eq!(
        rx.try_recv(),
        Ok(PreviewEvent::Viewer(request, Action::Open))
    );
    assert!(rx.try_recv().is_err());
}
