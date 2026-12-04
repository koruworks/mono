// SPDX-License-Identifier: MPL-2.0

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::*;
use crate::test_support::MemoryStore;

struct ClientHandle {
    tx: mpsc::Sender<RelayFrame>,
    rx: mpsc::Receiver<RelayFrame>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl ClientHandle {
    fn open(server: &SessionServer, toolsets: Toolsets, tool_pages: bool) -> Self {
        let (in_tx, in_rx) = mpsc::channel::<RelayFrame>(32);
        let (out_tx, out_rx) = mpsc::channel::<RelayFrame>(32);
        let in_rx = Arc::new(tokio::sync::Mutex::new(in_rx));
        let server = server.clone();
        let session_id = Uuid::new_v4();
        let task = tokio::spawn(async move {
            server
                .serve_session(
                    session_id,
                    toolsets,
                    tool_pages,
                    move || {
                        let rx = in_rx.clone();
                        async move { Ok(rx.lock().await.recv().await) }
                    },
                    move |frame| {
                        let tx = out_tx.clone();
                        async move { tx.send(frame).await.map_err(|e| e.to_string()) }
                    },
                )
                .await
        });
        Self {
            tx: in_tx,
            rx: out_rx,
            task,
        }
    }

    async fn send(&self, msg: Value) {
        self.tx
            .send(RelayFrame::Message {
                line: msg.to_string(),
            })
            .await
            .expect("send frame");
    }

    async fn recv_response(&mut self) -> Value {
        loop {
            match self.rx.recv().await.expect("frame before EOF") {
                RelayFrame::Message { line } => {
                    let parsed: Value = serde_json::from_str(&line).expect("JSON-RPC response");
                    if parsed.get("id").is_some() {
                        return parsed;
                    }
                }
                RelayFrame::Close => panic!("unexpected Close before response"),
            }
        }
    }

    async fn initialize(&mut self) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "relay-test", "version": "0.1.0"}
            }
        }))
        .await;
        let reply = self.recv_response().await;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;
        reply
    }

    async fn close(self) {
        let _ = self.tx.send(RelayFrame::Close).await;
        drop(self.tx);
        self.task
            .await
            .expect("session task join")
            .expect("session clean shutdown");
    }
}

#[tokio::test]
async fn two_sessions_keep_independent_toolsets_paging_resources_views_and_upload_isolation() {
    let store = MemoryStore::new();
    let workspace = store.workspace.to_storage();
    let doc_id = store.add_page("Relay Doc").to_storage();
    let local_backend = store.backend().with_upload_origin("http://127.0.0.1:49999");
    let uploads = local_backend.uploads();
    let server = SessionServer::new(Arc::new(local_backend), HandlerFamilies::local_mcp_m2());

    // Session A: docs only, paged tools/list ON.
    let mut sess_a = ClientHandle::open(&server, Toolsets::parse("docs").unwrap(), true);
    // Session B: tasks only, paged tools/list OFF.
    let mut sess_b = ClientHandle::open(&server, Toolsets::parse("tasks").unwrap(), false);

    let init_a = sess_a.initialize().await;
    assert!(init_a["result"]["capabilities"]["tools"].is_object());
    assert!(init_a["result"]["capabilities"]["resources"].is_object());
    let init_b = sess_b.initialize().await;
    assert!(init_b["result"]["capabilities"]["tools"].is_object());

    // Session A paginates docs+views+core across multiple pages.
    let mut a_tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        sess_a
            .send(json!({"jsonrpc": "2.0", "id": 10 + pages, "method": "tools/list", "params": params}))
            .await;
        let reply = sess_a.recv_response().await;
        for tool in reply["result"]["tools"].as_array().unwrap() {
            a_tools.push(tool["name"].as_str().unwrap().to_owned());
        }
        cursor = reply["result"]["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert!(pages >= 2, "Session A must paginate with tool_pages=true");
    assert!(a_tools.iter().any(|n| n == "read_document"));
    assert!(a_tools.iter().any(|n| n == crate::apps::SHOW_DOCUMENT));
    assert!(!a_tools.iter().any(|n| n == "list_tasks"));

    // Session B returns tasks+core in one page without interfering with Session A.
    sess_b
        .send(json!({"jsonrpc": "2.0", "id": 20, "method": "tools/list"}))
        .await;
    let b_list = sess_b.recv_response().await;
    assert!(b_list["result"]["nextCursor"].is_null());
    let b_tools: Vec<&str> = b_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(b_tools.contains(&"list_tasks"));
    assert!(!b_tools.contains(&"read_document"));

    // Resources and views work completely through the relay.
    sess_a
        .send(json!({"jsonrpc": "2.0", "id": 30, "method": "resources/list"}))
        .await;
    let res_list = sess_a.recv_response().await;
    assert!(
        res_list["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == crate::ESSENTIALS_RESOURCE_URI)
    );

    let view_uri = res_list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|r| {
            r["uri"]
                .as_str()
                .filter(|u| u.starts_with("ui://koru/document"))
        })
        .expect("document view resource listed")
        .to_owned();
    sess_a
        .send(json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "resources/read",
            "params": {"uri": view_uri}
        }))
        .await;
    let view_res = sess_a.recv_response().await;
    assert!(
        view_res["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<!doctype html>")
    );

    sess_a
        .send(json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tools/call",
            "params": {
                "name": crate::apps::SHOW_DOCUMENT,
                "arguments": {"workspace_id": workspace, "document_id": doc_id}
            }
        }))
        .await;
    let shown = sess_a.recv_response().await;
    assert_eq!(shown["result"]["isError"], false);

    // Upload authority isolation: upload minted in Session A cannot be placed
    // by Session C (a second docs session on the same worker).
    let mut sess_c = ClientHandle::open(&server, Toolsets::parse("docs").unwrap(), false);
    sess_c.initialize().await;

    sess_a
        .send(json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "create_image_upload",
                "arguments": {"workspace_id": workspace, "name": "a.png"}
            }
        }))
        .await;
    let upload_reply = sess_a.recv_response().await;
    assert_eq!(upload_reply["result"]["isError"], false);
    let upload_id = upload_reply["result"]["structuredContent"]["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = upload_reply["result"]["structuredContent"]["upload"]["headers"]["authorization"]
        .as_str()
        .unwrap()
        .strip_prefix(crate::image_upload::UPLOAD_AUTHORIZATION_SCHEME)
        .unwrap()
        .trim()
        .to_owned();

    // Complete upload with a minimal valid 1x1 PNG.
    let mut png = Vec::new();
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    struct FakeBlobStore;
    impl crate::ImageBlobStore for FakeBlobStore {
        fn put_image(
            &self,
            _: &str,
            bytes: Vec<u8>,
            mime: &str,
            name: Option<&str>,
        ) -> Result<koru_store_core::model::Blob, crate::ToolError> {
            Ok(koru_store_core::model::Blob {
                hash: koru_store_core::model::BlobHash::from_digest("sha256", &"a".repeat(64))
                    .unwrap(),
                mime: mime.to_owned(),
                size: bytes.len() as u64,
                filename: name.map(str::to_owned),
                created_at: koru_store_core::model::Timestamp::now(),
                attributes: Default::default(),
            })
        }
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let completed = uploads
        .complete(&upload_id, &token, &png, now_ms, &FakeBlobStore)
        .expect("complete upload");
    assert_eq!(completed.upload_id, upload_id);

    // Session C reads the document to get its revision, then tries to place
    // Session A's upload_id -> must be refused (foreign principal).
    sess_c
        .send(json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "tools/call",
            "params": {
                "name": "read_document",
                "arguments": {"workspace_id": workspace, "document_id": doc_id}
            }
        }))
        .await;
    let doc_read = sess_c.recv_response().await;
    let base_revision = doc_read["result"]["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let root_id = doc_read["result"]["structuredContent"]["root_node_id"]
        .as_str()
        .unwrap()
        .to_owned();

    sess_c
        .send(json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "add_image",
                "arguments": {
                    "workspace_id": workspace,
                    "document_id": doc_id,
                    "base_revision": base_revision,
                    "parent_id": root_id,
                    "upload_id": upload_id
                }
            }
        }))
        .await;
    let foreign_place = sess_c.recv_response().await;
    assert_eq!(
        foreign_place["result"]["isError"], true,
        "Session C must not place Session A's upload: {foreign_place}"
    );

    sess_a.close().await;
    sess_b.close().await;
    sess_c.close().await;
}
