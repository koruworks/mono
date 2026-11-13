// SPDX-License-Identifier: MPL-2.0

//! Receipt-owned temporary storage. Native support is deliberately narrow:
//! Windows atomic no-replace promotion and a nonblocking allocation lease.
//! Other platforms fail explicitly until their native contract is implemented.
use super::*;
use koru_store_core::adoption::{Job, OwnedStage};

pub(super) fn allocate(
    backend: &SqliteBackend,
    job: &Job,
) -> Result<Box<dyn OwnedStage<SqliteWorkspace>>> {
    job.validate()?;
    if backend.is_memory() {
        return Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ));
    }
    #[cfg(windows)]
    {
        native::allocate(backend, job)
    }
    #[cfg(not(windows))]
    {
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ))
    }
}

pub(super) fn recover(
    backend: &SqliteBackend,
    job: &Job,
) -> Result<Box<dyn koru_store_core::adoption::OwnedPromotion>> {
    job.validate()?;
    if backend.is_memory() {
        return Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ));
    }
    #[cfg(windows)]
    {
        native::recover(backend, job)
    }
    #[cfg(not(windows))]
    {
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ))
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use koru_store_core::adoption::{AllocationReceipt, OwnedPromotion, Phase};
    use koru_store_core::{Code, Error};
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK,
        LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    const RECEIPT: &str = "adoption-owner.v1";
    const STAGES: &str = ".adoption";
    fn storage(_: impl std::fmt::Display) -> Error {
        Error::new(
            Code::StorageFailed,
            "owned adoption storage operation failed",
        )
    }
    fn conflict() -> Error {
        Error::bare(Code::IdempotencyConflict)
    }

    struct Stage {
        receipt: AllocationReceipt,
        repo: Option<SqliteWorkspace>,
        source: PathBuf,
        destination: PathBuf,
        lease: File,
    }
    struct Promotion {
        receipt: AllocationReceipt,
        source: PathBuf,
        destination: PathBuf,
        _lease: File,
    }

    fn source(backend: &SqliteBackend, receipt: &AllocationReceipt) -> PathBuf {
        let nonce = receipt
            .allocation
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        backend
            .root
            .join(WORKSPACES_DIR)
            .join(STAGES)
            .join(format!("{}-{nonce}", receipt.operation.to_storage()))
    }
    fn lease(backend: &SqliteBackend, receipt: &AllocationReceipt) -> Result<File> {
        // The lease lives outside the promoted directory: Windows refuses a
        // directory rename while a child file handle remains open, including
        // a share-delete receipt handle. A lease file is never ownership.
        let parent = backend.root.join(WORKSPACES_DIR).join(".adoption-leases");
        std::fs::create_dir_all(&parent).map_err(storage)?;
        let name = source(backend, receipt)
            .file_name()
            .ok_or_else(conflict)?
            .to_owned();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(parent.join(name))
            .map_err(storage)?;
        // Synchronous handle, FAIL_IMMEDIATELY: never wait under any Store or
        // catalog guard. Closing the handle releases the lock even on panic.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        let locked = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if locked == 0 {
            return Err(Error::new(
                Code::StorageFailed,
                "adoption allocation is already in use",
            ));
        }
        Ok(file)
    }
    fn check_receipt(path: &Path, expected: &AllocationReceipt, fresh: bool) -> Result<()> {
        let mut file = open_receipt(path, fresh)?;
        let bytes = expected.canonical()?;
        if fresh {
            file.write_all(&bytes).map_err(storage)?;
            file.sync_all().map_err(storage)?;
        }
        file.seek(SeekFrom::Start(0)).map_err(storage)?;
        let mut held = Vec::new();
        (&mut file)
            .take(4097)
            .read_to_end(&mut held)
            .map_err(storage)?;
        if held != bytes {
            return Err(conflict());
        }
        Ok(())
    }
    fn open_receipt(path: &Path, fresh: bool) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(fresh)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
            .map_err(storage)
    }
    pub(super) fn allocate(
        backend: &SqliteBackend,
        job: &Job,
    ) -> Result<Box<dyn OwnedStage<SqliteWorkspace>>> {
        if !matches!(
            job.phase,
            Phase::Reserved { .. } | Phase::Allocated { .. } | Phase::Receiving { .. }
        ) {
            return Err(conflict());
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let lease = lease(backend, &receipt)?;
        let source = source(backend, &receipt);
        std::fs::create_dir_all(source.parent().ok_or_else(conflict)?).map_err(storage)?;
        let fresh = match std::fs::create_dir(&source) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(storage(error)),
        };
        // A crash before receipt creation leaves an unowned directory. Never
        // fill its missing marker based on shape; reserve another nonce.
        check_receipt(&source.join(RECEIPT), &receipt, fresh)?;
        let path = source.join(WORKSPACE_FILE);
        let repo = if matches!(job.phase, Phase::Reserved { .. }) {
            // An exact receipt authorizes recovery of interrupted initialization.
            SqliteWorkspace::open(&path)?
        } else {
            let connection = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .map_err(crate::db::sql_failed)?;
            SqliteWorkspace::reopen_adoption(connection)?
        };
        Ok(Box::new(Stage {
            receipt,
            repo: Some(repo),
            source,
            destination: backend.workspace_dir(job.intent.consent.workspace),
            lease,
        }))
    }
    pub(super) fn recover(backend: &SqliteBackend, job: &Job) -> Result<Box<dyn OwnedPromotion>> {
        if !matches!(job.phase, Phase::Ready { .. }) {
            return Err(conflict());
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let lease = lease(backend, &receipt)?;
        let source = source(backend, &receipt);
        let destination = backend.workspace_dir(job.intent.consent.workspace);
        let retained = if source.try_exists().map_err(storage)? {
            &source
        } else {
            &destination
        };
        check_receipt(&retained.join(RECEIPT), &receipt, false)?;
        if retained == &source {
            let connection = rusqlite::Connection::open_with_flags(
                source.join(WORKSPACE_FILE),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .map_err(crate::db::sql_failed)?;
            SqliteWorkspace::reopen_adoption(connection)?.close_adoption()?;
        }
        Ok(Box::new(Promotion {
            receipt,
            source,
            destination,
            _lease: lease,
        }))
    }
    impl OwnedStage<SqliteWorkspace> for Stage {
        fn receipt(&self) -> &AllocationReceipt {
            &self.receipt
        }
        fn repository(&mut self) -> &mut SqliteWorkspace {
            self.repo.as_mut().expect("open owned stage")
        }
        fn close(mut self: Box<Self>) -> Result<Box<dyn OwnedPromotion>> {
            self.repo
                .take()
                .expect("open owned stage")
                .close_adoption()?;
            let Stage {
                receipt,
                source,
                destination,
                lease,
                ..
            } = *self;
            Ok(Box::new(Promotion {
                receipt,
                source,
                destination,
                _lease: lease,
            }))
        }
    }
    impl OwnedPromotion for Promotion {
        fn receipt(&self) -> &AllocationReceipt {
            &self.receipt
        }
        fn promote(&mut self, ready: &Job) -> Result<()> {
            if !matches!(ready.phase, Phase::Ready { .. }) {
                return Err(conflict());
            }
            self.receipt.check_job(ready)?;
            if !self.source.try_exists().map_err(storage)? {
                // Exact already-promoted receipt recovers a lost rename reply.
                return check_receipt(&self.destination.join(RECEIPT), &self.receipt, false);
            }
            let source: Vec<u16> = self
                .source
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            let destination: Vec<u16> = self
                .destination
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            // Deliberately omit REPLACE_EXISTING and COPY_ALLOWED. Both paths
            // are children of one root; no check-then-overwriting rename.
            if unsafe {
                MoveFileExW(
                    source.as_ptr(),
                    destination.as_ptr(),
                    MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                let error = std::io::Error::last_os_error();
                // This post-failure observation only classifies the refusal;
                // it never authorizes replacement or a second rename.
                let collision = matches!(error.raw_os_error(), Some(80 | 183))
                    || std::fs::symlink_metadata(&self.destination).is_ok();
                return Err(Error::new(
                    if collision {
                        Code::WorkspaceExists
                    } else {
                        Code::StorageFailed
                    },
                    format!(
                        "adoption destination could not be claimed without replacement (native error {:?})",
                        error.raw_os_error()
                    ),
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
