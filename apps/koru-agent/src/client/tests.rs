// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn status_names_the_routing_log_without_disclosing_the_raw_root() {
    let raw_root = r"C:\Users\Private Person\seeded-root-for-status";
    let paths = Paths::for_root(raw_root.into());

    let line = routing_log_status(&paths);

    assert_eq!(line, "  route log: agent/routing.log");
    assert!(!line.contains(raw_root));
    assert!(!line.contains("Private Person"));
}

#[test]
fn status_appends_supervised_worker_failure_reason_when_not_serving() {
    let workers = vec![
        koru_agent_wire::WorkerDiagnostic {
            role: "mcp".into(),
            state: "exhausted".into(),
            last_error: Some(
                "exit 1: model documentation check failed: documentation_missing".into(),
            ),
        },
        koru_agent_wire::WorkerDiagnostic {
            role: "bots".into(),
            state: "exhausted".into(),
            last_error: Some("exit 1: database locked".into()),
        },
    ];
    let mcp = append_worker_reason("  mcp:       not serving".into(), &workers, "mcp");
    assert_eq!(
        mcp,
        "  mcp:       not serving (exhausted: exit 1: model documentation check failed: documentation_missing)"
    );
    // Serving workers keep their clean line.
    let serving = append_worker_reason("  mcp:       serving (v0.0.3)".into(), &workers, "mcp");
    assert_eq!(serving, "  mcp:       serving (v0.0.3)");

    let bots = extra_worker_status_line(&workers[1]);
    assert!(bots.contains("bots:"), "{bots}");
    assert!(bots.contains("database locked"), "{bots}");
}
