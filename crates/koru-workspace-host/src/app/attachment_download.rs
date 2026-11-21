// SPDX-License-Identifier: MPL-2.0

//! Worker-to-window feedback for one guarded attachment transfer.
use super::*;
use koru_i18n::{Key, current, fill, t};
use koru_store_wire::AttachmentStatus;

pub(super) struct Notice {
    source: WindowId,
    workspace: WorkspaceId,
    profile: Option<uuid::Uuid>,
    id: u128,
    name: String,
    completions: mpsc::Sender<ImportMessage>,
    wake: EventLoopProxy<Wake>,
}

pub(super) struct Update {
    source: WindowId,
    workspace: WorkspaceId,
    profile: Option<uuid::Uuid>,
    id: u128,
    message: String,
    fraction: Option<f32>,
    begin: bool,
    finished: bool,
}

impl Notice {
    pub(super) fn new(
        worker: &FileActionWorker,
        source: WindowId,
        workspace: koru_store_core::WorkspaceId,
        profile: Option<uuid::Uuid>,
        name: &str,
    ) -> Self {
        let notice = Self {
            source,
            workspace: WorkspaceId::from_uuid(workspace.as_uuid()),
            profile,
            id: uuid::Uuid::new_v4().as_u128(),
            name: name.chars().filter(|c| !c.is_control()).take(120).collect(),
            completions: worker.completions.clone(),
            wake: worker.wake.clone(),
        };
        notice.send(
            t(current(), Key::AttachmentWaiting).into(),
            None,
            true,
            false,
        );
        notice
    }
    fn send(&self, message: String, fraction: Option<f32>, begin: bool, finished: bool) {
        let _ = self
            .completions
            .send(ImportMessage::AttachmentDownload(Update {
                source: self.source,
                workspace: self.workspace,
                profile: self.profile,
                id: self.id,
                message: format!("{} — {}", self.name, message),
                fraction,
                begin,
                finished,
            }));
        let _ = self.wake.send_event(Wake::Import);
    }
    pub(super) fn status(&self, status: AttachmentStatus) {
        let (message, fraction) = progress(status);
        self.send(message, fraction, false, false);
    }
    pub(super) fn finish(&self, result: Result<(), koru_store_core::Code>) {
        use koru_store_core::Code;
        let message = match result {
            Ok(()) => t(current(), Key::AttachmentReady),
            Err(Code::UnsupportedMediaType) => t(current(), Key::AttachmentSaveFirst),
            Err(Code::PayloadTooLarge) => t(current(), Key::AttachmentLimit),
            Err(Code::Forbidden) => t(current(), Key::AttachmentUnavailable),
            Err(_) => t(current(), Key::AttachmentRetry),
        };
        self.send(message.into(), None, false, true);
    }
}

fn progress(status: AttachmentStatus) -> (String, Option<f32>) {
    use AttachmentStatus as S;
    match status {
        S::Receiving { received, total } if total > 0 && received < total => {
            let percent = (u128::from(received) * 100 / u128::from(total)).min(99);
            (
                fill(
                    t(current(), Key::AttachmentReceiving),
                    &[&percent.to_string()],
                ),
                Some(received as f32 / total as f32),
            )
        }
        S::Receiving { .. } | S::Available { .. } => {
            (t(current(), Key::AttachmentChecking).into(), None)
        }
        S::Unavailable => (t(current(), Key::AttachmentWaitingPeer).into(), None),
        S::Queued | S::Arriving => (t(current(), Key::AttachmentStarting).into(), None),
        S::FreeSpace => (t(current(), Key::AttachmentNoSpace).into(), None),
        S::WorkspaceBudget | S::LargePicture { .. } => {
            (t(current(), Key::AttachmentLimit).into(), None)
        }
    }
}

impl<H: Host> App<H> {
    pub(super) fn attachment_download_update(&mut self, update: Update) {
        if self.runtime.workspace.current() != Some(update.workspace)
            || self.runtime.profile.id().map(|id| id.as_uuid()) != update.profile
        {
            return;
        }
        let Some(pane) = self.panes.get_mut(&update.source) else {
            return;
        };
        let changed = if update.begin {
            pane.view
                .begin_attachment_download(update.id, update.message)
        } else {
            pane.view.update_attachment_download(
                update.id,
                update.message,
                update.fraction,
                update.finished,
            )
        };
        if changed {
            pane.needs_frame.set(true);
            pane.window.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests;
