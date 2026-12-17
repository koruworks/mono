// SPDX-License-Identifier: MPL-2.0
use super::*;
use std::io::Read;
use std::net::TcpListener;

#[test]
fn legacy_service_still_lists_rooms_without_offering_create_room() {
    // Use the previous gateway's two HTTP shapes with today's blocking client.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, reply) in [
            (
                "GET /v1/status ",
                serde_json::json!({
                    "api_version": 1, "channel": "test", "started_at": 0,
                    "gateway": "ready", "store": "ready", "ai": "ready",
                    "capabilities": ["ai", "bots_metrics"],
                    "engine_boot": "prior", "assign_summary_rev": 17
                }),
            ),
            (
                "POST /v1/ai/bots/threads ",
                serde_json::json!({
                    "kind": "workspace_rooms", "items": [], "next": null
                }),
            ),
        ] {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut lines = reader.by_ref().lines();
            assert!(lines.next().unwrap().unwrap().starts_with(path));
            let headers: Vec<_> = lines
                .map(|line| line.unwrap().to_ascii_lowercase())
                .take_while(|line| !line.is_empty())
                .collect();
            if path.starts_with("GET") {
                assert!(headers.iter().any(|h| h == "x-koru-assignment-status: 1"));
            } else {
                let length = headers
                    .iter()
                    .find_map(|h| h.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap()["kind"],
                    "workspace_rooms"
                );
            }
            let body = reply.to_string();
            write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        }
    });
    let client = Client::from_gateway(koru_api_discovery::GatewayHello {
        api_version: 1,
        segment: "test".into(),
        gateway_version: "test".into(),
        api_endpoint: endpoint,
        instance_id: "test".into(),
        supervisor_launch_id: None,
        capabilities: vec!["ai".into()],
        session: koru_api_discovery::SessionCredential::new("secret".into(), i64::MAX),
    })
    .unwrap();
    let status = client.assignment_gateway_status().unwrap();
    assert_eq!(status.assign_summary_rev, Some(17));
    assert!(
        !status
            .capabilities
            .iter()
            .any(|name| name == CREATE_ROOM_CAPABILITY)
    );
    assert!(matches!(
        client.ai().bot_thread(&bot_threads::Command::WorkspaceRooms {
            workspace: koru_ai_core::WorkspaceId::new().as_uuid(), after: None, limit: 8,
        }).unwrap(),
        bot_threads::Response::WorkspaceRooms { items, next: None } if items.is_empty()
    ));
    server.join().unwrap();
}
