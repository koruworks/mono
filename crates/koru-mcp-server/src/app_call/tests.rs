// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_ai_core::app_calls::{Capability, codes};
use std::sync::Mutex;

/// Keeps what the backend was asked, and answers as the AI worker would.
struct Worker {
    asked: Mutex<Vec<(String, Value)>>,
    answer: Value,
}

impl Worker {
    fn answering(answer: Value) -> Arc<Self> {
        Arc::new(Self {
            asked: Mutex::new(Vec::new()),
            answer,
        })
    }

    fn asked(&self) -> Vec<(String, Value)> {
        self.asked.lock().expect("the calls").clone()
    }
}

impl Backend for Worker {
    fn invoke(&self, _: &RequestContext, tool: &str, arguments: Value) -> Result<Value, ToolError> {
        self.asked
            .lock()
            .expect("the calls")
            .push((tool.to_owned(), arguments));
        Ok(self.answer.clone())
    }
    fn doctor(&self) -> Result<Value, ToolError> {
        Ok(json!({"ok": true}))
    }
}

fn an_app() -> Value {
    json!({
        "name": "Planner",
        "files": {"app.js": "// The Budget 2027 page is named here."},
        "base_revision": 2,
    })
}

fn with_permission(mut app: Value) -> (Value, Capability) {
    let capability = Capability::mint();
    app["capability"] = capability.0.clone().into();
    (app, capability)
}

#[test]
fn the_published_tool_is_the_one_definition_plus_the_permission() {
    let published = tools();
    assert_eq!(published.len(), 1);
    let tool = &published[0];
    assert_eq!(tool.name, app_calls::TOOL);

    let mut expected = app_calls::definition().input_schema;
    expected["properties"]["capability"] =
        json!({"type": "string", "minLength": 45, "maxLength": 45});
    expected["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("capability"));
    assert_eq!(Value::Object((*tool.input_schema).clone()), expected);

    // It changes something, it can be undone, and it reaches only Koru.
    let hints = tool.annotations.clone().expect("the hints");
    assert_eq!(hints.read_only_hint, Some(false));
    assert_eq!(hints.destructive_hint, Some(false));
    assert_eq!(hints.open_world_hint, Some(false));
    let description = tool.description.as_deref().unwrap_or_default();
    assert!(description.contains("capability"), "{description}");
}

#[test]
fn a_call_is_split_into_the_permission_and_the_app() {
    let (arguments, capability) = with_permission(an_app());
    let request = request(app_calls::TOOL, arguments).expect("a request");
    assert_eq!(request.capability, capability);
    assert_eq!(
        request.arguments.0,
        an_app(),
        "the app, without the permission"
    );
    assert!(uuid::Uuid::parse_str(&request.call_id).is_ok());
    // Neither the permission nor the app is printed with the request.
    let printed = format!("{request:?}");
    assert!(!printed.contains(&capability.0), "{printed}");
    assert!(!printed.contains("Budget 2027"), "{printed}");
}

#[test]
fn a_call_without_a_permission_is_refused_before_it_travels() {
    for arguments in [
        an_app(),
        {
            let mut app = an_app();
            app["capability"] = "koru-app-not-a-permission".into();
            app
        },
        {
            let mut app = an_app();
            app["capability"] = json!(7);
            app
        },
        json!("not an object"),
    ] {
        let error = request(app_calls::TOOL, arguments).expect_err("no permission");
        assert_eq!(error.code, codes::UNAVAILABLE);
        assert_eq!(error.message, codes::sentence(codes::UNAVAILABLE));
    }
    assert!(request("save_page", with_permission(an_app()).0).is_err());
}

#[test]
fn an_app_over_the_limit_is_refused_and_not_quoted() {
    let mut app = an_app();
    app["files"]["app.js"] = format!("// Budget 2027\n{}", "x".repeat(app_calls::MAX_BYTES)).into();
    let error = request(app_calls::TOOL, with_permission(app).0).expect_err("too large");
    assert_eq!(error.code, codes::TOO_LARGE);
    assert!(!error.message.contains("Budget 2027"), "{}", error.message);
    assert!(error.details.is_none());

    // One byte under the limit travels.
    let mut app = json!({"files": {"app.js": ""}});
    let room = app_calls::MAX_BYTES - serde_json::to_vec(&app).unwrap().len();
    app["files"]["app.js"] = "x".repeat(room).into();
    assert!(request(app_calls::TOOL, with_permission(app).0).is_ok());
}

#[test]
fn a_refusal_keeps_its_code_and_its_sentence() {
    let error = refused(app_calls::refusal(codes::NOT_OPEN).content());
    assert_eq!(error.code, codes::NOT_OPEN);
    assert_eq!(error.message, codes::sentence(codes::NOT_OPEN));
    // An answer with no code still reads as a refusal.
    let error = refused(json!({"status": "refused"}));
    assert_eq!(error.code, codes::UNAVAILABLE);
    assert_eq!(error.message, codes::sentence(codes::UNAVAILABLE));
}

#[test]
fn the_bridge_passes_the_app_to_the_worker_and_the_answer_back() {
    let worker = Worker::answering(app_calls::Outcome::shown(1).content());
    let server = KoruMcp::new(worker.clone(), RequestContext::local());
    let (arguments, capability) = with_permission(an_app());

    let result = server.app_call(app_calls::TOOL, arguments);
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(
        result.structured_content.as_ref().expect("the answer")["status"],
        "shown"
    );

    let asked = worker.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].0, "app_tool",
        "the waiting route, not a tool of its own"
    );
    assert_eq!(asked[0].1["capability"], capability.0);
    assert_eq!(asked[0].1["arguments"], an_app());
}

#[test]
fn an_agent_outside_koru_is_refused_without_asking_the_worker() {
    let worker = Worker::answering(app_calls::Outcome::shown(1).content());
    let server = KoruMcp::new(worker.clone(), RequestContext::local())
        .with_session_origin(false, Some("Another agent".into()));
    let result = server.app_call(app_calls::TOOL, with_permission(an_app()).0);
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_content.as_ref().expect("the refusal")["code"],
        codes::UNAVAILABLE
    );
    assert!(worker.asked().is_empty());
}

#[test]
fn a_bridge_started_without_the_toolset_refuses_by_its_name() {
    let worker = Worker::answering(app_calls::Outcome::shown(1).content());
    let server = KoruMcp::new(worker.clone(), RequestContext::local())
        .with_toolsets(Toolsets::parse("docs").expect("docs"));
    let result = server.app_call(app_calls::TOOL, with_permission(an_app()).0);
    assert_eq!(result.is_error, Some(true));
    let error = result.structured_content.as_ref().expect("the refusal");
    assert_eq!(error["code"], "toolset_disabled");
    assert_eq!(error["details"]["toolset"], "apps");
    assert!(worker.asked().is_empty());
}

#[test]
fn with_koru_apps_switched_off_the_tool_is_refused_and_not_named() {
    let off = koru_features::Features {
        frond: false,
        ..koru_features::Features::ALL_ON
    };
    koru_features::testing::with(off, || {
        let worker = Worker::answering(app_calls::Outcome::shown(1).content());
        let server = KoruMcp::new(worker.clone(), RequestContext::local());
        let result = server.app_call(app_calls::TOOL, with_permission(an_app()).0);
        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            result.structured_content.as_ref().expect("the refusal")["code"],
            codes::UNAVAILABLE
        );
        assert!(worker.asked().is_empty());

        // Neither on nor off: a toolset this build does not have.
        assert!(!Toolsets::all().enabled().any(|set| set == Toolset::Apps));
        assert!(
            !Toolsets::bot_defaults()
                .disabled()
                .any(|set| set == Toolset::Apps)
        );
        let note = Toolsets::bot_defaults().note().unwrap_or_default();
        assert!(!note.contains(", apps"), "{note}");
        assert_eq!(Toolsets::all().note(), None);
    });
}

/// The registration: one tool, for a person's chat only, in a family and a
/// toolset of its own, off for Koru's Bots and for Koru AI's own dispatcher.
#[test]
fn the_tool_is_registered_once_in_its_own_family_and_toolset() {
    use crate::registry::{CatalogSelection, HandlerFamilies, HandlerFamily, is_eligible, spec};
    let entry = spec(app_calls::TOOL).expect("registered");
    assert_eq!(entry.group, Toolset::Apps);
    assert_eq!(entry.family, HandlerFamily::App);
    assert!(!entry.bot_supported);
    assert_eq!(Toolset::Apps.tools(), NAMES);
    assert!(crate::registry::is_app_call(app_calls::TOOL));
    assert!(!crate::registry::is_app_call("save_page"));

    assert!(HandlerFamilies::local_mcp_m2().contains(HandlerFamily::App));
    assert!(!HandlerFamilies::koru_ai().contains(HandlerFamily::App));
    assert!(!HandlerFamilies::hosted().contains(HandlerFamily::App));
    assert!(!Toolsets::bot_defaults().contains(Toolset::Apps));
    assert!(!is_eligible(entry, &CatalogSelection::koru_ai()));
    assert!(!is_eligible(entry, &CatalogSelection::bot_native()));
    assert!(
        !crate::registry::koru_ai_tool_catalog()
            .iter()
            .any(|tool| tool.name == app_calls::TOOL)
    );
}

/// Over the real protocol: a chat of Koru's own is listed the tool, an agent
/// from outside is not, and the call is answered beside other calls.
#[tokio::test]
async fn only_a_chat_of_korus_own_is_listed_the_tool() {
    use rmcp::ServiceExt;

    for (internal, listed) in [(true, true), (false, false)] {
        let worker = Worker::answering(app_calls::Outcome::shown(1).content());
        let (server_transport, client_transport) = tokio::io::duplex(256 * 1024);
        let server = KoruMcp::new(worker.clone(), RequestContext::local())
            .with_session_origin(internal, None);
        let server_task = tokio::spawn(async move {
            if let Ok(running) = server.serve(server_transport).await {
                let _ = running.waiting().await;
            }
        });
        let client = ().serve(client_transport).await.expect("MCP initialize handshake");
        let names: Vec<String> = client
            .peer()
            .list_all_tools()
            .await
            .expect("tools/list")
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        assert_eq!(
            names.iter().any(|name| name == app_calls::TOOL),
            listed,
            "internal: {internal}"
        );

        let arguments = with_permission(an_app()).0;
        let answer = client
            .peer()
            .call_tool(
                rmcp::model::CallToolRequestParams::new(app_calls::TOOL)
                    .with_arguments(arguments.as_object().expect("an object").clone()),
            )
            .await
            .expect("a tool result either way");
        assert_eq!(answer.is_error, Some(!internal), "{answer:?}");
        assert_eq!(worker.asked().len(), usize::from(internal));
        server_task.abort();
    }
}
