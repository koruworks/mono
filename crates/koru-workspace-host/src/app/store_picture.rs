// SPDX-License-Identifier: MPL-2.0

//! Copy a referenced picture into Files without changing its document node.
use super::*;
use koru_core::{
    DocumentId, WorkspaceDoc,
    node::{Content, Kind, Node},
    schema::Parent,
};

fn picture_name(name: Option<String>, mime: &str) -> String {
    let name = name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| koru_i18n::t(koru_i18n::current(), koru_i18n::Key::CanvasImage).into());
    let extension = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "png",
    };
    if std::path::Path::new(&name).extension().is_some() {
        name
    } else {
        format!("{name}.{extension}")
    }
}

impl<H: Host> App<H> {
    pub(super) fn store_picture(&mut self, document: DocumentId, node: NodeId) {
        let Some(workspace) = self.runtime.workspace.current() else {
            return;
        };
        if !self.runtime.workspace.may_write() {
            return;
        }
        let Some(item) = self
            .runtime
            .workspace
            .document(document)
            .and_then(|doc| doc.read(node).ok())
        else {
            return;
        };
        if item.kind != Kind::Image {
            return;
        }
        let Content::Blob { hash, mime, .. } = item.content else {
            return;
        };
        let name = picture_name(item.meta.name, &mime);
        let scope = crate::image_decode::view_scope(&self.runtime.workspace, document);
        let store_workspace = koru_store_core::WorkspaceId::from_uuid(workspace.as_uuid());
        let shared = match scope {
            koru_draw::image::ImageViewScope::Private(id)
                if id == workspace.as_uuid().as_u128() =>
            {
                false
            }
            koru_draw::image::ImageViewScope::Shared { workspace: id, .. }
                if id == workspace.as_uuid().as_u128() =>
            {
                true
            }
            _ => return,
        };
        let basis = self.runtime.workspace.attachment_basis_in(store_workspace);
        if shared && basis.is_none() {
            return;
        }
        let Some(blobs) = self.runtime.workspace.image_blobs_for_document(document) else {
            return;
        };
        let tx = self.import_tx.clone();
        let proxy = self.wake_proxy.clone();
        let root = self.gateway_root.clone();
        let segment = koru_workspace::fromstore::segment().to_owned();
        let spawn = std::thread::Builder::new()
            .name("koru-store-picture".into())
            .spawn(move || {
                let result = (|| -> Result<(), String> {
                    let client = client_at_segment(&segment, root.as_deref())
                        .map_err(|error| error.to_string())?;
                    if let Some(basis) = basis.filter(|_| shared) {
                        let bytes = blobs
                            .get_shared(document, &hash, koru_read::image_decode::INPUT_LIMIT)
                            .map_err(|error| error.to_string())?;
                        let intent = koru_store_core::shared_blobs::AttachmentFileIntent {
                            name: name.clone(),
                            mime: mime.clone(),
                            idempotency_key: uuid::Uuid::new_v4().to_string(),
                            parent: None,
                            index: None,
                        };
                        client
                            .store()
                            .create_shared_attachment_file_with_basis(
                                store_workspace,
                                basis.genesis,
                                &intent,
                                || Box::new(std::io::Cursor::new(bytes.clone())),
                                &basis,
                            )
                            .map_err(|error| error.to_string())?;
                    } else {
                        let id = koru_store_core::DocumentId::new();
                        let mut file =
                            Node::file(&name, hash, &mime).map_err(|error| error.to_string())?;
                        file.id = NodeId::from_uuid(id.as_uuid());
                        let mut doc = WorkspaceDoc::create(workspace, &name)
                            .map_err(|error| error.to_string())?;
                        doc.insert(Parent::Root, file)
                            .map_err(|error| error.to_string())?;
                        client
                            .store()
                            .import_document_at_with_mime(
                                store_workspace,
                                id,
                                &name,
                                koru_core::explore::KIND_FILE,
                                Some(&mime),
                                None,
                                doc.export_snapshot().map_err(|error| error.to_string())?,
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(())
                })();
                let _ = tx.send(ImportMessage::PictureStored { workspace, result });
                let _ = proxy.send_event(Wake::Import);
            });
        if let Err(error) = spawn {
            self.report(ErrorReport::new(
                koru_i18n::t(koru_i18n::current(), koru_i18n::Key::ImageStoreAsFileFailed),
                error.to_string(),
            ));
        }
    }
}

#[cfg(test)]
mod tests;
