// SPDX-License-Identifier: MPL-2.0

//! One workspace's tasks as a phone lists them: the five queues' counts, the
//! lists with theirs, and one page of rows.
//!
//! **Nothing here decides what a task is or where it belongs.** The embedded
//! Store answers the same tasks query the desktop's Tasks view asks
//! (`koru_store_wire::tasks`), over the same read model, so a queue's number on
//! a phone is the number the desktop shows. What this module adds is the
//! phone's framing of that question: one workspace, counts on the first page,
//! and each row flattened to the handful of fields a row is drawn from.
//!
//! **The phone states the days.** The store carries no timezone database and
//! never guesses a date, so the platform that knows the reader's zone sends
//! the edges ([`TaskWindows`]) and this host forwards them untouched.
//!
//! One write: [`MobileHost::set_task_completed`] completes or reopens a task
//! through the domain's own commands. Adding a task, and every other task
//! field, is not here.

use koru_core::attributes::{KEY_DUE, KEY_LIST, KEY_PRIORITY};
use koru_core::system::SystemDoc;
use koru_store_core::WorkspaceId;
use koru_store_wire::tasks::{BUCKETS, TaskQuery, TaskQueryResponse, TaskRow};

use crate::MobileHost;

/// The priority an undated task must reach to be *Next* rather than *Later*.
///
/// The store takes it on the wire because it is a product rule, and the
/// desktop states `high` (`apps/koru/src/tasks_view/query.rs`). It is stated
/// again here rather than by each phone shim so the two phones cannot differ;
/// if the rule moves, it moves in these two places.
const MIN_NEXT_PRIORITY: &str = "high";

/// Rows per page. A phone draws one screen of them and asks again at the end.
const PAGE_ROWS: usize = 100;

/// The reader's days, as the platform resolved them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskWindows {
    pub today: String,
    pub horizon: String,
    pub upcoming_horizon: String,
    pub today_ends_millis: i64,
    pub horizon_ends_millis: i64,
    pub upcoming_ends_millis: i64,
    pub now_millis: i64,
    pub completed_on_or_after: String,
}

/// Which page is wanted. `bucket` and `list_id` are both empty for the counts
/// alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TasksAsk {
    pub workspace_id: String,
    pub windows: TaskWindows,
    pub bucket: String,
    pub list_id: String,
    pub after: Option<String>,
    /// `due`, `priority`, `modified` or `manual`; empty is the store's
    /// default, which is `due`.
    pub sort: String,
    /// *Show recently completed*: the first day whose completions stay on the
    /// page they were ticked on. The phone states it, as it states every day.
    pub recently_completed_since: Option<String>,
}

/// The orders a page can be asked in, by the store's own tokens.
const SORTS: [&str; 4] = ["due", "priority", "modified", "manual"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketCount {
    pub bucket: String,
    pub count: u32,
    pub overdue: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListSummary {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub depth: u32,
    pub count: u32,
    pub overdue: u32,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskItem {
    pub task: String,
    pub document_id: String,
    pub node_id: String,
    pub title: String,
    pub breadcrumb: String,
    pub completed: bool,
    pub document_trashed: bool,
    pub due_kind: Option<String>,
    pub due_value: Option<String>,
    pub due_zone: Option<String>,
    pub priority: Option<String>,
    pub list_id: Option<String>,
    pub overdue: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TasksView {
    pub workspace_id: String,
    pub buckets: Vec<BucketCount>,
    pub lists: Vec<ListSummary>,
    pub rows: Vec<TaskItem>,
    pub projected: bool,
    pub next_after: Option<String>,
}

/// A strict `YYYY-MM-DD`. The store refuses anything else too; checking here
/// names the phone's mistake instead of reporting a storage failure.
fn is_day(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

impl TaskWindows {
    fn validate(&self) -> Result<(), String> {
        let days = [
            &self.today,
            &self.horizon,
            &self.upcoming_horizon,
            &self.completed_on_or_after,
        ];
        if days.iter().all(|day| is_day(day)) {
            Ok(())
        } else {
            Err("invalid_task_windows".to_owned())
        }
    }

    fn bucket_windows(&self) -> serde_json::Value {
        serde_json::json!({
            "today": self.today,
            "horizon": self.horizon,
            "upcoming_horizon": self.upcoming_horizon,
            "today_ends_ms": self.today_ends_millis,
            "horizon_ends_ms": self.horizon_ends_millis,
            "upcoming_ends_ms": self.upcoming_ends_millis,
            "now_ms": self.now_millis,
            "min_next_priority": MIN_NEXT_PRIORITY,
        })
    }

    /// What counts as late, for the per-list split: a day before today, an
    /// instant before now.
    fn overdue(&self) -> serde_json::Value {
        serde_json::json!({
            "dates": { "before": self.today },
            "instants": { "before_ms": self.now_millis },
        })
    }
}

/// A query built from its JSON, so every field this host does not name keeps
/// the wire crate's own default and a field added there needs no edit here.
fn query(value: serde_json::Value) -> Result<TaskQuery, String> {
    serde_json::from_value(value).map_err(|_| "invalid_task_query".to_owned())
}

fn count(value: usize) -> u32 {
    value.min(u32::MAX as usize) as u32
}

/// Whether an open row's due has passed, by the rule the desktop draws with:
/// a calendar day is late once it has ended, an instant the moment it passes.
/// A floating wall clock is judged by its day.
fn overdue(kind: &str, value: &str, windows: &TaskWindows) -> bool {
    match kind {
        "date" => value < windows.today.as_str(),
        "datetime_floating" => value
            .get(..10)
            .is_some_and(|day| day < windows.today.as_str()),
        "datetime_zoned" => value.parse::<i64>().is_ok_and(|at| at < windows.now_millis),
        _ => false,
    }
}

fn item(row: TaskRow, windows: &TaskWindows) -> TaskItem {
    let completed = row.lifecycle == "completed";
    let attribute = |role: &str| row.attributes.iter().find(|value| value.role == role);
    let due = attribute(KEY_DUE);
    TaskItem {
        overdue: !completed && due.is_some_and(|due| overdue(&due.kind, &due.value, windows)),
        due_kind: due.map(|due| due.kind.clone()),
        due_value: due.map(|due| due.value.clone()),
        due_zone: due.and_then(|due| due.zone.clone()),
        priority: attribute(KEY_PRIORITY).map(|value| value.value.clone()),
        list_id: attribute(KEY_LIST).map(|value| value.value.clone()),
        task: row.task,
        document_id: row.document.to_storage(),
        node_id: row.node,
        title: row.title,
        breadcrumb: row.breadcrumb,
        completed,
        document_trashed: row.document_trashed,
    }
}

impl MobileHost {
    fn ask_tasks(&self, query: TaskQuery) -> Result<TaskQueryResponse, String> {
        self.store
            .query_tasks(query)
            .map_err(|error| crate::store_worker_code(&error).to_owned())?
            .map_err(|error| error.code().as_str().to_owned())
    }

    /// The live lists in rail order, parents before their children, read from
    /// the workspace's system document. A workspace that has none yet — or
    /// whose system document has not arrived — has no lists, which is not an
    /// error: the queues still answer.
    fn task_lists(&self, workspace: WorkspaceId) -> Result<Vec<ListSummary>, String> {
        let snapshots = self.with_store(move |store| {
            let entries = store
                .documents(workspace)
                .map_err(|error| error.code().as_str().to_owned())?;
            Ok(entries
                .into_iter()
                .filter(|entry| {
                    entry.kind == koru_core::explore::KIND_SYSTEM && entry.trashed_at.is_none()
                })
                .filter_map(|entry| store.snapshot(workspace, entry.id).ok())
                .collect::<Vec<_>>())
        })?;
        let mut system: Option<SystemDoc> = None;
        for snapshot in &snapshots {
            match &mut system {
                // Two devices can each have created one before they met; the
                // desktop reads them as one table, and so does this.
                Some(system) => {
                    let _ = system.absorb(snapshot);
                }
                None => system = SystemDoc::from_snapshot(snapshot).ok(),
            }
        }
        let Some(system) = system else {
            return Ok(Vec::new());
        };
        Ok(system
            .list_tree()
            .nodes()
            .iter()
            .map(|node| ListSummary {
                id: node.entry.id.to_storage(),
                name: node.entry.name.clone(),
                parent_id: node.parent.map(|parent| parent.to_storage()),
                depth: count(node.depth),
                count: 0,
                overdue: 0,
                color: node.entry.color.clone(),
            })
            .collect())
    }

    pub(crate) fn view_tasks(&self, ask: TasksAsk) -> Result<TasksView, String> {
        let workspace = WorkspaceId::parse(&ask.workspace_id)
            .ok_or_else(|| "invalid_workspace_id".to_owned())?;
        ask.windows.validate()?;
        if !ask.bucket.is_empty() && !ask.list_id.is_empty() {
            return Err("invalid_task_selection".to_owned());
        }
        if !ask.bucket.is_empty() && !BUCKETS.contains(&ask.bucket.as_str()) {
            return Err("invalid_task_bucket".to_owned());
        }
        if !ask.sort.is_empty() && !SORTS.contains(&ask.sort.as_str()) {
            return Err("invalid_task_sort".to_owned());
        }
        if ask
            .recently_completed_since
            .as_deref()
            .is_some_and(|day| !is_day(day))
        {
            return Err("invalid_task_windows".to_owned());
        }
        let sort = if ask.sort.is_empty() {
            "due"
        } else {
            ask.sort.as_str()
        };
        let scope = serde_json::json!([workspace]);
        let windows = &ask.windows;
        let mut view = TasksView {
            workspace_id: workspace.to_storage(),
            projected: true,
            ..TasksView::default()
        };

        // The counts come from their own statements over the whole corpus, not
        // from the page: a phone cannot count the rows it did not fetch.
        if ask.after.is_none() {
            let buckets = self.ask_tasks(query(serde_json::json!({
                "workspaces": scope,
                "group_by": "bucket",
                "bucket_windows": windows.bucket_windows(),
                "completed_on_or_after": windows.completed_on_or_after,
                "limit": 1,
            }))?)?;
            view.projected &= buckets.projected;
            // Always five, in agenda order: a queue nothing is in is a zero a
            // person can see, not a missing row.
            view.buckets = BUCKETS
                .iter()
                .map(|bucket| {
                    let group = buckets.groups.iter().find(|group| group.list == *bucket);
                    BucketCount {
                        bucket: (*bucket).to_owned(),
                        count: count(group.map_or(0, |group| group.count)),
                        overdue: count(group.map_or(0, |group| group.overdue)),
                    }
                })
                .collect();

            let per_list = self.ask_tasks(query(serde_json::json!({
                "workspaces": scope,
                "group_by": "list",
                "overdue": windows.overdue(),
                "limit": 1,
            }))?)?;
            view.projected &= per_list.projected;
            view.lists = self.task_lists(workspace)?;
            for list in &mut view.lists {
                if let Some(group) = per_list.groups.iter().find(|group| group.list == list.id) {
                    list.count = count(group.count);
                    list.overdue = count(group.overdue);
                }
            }
        }

        let page = if !ask.bucket.is_empty() {
            Some(serde_json::json!({
                "workspaces": scope,
                "bucket": ask.bucket,
                "bucket_windows": windows.bucket_windows(),
                "completed_on_or_after": windows.completed_on_or_after,
                "recently_completed_since": ask.recently_completed_since,
                "sort": sort,
                "limit": PAGE_ROWS,
                "after": ask.after,
            }))
        } else if !ask.list_id.is_empty() {
            Some(serde_json::json!({
                "workspaces": scope,
                "list": ask.list_id,
                "recently_completed_since": ask.recently_completed_since,
                "sort": sort,
                "limit": PAGE_ROWS,
                "after": ask.after,
            }))
        } else {
            None
        };
        if let Some(page) = page {
            let answer = self.ask_tasks(query(page)?)?;
            view.projected &= answer.projected;
            view.next_after = answer.next_after;
            view.rows = answer
                .rows
                .into_iter()
                .map(|row| item(row, windows))
                .collect();
        }
        Ok(view)
    }

    /// Complete or reopen one task, through the canonical commands
    /// (`koru_core::tasks::complete_task` / `reopen_task`) — the ones the
    /// desktop's check mark runs, so the cascade and the reopen chain are the
    /// domain's and not a phone's reading of them.
    ///
    /// The document is found by id alone and need not be one a person browses:
    /// a task added straight to a list lives in the workspace's tasks
    /// document, which no page list shows.
    pub(crate) fn set_task_completed(
        &self,
        document_id: &str,
        node_id: &str,
        completed: bool,
        on: &str,
    ) -> Result<(), String> {
        let document = koru_store_core::DocumentId::parse(document_id)
            .ok_or_else(|| "invalid_document_id".to_owned())?;
        let node = koru_core::NodeId::parse(node_id).ok_or_else(|| "invalid_task_id".to_owned())?;
        // Asked for only when it is written: a reopen records no day.
        let day = if completed {
            Some(
                koru_core::time::DateOnly::parse(on)
                    .ok_or_else(|| "invalid_task_day".to_owned())?,
            )
        } else {
            None
        };
        let at = koru_store_core::Timestamp::from_millis(crate::now_millis());
        self.with_store(move |store| {
            let workspace = store
                .locate(document)
                .map_err(|error| error.code().as_str().to_owned())?
                .ok_or_else(|| "document_not_found".to_owned())?;
            let fork = store
                .fork_document(workspace, document)
                .map_err(|error| error.code().as_str().to_owned())?;
            // The Store's own peer, as a body edit writes on: a fresh peer per
            // tick would be a version-vector entry every replica keeps forever.
            fork.set_peer_id(store.peer_id())
                .map_err(|_| "document_peer_failed".to_owned())?;
            let mut model = koru_core::WorkspaceDoc::adopt(fork)
                .map_err(|_| "invalid_document_snapshot".to_owned())?;
            let before = model.version();
            // The same two stamps the rename seam writes, after `before` so
            // they travel with this update: a task command mints `task:`
            // references from them.
            model
                .stamp_workspace_id(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()))
                .map_err(|_| "invalid_document_snapshot".to_owned())?;
            model
                .stamp_document_id(koru_core::DocumentId::from_uuid(document.as_uuid()))
                .map_err(|_| "invalid_document_snapshot".to_owned())?;
            let outcome = match day {
                Some(day) => koru_core::tasks::complete_task(
                    &mut model,
                    node,
                    koru_core::tasks::LifecycleReason::ExplicitComplete,
                    day,
                ),
                None => koru_core::tasks::reopen_task(
                    &mut model,
                    node,
                    koru_core::tasks::LifecycleReason::ExplicitReopen,
                ),
            };
            // One code for every refusal: the row is gone, or is no longer a
            // task. Either way the list the phone drew is stale.
            outcome.map_err(|_| "task_not_found".to_owned())?;
            let update = model
                .export_updates_since(&before)
                .map_err(|_| "document_export_failed".to_owned())?;
            store
                .apply_update(
                    workspace,
                    document,
                    update,
                    at,
                    koru_store_core::ports::UpdateOrigin::Store,
                )
                .map_err(|error| error.code().as_str().to_owned())?;
            store
                .flush(workspace, document, at)
                .map_err(|error| error.code().as_str().to_owned())
        })?;
        self.network.notify_local_change();
        self.wake_cloud();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
