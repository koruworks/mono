// SPDX-License-Identifier: MPL-2.0

//! Blocking assignment work. Only the window owns selection, input and focus.
//! A failed round-trip returns the same draft, including partial uploads.

use koru_ai_core::attachments::{MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS_PER_MESSAGE};
use koru_ai_core::bots::assignment::{EntityOrigin, SuppliedContextRef};
use koru_ai_core::bots::{BotCommand, BotId, BotLifecycle, BotResponse};
use koru_ai_core::{AttachmentSource, ChatAttachmentId, ChatId};
use koru_api_client::{
    Client,
    bot_threads::{Command, Response},
};
use koru_editor::components::entity_picker::ExtraChoice;
use koru_i18n::Key;
use std::io::Read;
use std::path::PathBuf;
use uuid::Uuid;

pub(super) fn failure(code: &str) -> Key {
    match code {
        // The gateway scope check and the engine ownership check both
        // answer HTTP 403, with distinct stable codes.
        code if code == koru_ai_core::bots::BotError::Forbidden.code() => Key::AssignDenied,
        "forbidden" | "not_allowed" | "access_denied" | "unauthenticated" => Key::AssignDenied,
        "offline" | "gateway_unavailable" | "transport" => Key::AssignOffline,
        _ => Key::AssignUnavailable,
    }
}

pub(super) fn bots(client: Client, workspace: Uuid) -> Result<Vec<Bot>, Key> {
    let result = client
        .ai()
        .bots(&BotCommand::List {
            workspace: koru_ai_core::WorkspaceId::from_uuid(workspace),
        })
        .map_err(|e| failure(&e.code))?;
    let BotResponse::List { bots } = result else {
        return Err(Key::AssignUnavailable);
    };
    Ok(bots
        .into_iter()
        .filter(|b| {
            !b.paused
                && b.lifecycle == BotLifecycle::Active
                && b.home_workspace.as_uuid() == workspace
        })
        .map(|b| Bot {
            id: b.id,
            avatar: b.avatar(),
            name: b.config.name,
            role: b.config.role.document.as_uuid(),
        })
        .collect())
}

#[derive(Clone)]
pub(super) struct Bot {
    pub id: BotId,
    pub name: String,
    pub avatar: u8,
    pub role: Uuid,
}

pub(super) fn threads(client: Client, bot_id: BotId) -> Result<Vec<ExtraChoice>, Key> {
    let mut cursor = None;
    let mut rows = Vec::new();
    loop {
        let result = client
            .ai()
            .bots(&BotCommand::ListBotChats {
                bot_id,
                cursor,
                limit: 100,
            })
            .map_err(|e| failure(&e.code))?;
        let BotResponse::Chats { page } = result else {
            return Err(Key::AssignUnavailable);
        };
        rows.extend(page.chats.into_iter().map(|c| ExtraChoice {
            id: c.chat.id.as_uuid().to_string(),
            title: c.chat.title,
            note: None,
        }));
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(rows);
        }
    }
}

#[derive(Clone)]
pub(super) struct File {
    pub id: ChatAttachmentId,
    pub name: String,
    // Discard local paths once uploaded. They never cross the wire.
    pub(super) pending: Option<PathBuf>,
}

#[derive(Clone)]
pub(super) struct Draft {
    pub id: Uuid,
    pub entity: EntityOrigin,
    pub bot: Option<Bot>,
    pub context: Vec<SuppliedContextRef>,
    pub files: Vec<File>,
    pub thread: Option<ChatId>,
}

pub(super) enum Job {
    Attach(String),
    Remove(usize),
    Submit(String),
    Switch(Bot),
}

impl Draft {
    pub fn toggle(&mut self, page: SuppliedContextRef) {
        if let Some(index) = self
            .context
            .iter()
            .position(|p| p.document_id == page.document_id)
        {
            self.context.remove(index);
        } else {
            self.context.push(page);
        }
    }
    pub fn cancel(&self) -> Option<Command> {
        self.thread
            .map(|thread| Command::CancelPreparedAssignment { thread })
    }

    pub fn submit(&self, instructions: String) -> Result<Command, Key> {
        if self.files.iter().any(|f| f.pending.is_some()) {
            return Err(Key::AssignUnavailable);
        }
        Ok(Command::Assign {
            id: self.id,
            thread: self.thread,
            assignees: vec![self.bot.as_ref().ok_or(Key::AssignUnavailable)?.id],
            mentions: Vec::new(),
            entity: self.entity.clone(),
            instructions,
            supplied_context: self.context.clone(),
            attachments: self.files.iter().map(|f| f.id.as_uuid()).collect(),
        })
    }

    fn stage(&mut self, client: &Client) -> Result<(), Key> {
        self.stage_with(
            |request| {
                let Response::PreparedAssignment { thread } = client
                    .ai()
                    .bot_thread(&request)
                    .map_err(|e| failure(&e.code))?
                else {
                    return Err(Key::AssignUnavailable);
                };
                Ok(thread)
            },
            |thread, file, path| {
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .and_then(|file| file.take(MAX_ATTACHMENT_BYTES + 1).read_to_end(&mut bytes))
                    .map_err(|_| Key::AssignUnavailable)?;
                client
                    .ai()
                    .put_attachment(
                        thread,
                        file.id,
                        &file.name,
                        AttachmentSource::FilePicker,
                        bytes.into(),
                    )
                    .map_err(|e| failure(&e.code))?;
                Ok(())
            },
        )
    }

    pub(super) fn stage_with(
        &mut self,
        reserve: impl FnOnce(Command) -> Result<ChatId, Key>,
        mut upload: impl FnMut(ChatId, &File, &std::path::Path) -> Result<(), Key>,
    ) -> Result<(), Key> {
        if self.files.is_empty() {
            return Ok(());
        }
        let thread = match self.thread {
            Some(thread) => thread,
            None => {
                let request = Command::PrepareAssignment {
                    id: self.id,
                    assignees: vec![self.bot.as_ref().ok_or(Key::AssignUnavailable)?.id],
                    entity: self.entity.clone(),
                };
                let thread = reserve(request)?;
                self.thread = Some(thread);
                thread
            }
        };
        for file in &mut self.files {
            let Some(path) = file.pending.as_ref() else {
                continue;
            };
            upload(thread, file, path)?;
            file.pending = None;
        }
        Ok(())
    }

    pub fn run(&mut self, client: &Client, job: Job) -> Result<Option<Uuid>, Key> {
        match job {
            Job::Attach(title) => {
                let Some(paths) =
                    koru_workspace_host::dialogs::pick_open_files(&title, &[], None, None)
                else {
                    return Ok(None);
                };
                if paths.len() + self.files.len() > MAX_ATTACHMENTS_PER_MESSAGE {
                    return Err(Key::AssignUnavailable);
                }
                self.files.extend(paths.into_iter().map(|path| {
                    File {
                        name: path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        id: ChatAttachmentId::new(),
                        pending: Some(path),
                    }
                }));
                self.stage(client)?;
            }
            Job::Remove(index) => {
                let file = self.files.get(index).ok_or(Key::AssignUnavailable)?;
                if let Some(thread) = self.thread
                    && file.pending.is_none()
                {
                    client
                        .ai()
                        .remove_attachment(thread, file.id)
                        .map_err(|e| failure(&e.code))?;
                }
                self.files.remove(index);
            }
            Job::Switch(bot) => {
                // A prepared thread belongs to its lead. Changing the lead is
                // allowed after removing its files, never by losing a file.
                if !self.files.is_empty() {
                    return Err(Key::AssignUnavailable);
                }
                if let Some(cancel) = self.cancel() {
                    client
                        .ai()
                        .bot_thread(&cancel)
                        .map_err(|e| failure(&e.code))?;
                }
                self.thread = None;
                self.id = Uuid::new_v4();
                self.bot = Some(bot);
            }
            Job::Submit(instructions) => {
                self.stage(client)?;
                let result = client
                    .ai()
                    .bot_thread(&self.submit(instructions)?)
                    .map_err(|e| failure(&e.code))?;
                if let Response::Accepted {
                    thread, request, ..
                } = result
                    && request == self.id
                {
                    return Ok(Some(thread));
                }
                return Err(Key::AssignUnavailable);
            }
        }
        Ok(None)
    }
}
