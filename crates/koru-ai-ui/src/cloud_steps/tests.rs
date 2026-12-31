// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::tool_groups::{call_line, group_steps, step_kind};
use koru_ai_core::{
    CLOUD_STEP_LABEL, ChatId, InferenceAttemptId, MessageId, Timestamp, ToolActivityStatus,
    ToolApproval, ToolInvocationId,
};
use koru_session_protocol::cloud_seat::SeatActivity;

/// A call as the chat keeps one the engine reported starting.
fn call(label: &str) -> ToolActivity {
    ToolActivity {
        id: ToolInvocationId::new(),
        attempt_id: InferenceAttemptId::new(),
        chat_id: ChatId::new(),
        assistant_message_id: MessageId::new(),
        tool_name: "agent.other".into(),
        read_only: false,
        status: ToolActivityStatus::Running,
        approval: ToolApproval::NotRequired,
        proposed_at: Timestamp::from_millis(1),
        started_at: None,
        completed_at: None,
        result_bytes: None,
        error_code: None,
        target_workspace_id: None,
        target_document_id: None,
        error_message: None,
        agent_label: Some(label.to_owned()),
        agent_summary: None,
        agent_input: None,
        agent_output: None,
        text_offset: None,
        display_target: None,
        live: None,
        parent: None,
    }
}

#[test]
fn every_step_a_seat_can_name_says_what_the_contract_says_it_does() {
    for activity in SeatActivity::ALL {
        let row = call(&format!("{CLOUD_STEP_LABEL}{}", activity.as_str()));
        let step = of(&row).unwrap();
        // The contract names the desktop string by its key.
        assert_eq!(
            format!("{:?}", step.says.unwrap()),
            activity.desktop_string(),
            "{}",
            activity.as_str()
        );
        // In every language it is that string and never the label itself.
        for lang in Lang::ALL {
            let said = step.line(lang);
            assert_eq!(said, t(lang, step.says.unwrap()));
            assert!(!said.is_empty() && !said.contains("cloud_activity"));
            assert_eq!(call_line(&row, lang), said);
        }
        assert!(crate::bot_presentation::current_activity(&row));
    }
}

#[test]
fn a_step_is_counted_as_the_kind_of_work_it_names() {
    let kind = |name: &str| step_kind(&call(&format!("{CLOUD_STEP_LABEL}{name}")));
    assert_eq!(kind("reading"), Some(StepKind::Read));
    assert_eq!(kind("searching_files"), Some(StepKind::SearchFiles));
    assert_eq!(kind("searching_web"), Some(StepKind::Web));
    assert_eq!(kind("reading_web"), Some(StepKind::Web));
    assert_eq!(kind("running_command"), Some(StepKind::Command));
    assert_eq!(kind("editing"), Some(StepKind::Edit));
    assert_eq!(kind("using_koru"), Some(StepKind::Koru));
    assert_eq!(kind("using_tool"), Some(StepKind::Tool));
    // Waiting is said while it lasts and is not a step of the reply.
    for name in ["waiting", "thinking", "typing", "waiting_permission"] {
        assert_eq!(kind(name), None, "{name}");
    }
}

#[test]
fn a_name_this_build_does_not_know_shows_nothing() {
    let row = call(&format!("{CLOUD_STEP_LABEL}folding_laundry"));
    let step = of(&row).unwrap();
    assert_eq!(step.says, None);
    assert_eq!(step.kind, None);
    assert_eq!(step.line(Lang::En), "");
    assert_eq!(call_line(&row, Lang::En), "");
    assert_eq!(step_kind(&row), None);
    assert!(!crate::bot_presentation::current_activity(&row));
    assert!(group_steps(&[&row], |_| None).is_empty());
    // Only a label that begins as the engine writes it is a cloud step.
    assert_eq!(of(&call("Read src/main.rs")), None);
    assert_eq!(of(&call("reading")), None);
}
