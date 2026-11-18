// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_core::schema::{Parent, WorkspaceDoc};
use koru_mcp_server::{Backend, LocalBackend, RequestContext};
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native MCP shared image publication"]
async fn mcp_writer_adds_and_copies_images_through_original_scoped_store_publication() {
    let root = tempfile::tempdir().unwrap();
    let node = LiveNode::create(root.path(), 93).await;
    let workspace = node.fixture.workspace;
    let (source, source_root, target, target_root) = {
        let mut store = node.fixture.state.store.lock().unwrap();
        let mut make_page = |title: &str| {
            let (document, _) = store
                .local_client()
                .create_document(workspace, title, "page", None, None, at())
                .unwrap();
            let mut model = WorkspaceDoc::create(
                koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
                title,
            )
            .unwrap();
            let root = model
                .insert(Parent::Root, koru_core::Node::document(title).unwrap())
                .unwrap();
            store
                .apply_update(
                    workspace,
                    document,
                    model.export_snapshot().unwrap(),
                    at(),
                    koru_store_core::ports::UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(workspace, document, at()).unwrap();
            (document, root)
        };
        let (source, source_root) = make_page("Source");
        let (target, target_root) = make_page("Target");
        (source, source_root, target, target_root)
    };
    node.fixture
        .share(ShareWorkspace::fresh(node.profile()))
        .await
        .unwrap();

    let rendezvous = root.path().join("mcp-fixture-gateway");
    std::fs::create_dir_all(&rendezvous).unwrap();
    let state = node.fixture.state.clone();
    tokio::task::spawn_blocking(move || {
        let _server = crate::shared_workspace_client_tests::Server::start(state, &rendezvous);
        let client = koru_api_client::Client::open_at(koru_channel::segment(), &rendezvous).unwrap();
        let backend = LocalBackend::with_client_factory(std::sync::Arc::new(move || {
            koru_api_client::Client::open_at(koru_channel::segment(), &rendezvous)
        }))
        .with_upload_origin("http://127.0.0.1:1")
        // The contained decoder has its own native fixture. This verifies the
        // actual MCP-to-Store route and durable placement without starting it.
        .with_shared_image_verifier(|_| Ok(Some((1, 1))));
        let context = RequestContext::local();
        let invoke = |tool: &str, args: Value| backend.invoke(&context, tool, args);
        let workspace_id = workspace.to_storage();
        let source_id = source.to_storage();
        let target_id = target.to_storage();
        let revision = |resource: &str| {
            invoke("read_document", json!({"workspace_id": workspace_id, "document_id": resource}))
                .unwrap()["revision"].as_str().unwrap().to_owned()
        };
        let grant = invoke("create_image_upload", json!({"workspace_id": workspace_id, "document_id": source_id})).unwrap();
        let upload_id = grant["upload_id"].as_str().unwrap();
        let token = grant["upload"]["headers"]["authorization"].as_str().unwrap().strip_prefix("Upload ").unwrap();
        let bytes = [137, 80, 78, 71, 13, 10, 26, 10];
        let completed = backend.uploads().complete(upload_id, token, &bytes, koru_store_core::model::Timestamp::now().millis(), &backend).unwrap();
        let image_id = uuid::Uuid::new_v4().to_string();
        let outside = invoke("add_image", json!({
            "workspace_id": workspace_id, "document_id": target_id, "base_revision": revision(&target_id),
            "upload_id": upload_id, "node_id": image_id, "parent_id": target_root.to_string(),
            "after_node_id": null,
        })).unwrap_err();
        assert_eq!(outside.code, "permission_denied");

        let added = invoke("add_image", json!({
            "workspace_id": workspace_id, "document_id": source_id, "base_revision": revision(&source_id),
            "upload_id": upload_id, "node_id": image_id, "parent_id": source_root.to_string(),
            "after_node_id": null,
        })).unwrap();
        assert_eq!(added["hash"], completed.hash);
        let replacement_grant = invoke("create_image_upload", json!({
            "workspace_id": workspace_id, "document_id": source_id,
        })).unwrap();
        let replacement_id = replacement_grant["upload_id"].as_str().unwrap();
        let replacement_token = replacement_grant["upload"]["headers"]["authorization"]
            .as_str().unwrap().strip_prefix("Upload ").unwrap();
        let mut replacement_bytes = bytes.to_vec();
        replacement_bytes.push(1);
        let replacement = backend.uploads().complete(
            replacement_id, replacement_token, &replacement_bytes,
            koru_store_core::model::Timestamp::now().millis(), &backend,
        ).unwrap();
        assert_ne!(replacement.hash, completed.hash);
        let replaced = invoke("replace_image", json!({
            "workspace_id": workspace_id, "document_id": source_id, "base_revision": revision(&source_id),
            "upload_id": replacement_id, "node_id": image_id,
        })).unwrap();
        assert_eq!(replaced["hash"], replacement.hash);
        let current_source = WorkspaceDoc::from_snapshot(&client.snapshot(workspace, source).unwrap()).unwrap();
        let source_id_typed = koru_core::NodeId::parse(&image_id).unwrap();
        let koru_core::Content::Blob { hash, .. } = current_source.read(source_id_typed).unwrap().content else {
            panic!("the previously added picture did not remain in place");
        };
        assert_eq!(hash.0, replacement.hash);

        let copied = invoke("copy_image", json!({
            "source_workspace_id": workspace_id, "source_document_id": source_id, "source_node_id": image_id,
            "workspace_id": workspace_id, "document_id": target_id, "base_revision": revision(&target_id),
            "parent_id": target_root.to_string(), "after_node_id": null,
        })).unwrap();
        assert_eq!(copied["hash"], replacement.hash);
        let current_target = WorkspaceDoc::from_snapshot(&client.snapshot(workspace, target).unwrap()).unwrap();
        let target_id_typed = koru_core::NodeId::parse(copied["node_id"].as_str().unwrap()).unwrap();
        let koru_core::Content::Blob { hash, .. } = current_target.read(target_id_typed).unwrap().content else {
            panic!("copy was acknowledged without a durable picture node");
        };
        assert_eq!(hash.0, replacement.hash);
    }).await.unwrap();
}
