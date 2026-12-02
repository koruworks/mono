// SPDX-License-Identifier: MPL-2.0

//! Publication uses already-owned file handles. A pathname may be replaced by
//! another process; it must never choose the source object of a rename.

use super::*;

#[cfg(windows)]
pub(super) fn open_original(path: &Path) -> DirectoryResult<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    OpenOptions::new()
        .access_mode(0x8000_0000 | 0x0001_0000) // GENERIC_READ | DELETE
        .share_mode(1) // readers only; refuse other writes and namespace changes
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io_error)
}

#[cfg(not(windows))]
pub(super) fn open_original(_path: &Path) -> DirectoryResult<File> {
    Err(unavailable())
}

#[cfg(windows)]
pub(in super::super) fn rename_exclusive(file: &File, destination: &Path) -> DirectoryResult<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
    };
    let mut name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    // checked() returns canonical Win32 verbatim paths. FileRenameInfo needs
    // the NT spelling, including for UNC and names beyond MAX_PATH.
    if !name.starts_with(&[92, 92, 63, 92]) || name.contains(&0) {
        return Err(DirectoryError::new(
            "invalid_request",
            "Expected a canonical destination",
        ));
    }
    name[1] = 63; // \\?\ -> \??\, preserving every remaining UTF-16 unit
    let name_bytes = name
        .len()
        .checked_mul(2)
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| DirectoryError::new("invalid_request", "The destination is too long"))?;
    name.push(0);
    // The Win32 wrapper needs an actual trailing NUL even though the length
    // excludes it. Without it the physical probe observed a garbage suffix.
    let bytes = (std::mem::offset_of!(FILE_RENAME_INFO, FileName) + name.len() * 2)
        .max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: aligned zeroed storage includes the struct and full NUL-terminated
    // name. The borrowed DELETE-capable handle remains live for the call.
    let renamed = unsafe {
        (*info).Anonymous.ReplaceIfExists = 0;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = name_bytes;
        std::ptr::copy_nonoverlapping(name.as_ptr(), (*info).FileName.as_mut_ptr(), name.len());
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            bytes as u32,
        )
    };
    if renamed == 0 {
        let error = std::io::Error::last_os_error();
        return Err(if error.kind() == std::io::ErrorKind::AlreadyExists {
            DirectoryError::new("already_exists", "A file already exists at this location")
        } else {
            io_error(error)
        });
    }
    Ok(())
}

#[cfg(not(windows))]
pub(in super::super) fn rename_exclusive(_file: &File, _destination: &Path) -> DirectoryResult<()> {
    Err(unavailable())
}

#[cfg(not(windows))]
fn unavailable() -> DirectoryError {
    DirectoryError::new(
        "capability_unavailable",
        "Safe native file publication is unavailable on this platform",
    )
}
