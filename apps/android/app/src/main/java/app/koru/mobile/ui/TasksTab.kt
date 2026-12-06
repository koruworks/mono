// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import android.text.format.DateUtils
import androidx.activity.compose.BackHandler
import androidx.annotation.StringRes
import androidx.compose.foundation.clickable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.List
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.DateRange
import androidx.compose.material.icons.outlined.Inbox
import androidx.compose.material.icons.outlined.MoreHoriz
import androidx.compose.material.icons.outlined.RadioButtonUnchecked
import androidx.compose.material.icons.outlined.SkipNext
import androidx.compose.material.icons.outlined.WbSunny
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.koru.mobile.R
import app.koru.mobile.domain.*
import app.koru.mobile.ui.theme.KoruTokens
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.time.ZoneId

/**
 * How long a re-read waits after the workspace's documents change. The Store
 * projects a document once it has been quiet for half a second, so asking
 * sooner is answered from the projection before the change.
 */
internal const val TASKS_SETTLE_MILLIS = 700L

/** How long to wait before asking again while the read model is catching up. */
internal const val TASKS_CATCH_UP_MILLIS = 1_500L

@StringRes
internal fun taskBucketLabel(bucket: TaskBucket): Int = when (bucket) {
    TaskBucket.Today -> R.string.tab_today
    TaskBucket.Next -> R.string.tasks_queue_next
    TaskBucket.Upcoming -> R.string.tasks_queue_upcoming
    TaskBucket.Later -> R.string.tasks_queue_later
    TaskBucket.Completed -> R.string.tasks_queue_completed
}

private fun taskBucketIcon(bucket: TaskBucket): ImageVector = when (bucket) {
    TaskBucket.Today -> Icons.Outlined.WbSunny
    TaskBucket.Next -> Icons.Outlined.SkipNext
    TaskBucket.Upcoming -> Icons.Outlined.DateRange
    TaskBucket.Later -> Icons.Outlined.Inbox
    TaskBucket.Completed -> Icons.Outlined.CheckCircle
}

/**
 * Where a task is, without the workspace it is already being shown under: a
 * breadcrumb is the workspace, then the page path, then the rows above the
 * task, joined by `" / "`.
 */
internal fun taskPlace(breadcrumb: String): String {
    val parts = breadcrumb.split(" / ")
    return if (parts.size > 1) parts.drop(1).joinToString(" / ") else breadcrumb
}

/**
 * A due as one instant to word, and whether it names a time of day. A
 * calendar day is read at its noon so no zone's offset can move it to the day
 * before or after.
 */
internal fun taskDueInstant(due: TaskDue, zone: ZoneId): Pair<Long, Boolean> = when (due) {
    is TaskDue.Day -> due.date.atTime(12, 0).atZone(zone).toInstant().toEpochMilli() to false
    is TaskDue.Floating -> due.at.atZone(zone).toInstant().toEpochMilli() to true
    is TaskDue.Moment -> due.epochMillis to true
}

/** *Today*, *Tomorrow*, *Dec 4*, with the time when the due names one. */
@Composable
internal fun taskDueLabel(due: TaskDue, nowMillis: Long): String {
    val context = LocalContext.current
    val (at, timed) = taskDueInstant(due, ZoneId.systemDefault())
    val day = DateUtils.getRelativeTimeSpanString(at, nowMillis, DateUtils.DAY_IN_MILLIS, DateUtils.FORMAT_ABBREV_ALL).toString()
    return if (timed) "$day ${DateUtils.formatDateTime(context, at, DateUtils.FORMAT_SHOW_TIME)}" else day
}

/**
 * The Tasks tab: the five queues and the workspace's lists with their counts,
 * and one queue's or one list's tasks behind each. A row's mark ticks the task
 * and the row opens the page it is written in, when it is written in one:
 * [canOpen] is false for a task that lives in no page a person can open.
 *
 * [saved] is which page is open ([TaskPage.saved]), held by the caller so
 * Today can open this tab on a queue. [refresh] is anything that changes when
 * the workspace's documents do. [view] is how a page's rows are ordered and
 * whether just-ticked ones stay; the mark beside a page's title changes it,
 * and [load] is expected to answer by it.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun TasksTab(
    workspaceId: WorkspaceId,
    saved: String?,
    onPage: (TaskPage?) -> Unit,
    refresh: Any?,
    view: TaskViewOptions,
    onView: (TaskViewOptions) -> Unit,
    load: suspend (TaskPage?, String?) -> TaskBoard?,
    canOpen: (DocumentId) -> Boolean,
    onOpen: (DocumentId) -> Unit,
    setCompleted: suspend (TaskRow, Boolean) -> Boolean,
) {
    val page = TaskPage.restore(saved)
    var board by remember(workspaceId, saved) { mutableStateOf<TaskBoard?>(null) }
    var failed by remember(workspaceId, saved) { mutableStateOf(false) }
    var attempt by remember { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()
    val nowMillis = remember(board) { System.currentTimeMillis() }
    var showView by remember { mutableStateOf(false) }
    var answeredView by remember { mutableStateOf(view) }

    LaunchedEffect(workspaceId, saved, refresh, attempt, view) {
        // A re-read caused by a change waits for the projector; a first read
        // has nothing to wait for, and neither does the same rows asked for
        // in another order.
        if (board != null && answeredView == view) delay(TASKS_SETTLE_MILLIS)
        answeredView = view
        while (true) {
            val answer = load(page, null)
            if (answer == null) {
                failed = board == null
                break
            }
            failed = false
            board = answer
            if (answer.projected) break
            delay(TASKS_CATCH_UP_MILLIS)
        }
    }
    BackHandler(enabled = page != null) { onPage(null) }

    if (showView) {
        ModalBottomSheet(onDismissRequest = { showView = false }) {
            WorkspaceFilterRow(
                label = stringResource(R.string.tasks_show_recently_completed),
                checked = view.recentlyCompleted,
                onCheckedChange = { onView(view.copy(recentlyCompleted = it)) },
            )
            HorizontalDivider(Modifier.padding(vertical = 8.dp))
            Text(
                stringResource(R.string.sort_by),
                modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp),
                style = MaterialTheme.typography.titleMedium,
            )
            TaskSort.entries.forEach { sort ->
                WorkspaceSortRow(
                    label = stringResource(
                        when (sort) {
                            TaskSort.Due -> R.string.tasks_sort_due
                            TaskSort.Priority -> R.string.tasks_sort_priority
                            TaskSort.Modified -> R.string.tasks_sort_modified
                            TaskSort.Manual -> R.string.tasks_sort_manual
                        },
                    ),
                    selected = view.sort == sort,
                    onSelect = { onView(view.copy(sort = sort)) },
                )
            }
            Spacer(Modifier.height(24.dp))
        }
    }

    val current = board
    Column(Modifier.fillMaxSize()) {
        if (page == null) {
            ScreenTitle(stringResource(R.string.tab_tasks), Modifier.padding(start = PageMargin, end = PageMargin, top = 12.dp))
        } else {
            Row(Modifier.fillMaxWidth().padding(start = 4.dp, end = PageMargin, top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                BackButton(onClick = { onPage(null) })
                Text(
                    when (page) {
                        is TaskPage.Queue -> stringResource(taskBucketLabel(page.bucket))
                        is TaskPage.InList -> current?.lists?.firstOrNull { it.id == page.listId }?.name.orEmpty()
                    },
                    modifier = Modifier.weight(1f).semantics { heading() },
                    style = KoruTokens.type.pageTitle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                IconButton(onClick = { showView = true }) {
                    Icon(
                        Icons.Outlined.MoreHoriz,
                        contentDescription = stringResource(R.string.tasks_view_options),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
        when {
            current == null && failed -> PlaceholderState(
                icon = Icons.Outlined.Inbox,
                title = stringResource(R.string.tasks_failed),
                body = "",
                modifier = Modifier.weight(1f),
                action = { TextButton(onClick = { attempt++ }) { Text(stringResource(R.string.retry)) } },
            )
            current == null -> Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                CircularProgressIndicator()
            }
            else -> LazyColumn(
                Modifier.weight(1f),
                contentPadding = PaddingValues(start = PageMargin, end = PageMargin, top = 8.dp, bottom = 24.dp),
            ) {
                if (!current.projected) item("catching-up") {
                    Text(
                        stringResource(R.string.tasks_catching_up),
                        Modifier.padding(vertical = 8.dp),
                        style = KoruTokens.type.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (page == null) {
                    taskOverview(current, onPage)
                } else {
                    taskRows(current.rows, nowMillis, canOpen, onOpen) { row, done ->
                        // Drawn at once, then read back: the answer after the
                        // write is what stays, whether or not it was accepted.
                        board = current.withCompleted(row.task, done)
                        scope.launch {
                            setCompleted(row, done)
                            attempt++
                        }
                    }
                    if (current.rows.isEmpty()) item("empty") {
                        Text(
                            stringResource(R.string.tasks_empty),
                            Modifier.padding(vertical = 16.dp),
                            style = KoruTokens.type.body,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    val next = current.nextAfter
                    if (next != null) item("more") {
                        TextButton(onClick = {
                            scope.launch { load(page, next)?.let { later -> board = current.plus(later) } }
                        }) { Text(stringResource(R.string.tasks_more)) }
                    }
                }
            }
        }
    }
}

/** The five queues, then the lists, each with how much open work is in it. */
private fun LazyListScope.taskOverview(board: TaskBoard, onPage: (TaskPage?) -> Unit) {
    items(TaskBucket.entries, key = { "queue:${it.token}" }) { bucket ->
        val count = board.count(bucket)
        TaskGroupRow(
            icon = taskBucketIcon(bucket),
            name = stringResource(taskBucketLabel(bucket)),
            count = count.count,
            overdue = count.overdue,
            indent = 0,
            onClick = { onPage(TaskPage.Queue(bucket)) },
        )
        Hairline()
    }
    item("lists") { SectionLabel(stringResource(R.string.tasks_lists), Modifier.padding(top = 28.dp, bottom = 4.dp)) }
    if (board.lists.isEmpty()) item("no-lists") {
        Text(
            stringResource(R.string.tasks_lists_empty),
            Modifier.padding(vertical = 12.dp),
            style = KoruTokens.type.body,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    items(board.lists, key = { "list:${it.id}" }) { list ->
        TaskGroupRow(
            icon = Icons.AutoMirrored.Outlined.List,
            name = list.name.ifBlank { stringResource(R.string.untitled) },
            count = list.count,
            overdue = list.overdue,
            indent = list.depth,
            onClick = { onPage(TaskPage.InList(list.id)) },
        )
        Hairline()
    }
}

/** One queue or one list: its mark, its name, and its open count. */
@Composable
private fun TaskGroupRow(icon: ImageVector, name: String, count: Int, overdue: Int, indent: Int, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = TouchTarget)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(start = (indent.coerceAtMost(4) * 20).dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
        Text(name, Modifier.weight(1f), style = KoruTokens.type.row, maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (overdue > 0) {
            Text(
                stringResource(R.string.tasks_overdue_count, overdue),
                style = KoruTokens.type.meta,
                color = MaterialTheme.colorScheme.error,
                maxLines = 1,
            )
        }
        Text(count.toString(), style = KoruTokens.type.meta, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
    }
}

/** Task rows, shared by a Tasks page and Today's own section. */
internal fun LazyListScope.taskRows(
    rows: List<TaskRow>,
    nowMillis: Long,
    canOpen: (DocumentId) -> Boolean,
    onOpen: (DocumentId) -> Unit,
    onToggle: (TaskRow, Boolean) -> Unit,
) {
    items(rows, key = { "task:${it.task}" }) { row ->
        TaskRowItem(row, nowMillis, canOpen(row.documentId), onOpen, onToggle)
        Hairline()
    }
}

/**
 * One task: whether it is done, what it says, and when and where. The mark is
 * a checkbox with a full touch target of its own, so ticking never opens the
 * page and opening never ticks. A task written in no page a person can open
 * ([opens] false) is a row that only ticks.
 */
@Composable
private fun TaskRowItem(
    row: TaskRow,
    nowMillis: Long,
    opens: Boolean,
    onOpen: (DocumentId) -> Unit,
    onToggle: (TaskRow, Boolean) -> Unit,
) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = TouchTarget)
            .then(if (opens) Modifier.clickable(role = Role.Button) { onOpen(row.documentId) } else Modifier),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier
                .size(width = 36.dp, height = TouchTarget)
                .toggleable(value = row.completed, role = Role.Checkbox) { onToggle(row, it) },
            contentAlignment = Alignment.CenterStart,
        ) {
            Icon(
                if (row.completed) Icons.Outlined.CheckCircle else Icons.Outlined.RadioButtonUnchecked,
                contentDescription = stringResource(if (row.completed) R.string.tasks_done else R.string.tasks_open),
                tint = if (row.completed) MaterialTheme.colorScheme.primary else muted,
                modifier = Modifier.size(22.dp),
            )
        }
        Column(Modifier.weight(1f).padding(vertical = 8.dp)) {
            Text(
                row.title.ifBlank { stringResource(R.string.untitled) },
                style = KoruTokens.type.row,
                color = if (row.completed) muted else MaterialTheme.colorScheme.onSurface,
                textDecoration = if (row.completed) TextDecoration.LineThrough else null,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            val due = row.due?.let { taskDueLabel(it, nowMillis) }
            val place = taskPlace(row.breadcrumb)
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (due != null) {
                    Text(due, style = KoruTokens.type.meta, color = if (row.overdue) MaterialTheme.colorScheme.error else muted, maxLines = 1)
                }
                if (row.documentTrashed) {
                    Text(stringResource(R.string.tasks_in_trash), style = KoruTokens.type.meta, color = muted, maxLines = 1)
                }
                Text(place, Modifier.weight(1f, fill = false), style = KoruTokens.type.meta, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}
