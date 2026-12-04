// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.services

import app.koru.contract.api.v1.TaskWindows as WireTaskWindows
import app.koru.contract.api.v1.TasksView as WireTasksView
import app.koru.mobile.domain.*

/** The days as the host forwards them: strict `YYYY-MM-DD`, which is what
 *  `LocalDate.toString` writes for every year a task can be due in. */
internal fun TaskDays.toWire(): WireTaskWindows = WireTaskWindows.newBuilder()
    .setToday(today.toString())
    .setHorizon(horizon.toString())
    .setUpcomingHorizon(upcomingHorizon.toString())
    .setTodayEndsMillis(todayEndsMillis)
    .setHorizonEndsMillis(horizonEndsMillis)
    .setUpcomingEndsMillis(upcomingEndsMillis)
    .setNowMillis(nowMillis)
    .setCompletedOnOrAfter(completedOnOrAfter.toString())
    .build()

/** The generated task DTOs become domain values here and nowhere else. A
 *  queue token this build does not know is dropped rather than guessed at. */
internal fun WireTasksView.toBoard(): TaskBoard {
    if (hasErrorCode()) error(errorCode)
    return TaskBoard(
        buckets = bucketsList.mapNotNull { row ->
            TaskBucket.of(row.bucket)?.let { TaskBucketCount(it, row.count, row.overdue) }
        },
        lists = listsList.map { row ->
            TaskListRow(
                id = row.id,
                name = row.name,
                parentId = row.parentId.takeIf { row.hasParentId() },
                depth = row.depth,
                count = row.count,
                overdue = row.overdue,
                color = row.color.takeIf { row.hasColor() },
            )
        },
        rows = rowsList.map { row ->
            TaskRow(
                task = row.task,
                documentId = DocumentId(row.documentId),
                nodeId = row.nodeId,
                title = row.title,
                breadcrumb = row.breadcrumb,
                completed = row.completed,
                documentTrashed = row.documentTrashed,
                due = TaskDue.parse(
                    row.dueKind.takeIf { row.hasDueKind() },
                    row.dueValue.takeIf { row.hasDueValue() },
                    row.dueZone.takeIf { row.hasDueZone() },
                ),
                priority = row.priority.takeIf { row.hasPriority() },
                listId = row.listId.takeIf { row.hasListId() },
                overdue = row.overdue,
            )
        },
        projected = projected,
        nextAfter = nextAfter.takeIf { hasNextAfter() },
    )
}

/** The embedded Store's tasks query, as [TaskService]. */
class NativeTaskService(private val native: NativeDeviceLinkService) : TaskService {
    override suspend fun board(workspaceId: WorkspaceId, days: TaskDays, page: TaskPage?, after: String?, view: TaskViewOptions): TaskBoard =
        try {
            native.tasks(workspaceId, days, page, after, view)
        } catch (error: IllegalStateException) {
            val code = error.message ?: "unknown"
            throw AppFailure(
                if (code == "native_library_missing") AppErrorCode.Unavailable else AppErrorCode.Unknown,
                "tasks for ${workspaceId.value} could not be read ($code)",
            )
        }

    override suspend fun setCompleted(documentId: DocumentId, nodeId: String, completed: Boolean, on: java.time.LocalDate) =
        try {
            native.mutateTask(documentId, nodeId, completed, on)
        } catch (error: IllegalStateException) {
            val code = error.message ?: "unknown"
            throw AppFailure(
                when (code) {
                    "native_library_missing" -> AppErrorCode.Unavailable
                    "task_not_found", "document_not_found" -> AppErrorCode.NotFound
                    else -> AppErrorCode.Unknown
                },
                "task in ${documentId.value} could not be changed ($code)",
            )
        }
}
