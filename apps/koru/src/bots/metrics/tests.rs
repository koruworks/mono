// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_i18n::Lang;
use koru_time_zone::SystemZone;
use std::sync::Arc;

fn fixture() -> MetricsView {
    let ws = WorkspaceId::new();
    let mut v = MetricsView::new(ws, MetricsScope::Workspace);
    v.visibility(Some(ws), true);
    let range = MetricsRange::Month;
    let scope = MetricsScope::Workspace;
    let time = 1_780_000_000_000;
    let s = MetricsSnapshotIdentity {
        workspace: ws,
        scope,
        range,
        metrics_rev: 2,
        engine_boot: Uuid::new_v4(),
        window: ResolvedTimeWindow {
            edges: (0..=30).map(|i| time + i * 86_400_000).collect(),
            displayed_days: 30,
            sample_ms: time,
        },
    };
    let totals = MetricsTotals {
        turns: 1842,
        tokens: 148600000,
        usage_reported_turns: 1828,
        active_ms: 54080000,
        measured_turns: 1842,
        pages: 61,
        answered: 1776,
        stopped: 41,
        failed: 25,
    };
    let overview = MetricsOverview {
        snapshot: s.clone(),
        scope_title: None,
        bot_count: 16,
        next_window_expiry_ms: None,
        totals: totals.clone(),
        mix: Default::default(),
        activity: vec![MetricsActivity::default(); 30],
        active_days: 0,
        api_ms: 0,
        api_measured_turns: 0,
        model_calls: 0,
        sources: [0; 6],
        tools: Default::default(),
        tools_more: 0,
        questions_answered: 0,
        questions_cancelled: 0,
        operations_applied: 0,
        operations_refused: 0,
        operations_unresolved: 0,
        firings: Default::default(),
        show_routines: true,
        by_provider_account: vec![],
    };
    let bots = MetricsBotsPage {
        snapshot: s.clone(),
        next: None,
        rows: (0..16)
            .map(|i| MetricsBotRow {
                bot_id: Some(BotId::mint()),
                name: Some(format!("Long test bot {i}")),
                avatar: Some(0),
                provider: Some("claude-acp".into()),
                model: Some("opus".into()),
                subtotal: None,
                totals: totals.clone(),
                last_context: Some((17, 100)),
            })
            .collect(),
    };
    let live = MetricsLiveSnapshot {
        engine_boot: s.engine_boot,
        metrics_live_rev: 3,
        live_seq: 1,
        next_expiry_ms: None,
        workspace: Default::default(),
        scoped: Default::default(),
        device_slots: 5,
        occupied: 4,
        awake_workers: 4,
        next_due_ms: None,
        visible: vec![],
    };
    let page = MetricsPageRequest {
        request: MetricsRequest {
            workspace: ws,
            scope,
            range,
            window: time,
            requester_id: Uuid::new_v4(),
            request_seq: 1,
        },
        sort: MetricsSort::Tokens,
        descending: true,
        cursor: None,
        expected_snapshot: Some(s),
    };
    v.state.data = Some(Arc::new(state::Data {
        accounts: accounts::tests::fixture(299, false),
        routines: Some(MetricsRoutinesPage {
            snapshot: overview.snapshot.clone(),
            next: None,
            rows: vec![MetricsRoutineRow {
                routine_id: Some(ScheduleId::from_uuid(Uuid::new_v4())),
                thread_id: Some(ChatId::new()),
                bot_id: bots.rows[0].bot_id,
                name: Some("Daily summary".into()),
                bot_name: Some("CTO".into()),
                bot_avatar: Some(0),
                recurrence: None,
                enabled: true,
                next_due_ms: None,
                subtotal: None,
                totals,
                firings: Default::default(),
            }],
        }),
        routine_cursor: None,
        overview,
        bots,
        live,
        zone: SystemZone::utc(),
        updated: time,
        page,
    }));
    v
}
#[test]
fn hidden_and_workspace_switches_retire_results_and_deadlines() {
    let mut v = fixture();
    let ws = v.state.workspace;
    v.visibility(Some(ws), false);
    assert!(v.state.data.is_none() && v.maintenance_deadline().is_none());
    assert!(!v.state.tick(Instant::now()));
    v.visibility(Some(ws), true);
    assert!(v.maintenance_deadline().is_some());
    v.open(ws, MetricsScope::Bot(BotId::mint()));
    v.visibility(Some(WorkspaceId::new()), true);
    assert_eq!(v.state.scope, MetricsScope::Workspace);
    assert!(v.state.data.is_none());
}
#[test]
fn zero_buckets_and_final_bot_have_reachable_measured_bounds() {
    let mut v = fixture();
    for lang in Lang::ALL {
        for width in [355., 1220.] {
            let mut build = |scroll| {
                let mut controls = vec![];
                let (tree, _) = view::tree(
                    &v.state,
                    &mut v.engine,
                    &mut controls,
                    lang,
                    width,
                    scroll,
                    Interaction::default(),
                );
                let f = tree.layout(
                    &mut v.engine,
                    &mut v.cache,
                    Rect::new(0., 0., width, 620.),
                    FrameCx::root(),
                );
                (f, controls)
            };
            let (f, controls) = build(0.);
            let bars: Vec<_> = f.named("Activity bucket").collect();
            assert_eq!(bars.len(), 30);
            assert!(
                bars.iter()
                    .all(|b| b.rect.w > 0. && b.rect.h > 0. && b.label.is_some()),
                "{lang:?} {width}"
            );
            assert_eq!(f.named("Unknown account").count(), 1);
            assert_eq!(f.named("Account choice").count(), 10);
            assert_eq!(
                controls
                    .iter()
                    .filter(|a| matches!(a, Action::Routine(..)))
                    .count(),
                1
            );
            for a in &controls {
                assert!(f.node(a.id()).is_some(), "{a:?}");
            }
            for last in [
                controls
                    .iter()
                    .rfind(|a| matches!(a, Action::Bot(_)))
                    .unwrap()
                    .id(),
                controls
                    .iter()
                    .rfind(|a| matches!(a, Action::Routine(..)))
                    .unwrap()
                    .id(),
                controls.last().unwrap().id(),
            ] {
                let (_, offset) = f.reveal(last).unwrap();
                let (frame, _) = build(offset);
                let rect = frame.node(last).unwrap().rect;
                assert_eq!(
                    frame.hit_at(rect.x + rect.w / 2., rect.y + rect.h / 2.),
                    Some(last),
                    "{lang:?} {width} {rect:?}"
                );
            }
        }
    }
}

#[test]
fn account_filters_remain_local_and_independent_and_clear_on_workspace_change() {
    let mut v = fixture();
    let key = accounts::key("claude", Some("koru"));
    let other = accounts::key("codex", None);
    assert!(v.activate(Action::Account(0, Some(key))));
    assert!(v.activate(Action::Account(1, Some(other))));
    assert_eq!(v.state.selected, [Some(key), Some(other), None]);
    assert!(v.activate(Action::Account(1, None)));
    assert_eq!(v.state.selected, [Some(key), None, None]);
    assert_eq!(v.state.data.as_ref().unwrap().overview.totals.turns, 1842);
    v.visibility(Some(WorkspaceId::new()), true);
    assert_eq!(v.state.selected, [None; 3]);
    assert!(v.state.data.is_none());
}
