// SPDX-License-Identifier: MPL-2.0

//! Local file work is addressed by a tab instance and the editor's request
//! ticket. A late reply can never write into a replacement tab or buffer.
use super::*;
use crate::notepad_view::{FileFailure, NotepadRequest, NotepadView, ReadTicket};
use koru_api_client::directory_roots::*;
use koru_workspace_host::directory_roots::session::{FileTabRef, RecentFiles};
use std::{
    cell::Cell,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

mod ime;

#[derive(Default)]
pub(super) struct DirectoryFiles {
    pub(super) recents: RecentFiles,
    jobs: Vec<Job>,
    copies: Vec<(u64, u64, Vec<u8>)>,
    restored: Vec<u64>,
    explicit_loads: std::collections::HashSet<u64>,
    pub(super) reactivated: Cell<bool>,
    focused: Option<u64>,
}
struct Job {
    tab: u64,
    operation: Operation,
    receiver: Receiver<Reply>,
}
#[derive(Clone, Copy)]
enum Operation {
    Read(ReadTicket),
    Save(u64),
    Copy(u64),
}
impl Operation {
    fn failed(self, failure: Failure) -> Reply {
        match self {
            Self::Read(ticket) => Reply::Read(ticket, Err(failure)),
            Self::Save(id) => Reply::Save(id, Err(failure)),
            Self::Copy(id) => Reply::Copy(id, Err(failure)),
        }
    }
}
enum Reply {
    Read(ReadTicket, Result<DirectoryFile, Failure>),
    Save(u64, Result<DirectoryWriteResult, Failure>),
    Copy(u64, Result<DirectoryWriteResult, Failure>),
}
struct Failure {
    failure: FileFailure,
    recovery: Vec<DirectoryPath>,
}
impl Failure {
    fn message(message: String) -> Self {
        Self {
            failure: FileFailure::Unavailable(message),
            recovery: Vec::new(),
        }
    }
    fn public(error: PublicError) -> Self {
        let recovery = recovery_paths(&error);
        let failure = match &error {
            PublicError::Failure(f) if f.code == "changed_on_disk" => FileFailure::ChangedOnDisk,
            PublicError::Failure(f) if f.code == "unsupported_file" => {
                FileFailure::Unsupported(f.message.clone())
            }
            PublicError::Failure(f) if f.code == "read_only" => FileFailure::Other(format!(
                "{}: {}",
                koru_i18n::t(crate::format::lang(), koru_i18n::Key::TerminalReadOnly),
                f.message
            )),
            _ => FileFailure::Unavailable(error.to_string()),
        };
        Self { failure, recovery }
    }
}
impl DirectoryFiles {
    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.jobs.is_empty()).then(|| Instant::now() + Duration::from_millis(30))
    }
    fn work(
        &mut self,
        tab: u64,
        operation: Operation,
        task: impl FnOnce(Result<koru_api_client::Client, Failure>) -> Reply + Send + 'static,
    ) {
        let root = crate::search::gateway_root();
        let (sender, receiver) = mpsc::channel();
        // Unit tests never start a transport, even through a dependency.
        if cfg!(test) {
            return;
        }
        // A failed spawn/panic disconnects the receiver; polling translates it
        // into this operation's failure, so no editor remains saving forever.
        let _ = std::thread::Builder::new()
            .name("koru-file-pane".into())
            .spawn(move || {
                let scopes = &[READ_SCOPE, WRITE_SCOPE];
                let client = match root {
                    Some(root) => koru_api_client::Client::connect_at_first_party(
                        koru_channel::segment(),
                        root,
                        scopes,
                    ),
                    None => koru_api_client::Client::connect_first_party(
                        koru_channel::segment(),
                        scopes,
                    ),
                }
                .map_err(|error| Failure::message(error.to_string()));
                let _ = sender.send(task(client));
            });
        self.jobs.push(Job {
            tab,
            operation,
            receiver,
        });
    }
}
pub(super) fn file_name(target: &DirectoryTarget) -> String {
    target
        .relative
        .to_path_buf()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| {
            koru_i18n::t(crate::format::lang(), koru_i18n::Key::DirectoryUnavailable).to_owned()
        })
}
impl MainView {
    pub(super) fn restored_directory_file(
        &mut self,
        root: DirectoryRootId,
        relative: DirectoryPath,
    ) -> Tab {
        let target = DirectoryTarget { root, relative };
        let mut tab = Tab::notepad(NotepadView::loading(target.clone(), file_name(&target)));
        self.join_directory_rename(&mut tab);
        self.directory_files.restored.push(tab.id);
        tab
    }
    pub(super) fn file_view_mut(&mut self, id: u64) -> Option<&mut NotepadView> {
        self.panes
            .iter_groups_mut()
            .flat_map(|(_, group)| group.tabs_mut().iter_mut())
            .find(|tab| tab.id == id)
            .and_then(Tab::notepad_view_mut)
    }
    pub(super) fn open_directory_file(&mut self, target: DirectoryTarget) -> bool {
        if let Some(file) = FileTabRef::new(target.root, target.relative.clone()) {
            self.directory_files.recents.record(file);
        }
        let existing = self.panes.iter_groups().find_map(|(path, group)| {
            group
                .tabs()
                .iter()
                .enumerate()
                .find(|(_, tab)| {
                    tab.notepad_view()
                        .is_some_and(|view| view.target() == &target)
                })
                .map(|(index, _)| (path.clone(), index))
        });
        if let Some((path, index)) = existing {
            self.panes.set_focus(path);
            self.select(index);
            return true;
        }
        let mut tab = Tab::notepad(NotepadView::loading(target.clone(), file_name(&target)));
        self.join_directory_rename(&mut tab);
        self.directory_files.explicit_loads.insert(tab.id);
        self.tabs_mut().push(tab);
        self.slides_mut().clear();
        self.relayout();
        self.select(self.tabs().len() - 1);
        true
    }
    pub(super) fn directory_copy_destination(
        &mut self,
        tab: u64,
        request: u64,
        path: Option<PathBuf>,
    ) -> bool {
        let Some(index) = self
            .directory_files
            .copies
            .iter()
            .position(|(id, ticket, _)| *id == tab && *ticket == request)
        else {
            return false;
        };
        let (_, _, bytes) = self.directory_files.copies.remove(index);
        let Some(path) = path else {
            if let Some(view) = self.file_view_mut(tab) {
                view.apply_copy_result(request, None, Vec::new());
            }
            return true;
        };
        self.directory_files
            .work(tab, Operation::Copy(request), move |client| {
                Reply::Copy(
                    request,
                    client.and_then(|client| {
                        let label = |key| koru_i18n::t(crate::format::lang(), key).to_owned();
                        let parent =
                            path.parent()
                                .filter(|_| path.is_absolute())
                                .ok_or_else(|| {
                                    Failure::message(label(
                                        koru_i18n::Key::DirectoryCopyAttachedFolder,
                                    ))
                                })?;
                        let name = path.file_name().ok_or_else(|| {
                            Failure::message(label(koru_i18n::Key::DirectoryCopyFileName))
                        })?;
                        let resolved = client
                            .directory_roots()
                            .resolve(&ResolveDirectory {
                                path: DirectoryPath::from_path(parent),
                            })
                            .map_err(Failure::public)?;
                        let binding = resolved
                            .binding
                            .filter(|binding| binding.status == DirectoryRootStatus::Active)
                            .ok_or_else(|| {
                                Failure::message(label(koru_i18n::Key::DirectoryCopyAttachedFolder))
                            })?;
                        let mut relative = resolved
                            .relative
                            .to_path_buf()
                            .map_err(|error| Failure::message(error.to_string()))?;
                        relative.push(name);
                        client
                            .directory_roots()
                            .copy_file(&CopyDirectoryFile {
                                target: DirectoryTarget {
                                    root: binding.root.id,
                                    relative: DirectoryPath::from_path(&relative),
                                },
                                bytes,
                            })
                            .map_err(Failure::public)
                    }),
                )
            });
        true
    }
    pub(super) fn maintain_directory_files(&mut self) -> bool {
        let mut changed = false;
        let live: std::collections::HashSet<_> = self
            .panes
            .iter_groups()
            .flat_map(|(_, group)| group.tabs().iter().map(|tab| tab.id))
            .collect();
        self.directory_files
            .explicit_loads
            .retain(|id| live.contains(id));
        self.directory_files.restored.retain(|id| live.contains(id));
        self.directory_files
            .copies
            .retain(|(id, _, _)| live.contains(id));
        // Only a successful registry read proves absence. Unavailable roots
        // remain real loading/error panes and can recover when the root returns.
        if let Some(snapshot) = &self.directory_ui.snapshot {
            let roots: Vec<_> = snapshot
                .roots
                .iter()
                .map(|binding| binding.root.id)
                .collect();
            self.directory_files
                .recents
                .retain_known_roots(|root| roots.contains(&root));
            let restored = std::mem::take(&mut self.directory_files.restored);
            for (_, group) in self.panes.iter_groups_mut() {
                let indexes: Vec<_> = group
                    .tabs()
                    .iter()
                    .enumerate()
                    .filter(|(_, tab)| {
                        restored.contains(&tab.id)
                            && tab.notepad_view().is_some_and(|view| {
                                !roots.contains(&view.target().root) && !view.requires_close_guard()
                            })
                    })
                    .map(|(index, _)| index)
                    .collect();
                for index in indexes.into_iter().rev() {
                    changed |= group.close_tab(index);
                }
            }
        }
        let focused = self
            .tabs()
            .active_tab()
            .notepad_view()
            .map(|_| self.tabs().active_tab().id);
        let reactivated = self.directory_files.reactivated.replace(false);
        if reactivated {
            for (_, group) in self.panes.iter_groups_mut() {
                for tab in group.tabs_mut().iter_mut() {
                    if let Some(view) = tab.notepad_view_mut() {
                        view.request_check();
                    }
                }
            }
        }
        if focused != self.directory_files.focused {
            self.directory_files.focused = focused;
            if let Some(id) = focused
                && let Some(view) = self.file_view_mut(id)
            {
                view.request_check();
            }
        }
        let mut replies = Vec::new();
        self.directory_files
            .jobs
            .retain(|job| match job.receiver.try_recv() {
                Ok(reply) => {
                    replies.push((job.tab, reply));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    replies.push((
                        job.tab,
                        job.operation.failed(Failure::message(
                            koru_i18n::t(
                                crate::format::lang(),
                                koru_i18n::Key::DirectoryUnavailable,
                            )
                            .to_owned(),
                        )),
                    ));
                    false
                }
            });
        for (tab, reply) in replies {
            let Some(view) = self.file_view_mut(tab) else {
                continue;
            };
            match reply {
                Reply::Read(ticket, Ok(file)) => {
                    changed |= view.apply_read(ticket, file);
                }
                Reply::Read(ticket, Err(error)) => {
                    changed |= view.apply_read_error(ticket, error.failure);
                }
                Reply::Save(id, Ok(result)) => {
                    view.apply_saved(id, result.file.fingerprint, result.recovery_paths);
                    changed = true;
                }
                Reply::Save(id, Err(error)) => {
                    view.apply_save_error(id, error.failure, error.recovery);
                    changed = true;
                }
                Reply::Copy(id, result) => {
                    let (answer, recovery) = match result {
                        Ok(result) => (Ok(()), result.recovery_paths),
                        Err(error) => {
                            let message = match error.failure {
                                FileFailure::ChangedOnDisk => koru_i18n::t(
                                    crate::format::lang(),
                                    koru_i18n::Key::DirectoryExternalChanged,
                                )
                                .to_owned(),
                                FileFailure::Unavailable(message)
                                | FileFailure::Unsupported(message)
                                | FileFailure::Other(message) => message,
                            };
                            (Err(message), error.recovery)
                        }
                    };
                    view.apply_copy_result(id, Some(answer), recovery);
                    changed = true;
                }
            }
        }
        let mut requests = Vec::new();
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                let id = tab.id;
                if let Some(view) = tab.notepad_view_mut() {
                    requests.extend(
                        view.take_requests()
                            .into_iter()
                            .map(|request| (id, request)),
                    );
                }
            }
        }
        for (tab, request) in requests {
            changed = true;
            match request {
                NotepadRequest::Read { target, ticket } => {
                    let unavailable = self.directory_ui.supported == Some(false)
                        || self.directory_ui.snapshot.as_ref().is_some_and(|snapshot| {
                            snapshot
                                .roots
                                .iter()
                                .find(|binding| binding.root.id == target.root)
                                .is_none_or(|binding| binding.status != DirectoryRootStatus::Active)
                        });
                    if unavailable {
                        let message = koru_i18n::t(
                            crate::format::lang(),
                            koru_i18n::Key::DirectoryUnavailable,
                        )
                        .to_owned();
                        if let Some(view) = self.file_view_mut(tab) {
                            changed |=
                                view.apply_read_error(ticket, FileFailure::Unavailable(message));
                        }
                        continue;
                    }
                    let background =
                        matches!(ticket.intent, crate::notepad_view::ReadIntent::Check)
                            && !self.directory_files.explicit_loads.remove(&tab);
                    self.directory_files
                        .work(tab, Operation::Read(ticket), move |client| {
                            Reply::Read(
                                ticket,
                                client.and_then(|client| {
                                    if background {
                                        client
                                            .directory_roots()
                                            .check_file(&target)
                                            .map_err(Failure::public)
                                    } else {
                                        client
                                            .directory_roots()
                                            .read_file(&target)
                                            .map_err(Failure::public)
                                    }
                                }),
                            )
                        })
                }
                NotepadRequest::Save {
                    request_id,
                    target,
                    expected_fingerprint,
                    bytes,
                } => self
                    .directory_files
                    .work(tab, Operation::Save(request_id), move |client| {
                        Reply::Save(
                            request_id,
                            client.and_then(|client| {
                                client
                                    .directory_roots()
                                    .save_file(&SaveDirectoryFile {
                                        target,
                                        expected_fingerprint,
                                        bytes,
                                    })
                                    .map_err(Failure::public)
                            }),
                        )
                    }),
                NotepadRequest::SaveCopy { request_id, bytes } => {
                    let Some(view) = self.file_view_mut(tab) else {
                        continue;
                    };
                    let name = view.name().to_owned();
                    self.directory_files.copies.push((tab, request_id, bytes));
                    self.ask_pane(PaneRequest::ChooseDirectoryFileCopy {
                        tab,
                        request: request_id,
                        name,
                    });
                }
                NotepadRequest::ConfirmReload => self.confirm_directory_reload(tab),
                NotepadRequest::OpenInApp { target } => {
                    self.directory_action(crate::panes::directory_tree::Action::OpenInApp(target));
                }
                // Pressed by a screen reader: the menu a click on the `…`
                // opens, under the same button — only for the tab in front,
                // which is the only one that shows it.
                NotepadRequest::OpenMenu => {
                    if self.tabs().active_tab().id == tab
                        && let Some(button) = self.document_ai_button()
                    {
                        self.open_document_menu(button.rect());
                    }
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests;
