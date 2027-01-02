// SPDX-License-Identifier: MPL-2.0

//! The Shell's own delete, told to recycle and stopped where it would not.

use std::path::Path;
use std::{cell::Cell, rc::Rc};

use crate::RecycleError;
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IBindCtx,
};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, PCWSTR, Ref, Result as ComResult};

/// What the Shell told the sink about the one item.
#[derive(Default)]
struct Outcome {
    /// The Shell was going to delete it outright; it was stopped.
    refused: Cell<bool>,
    /// It is in the Recycle Bin.
    recycled: Cell<bool>,
}

#[windows::core::implement(IFileOperationProgressSink)]
struct Sink(Rc<Outcome>);

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> ComResult<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> ComResult<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    /// The Shell sets this flag only on an item it is going to recycle.
    /// Without it the item would be deleted outright — a volume with no
    /// Recycle Bin, or an item too large for it — so the delete is
    /// stopped here, before the item is touched.
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> ComResult<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.0.refused.set(true);
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    /// A recycled item comes back as the one now in the Recycle Bin.
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        deleted: HRESULT,
        recycled: Ref<IShellItem>,
    ) -> ComResult<()> {
        if deleted.is_ok() && !recycled.is_null() {
            self.0.recycled.set(true);
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> ComResult<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> ComResult<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> ComResult<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> ComResult<()> {
        Ok(())
    }
}

fn com(error: windows::core::Error) -> RecycleError {
    // HRESULT_FROM_WIN32 of file-not-found and path-not-found.
    if matches!(error.code().0 as u32, 0x8007_0002 | 0x8007_0003) {
        RecycleError::Missing(error.message())
    } else {
        RecycleError::Shell(error.message())
    }
}

/// `path` as the Shell parses it: without the long-path prefix, and ended.
fn parsing_name(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    let mut name: Vec<u16> = if wide.starts_with(&unc) {
        r"\\"
            .encode_utf16()
            .chain(wide[unc.len()..].iter().copied())
            .collect()
    } else if wide.starts_with(&verbatim) {
        wide[verbatim.len()..].to_vec()
    } else {
        wide
    };
    name.push(0);
    name
}

/// Move the item at `path` to the Recycle Bin, or leave it where it is.
///
/// On a thread of its own: the Shell wants a single-threaded apartment,
/// and the worker this is called on is not this code's to initialise.
pub(crate) fn recycle(path: &Path) -> Result<(), RecycleError> {
    let name = parsing_name(path);
    std::thread::Builder::new()
        .name("koru-recycle".into())
        .spawn(move || {
            // SAFETY: initialised and uninitialised on this thread alone;
            // every COM object `operate` makes is dropped before it returns.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                    .ok()
                    .map_err(com)?;
                let result = operate(&name);
                CoUninitialize();
                result
            }
        })
        .map_err(|error| RecycleError::Shell(error.to_string()))?
        .join()
        .map_err(|_| RecycleError::NoAnswer)?
}

/// # Safety
/// COM is initialised on this thread, and `name` ends in a NUL.
unsafe fn operate(name: &[u16]) -> Result<(), RecycleError> {
    let outcome = Rc::new(Outcome::default());
    // SAFETY: `name` is a live NUL-terminated string for each call that
    // reads it; the interfaces are used on the thread that made them.
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None::<&IBindCtx>).map_err(com)?;
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(com)?;
        // No dialog of any kind: this process has no window to own one.
        operation
            .SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)
            .map_err(com)?;
        let sink: IFileOperationProgressSink = Sink(outcome.clone()).into();
        operation.DeleteItem(&item, &sink).map_err(com)?;
        let performed = operation.PerformOperations();
        if outcome.refused.get() {
            return Err(RecycleError::Refused);
        }
        performed.map_err(com)?;
        if operation.GetAnyOperationsAborted().map_err(com)?.as_bool() || !outcome.recycled.get() {
            return Err(RecycleError::NotMoved);
        }
    }
    Ok(())
}
