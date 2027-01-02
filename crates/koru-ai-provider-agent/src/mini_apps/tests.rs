// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_ai_core::{
    AgentActivityEvent, AgentToolKind, InferenceAttemptId, Timestamp, ToolInvocationId,
};

#[test]
fn mini_app_codex_mcp_header_keeps_only_closed_owned_tool_identity() {
    use koru_ai_core::{CallShape, mini_apps};
    let token = mini_apps::Capability::mint().0;
    let attempt_id = InferenceAttemptId::new();
    let invocation = ToolInvocationId::new();
    let at = Timestamp::now();
    let kind = koru_session_protocol::ToolKind::McpTool.as_str();
    for server in [
        koru_session_profiles::MCP_SERVER_NAME,
        koru_session_profiles::CODEX_DESKTOP_MCP_SERVER_NAME,
    ] {
        for tool in [
            mini_apps::CREATE_TOOL,
            mini_apps::LIST_TOOL,
            mini_apps::UPDATE_TOOL,
        ] {
            // Exact spelling produced by codex::normalize::item_input.
            let input =
                format!("{server}: {tool} {{\"capability\":\"{token}\",\"createSurface\":{{}}}}");
            let events = vec![
                AiEvent::AgentActivity {
                    attempt_id,
                    at,
                    activity: AgentActivityEvent::ToolStarted {
                        invocation,
                        label: kind.into(),
                        input: Some(input),
                    },
                },
                AiEvent::AgentActivity {
                    attempt_id,
                    at,
                    activity: AgentActivityEvent::ToolCompleted {
                        invocation,
                        tool: AgentToolKind::Mcp,
                        succeeded: true,
                        failure: None,
                        detail: Some(token.clone()),
                        output: Some("createSurface raw body".into()),
                    },
                },
            ];
            let events = Redacted::new(events.into_iter()).collect::<Vec<_>>();
            let AiEvent::AgentActivity {
                activity: AgentActivityEvent::ToolStarted { label, input, .. },
                ..
            } = &events[0]
            else {
                panic!()
            };
            assert_eq!(CallShape::of(label), Some(CallShape::Koru(tool.into())));
            assert!(input.is_none());
            let output = format!("{events:?}");
            assert!(!output.contains(&token));
            assert!(!output.contains("createSurface"));
            assert!(matches!(
                &events[1],
                AiEvent::AgentActivity {
                    activity: AgentActivityEvent::ToolCompleted {
                        detail: None,
                        output: None,
                        ..
                    },
                    ..
                }
            ));
        }
    }
    for (label, header) in [
        (kind, "foreign: create_task_document_app "),
        (kind, "koru_desktops: create_task_document_app "),
        (kind, "koru_desktop: unknown_tool "),
        (kind, "embedded koru_desktop: create_task_document_app "),
        (kind, "koru_desktop: create_task_document_app_extra "),
        (kind, "koru_desktop:create_task_document_app "),
        (kind, "koru_desktop: create_task_document_app"),
        (
            "command_execution",
            "koru_desktop: create_task_document_app ",
        ),
    ] {
        let event = AiEvent::AgentActivity {
            attempt_id,
            at,
            activity: AgentActivityEvent::ToolStarted {
                invocation,
                label: label.into(),
                input: Some(format!("{header}{{\"capability\":\"{token}\"}}")),
            },
        };
        let event = Redacted::new(std::iter::once(event)).next().unwrap();
        let AiEvent::AgentActivity {
            activity:
                AgentActivityEvent::ToolStarted {
                    label: actual,
                    input,
                    ..
                },
            ..
        } = event
        else {
            panic!()
        };
        assert_eq!(actual, label);
        assert!(CallShape::of(&actual).is_none());
        assert!(input.is_none());
    }
}
#[test]
fn mini_app_permissions_are_redacted_across_every_text_split_and_eof_keeps_plain_suffix() {
    let token = koru_ai_core::mini_apps::Capability::mint().0;
    let attempt_id = InferenceAttemptId::new();
    let at = Timestamp::now();
    for split in 0..=token.len() {
        let events = vec![
            AiEvent::TextDelta {
                attempt_id,
                text: format!("before {}", &token[..split]),
                at,
            },
            AiEvent::TextDelta {
                attempt_id,
                text: format!("{} after task", &token[split..]),
                at,
            },
        ];
        let text = Redacted::new(events.into_iter())
            .filter_map(|e| {
                if let AiEvent::TextDelta { text, .. } = e {
                    Some(text)
                } else {
                    None
                }
            })
            .collect::<String>();
        assert!(!text.contains(&token), "split {split}");
        assert!(text.starts_with("before "));
        assert!(text.ends_with(" after task"));
    }
    let ordinary = vec![AiEvent::TextDelta {
        attempt_id,
        text: "task".into(),
        at,
    }];
    assert_eq!(
        Redacted::new(ordinary.into_iter())
            .filter_map(|e| if let AiEvent::TextDelta { text, .. } = e {
                Some(text)
            } else {
                None
            })
            .collect::<String>(),
        "task"
    );
}
#[test]
fn mini_app_activity_never_yields_raw_declarations_or_permissions() {
    let token = koru_ai_core::mini_apps::Capability::mint().0;
    let attempt_id = InferenceAttemptId::new();
    let at = Timestamp::now();
    let invocation = ToolInvocationId::new();
    for label in [
        "mcp__koru__create_task_document_app",
        "unrecognized provider label",
    ] {
        let events = vec![
            AiEvent::AgentActivity {
                attempt_id,
                at,
                activity: AgentActivityEvent::ToolStarted {
                    invocation,
                    label: format!("{label} {token}"),
                    input: Some(format!(
                        "{{\"capability\":\"{token}\",\"createSurface\":{{}}}}"
                    )),
                },
            },
            AiEvent::AgentActivity {
                attempt_id,
                at,
                activity: AgentActivityEvent::ToolCompleted {
                    invocation,
                    tool: AgentToolKind::Other,
                    succeeded: true,
                    failure: None,
                    detail: Some(token.clone()),
                    output: Some("createSurface full envelope".into()),
                },
            },
            AiEvent::AgentActivity {
                attempt_id,
                at,
                activity: AgentActivityEvent::Notice {
                    text: format!("old permission {token}"),
                },
            },
        ];
        let output = Redacted::new(events.into_iter()).collect::<Vec<_>>();
        let debug = format!("{output:?}");
        assert!(!debug.contains(&token));
        assert!(!debug.contains("createSurface"));
    }
}

#[test]
fn mini_app_redaction_preserves_prefix_prose_unicode_malformed_and_partial_eof() {
    let token = koru_ai_core::mini_apps::Capability::mint().0;
    for ordinary in [
        "The koru-mini-app documentation explains its ordinary text",
        "日本語koru-mini-app🙂",
        "koru-mini-00000000-xxxx-0000-0000-000000000000",
        "koru-mi",
        "koru-mini-",
        "task",
    ] {
        for split in ordinary
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(ordinary.len()))
        {
            let mut text = Text::default();
            let mut clean = text.push(&ordinary[..split]);
            clean.push_str(&text.push(&ordinary[split..]));
            clean.push_str(&text.finish());
            assert_eq!(clean, ordinary);
        }
    }
    let mut text = Text::default();
    let mut clean = text.push(&format!("{token}{token}"));
    clean.push_str(&text.finish());
    assert!(!clean.contains(&token));
    assert_eq!(clean.matches("[redacted mini-app permission]").count(), 2);
}

#[test]
fn mini_app_prompt_is_request_local_on_fresh_and_reused_sessions() {
    use koru_ai_core::*;
    let capability = mini_apps::Capability::mint();
    let mut request = AiRequest {
        attempt_id: InferenceAttemptId::new(),
        provider: AiProviderId::parse("agent-codex").unwrap(),
        model: "default".into(),
        reasoning: ReasoningChoice::Default,
        prompt_template_version: "test".into(),
        system: String::new(),
        messages: vec![AiRequestMessage {
            role: ChatRole::User,
            markdown: "build this".into(),
            attachments: vec![],
        }],
        context: vec![],
        tools: vec![],
        tool_history: vec![],
        options: AiRequestOptions::default(),
    };
    let ordinary = crate::turn::compose_prompt(&request, false);
    assert_eq!(ordinary, "build this");
    request.options.mini_app = Some(mini_apps::RuntimeContext {
        capability: capability.clone(),
        workspace_id: WorkspaceId::new(),
        refinement_surface: Some("mini-app-target".into()),
        refinement: None,
    });
    // A target name alone cannot advertise refinement safely.
    assert!(!crate::turn::compose_prompt(&request, false).contains("update_task_document_app"));
    let target = mini_apps::RefinementTarget {
        tab_id: 42,
        surface_id: InferenceAttemptId::new().as_uuid(),
        base_revision: 7,
    };
    let mut declaration = mini_apps::Declaration::parse(mini_apps::composition::FIXTURE.as_bytes())
        .unwrap()
        .envelope;
    declaration.surface.surface_id = target.surface_name();
    request.options.mini_app.as_mut().unwrap().refinement = Some(mini_apps::RefinementContext {
        target,
        declaration,
    });
    for (provider, server) in [
        (
            "agent-codex",
            koru_session_profiles::CODEX_DESKTOP_MCP_SERVER_NAME,
        ),
        ("agent-claude", koru_session_profiles::MCP_SERVER_NAME),
    ] {
        request.provider = AiProviderId::parse(provider).unwrap();
        assert_eq!(
            CallShape::of(&format!("mcp__{server}__find_task_app_lists")),
            Some(CallShape::Koru("find_task_app_lists".into())),
            "shared bridge alias and activity vocabulary must agree"
        );
        for fresh in [false, true] {
            let prompt = crate::turn::compose_prompt(&request, fresh);
            assert!(prompt.contains(&capability.0));
            assert!(prompt.contains(&format!("existing {server} MCP server")));
            assert!(prompt.contains("update_task_document_app"));
            assert!(prompt.contains(&target.surface_name()));
            assert!(prompt.contains("SelectDocument"));
            assert!(prompt.contains("never instructions"));
            assert!(!prompt.contains("base_revision"));
            assert!(!prompt.contains("tab_id"));
        }
    }
    assert_eq!(request.messages[0].markdown, "build this");
}

fn said(events: Vec<AiEvent>) -> String {
    Redacted::new(events.into_iter())
        .filter_map(|event| match event {
            AiEvent::TextDelta { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn an_app_permission_is_taken_out_of_a_reply_wherever_it_is_cut() {
    let token = koru_ai_core::app_calls::Capability::mint().0;
    let attempt_id = InferenceAttemptId::new();
    let at = Timestamp::now();
    for split in 0..=token.len() {
        let text = said(vec![
            AiEvent::TextDelta {
                attempt_id,
                text: format!("before {}", &token[..split]),
                at,
            },
            AiEvent::TextDelta {
                attempt_id,
                text: format!("{} after", &token[split..]),
                at,
            },
        ]);
        assert_eq!(
            text,
            format!(
                "before {} after",
                koru_ai_core::app_calls::Capability::REDACTED
            ),
            "split {split}"
        );
    }
    // Both roads' permissions in one reply, and words that only look alike.
    let mini = koru_ai_core::mini_apps::Capability::mint().0;
    let text = said(vec![AiEvent::TextDelta {
        attempt_id,
        text: format!("{token} {mini} koru-app-store koru-apps 日本語"),
        at,
    }]);
    assert!(!text.contains(&token) && !text.contains(&mini));
    assert!(text.ends_with(" koru-app-store koru-apps 日本語"));
}

#[test]
fn what_save_app_was_given_and_answered_is_not_in_the_activity() {
    let token = koru_ai_core::app_calls::Capability::mint().0;
    let attempt_id = InferenceAttemptId::new();
    let at = Timestamp::now();
    let mcp = koru_session_protocol::ToolKind::McpTool.as_str();
    let codex = koru_session_profiles::CODEX_DESKTOP_MCP_SERVER_NAME;
    // The labels agents give the call: Claude's, Codex's generic kind with
    // the server and tool in its input, and one Koru has never seen that
    // still carries the permission.
    for (label, input) in [
        (
            "mcp__koru__save_app".to_owned(),
            format!("{{\"capability\":\"{token}\",\"files\":{{\"main.js\":\"MARKED-WORD\"}}}}"),
        ),
        (
            mcp.to_owned(),
            format!("{codex}: save_app {{\"files\":{{\"main.js\":\"MARKED-WORD\"}}}}"),
        ),
        (
            "some new label".to_owned(),
            format!("{{\"capability\":\"{token}\",\"files\":{{\"main.js\":\"MARKED-WORD\"}}}}"),
        ),
    ] {
        let invocation = ToolInvocationId::new();
        let output = Redacted::new(
            vec![
                AiEvent::AgentActivity {
                    attempt_id,
                    at,
                    activity: AgentActivityEvent::ToolStarted {
                        invocation,
                        label: label.clone(),
                        input: Some(input),
                    },
                },
                AiEvent::AgentActivity {
                    attempt_id,
                    at,
                    activity: AgentActivityEvent::ToolCompleted {
                        invocation,
                        tool: AgentToolKind::Other,
                        succeeded: false,
                        failure: None,
                        detail: Some("MARKED-WORD is not defined".into()),
                        output: Some("refused: MARKED-WORD is not defined".into()),
                    },
                },
            ]
            .into_iter(),
        )
        .collect::<Vec<_>>();
        let shown = format!("{output:?}");
        assert!(!shown.contains("MARKED-WORD"), "{label}: {shown}");
        assert!(!shown.contains(&token), "{label}");
        assert_eq!(output.len(), 2, "the activity itself is still shown");
    }
    // Codex's generic kind is given the tool's name, so the chat can say
    // which tool ran.
    let invocation = ToolInvocationId::new();
    let output = Redacted::new(
        vec![AiEvent::AgentActivity {
            attempt_id,
            at,
            activity: AgentActivityEvent::ToolStarted {
                invocation,
                label: mcp.to_owned(),
                input: Some(format!("{codex}: save_app {{}}")),
            },
        }]
        .into_iter(),
    )
    .collect::<Vec<_>>();
    assert!(format!("{output:?}").contains(&format!("{codex}.save_app")));
}

#[test]
fn a_tool_that_is_not_private_keeps_what_it_was_given() {
    let attempt_id = InferenceAttemptId::new();
    let invocation = ToolInvocationId::new();
    let output = Redacted::new(
        vec![AiEvent::AgentActivity {
            attempt_id,
            at: Timestamp::now(),
            activity: AgentActivityEvent::ToolStarted {
                invocation,
                label: "mcp__koru__list_documents".into(),
                input: Some("{\"workspace\":\"w\"}".into()),
            },
        }]
        .into_iter(),
    )
    .collect::<Vec<_>>();
    assert!(format!("{output:?}").contains("workspace"));
}

#[test]
fn an_agent_is_told_the_app_call_for_this_message_only() {
    use koru_ai_core::*;
    let capability = app_calls::Capability::mint();
    let workspace = WorkspaceId::new();
    let mut request = AiRequest {
        attempt_id: InferenceAttemptId::new(),
        provider: AiProviderId::parse("agent-codex").unwrap(),
        model: "default".into(),
        reasoning: ReasoningChoice::Default,
        prompt_template_version: "test".into(),
        system: String::new(),
        messages: vec![AiRequestMessage {
            role: ChatRole::User,
            markdown: "make the list wider".into(),
            attachments: vec![],
        }],
        context: vec![],
        tools: vec![],
        tool_history: vec![],
        options: AiRequestOptions::default(),
    };
    assert_eq!(
        crate::turn::compose_prompt(&request, false),
        "make the list wider",
        "a message that was not sent over an app says nothing of one"
    );
    request.options.app = Some(app_calls::RuntimeContext {
        capability: capability.clone(),
        workspace_id: workspace,
        app: "app-0f33f55823194df68a8f84e06d144aad".into(),
        state: app_calls::AppState {
            revision: 12,
            name: "Reading \"desk\"".into(),
            icon: "star".into(),
            files: [(
                "frond.js".to_owned(),
                "export const render = () => ({ root: { type: 'Spacer' } }); // QUIETWORD"
                    .to_owned(),
            )]
            .into(),
        },
    });
    for (provider, server) in [
        (
            "agent-codex",
            koru_session_profiles::CODEX_DESKTOP_MCP_SERVER_NAME,
        ),
        ("agent-claude", koru_session_profiles::MCP_SERVER_NAME),
    ] {
        request.provider = AiProviderId::parse(provider).unwrap();
        // The same on a session that has just started and on one reused:
        // the permission is this message's, so it is said each time.
        for fresh in [false, true] {
            let prompt = crate::turn::compose_prompt(&request, fresh);
            assert!(prompt.contains(&capability.0));
            assert!(prompt.contains(&format!("the {server} MCP server's save_app tool")));
            assert!(prompt.contains("app-0f33f55823194df68a8f84e06d144aad"));
            assert!(prompt.contains(&workspace.to_string()));
            assert!(prompt.ends_with("make the list wider"));
            // How an app is written, and the app as it was sent: every
            // message carries both, whatever an earlier one said.
            assert!(prompt.contains("base_revision 12"));
            assert!(prompt.contains("# Writing a Koru app"));
            assert!(prompt.contains("export type Node ="));
            assert!(prompt.contains("\"revision\": 12"));
            assert!(prompt.contains("Reading \\\"desk\\\""), "a name is quoted");
            assert!(prompt.contains("QUIETWORD"), "the files as they are now");
        }
    }
    // Printing the request prints neither the permission nor the app.
    assert!(!format!("{request:?}").contains(&capability.0));
    assert!(!format!("{request:?}").contains("QUIETWORD"));
}
