// SPDX-License-Identifier: MPL-2.0
//! The engine ranks before cutting a page. Store labels and the window's
//! Chat projection can make it larger, so cut again using the same key.
use super::*;
use koru_ai_core::{ProfileId, bots::threads as listing};
use std::collections::{BTreeMap, BTreeSet};

struct Names(BTreeMap<DocumentId, String>);

impl Names {
    fn apply(&self, row: &mut listing::Row) {
        row.page_name = row
            .origin
            .as_ref()
            .and_then(|o| o.document_id)
            .and_then(|id| self.0.get(&DocumentId::from_uuid(id)).cloned());
    }
}

fn fits<T: serde::Serialize>(item: &T, bytes: &mut usize) -> Result<bool, Error> {
    *bytes += serde_json::to_vec(item)
        .map_err(|_| Error::EngineUnavailable)?
        .len()
        + 1;
    Ok(*bytes <= person::MAX_COMMAND_BYTES)
}

// Includes both page wrappers, exact counts, stamp and largest cursor.
const ENVELOPE: usize = 1024;

impl Gateway {
    fn names<'a>(
        &self,
        owner: BotOwner,
        workspace: WorkspaceId,
        rows: impl Iterator<Item = &'a listing::Row>,
    ) -> Result<Names, Error> {
        let documents = rows
            .filter_map(|row| row.origin.as_ref())
            .filter(|origin| origin.workspace_id == workspace.as_uuid())
            .filter_map(|origin| origin.document_id.map(DocumentId::from_uuid))
            .collect::<BTreeSet<_>>();
        if documents.is_empty() {
            return Ok(Names(BTreeMap::new()));
        }
        let documents = documents.into_iter().collect::<Vec<_>>();
        self.authority
            .page_names(owner, workspace, &documents)
            .map(Names)
            .map_err(authority_error)
    }

    pub(super) fn ranked_chats(
        &self,
        owner: BotOwner,
        bot: &Bot,
        profile: ProfileId,
        view: listing::View,
        limit: u16,
    ) -> Result<BotResponse, Error> {
        let person::RankedConversations { items, mut view } = self.person_read(
            owner,
            Query::RankedConversations {
                bot: bot.id.as_uuid(),
                view,
                limit,
            },
        )?;
        let names = self.names(owner, bot.home_workspace, items.iter().map(|(_, row)| row))?;
        let mut chats = Vec::<BotConversation>::new();
        let mut bytes = ENVELOPE;
        for (thread, mut activity) in items {
            names.apply(&mut activity);
            let mut item = Self::conversation_view(bot, &thread, profile)?;
            item.activity = Some(activity);
            if !fits(&item, &mut bytes)? {
                let after = chats
                    .last()
                    .and_then(|c| c.activity.as_ref())
                    .ok_or(Error::InputTooSmall)?
                    .rank();
                view.next = Some(listing::RankCursor {
                    stamp: view.stamp,
                    after,
                    selection: view.selection,
                });
                break;
            }
            chats.push(item);
        }
        Ok(BotResponse::Chats {
            page: BotChatPage {
                chats,
                next_cursor: None,
                view: Some(view),
            },
        })
    }

    pub(super) fn workspace_threads(
        &self,
        owner: BotOwner,
        request: listing::Threads,
    ) -> Result<listing::Page, Error> {
        let workspace = request.workspace;
        self.window_workspace(owner, workspace)?;
        let mut page: listing::Page = self.person_read(owner, Query::WorkspaceThreads(request))?;
        let names = self.names(owner, workspace, page.items.iter())?;
        let mut bytes = ENVELOPE;
        for mut row in std::mem::take(&mut page.items) {
            names.apply(&mut row);
            if !fits(&row, &mut bytes)? {
                let last = page.items.last().ok_or(Error::InputTooSmall)?;
                page.next = Some(listing::Cursor {
                    stamp: page.stamp,
                    activity_ms: last.activity_ms,
                    thread: last.thread,
                    selection: page.selection,
                });
                break;
            }
            page.items.push(row);
        }
        Ok(page)
    }
}
