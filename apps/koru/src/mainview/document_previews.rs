// SPDX-License-Identifier: MPL-2.0

//! **Previews of the documents Bots made** (Steven, 2026-12-01: "Ideally it
//! also shows a preview of the content itself … whatever we create can be
//! used to create a home screen like this with previews").
//!
//! A chat asks for a document's preview
//! ([`koru_ai_ui::ChatSurface::take_document_preview_requests`]); this reads
//! the page's snapshot from the Store on a worker, never on the frame, and
//! at the next frame draws the page once — the read-only page a result
//! opens as ([`crate::result_document::ResultDocument`]), so the preview is
//! the editor's own rendering — into a scene every tile showing that page
//! replays at its own size.
//!
//! **Drawn once, again only when it has to be**: for a newer save of the page
//! (the chat asks with a higher revision) and when the theme changes, since a
//! drawing keeps the colours it was made in. A page the Store cannot give, or
//! bytes that are not a page, answer `None` and the tile keeps its grey lines.
//! Pictures the page holds show as they stand when it is drawn.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use koru_ai_core::DocumentId;
use koru_ai_ui::{DocumentPreview, DocumentPreviewRequest};
use koru_draw::ImageCache;
use vello::Scene;
use vello::kurbo::Affine;

use super::MainView;

/// The width a preview's page is laid out at: a reading column, so a page
/// wraps as it would open.
pub(crate) const PAGE_W: f32 = 760.0;
/// How much of the page is drawn: more than any tile shows.
const PAGE_H: f32 = 720.0;

/// The colours a drawing was made in.
type ThemeKey = ([u32; 4], [u32; 4]);

fn theme_key() -> ThemeKey {
    let p = koru_draw::theme::p();
    (
        p.bg.components.map(f32::to_bits),
        p.text.components.map(f32::to_bits),
    )
}

#[derive(Default)]
pub(crate) struct DocumentPreviews {
    /// Snapshots being read, each on its own worker.
    reading: Vec<Reading>,
    /// Snapshots read, waiting for a frame to be drawn in.
    to_draw: Vec<(DocumentId, u64, Option<Arc<Vec<u8>>>)>,
    /// What each page was drawn from and as.
    drawn: HashMap<DocumentId, Drawn>,
}

struct Reading {
    document: DocumentId,
    revision: u64,
    answer: Receiver<Option<Vec<u8>>>,
}

struct Drawn {
    revision: u64,
    bytes: Option<Arc<Vec<u8>>>,
    preview: Option<DocumentPreview>,
    theme: ThemeKey,
}

impl DocumentPreviews {
    /// Whether `document` at `revision` is drawn, being read or waiting.
    fn covers(&self, document: DocumentId, revision: u64) -> bool {
        self.drawn
            .get(&document)
            .is_some_and(|drawn| drawn.revision >= revision)
            || self
                .reading
                .iter()
                .any(|reading| reading.document == document && reading.revision >= revision)
            || self
                .to_draw
                .iter()
                .any(|(waiting, at, _)| *waiting == document && *at >= revision)
    }

    /// Answers the workers gave since the last pass, now waiting for a frame.
    fn collect(&mut self) -> bool {
        let mut changed = false;
        let to_draw = &mut self.to_draw;
        self.reading
            .retain(|reading| match reading.answer.try_recv() {
                Ok(bytes) => {
                    to_draw.push((reading.document, reading.revision, bytes.map(Arc::new)));
                    changed = true;
                    false
                }
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => {
                    to_draw.push((reading.document, reading.revision, None));
                    changed = true;
                    false
                }
            });
        changed
    }

    /// Every drawing made in other colours, drawn again in these.
    fn redraw_for_theme(&mut self) -> bool {
        let now = theme_key();
        let mut changed = false;
        for (document, drawn) in &mut self.drawn {
            if drawn.theme != now && drawn.bytes.is_some() {
                drawn.theme = now;
                self.to_draw
                    .push((*document, drawn.revision, drawn.bytes.clone()));
                changed = true;
            }
        }
        changed
    }
}

/// **Draw one page** from its snapshot: the read-only page a result opens
/// as, laid out [`PAGE_W`] wide and drawn from its top-left corner. `None`
/// for bytes that are not a page.
pub(crate) fn draw_page(bytes: &[u8], images: &ImageCache) -> Option<DocumentPreview> {
    let mut page = crate::result_document::ResultDocument::of(bytes, false)?;
    page.set_viewport(PAGE_W, PAGE_H);
    let mut scene = Scene::new();
    // A page nobody sees: nothing in it belongs to the window's inspection.
    let _quiet = koru_draw::inspect::suspend();
    page.draw(
        &mut scene,
        images,
        Affine::IDENTITY,
        false,
        (f32::MIN, f32::MIN),
    );
    Some(DocumentPreview {
        scene: Arc::new(scene),
        page_width: PAGE_W,
    })
}

impl MainView {
    /// **The previews' pass**: the chats' new asks go to workers, a page
    /// already drawn is handed back at once, and read snapshots wait for the
    /// next frame. Returns whether anything changed.
    pub(super) fn maintain_document_previews(&mut self) -> bool {
        let mut asks: Vec<DocumentPreviewRequest> = self.ai_chat.take_document_preview_requests();
        self.each_tab_mut(|tab| {
            if let Some(view) = tab.view.chat_view_mut() {
                asks.extend(view.take_document_preview_requests());
            }
            false
        });
        let mut changed = false;
        for ask in asks {
            if let Some(drawn) = self.document_previews.drawn.get(&ask.document)
                && drawn.revision >= ask.revision
            {
                let (revision, preview) = (drawn.revision, drawn.preview.clone());
                changed |= self.hand_out_preview(ask.document, revision, preview);
                continue;
            }
            if self.document_previews.covers(ask.document, ask.revision) {
                continue;
            }
            let (send, answer) = mpsc::channel();
            let client = self.delegate_client.clone();
            let wake = self.agent.wake_proxy();
            let (workspace, document) = (ask.workspace, ask.document);
            let started = std::thread::Builder::new()
                .name("koru-document-preview".to_owned())
                .spawn(move || {
                    use koru_workspace::explore::{store_document, store_workspace};
                    let bytes = client.and_then(|client| {
                        let store_doc =
                            store_document(koru_core::DocumentId::from_uuid(document.as_uuid()));
                        let snapshot_in = |ws: koru_ai_core::WorkspaceId| {
                            client
                                .snapshot(
                                    store_workspace(koru_core::WorkspaceId::from_uuid(
                                        ws.as_uuid(),
                                    )),
                                    store_doc,
                                )
                                .ok()
                        };
                        workspace.and_then(snapshot_in).or_else(|| {
                            let located = client.store().locate_document(document).ok()?;
                            snapshot_in(located.workspace)
                        })
                    });
                    if send.send(bytes).is_ok()
                        && let Some(proxy) = wake
                    {
                        let _ = proxy.send_event(koru_workspace_host::app::Wake::Store);
                    }
                });
            if started.is_ok() {
                self.document_previews.reading.push(Reading {
                    document: ask.document,
                    revision: ask.revision,
                    answer,
                });
            }
        }
        changed | self.document_previews.collect() | self.document_previews.redraw_for_theme()
    }

    /// **Draw the pages read since the last frame**, and hand each to the
    /// chats. Called at the top of a frame, where the image cache is.
    pub(super) fn draw_document_previews(&mut self, images: &ImageCache) {
        let to_draw = std::mem::take(&mut self.document_previews.to_draw);
        for (document, revision, bytes) in to_draw {
            let preview = bytes.as_deref().and_then(|bytes| draw_page(bytes, images));
            self.document_previews.drawn.insert(
                document,
                Drawn {
                    revision,
                    bytes,
                    preview: preview.clone(),
                    theme: theme_key(),
                },
            );
            self.hand_out_preview(document, revision, preview);
        }
    }

    /// Give every chat showing `document` its preview.
    fn hand_out_preview(
        &mut self,
        document: DocumentId,
        revision: u64,
        preview: Option<DocumentPreview>,
    ) -> bool {
        let mut changed = self
            .ai_chat
            .set_document_preview(document, revision, preview.clone());
        changed |= self.each_tab_mut(|tab| {
            tab.view
                .chat_view_mut()
                .is_some_and(|view| view.set_document_preview(document, revision, preview.clone()))
        });
        changed
    }
}

#[cfg(test)]
mod tests;
