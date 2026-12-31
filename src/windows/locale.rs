pub(super) struct Labels {
    pub open: &'static str,
    pub pin: &'static str,
    pub unpin: &'static str,
    pub more: &'static str,
    pub heading: &'static str,
    pub content: &'static str,
    pub open_with: &'static str,
    pub copy_path: &'static str,
    pub share: &'static str,
    pub reload: &'static str,
    pub topmost_on: &'static str,
    pub topmost_off: &'static str,
    pub topmost: &'static str,
    pub restore: &'static str,
    pub maximize: &'static str,
    pub exit_fullscreen: &'static str,
    pub fullscreen: &'static str,
    pub close: &'static str,
    pub minimize: &'static str,
}

impl Labels {
    pub(super) fn current() -> &'static Self {
        if std::env::var_os("RUSTY_QUICKLOOK_PSEUDO").as_deref() == Some(std::ffi::OsStr::new("1"))
        {
            &PSEUDO
        } else {
            &ENGLISH
        }
    }
}

// Generate the expanded test catalog from exactly the same keys as English.
macro_rules! catalog {
    ($($field:ident:$value:literal,)+) => {
        #[cfg(test)]
        #[test]
        fn expanded_catalog_covers_nonempty_host_labels(){
          $(assert!(!ENGLISH.$field.trim().is_empty());
            assert!(PSEUDO.$field.contains(ENGLISH.$field));
            assert!(PSEUDO.$field.len()>ENGLISH.$field.len());)+
        }
        pub(super) static ENGLISH: Labels = Labels { $($field:$value,)+  };
        pub(super) static PSEUDO: Labels = Labels { $($field:concat!("[!! ",$value," !!]"),)+  };
    }
}

catalog! {
    open: "Open",
    pin: "Pin",
    unpin: "Unpin",
    more: "More",
    heading: "Preview",
    content: "Preview content",
    open_with: "Open with…",
    copy_path: "Copy path",
    share: "Share…",
    reload: "Reload",
    topmost: "Always on top",
    topmost_on:"Always on top: On",
    topmost_off:"Always on top: Off",
    restore: "Restore size",
    maximize: "Maximize",
    minimize: "Minimize",
    exit_fullscreen: "Exit fullscreen",
    fullscreen: "Fullscreen",
    close: "Close",
}
