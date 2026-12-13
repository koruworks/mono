// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_api_client::{Client, GatewayStatus};
use koru_store_core::errors::Code;
use koru_time_zone::SystemZone;
use std::sync::{Arc, mpsc};

pub(super) struct Data {
    pub accounts: accounts::Accounts,
    pub overview: MetricsOverview,
    pub bots: MetricsBotsPage,
    pub routines: Option<MetricsRoutinesPage>,
    pub routine_cursor: Option<MetricsCursor>,
    pub live: MetricsLiveSnapshot,
    pub(super) page: MetricsPageRequest,
    pub zone: SystemZone,
    pub updated: i64,
}
type Target = (RosterBot, Option<ChatId>);
type Response = Result<(Data, Option<Target>), Key>;

pub(super) struct State {
    pub workspace: WorkspaceId,
    pub scope: MetricsScope,
    pub range: MetricsRange,
    pub data: Option<Arc<Data>>,
    pub notice: Option<Key>,
    pub visible: bool,
    pub next: Instant,
    pub target: Option<Target>,
    pub routine_cursor: Option<MetricsCursor>,
    pub routine_previous: Vec<Option<MetricsCursor>>,
    pub cursor: Option<MetricsCursor>,
    pub previous: Vec<Option<MetricsCursor>>,
    pub selected: [Option<u64>; 3],
    pub sort: MetricsSort,
    pub descending: bool,
    requester: Uuid,
    seq: u64,
    rx: Option<mpsc::Receiver<Response>>,
}

impl State {
    pub fn new(workspace: WorkspaceId, scope: MetricsScope) -> Self {
        Self {
            workspace,
            scope,
            range: MetricsRange::Month,
            visible: false,
            data: None,
            notice: None,
            next: Instant::now(),
            target: None,
            cursor: None,
            previous: vec![],
            routine_cursor: None,
            routine_previous: vec![],
            selected: [None; 3],
            sort: MetricsSort::Tokens,
            descending: true,
            requester: Uuid::new_v4(),
            seq: 0,
            rx: None,
        }
    }
    pub fn clear(&mut self) {
        // Dropping the receiver invalidates every sibling and navigation
        // result from the previous generation, including the status probe.
        self.rx = None;
        self.data = None;
        self.selected = [None; 3];
        self.target = None;
        self.notice = None;
        self.cursor = None;
        self.previous.clear();
        self.routine_previous.clear();
        self.routine_cursor = None;
        self.next = Instant::now();
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.visible.then_some(self.next)
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        if let Some(rx) = &self.rx {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Disconnected) => Err(Key::MetricsUnavailable),
                Err(mpsc::TryRecvError::Empty) => {
                    self.next = now + Duration::from_millis(50);
                    return false;
                }
            };
            self.rx = None;
            self.next = now + Duration::from_secs(5);
            match result {
                Ok((data, target)) => {
                    if self
                        .cursor
                        .as_ref()
                        .is_some_and(|c| c.snapshot != data.overview.snapshot)
                    {
                        self.previous.clear();
                        self.cursor = None;
                    }
                    if self.routine_cursor != data.routine_cursor {
                        self.routine_previous.clear();
                        self.routine_cursor = None;
                    }
                    for at in [
                        data.accounts.expires,
                        data.overview.next_window_expiry_ms,
                        data.live.next_expiry_ms,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        let wait = at
                            .saturating_sub(chrono::Utc::now().timestamp_millis())
                            .clamp(50, 5000);
                        self.next = self.next.min(now + Duration::from_millis(wait as u64));
                    }
                    self.target = target;
                    self.data = Some(Arc::new(data));
                    self.notice = None;
                }
                Err(reason) => {
                    self.clear();
                    self.notice = Some(reason);
                    self.next = now + Duration::from_secs(5);
                }
            }
            return true;
        }
        if now >= self.next {
            self.start(None);
        }
        false
    }
    pub fn start(&mut self, open: Option<Action>) {
        if !self.visible {
            return;
        }
        self.seq += 1;
        let job = Job {
            request: MetricsRequest {
                workspace: self.workspace,
                scope: self.scope,
                range: self.range,
                window: chrono::Utc::now().timestamp_millis(),
                requester_id: self.requester,
                request_seq: self.seq,
            },
            prior: self.data.clone(),
            routine_cursor: self.routine_cursor.clone(),
            cursor: self.cursor.clone(),
            sort: self.sort,
            descending: self.descending,
            open,
        };
        let (tx, rx) = mpsc::sync_channel(1);
        self.rx = Some(rx);
        self.next = Instant::now() + Duration::from_millis(50);
        if !cfg!(test) {
            let _ = std::thread::Builder::new()
                .name("koru metrics".into())
                .spawn(move || {
                    let _ = tx.send(job.run());
                });
        }
    }
}
struct Job {
    request: MetricsRequest,
    prior: Option<Arc<Data>>,
    cursor: Option<MetricsCursor>,
    routine_cursor: Option<MetricsCursor>,
    sort: MetricsSort,
    descending: bool,
    open: Option<Action>,
}

fn probe(client: &Client, ws: WorkspaceId) -> Result<GatewayStatus, Key> {
    let status = client.metrics_status(ws).map_err(|err| match err.code {
        Code::Forbidden => Key::MetricsForbidden,
        Code::InvalidRequest => Key::MetricsInvalidRequest,
        _ => Key::MetricsUnavailable,
    })?;
    if !status
        .capabilities
        .iter()
        .any(|c| c == koru_api_client::BOTS_METRICS_CAPABILITY)
        || status.metrics_supported == Some(false)
    {
        return Err(Key::MetricsUnsupported);
    }
    if status.metrics_supported != Some(true)
        || status.engine_boot.is_none()
        || status.metrics_rev.is_none()
        || status.metrics_live_rev.is_none()
    {
        return Err(Key::MetricsUnavailable);
    }
    Ok(status)
}
impl Job {
    fn run(&self) -> Response {
        self.read(true)
    }
    fn read(&self, retry: bool) -> Response {
        let client = super::super::link::connect_checked(crate::search::gateway_root().as_deref())
            .map_err(|err| {
                if err.code == Code::Forbidden {
                    Key::MetricsForbidden
                } else {
                    Key::MetricsUnavailable
                }
            })?;
        let status = probe(&client, self.request.workspace)?;
        let zone = SystemZone::detect();
        let boot = status
            .engine_boot
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Key::MetricsUnavailable)?;
        let now = self.request.window;
        let old = self.prior.as_deref().filter(|_| retry).filter(|v| {
            let s = &v.overview.snapshot;
            s.engine_boot == boot
                && Some(s.metrics_rev) == status.metrics_rev
                && v.zone == zone
                && now >= v.updated
                // A long gap between probes indicates suspension. The original
                // sample may be much older on a quiet, continuously visible tab.
                && now - v.updated < 15_000
                && v.overview.next_window_expiry_ms.is_none_or(|at| now < at)
        });
        let call = |command| {
            client
                .ai()
                .bots(&command)
                .map_err(|e| match e.code.as_str() {
                    "wrong_owner" | "not_allowed" | "forbidden" | "access_denied" => {
                        if self.request.scope == MetricsScope::Workspace {
                            Key::MetricsForbidden
                        } else {
                            probe(&client, self.request.workspace)
                                .err()
                                .unwrap_or(Key::MetricsTargetUnavailable)
                        }
                    }
                    "invalid_request" | "invalid" => Key::MetricsInvalidRequest,
                    _ => Key::MetricsUnavailable,
                })
        };
        let overview = if let Some(old) = old {
            old.overview.clone()
        } else {
            let BotResponse::MetricsOverview(MetricsOutcome::Ready(o)) =
                call(BotCommand::MetricsOverview(self.request.clone()))?
            else {
                return Err(Key::MetricsUnavailable);
            };
            o
        };
        let s = &overview.snapshot;
        if s.engine_boot != boot
            || s.workspace != self.request.workspace
            || s.scope != self.request.scope
            || s.range != self.request.range
        {
            return Err(Key::MetricsUnavailable);
        }
        let mut request = self.request.clone();
        request.window = s.window.sample_ms;
        let cursor = self.cursor.clone().filter(|c| c.snapshot == *s);
        let page = MetricsPageRequest {
            request,
            sort: self.sort,
            descending: self.descending,
            cursor: cursor.clone(),
            expected_snapshot: Some(s.clone()),
        };
        let bots = if let Some(old) = old.filter(|o| o.matches(&page)) {
            old.bots.clone()
        } else {
            let b = match call(BotCommand::MetricsBotsPage(page.clone()))? {
                BotResponse::MetricsBotsPage(MetricsOutcome::Ready(b)) => b,
                BotResponse::MetricsBotsPage(MetricsOutcome::StaleSnapshot { .. }) if retry => {
                    return self.read(false);
                }
                _ => return Err(Key::MetricsUnavailable),
            };
            if b.snapshot != *s {
                return Err(Key::MetricsUnavailable);
            }
            b
        };
        let routine_cursor = self.routine_cursor.clone().filter(|c| c.snapshot == *s);
        let routines = if !overview.show_routines {
            None
        } else if let Some(old) = old.filter(|o| o.routine_cursor == routine_cursor) {
            old.routines.clone()
        } else {
            let req = MetricsPageRequest {
                cursor: routine_cursor.clone(),
                sort: MetricsSort::Tokens,
                descending: true,
                ..page.clone()
            };
            match call(BotCommand::MetricsRoutinesPage(req))? {
                BotResponse::MetricsRoutinesPage(MetricsOutcome::Ready(r)) if r.snapshot == *s => {
                    Some(r)
                }
                BotResponse::MetricsRoutinesPage(MetricsOutcome::StaleSnapshot { .. }) if retry => {
                    return self.read(false);
                }
                _ => return Err(Key::MetricsUnavailable),
            }
        };
        let visible_bots: Vec<_> = bots.rows.iter().filter_map(|r| r.bot_id).collect();
        let live = if let Some(old) = old.filter(|o| {
            Some(o.live.metrics_live_rev) == status.metrics_live_rev
                && o.live.next_expiry_ms.is_none_or(|at| now < at)
                && o.bots
                    .rows
                    .iter()
                    .filter_map(|r| r.bot_id)
                    .eq(visible_bots.iter().copied())
        }) {
            old.live.clone()
        } else {
            let r = MetricsLiveRequest {
                workspace: s.workspace,
                scope: s.scope,
                visible_bots,
                requester_id: self.request.requester_id,
                live_seq: self.request.request_seq,
            };
            let BotResponse::MetricsLive(MetricsOutcome::Ready(l)) =
                call(BotCommand::MetricsLive(r))?
            else {
                return Err(Key::MetricsUnavailable);
            };
            if l.engine_boot != boot || l.live_seq != self.request.request_seq {
                return Err(Key::MetricsUnavailable);
            }
            l
        };
        let target = if let Some(Action::Bot(bot_id) | Action::Routine(bot_id, ..)) = self.open {
            let BotResponse::Bot { bot } = call(BotCommand::Read { bot_id })? else {
                return Err(Key::MetricsTargetUnavailable);
            };
            if bot.id != bot_id
                || bot.home_workspace != s.workspace
                || bot.lifecycle != BotLifecycle::Active
            {
                return Err(Key::MetricsTargetUnavailable);
            }
            let chat = if let Some(Action::Routine(_, schedule, chat)) = self.open {
                use koru_ai_core::bots::routines::RoutineDetailLive;
                use koru_api_client::bot_routines::{Command, Response};
                let reply = client
                    .ai()
                    .bot_routine(&Command::History {
                        bot: bot_id,
                        routine: schedule.as_uuid(),
                        before: None,
                    })
                    .map_err(|e| match e.code.as_str() {
                        "not_found" | "wrong_owner" | "forbidden" | "not_allowed" => {
                            probe(&client, s.workspace)
                                .err()
                                .unwrap_or(Key::MetricsTargetUnavailable)
                        }
                        _ => Key::MetricsUnavailable,
                    })?;
                let Response::History { snapshot } = reply else {
                    return Err(Key::MetricsTargetUnavailable);
                };
                if snapshot.thread != chat
                    || snapshot.detail.bot_id != bot_id
                    || snapshot.detail.schedule_id != schedule
                    || !matches!(snapshot.detail.live, RoutineDetailLive::Current { .. })
                {
                    return Err(Key::MetricsTargetUnavailable);
                }
                Some(chat)
            } else {
                None
            };
            Some((bot.into(), chat))
        } else {
            None
        };
        let roster = if let Some(old) = old {
            old.accounts.roster.clone()
        } else {
            let BotResponse::List { bots } = call(BotCommand::List {
                workspace: s.workspace,
            })?
            else {
                return Err(Key::MetricsUnavailable);
            };
            bots.into_iter()
                .filter(|b| b.lifecycle == BotLifecycle::Active && b.home_workspace == s.workspace)
                .map(|b| (b.id, b.config.model.provider.as_str().to_owned()))
                .collect()
        };
        let accounts = accounts::Accounts::refresh(
            old.map(|o| &o.accounts),
            roster,
            &overview.by_provider_account,
            now,
        );
        Ok((
            Data {
                accounts,
                overview,
                bots,
                routines,
                routine_cursor,
                live,
                zone,
                updated: now,
                page,
            },
            target,
        ))
    }
}
impl Data {
    fn matches(&self, p: &MetricsPageRequest) -> bool {
        self.page.sort == p.sort
            && self.page.descending == p.descending
            && self.page.cursor == p.cursor
    }
}
