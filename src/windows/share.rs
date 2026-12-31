use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::ApplicationModel::DataTransfer::{
    DataPackage, DataPackageOperation, DataRequest, DataRequestedEventArgs, DataTransferManager,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::core::{HSTRING, Interface, factory};
use windows_collections::IIterable;
use windows_future::AsyncOperationCompletedHandler;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

const WAITING: u8 = 0;
const REQUESTED: u8 = 1;
const CLOSED: u8 = 2;
const COMMITTED: u8 = 3;

/// Keep the selected file, its title and cancellation together, including while
/// WinRT is resolving the file after its preview has been replaced.
struct Target {
    path: HSTRING,
    title: HSTRING,
    state: AtomicU8,
}

impl Target {
    fn claim(&self) -> bool {
        self.state
            .compare_exchange(WAITING, REQUESTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn publish(&self, data: &DataPackage, file: StorageFile) -> windows::core::Result<()> {
        let item: IStorageItem = file.cast()?;
        let items = IIterable::<IStorageItem>::from(vec![Some(item)]);
        // A cancellation before or during file resolution must prevent publication.
        if self
            .state
            .compare_exchange(REQUESTED, COMMITTED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        data.Properties()?.SetTitle(&self.title)?;
        data.SetRequestedOperation(DataPackageOperation::Copy)?;
        data.SetStorageItemsReadOnly(&items)
    }
}

/// Owns the one-shot data request registration on the preview's UI thread.
/// Drop it before changing the target, reopening Share, or destroying the window.
#[must_use]
pub struct ShareRequest {
    manager: DataTransferManager,
    token: i64,
    target: Arc<Target>,
    _apartment: Apartment,
}

/// Display Windows Share on a preview HWND and provide the selected file on demand.
pub fn show(hwnd: isize, path: &Path) -> io::Result<ShareRequest> {
    let (registration, interop) = register(hwnd, path)?;
    // SAFETY: the source registration is active and tied to this validated HWND.
    unsafe { interop.ShowShareUIForWindow(HWND(hwnd as _)) }.map_err(io::Error::other)?;
    Ok(registration)
}

fn register(hwnd: isize, path: &Path) -> io::Result<(ShareRequest, IDataTransferManagerInterop)> {
    // SAFETY: the window APIs take a handle value and accept a null process-ID output.
    // The thread match also prohibits associating the registration with an unrelated HWND.
    if unsafe { GetWindowThreadProcessId(hwnd as _, null_mut()) != GetCurrentThreadId() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Share requires a preview window owned by the calling thread",
        ));
    }

    let path = std::path::absolute(path)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Share requires a file path"))?;
    let title = HSTRING::from_wide(&name.encode_wide().collect::<Vec<_>>());
    let path = HSTRING::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>());
    let apartment = Apartment::enter()?;
    let interop =
        factory::<DataTransferManager, IDataTransferManagerInterop>().map_err(io::Error::other)?;
    let hwnd = HWND(hwnd as _);
    // SAFETY: hwnd belongs to the calling UI thread, and this is the corresponding
    // WinRT class activation factory.
    let manager =
        unsafe { interop.GetForWindow::<DataTransferManager>(hwnd) }.map_err(io::Error::other)?;
    let target = Arc::new(Target {
        path,
        title,
        state: AtomicU8::new(WAITING),
    });
    let callback_target = Arc::clone(&target);
    let handler =
        TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let request = args.Request()?;
            if !callback_target.claim() {
                return fail(&request, "Select Share again to send the current file.");
            }
            if begin_transfer(&request, Arc::clone(&callback_target)).is_err() {
                fail(
                    &request,
                    "Windows could not open the selected file for sharing.",
                )?;
            }
            Ok(())
        });
    let token = manager.DataRequested(&handler).map_err(io::Error::other)?;
    let registration = ShareRequest {
        manager,
        token,
        target,
        _apartment: apartment,
    };
    Ok((registration, interop))
}

impl Drop for ShareRequest {
    fn drop(&mut self) {
        self.target.state.store(CLOSED, Ordering::Release);
        let _ = self.manager.RemoveDataRequested(self.token);
    }
}

fn begin_transfer(request: &DataRequest, target: Arc<Target>) -> windows::core::Result<()> {
    let operation = StorageFile::GetFileFromPathAsync(&target.path)?;
    let deferral = request.GetDeferral()?;
    let complete = deferral.clone();
    let completed_request = request.clone();
    let handler = AsyncOperationCompletedHandler::<StorageFile>::new(move |sender, _| {
        if target.state.load(Ordering::Acquire) == CLOSED {
            let _ = fail(&completed_request, "The selected preview has closed.");
        } else {
            let result = sender.ok().and_then(|operation| operation.GetResults());
            if result
                .and_then(|file| target.publish(&completed_request.Data()?, file))
                .is_err()
            {
                let _ = fail(
                    &completed_request,
                    "Windows could not open the selected file for sharing.",
                );
            }
        }
        let _ = complete.Complete();
        Ok(())
    });
    if operation.SetCompleted(&handler).is_err() {
        let _ = fail(
            request,
            "Windows could not open the selected file for sharing.",
        );
        let _ = deferral.Complete();
    }
    Ok(())
}

fn fail(request: &DataRequest, reason: &str) -> windows::core::Result<()> {
    request.FailWithDisplayText(&HSTRING::from(reason))
}

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn enter() -> io::Result<Self> {
        // SAFETY: enter only claims this thread's STA and balances each success in Drop.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(io::Error::other)?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the !Send marker keeps Drop on the thread that called RoInitialize.
        unsafe { RoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::preview::{PreviewOptions, PreviewWindow};

    #[test]
    #[ignore = "requires the Windows Share source service"]
    fn two_window_share_registrations_resolve_independently_and_cancel_on_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let files = [dir.path().join("alpha.txt"), dir.path().join("beta.txt")];
        let windows = [1, 2].map(|id| {
            let (sink, _events) = std::sync::mpsc::channel();
            PreviewWindow::create(0, id, sink, PreviewOptions::default()).unwrap()
        });
        for path in &files {
            std::fs::write(path, b"local fixture").unwrap();
        }
        // Real, distinct HWND registrations. Both data packages stay private
        // to this test, without showing the chooser or sending to any target.
        let (first, _) = register(windows[0].hwnd(), &files[0]).unwrap();
        let (second, _) = register(windows[1].hwnd(), &files[1]).unwrap();
        let pending = [&first, &second].map(|request| {
            assert!(request.target.claim());
            assert!(!request.target.claim());
            StorageFile::GetFileFromPathAsync(&request.target.path).unwrap()
        });
        for index in [1, 0] {
            let source = [&first, &second][index];
            let package = DataPackage::new().unwrap();
            let file = pending[index].join().unwrap();
            source.target.publish(&package, file).unwrap();
            let view = package.GetView().unwrap();
            let items = view.GetStorageItemsAsync().unwrap().join().unwrap();
            assert_eq!(items.Size().unwrap(), 1);
            let actual = items.GetAt(0).unwrap().Path().unwrap().to_os_string();
            assert_eq!(actual, files[index].as_os_str());
            assert_eq!(
                view.Properties().unwrap().Title().unwrap().to_os_string(),
                files[index].file_name().unwrap()
            );
        }
        drop(first);
        let (old, _) = register(windows[0].hwnd(), &files[1]).unwrap();
        let stale = Arc::clone(&old.target);
        assert!(stale.claim());
        let operation = StorageFile::GetFileFromPathAsync(&stale.path).unwrap();
        drop(old);
        let (new, _) = register(windows[0].hwnd(), &files[0]).unwrap();
        let package = DataPackage::new().unwrap();
        let err = stale
            .publish(&package, operation.join().unwrap())
            .unwrap_err();
        assert_eq!(err.code(), windows::Win32::Foundation::E_ABORT);
        assert!(new.target.claim());
    }
}
