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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native MCP shared task publication"]
async fn mcp_shared_tasks_use_the_admitting_writer_and_report_only_durable_edits() {
    use koru_mcp_server::{WorkspaceAccess, WorkspaceToolExecutor};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let a = LiveNode::create(root_a.path(), 91).await;
    let b = LiveNode::create(root_b.path(), 92).await;
    let workspace = a.fixture.workspace;
    let (document, task, page, line) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let (document, _) = store
            .local_client()
            .create_document(workspace, "Task fixture", "task-list", None, None, at())
            .unwrap();
        let mut model = WorkspaceDoc::create(
            koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
            "Task fixture",
        )
        .unwrap();
        let task = model
            .insert(
                Parent::Root,
                koru_core::Node::paragraph("Finish draft").unwrap(),
            )
            .unwrap();
        koru_core::tasks::ensure_task(
            &mut model,
            task,
            koru_core::attributes::TaskReason::Explicit,
        )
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
        let (page, _) = store
            .local_client()
            .create_document(workspace, "Notes", "page", None, None, at())
            .unwrap();
        let mut notes = WorkspaceDoc::create(
            koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
            "Notes",
        )
        .unwrap();
        let title = notes
            .insert(Parent::Root, koru_core::Node::document("Notes").unwrap())
            .unwrap();
        let line = notes
            .insert(
                Parent::Node(title),
                koru_core::Node::paragraph("Draft notes").unwrap(),
            )
            .unwrap();
        store
            .apply_update(
                workspace,
                page,
                notes.export_snapshot().unwrap(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, page, at()).unwrap();
        (document, task, page, line)
    };
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, MemberRole::Viewer).await;
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;

    let rendezvous = root_b.path().join("mcp-task-fixture-gateway");
    std::fs::create_dir_all(&rendezvous).unwrap();
    let base_request = json!({
        "workspace_id": workspace.to_storage(),
        "document_id": document.to_storage(),
        "node_id": task.to_storage(),
        "expected": "Finish draft",
        "done": true,
        "priority": "high",
        "due": {"type":"date","value":"2026-12-01"},
    });
    let server_root = rendezvous.clone();
    let state = b.fixture.state.clone();
    let server = tokio::task::spawn_blocking(move || {
        crate::shared_workspace_client_tests::Server::start(state, &server_root)
    })
    .await
    .unwrap();

    let call = |root: std::path::PathBuf, request: Value, viewer: bool| {
        tokio::task::spawn_blocking(move || {
            let open = move || koru_api_client::Client::open_at(koru_channel::segment(), &root);
            let client = open().unwrap();
            let executor = WorkspaceToolExecutor::new(Arc::new(LocalBackend::with_client_factory(
                Arc::new(open),
            )));
            let scope = RequestContext::local();
            let snapshot = || {
                WorkspaceDoc::from_snapshot(&client.snapshot(workspace, document).unwrap())
                    .unwrap()
                    .doc()
                    .oplog_vv()
            };
            let before = snapshot();
            // edit_document in a shared workspace: the same Writer rule as
            // update_task, no private history, and no private tag table.
            let edit = |revision: &Value, from: &str, to: &str| {
                json!({
                    "workspace_id": workspace.to_storage(),
                    "document_id": page.to_storage(),
                    "base_revision": revision,
                    "operations": [{
                        "op": "replace_text",
                        "node_id": line.to_storage(),
                        "expected": from,
                        "text": to,
                    }]
                })
            };
            if viewer {
                let error = executor.invoke(&scope, "update_task", request).unwrap_err();
                assert_eq!(error.code, "permission_denied");
                let error = executor
                    .invoke(
                        &scope,
                        "edit_document",
                        edit(&json!("0"), "Draft notes", "x"),
                    )
                    .unwrap_err();
                assert_eq!(error.code, "permission_denied", "a Viewer edits");
                assert_eq!(before, snapshot());
                return;
            }

            let mut no_read = RequestContext::local();
            no_read.scopes.retain(|scope| scope != "read_documents");
            let error = executor
                .invoke(
                    &no_read,
                    "list_tasks",
                    json!({
                        "workspace_ids": [workspace.to_storage()]
                    }),
                )
                .unwrap_err();
            assert_eq!(error.code, "permission_denied");
            let mut no_edit = RequestContext::local();
            no_edit.scopes.retain(|scope| scope != "edit_documents");
            assert_eq!(
                executor
                    .invoke(&no_edit, "update_task", request.clone())
                    .unwrap_err()
                    .code,
                "permission_denied"
            );
            let mut other = RequestContext::local();
            other.workspace_access = WorkspaceAccess::selected([WorkspaceId::new()]);
            assert_eq!(
                executor
                    .invoke(&other, "update_task", request.clone())
                    .unwrap_err()
                    .code,
                "permission_denied"
            );

            let mut invalid = request.clone();
            invalid["list"] = json!("not a list id");
            assert_eq!(
                executor
                    .invoke(&scope, "update_task", invalid)
                    .unwrap_err()
                    .code,
                "attribute_rejected"
            );
            assert_eq!(
                before,
                snapshot(),
                "refusing the list must also refuse done, due and priority"
            );
            let list_id = uuid::Uuid::new_v4().to_string();
            let mut assigned = request.clone();
            assigned["list"] = json!(list_id);
            let answer = executor.invoke(&scope, "update_task", assigned).unwrap();
            assert_eq!(answer["task"]["list"], list_id);
            let version_after_assign = snapshot();
            let mut clear = request.clone();
            clear["list"] = Value::Null;
            let cleared = executor.invoke(&scope, "update_task", clear).unwrap();
            assert!(cleared["task"]["list"].is_null());
            assert_ne!(snapshot(), version_after_assign);
            assert_eq!(answer["task"]["lifecycle"], "completed");
            assert_eq!(answer["task"]["priority"], "high");
            assert_eq!(answer["task"]["due"]["value"], "2026-12-01");
            assert!(answer.get("history").is_none());
            let version = snapshot();
            assert_ne!(version, before, "success must acknowledge a durable edit");
            let mut no_op = request;
            no_op
                .as_object_mut()
                .unwrap()
                .retain(|key, _| key != "priority" && key != "due");
            assert_eq!(
                executor.invoke(&scope, "update_task", no_op).unwrap()["task"]["lifecycle"],
                "completed"
            );
            assert_eq!(
                snapshot(),
                version,
                "repeating completion adds no Store update"
            );

            let read = |executor: &WorkspaceToolExecutor| {
                executor
                    .invoke(
                        &scope,
                        "read_document",
                        json!({
                            "workspace_id": workspace.to_storage(),
                            "document_id": page.to_storage(),
                        }),
                    )
                    .unwrap()["revision"]
                    .clone()
            };
            let edited = executor
                .invoke(
                    &scope,
                    "edit_document",
                    edit(&read(&executor), "Draft notes", "Final notes"),
                )
                .unwrap();
            assert!(
                edited.get("history").is_none(),
                "a shared edit captured private history"
            );
            let notes =
                WorkspaceDoc::from_snapshot(&client.snapshot(workspace, page).unwrap()).unwrap();
            assert_eq!(
                notes.read(line).unwrap().content.as_text(),
                Some("Final notes"),
                "a shared edit must be durable"
            );
            let mut tagged = edit(&read(&executor), "Final notes", "Final notes");
            tagged["operations"] = json!([{
                "op": "add_tag",
                "node_id": line.to_storage(),
                "expected": "Final notes",
                "tag": "urgent",
            }]);
            assert_eq!(
                executor
                    .invoke(&scope, "edit_document", tagged)
                    .unwrap_err()
                    .code,
                "invalid_request",
                "a shared edit created a private tag"
            );
        })
    };
    call(rendezvous.clone(), base_request.clone(), true)
        .await
        .unwrap();
    set_role(&a, b.profile(), Role::Editor).await;
    eventually(|| role_in(&b, workspace, b.profile()) == Some(Role::Editor)).await;
    call(rendezvous.clone(), base_request.clone(), false)
        .await
        .unwrap();

    // The first call to the client factory opens the admission client. The
    // next enters the document room with that original publication already
    // captured. Demote and promote while that operation is paused so that
    // the new room is writable but its exact membership basis differs.
    let (paused, arrived) = tokio::sync::oneshot::channel();
    let (resume, release) = std::sync::mpsc::channel();
    let pause = Mutex::new(Some((paused, release)));
    let dial = AtomicUsize::new(0);
    let mut reopen = base_request.clone();
    let race_root = rendezvous.clone();
    reopen["done"] = json!(false);
    let stale = tokio::task::spawn_blocking(move || {
        let executor = WorkspaceToolExecutor::new(Arc::new(LocalBackend::with_client_factory(
            Arc::new(move || {
                if dial.fetch_add(1, Ordering::SeqCst) == 1 {
                    let (paused, release) = pause.lock().unwrap().take().unwrap();
                    paused.send(()).unwrap();
                    release.recv_timeout(BOUND).unwrap();
                }
                koru_api_client::Client::open_at(koru_channel::segment(), &race_root)
            }),
        )));
        executor.invoke(&RequestContext::local(), "update_task", reopen)
    });
    tokio::time::timeout(BOUND, arrived).await.unwrap().unwrap();
    let current = || unit_of(&b, workspace).1.version();
    let version = current();
    set_role(&a, b.profile(), Role::Viewer).await;
    eventually(|| role_in(&b, workspace, b.profile()) == Some(Role::Viewer)).await;
    set_role(&a, b.profile(), Role::Editor).await;
    eventually(|| role_in(&b, workspace, b.profile()) == Some(Role::Editor)).await;
    assert_ne!(current(), version);
    resume.send(()).unwrap();
    assert_eq!(stale.await.unwrap().unwrap_err().code, "permission_denied");
    let snapshot = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let model = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    let fields = koru_core::tasks::TaskFields::of(&model.read(task).unwrap());
    assert_eq!(
        fields.lifecycle.as_str(),
        "completed",
        "a new grant must not publish the old task turn"
    );

    let task_version = model.doc().oplog_vv();
    let (pin_stated, resume_pin) = server.pause_after_manifest();
    let mut no_op = base_request;
    no_op
        .as_object_mut()
        .unwrap()
        .retain(|key, _| key != "priority" && key != "due");
    let stale_no_op = tokio::task::spawn_blocking(move || {
        let factory = Arc::new(move || {
            koru_api_client::Client::open_at(koru_channel::segment(), &rendezvous)
        });
        let executor =
            WorkspaceToolExecutor::new(Arc::new(LocalBackend::with_client_factory(factory)));
        executor.invoke(&RequestContext::local(), "update_task", no_op)
    });
    // The Store answered the pin request as Writer. Deliver that already
    // evaluated response only after the membership changes; the second
    // authority observation is what prevents a stale successful no-op.
    tokio::time::timeout(BOUND, pin_stated)
        .await
        .unwrap()
        .unwrap();
    set_role(&a, b.profile(), Role::Viewer).await;
    eventually(|| role_in(&b, workspace, b.profile()) == Some(Role::Viewer)).await;
    resume_pin.send(()).unwrap();
    assert_eq!(
        stale_no_op.await.unwrap().unwrap_err().code,
        "permission_denied"
    );
    let final_snapshot = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    assert_eq!(
        WorkspaceDoc::from_snapshot(&final_snapshot)
            .unwrap()
            .doc()
            .oplog_vv(),
        task_version,
        "neither stale task request may publish an update"
    );

    drop(server);
    b.stop_with_store_drain(true).await;
    a.stop_with_store_drain(true).await;
}
