// SPDX-License-Identifier: MPL-2.0

//! Receipt-owned temporary storage. Native support is deliberately narrow:
//! Windows atomic no-replace promotion and a nonblocking allocation lease.
//! Other platforms fail explicitly until their native contract is implemented.
use super::*;
use koru_store_core::adoption::{Job, OwnedStage};

pub(super) fn prepare_display(
    backend: &SqliteBackend,
    job: &Job,
) -> Result<Option<koru_store_core::bootstrap::PreparedAdoptionDisplay>> {
    job.validate()?;
    if backend.is_memory() {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        native::prepare_display(backend, job).map(Some)
    }
    #[cfg(not(windows))]
    {
        let _ = job;
        Ok(None)
    }
}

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

pub(super) fn open_published(backend: &SqliteBackend, job: &Job) -> Result<SqliteWorkspace> {
    #[cfg(windows)]
    {
        native::open_published(backend, job)
    }
    #[cfg(not(windows))]
    {
        let _ = (backend, job);
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ))
    }
}

pub(super) fn retirement(
    backend: &SqliteBackend,
    job: &Job,
) -> Result<Option<Box<dyn koru_store_core::adoption::OwnedPromotion>>> {
    job.validate()?;
    if backend.is_memory() {
        return if matches!(job.phase, koru_store_core::adoption::Phase::Admitted) {
            Ok(None)
        } else {
            Err(koru_store_core::Error::bare(
                koru_store_core::Code::SharedWorkspaceUnsupported,
            ))
        };
    }
    #[cfg(windows)]
    {
        native::retirement(backend, job)
    }
    #[cfg(not(windows))]
    {
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::SharedWorkspaceUnsupported,
        ))
    }
}

pub(super) fn prepare_completed_rejoin_cleanup(
    backend: &SqliteBackend,
    job: &Job,
) -> Result<Option<koru_store_core::adoption::CompletedRejoinCleanup>> {
    if backend.is_memory() {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        native::prepare_completed_rejoin_cleanup(backend, job).map(Some)
    }
    #[cfg(not(windows))]
    {
        let _ = job;
        Ok(None)
    }
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum CompletedStageEntry {
    Receipt,
    Data,
}

#[cfg(windows)]
fn completed_rejoin_stage_entry(
    name: &std::ffi::OsStr,
    ordinary_file: bool,
) -> Option<CompletedStageEntry> {
    if !ordinary_file {
        return None;
    }
    match name.to_str()? {
        ADOPTION_RECEIPT => Some(CompletedStageEntry::Receipt),
        ADOPTION_INDEX
        | WORKSPACE_FILE
        | "workspace.db-shm"
        | "workspace.db-wal"
        | "workspace.db-journal" => Some(CompletedStageEntry::Data),
        _ => None,
    }
}

#[cfg(windows)]
const ADOPTION_RECEIPT: &str = "adoption-owner.v1";
#[cfg(windows)]
const ADOPTION_INDEX: &str = "bootstrap-index.v1";

#[cfg(windows)]
mod native {
    use super::*;
    use koru_store_core::adoption::{AllocationReceipt, OwnedPromotion, Phase};
    use koru_store_core::ports::WorkspaceRepo;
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

    use super::{ADOPTION_INDEX as INDEX, ADOPTION_RECEIPT as RECEIPT};
    const STAGES: &str = ".adoption";
    pub(super) fn prepare_display(
        backend: &SqliteBackend,
        job: &Job,
    ) -> Result<koru_store_core::bootstrap::PreparedAdoptionDisplay> {
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let source = source(backend, &receipt);
        let destination = backend.workspace_dir(receipt.workspace);
        let job = job.clone();
        Ok(Box::new(move || {
            let directory = match job.phase {
                Phase::Ready { .. } if source.try_exists().map_err(storage)? => source,
                Phase::Ready { .. } | Phase::Promoted { .. } => {
                    if source.try_exists().map_err(storage)? {
                        return Err(conflict());
                    }
                    destination
                }
                _ => return Err(conflict()),
            };
            // Unlike the effect/recovery lease, every open here is existing
            // and read-only. Never call lease(), allocate(), or from_connection.
            // SQLite itself may create an empty WAL/SHM or change SHM read
            // coordination at this exact DB path; no application row is written.
            let mut file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(directory.join(RECEIPT))
                .map_err(storage)?;
            let mut bytes = Vec::new();
            (&mut file)
                .take(4097)
                .read_to_end(&mut bytes)
                .map_err(storage)?;
            if bytes != receipt.canonical()? {
                return Err(conflict());
            }
            drop(file);
            let index = koru_store_core::bootstrap::Index::decode(
                &std::fs::read(directory.join(INDEX)).map_err(storage)?,
            )?;
            if !matches!(job.phase, Phase::Ready { cut, .. } | Phase::Promoted { cut, .. } if cut == index.digest())
            {
                return Err(conflict());
            }
            let connection = rusqlite::Connection::open_with_flags(
                directory.join(WORKSPACE_FILE),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(crate::db::sql_failed)?;
            connection
                .execute_batch("BEGIN DEFERRED")
                .map_err(crate::db::sql_failed)?;
            let repo = SqliteWorkspace::read_adoption(connection)?;
            let activation = repo.shared_activation()?.ok_or_else(conflict)?;
            let id = index.index().governance;
            let governance = repo.capture_activation_document(id)?;
            let original_governance = repo
                .updates_after(id, None)?
                .first()
                .ok_or_else(conflict)?
                .bytes
                .clone();
            Ok(koru_store_core::bootstrap::CapturedAdoptionDisplay {
                allocation: receipt,
                index,
                receipt: activation,
                governance,
                original_governance,
            })
        }))
    }
    pub(super) fn open_published(backend: &SqliteBackend, job: &Job) -> Result<SqliteWorkspace> {
        if !matches!(job.phase, Phase::Complete { .. }) {
            return Err(conflict());
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let destination = backend.workspace_dir(receipt.workspace);
        check_receipt(&destination.join(RECEIPT), &receipt, false)?;
        let connection = rusqlite::Connection::open_with_flags(
            destination.join(WORKSPACE_FILE),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .map_err(crate::db::sql_failed)?;
        // Existing-only custody is established above. Normal supported forward
        // migrations remain available; no CREATE flag/creation seal is used.
        SqliteWorkspace::from_connection(connection)
    }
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
    fn retain_index(
        directory: &Path,
        job: &Job,
        index: &koru_store_core::bootstrap::VerifiedIndex,
    ) -> Result<()> {
        if !matches!(job.phase,Phase::Receiving { cut, .. } if cut == index.digest()) {
            return Err(conflict());
        }
        let bytes = index.index().canonical()?;
        let path = directory.join(INDEX);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(&bytes).map_err(storage)?;
                file.sync_all().map_err(storage)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let held = std::fs::read(&path).map_err(storage)?;
                if held != bytes {
                    return Err(Error::bare(Code::CorruptState));
                }
            }
            Err(error) => return Err(storage(error)),
        }
        Ok(())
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
            Phase::Reserved { .. }
                | Phase::Allocated { .. }
                | Phase::Receiving { .. }
                | Phase::Ready { .. }
        ) {
            return Err(conflict());
        }
        if matches!(job.phase, Phase::Ready { cut, .. } if job.member_name.as_ref().is_some_and(|name| name.acknowledged_cut == Some(cut)))
        {
            // After A's exact acknowledgement only read-only promotion
            // recovery remains. Reopening Ready is solely the pending own-name
            // transaction recovery, never a resource or public edit port.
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
        if !matches!(job.phase, Phase::Ready { .. } | Phase::Promoted { .. }) {
            return Err(conflict());
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let lease = lease(backend, &receipt)?;
        let source = source(backend, &receipt);
        let destination = backend.workspace_dir(job.intent.consent.workspace);
        if matches!(job.phase, Phase::Promoted { .. }) && source.try_exists().map_err(storage)? {
            // A durable Promoted phase proves that the no-replace move already
            // happened. Never publish a listing from an unpromoted source.
            return Err(conflict());
        }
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
    pub(super) fn retirement(
        backend: &SqliteBackend,
        job: &Job,
    ) -> Result<Option<Box<dyn OwnedPromotion>>> {
        if !job.phase.may_supersede() {
            return Err(conflict());
        }
        let destination = backend.workspace_dir(job.intent.consent.workspace);
        let canonical = destination.try_exists().map_err(storage)?;
        if !canonical && !matches!(job.phase, Phase::Retiring { .. } | Phase::Promoted { .. }) {
            return Ok(None);
        }
        if !matches!(
            job.phase,
            Phase::Ready { .. } | Phase::Promoted { .. } | Phase::Retiring { .. }
        ) {
            return Err(Error::bare(Code::WorkspaceExists));
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let lease = lease(backend, &receipt)?;
        let source = source(backend, &receipt);
        if canonical {
            check_receipt(&destination.join(RECEIPT), &receipt, false)?;
            if source.try_exists().map_err(storage)? {
                return Err(conflict());
            }
        } else {
            // Only a durable Retiring phase can recover a completed reverse
            // move. Promoted with no canonical bytes must not release a slot.
            if !matches!(job.phase, Phase::Retiring { .. }) {
                return Err(conflict());
            }
            check_receipt(&source.join(RECEIPT), &receipt, false)?;
        }
        Ok(Some(Box::new(Promotion {
            receipt,
            source,
            destination,
            _lease: lease,
        })))
    }

    pub(super) fn prepare_completed_rejoin_cleanup(
        backend: &SqliteBackend,
        job: &Job,
    ) -> Result<koru_store_core::adoption::CompletedRejoinCleanup> {
        if !matches!(job.phase, Phase::Complete { .. }) {
            return Err(conflict());
        }
        let receipt = AllocationReceipt::for_job(job)?;
        receipt.check_job(job)?;
        let root = backend.root.clone();
        Ok(Box::new(move || retire_completed_rejoin(root, receipt)))
    }

    fn retire_completed_rejoin(root: PathBuf, receipt: AllocationReceipt) -> Result<()> {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        let backend = SqliteBackend::new(root);
        let directory = source(&backend, &receipt);
        let Some(stage) = optional_metadata(&directory)? else {
            return Ok(());
        };
        let parent = directory.parent().ok_or_else(conflict)?;
        let workspaces = parent.parent().ok_or_else(conflict)?;
        let dirs = [
            stage,
            std::fs::symlink_metadata(parent).map_err(storage)?,
            std::fs::symlink_metadata(workspaces).map_err(storage)?,
        ];
        for meta in dirs {
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(conflict());
            }
        }

        let lease_parent = workspaces.join(".adoption-leases");
        if let Some(meta) = optional_metadata(&lease_parent)?
            && (!meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        {
            return Err(conflict());
        }
        let lease_path = lease_parent.join(directory.file_name().ok_or_else(conflict)?);
        if let Some(meta) = optional_metadata(&lease_path)?
            && (!meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        {
            return Err(conflict());
        }
        let _lease = lease(&backend, &receipt)?;

        // Re-read under the lease and use only the resolved owned directory.
        let Some(meta) = optional_metadata(&directory)? else {
            return Ok(());
        };
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(conflict());
        }
        for ancestor in [workspaces, parent] {
            let meta = std::fs::symlink_metadata(ancestor).map_err(storage)?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(conflict());
            }
        }
        let directory = directory.canonicalize().map_err(storage)?;
        let parent = parent.canonicalize().map_err(storage)?;
        if directory.parent() != Some(parent.as_path()) {
            return Err(conflict());
        }

        let mut files = Vec::new();
        let mut saw_receipt = false;
        for item in std::fs::read_dir(&directory).map_err(storage)? {
            let item = item.map_err(storage)?;
            let name = item.file_name();
            let meta = std::fs::symlink_metadata(item.path()).map_err(storage)?;
            let ordinary =
                meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0;
            match completed_rejoin_stage_entry(&name, ordinary).ok_or_else(conflict)? {
                CompletedStageEntry::Receipt => saw_receipt = true,
                CompletedStageEntry::Data => files.push(item.path()),
            }
        }
        if !saw_receipt {
            return Err(conflict());
        }
        let receipt_path = directory.join(RECEIPT);
        check_receipt(&receipt_path, &receipt, false)?;
        for file in files {
            std::fs::remove_file(file).map_err(storage)?;
        }
        std::fs::remove_file(receipt_path).map_err(storage)?;
        std::fs::remove_dir(&directory).map_err(storage)
    }

    fn optional_metadata(path: &Path) -> Result<Option<std::fs::Metadata>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(meta)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(storage(error)),
        }
    }

    fn move_no_replace(source: &Path, destination: &Path) -> Result<()> {
        let source_bytes: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination_bytes: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // Deliberately omit REPLACE_EXISTING and COPY_ALLOWED. Both paths are
        // on one owned volume; never check-then-overwrite or copy a directory.
        if unsafe {
            MoveFileExW(
                source_bytes.as_ptr(),
                destination_bytes.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            let error = std::io::Error::last_os_error();
            let collision = matches!(error.raw_os_error(), Some(80 | 183))
                || std::fs::symlink_metadata(destination).is_ok();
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
    impl OwnedStage<SqliteWorkspace> for Stage {
        fn receipt(&self) -> &AllocationReceipt {
            &self.receipt
        }
        fn repository(&mut self) -> &mut SqliteWorkspace {
            self.repo.as_mut().expect("open owned stage")
        }
        fn retain_index(
            &mut self,
            job: &Job,
            index: &koru_store_core::bootstrap::VerifiedIndex,
        ) -> Result<()> {
            self.receipt.check_job(job)?;
            retain_index(&self.source, job, index)
        }
        fn install_resource(
            &mut self,
            resource: &koru_store_core::bootstrap::PreparedResource,
            recheck: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            if resource.allocation() != &self.receipt {
                return Err(conflict());
            }
            self.repo
                .as_mut()
                .expect("open owned stage")
                .install_bootstrap_resource(resource, recheck)
        }
        fn commit_member_name(
            &mut self,
            commit: &koru_store_core::bootstrap::PreparedNameCommit,
            recheck: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            if commit.allocation() != &self.receipt {
                return Err(conflict());
            }
            self.repo
                .as_mut()
                .expect("open owned stage")
                .commit_bootstrap_name(commit, recheck)
        }
        fn seal_bootstrap(
            &mut self,
            job: &Job,
            index: &koru_store_core::bootstrap::VerifiedIndex,
            receipt: &koru_store_core::collaboration::ActivationReceipt,
            authority: &dyn koru_store_core::collaboration::Authority,
            extractor: &dyn koru_store_core::shared_blobs::ReferenceExtractor,
            recheck: &mut dyn FnMut() -> Result<()>,
        ) -> Result<koru_store_core::bootstrap::VerifiedInstallation> {
            self.receipt.check_job(job)?;
            let retained = koru_store_core::bootstrap::Index::decode(
                &std::fs::read(self.source.join(INDEX)).map_err(storage)?,
            )?;
            if retained.digest() != index.digest() {
                return Err(conflict());
            }
            let repo = self.repo.as_mut().expect("open owned stage");
            if matches!(job.phase, Phase::Receiving { .. }) {
                repo.install_bootstrap_receipt(job, index, receipt, recheck)?;
            } else if matches!(job.phase, Phase::Ready { cut, .. } if cut == index.digest()) {
                // Ready recovery reads the durable original index/receipt;
                // never synthesize a missing marker or rewrite its resources.
                recheck()?;
            } else {
                return Err(conflict());
            }
            koru_store_core::bootstrap::verify_installation(
                &self.receipt,
                repo,
                job,
                index,
                receipt,
                authority,
                extractor,
            )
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
        fn recover_installation(
            &mut self,
            job: &Job,
            authority: &dyn koru_store_core::collaboration::Authority,
            extractor: &dyn koru_store_core::shared_blobs::ReferenceExtractor,
        ) -> Result<koru_store_core::bootstrap::VerifiedInstallation> {
            self.receipt.check_job(job)?;
            let directory = if self.source.try_exists().map_err(storage)? {
                &self.source
            } else {
                &self.destination
            };
            check_receipt(&directory.join(RECEIPT), &self.receipt, false)?;
            let index = koru_store_core::bootstrap::Index::decode(
                &std::fs::read(directory.join(INDEX)).map_err(storage)?,
            )?;
            if !matches!(job.phase,Phase::Ready { cut, .. } | Phase::Promoted { cut, .. } if cut==index.digest())
            {
                return Err(conflict());
            }
            let connection = rusqlite::Connection::open_with_flags(
                directory.join(WORKSPACE_FILE),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(crate::db::sql_failed)?;
            let repo = SqliteWorkspace::reopen_adoption(connection)?;
            let receipt = repo.shared_activation()?.ok_or_else(conflict)?;
            let verified = koru_store_core::bootstrap::verify_installation(
                &self.receipt,
                &repo,
                job,
                &index,
                &receipt,
                authority,
                extractor,
            )?;
            drop(repo);
            Ok(verified)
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
            move_no_replace(&self.source, &self.destination)
        }
        fn retire(&mut self, retiring: &Job) -> Result<()> {
            if !matches!(retiring.phase, Phase::Retiring { .. }) {
                return Err(conflict());
            }
            self.receipt.check_job(retiring)?;
            if !self.destination.try_exists().map_err(storage)? {
                return check_receipt(&self.source.join(RECEIPT), &self.receipt, false);
            }
            check_receipt(&self.destination.join(RECEIPT), &self.receipt, false)?;
            move_no_replace(&self.destination, &self.source)
        }
    }
}

#[cfg(test)]
mod tests;
