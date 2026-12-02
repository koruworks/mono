// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.domain

import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeParseException

/** The five queues every task is in exactly one of, in agenda order. */
enum class TaskBucket(val token: String) {
    Today("today"), Next("next"), Upcoming("upcoming"), Later("later"), Completed("completed");

    companion object {
        fun of(token: String): TaskBucket? = entries.firstOrNull { it.token == token }
    }
}

/** Which rows a Tasks page shows: one queue, or one list. */
sealed interface TaskPage {
    data class Queue(val bucket: TaskBucket) : TaskPage
    data class InList(val listId: String) : TaskPage

    /** A form that survives a configuration change. */
    val saved: String
        get() = when (this) {
            is Queue -> "queue:${bucket.token}"
            is InList -> "list:$listId"
        }

    companion object {
        fun restore(saved: String?): TaskPage? = when {
            saved == null -> null
            saved.startsWith("queue:") -> TaskBucket.of(saved.removePrefix("queue:"))?.let(::Queue)
            saved.startsWith("list:") -> saved.removePrefix("list:").takeIf { it.isNotEmpty() }?.let(::InList)
            else -> null
        }
    }
}

/**
 * The reader's days, resolved here because the phone is what knows the zone:
 * the Store carries no timezone database and never guesses a date.
 *
 * *Next* ends seven days out and *Upcoming* thirty, the same rule the desktop
 * states; the Completed queue lists the last thirty days.
 */
data class TaskDays(
    val today: LocalDate,
    val horizon: LocalDate,
    val upcomingHorizon: LocalDate,
    val todayEndsMillis: Long,
    val horizonEndsMillis: Long,
    val upcomingEndsMillis: Long,
    val nowMillis: Long,
    val completedOnOrAfter: LocalDate,
    /** The first day *show recently completed* reaches back to: yesterday. */
    val recentlyCompletedSince: LocalDate,
) {
    companion object {
        const val NEXT_DAYS = 7L
        const val UPCOMING_DAYS = 30L
        const val COMPLETED_WINDOW_DAYS = 30L
        /** The desktop's rule (`RECENTLY_COMPLETED_DAYS`), stated again. */
        const val RECENTLY_COMPLETED_DAYS = 1L

        fun at(now: Instant, zone: ZoneId): TaskDays {
            val today = now.atZone(zone).toLocalDate()
            val horizon = today.plusDays(NEXT_DAYS)
            val upcoming = today.plusDays(UPCOMING_DAYS)
            // A day ends where the next one starts. `atStartOfDay` answers the
            // first instant that exists, so a midnight a zone skips is still
            // an edge and never an exception.
            fun ends(day: LocalDate) = day.plusDays(1).atStartOfDay(zone).toInstant().toEpochMilli()
            return TaskDays(
                today = today,
                horizon = horizon,
                upcomingHorizon = upcoming,
                todayEndsMillis = ends(today),
                horizonEndsMillis = ends(horizon),
                upcomingEndsMillis = ends(upcoming),
                nowMillis = now.toEpochMilli(),
                completedOnOrAfter = today.minusDays(COMPLETED_WINDOW_DAYS),
                recentlyCompletedSince = today.minusDays(RECENTLY_COMPLETED_DAYS),
            )
        }
    }
}

/** When a task is due, in one of Koru's three temporal types. */
sealed interface TaskDue {
    /** A calendar day, the same day in every zone. */
    data class Day(val date: LocalDate) : TaskDue
    /** A wall clock with no zone: 9:00 wherever the reader is. */
    data class Floating(val at: LocalDateTime) : TaskDue
    /** One moment, and the zone it was meant in when one was recorded. */
    data class Moment(val epochMillis: Long, val zone: String?) : TaskDue

    companion object {
        /** Null for a kind or a value this build cannot read: a due nobody
         *  can parse is shown as no due, never as a wrong date. */
        fun parse(kind: String?, value: String?, zone: String?): TaskDue? {
            if (kind == null || value == null) return null
            return try {
                when (kind) {
                    "date" -> Day(LocalDate.parse(value))
                    "datetime_floating" -> Floating(LocalDateTime.parse(value))
                    "datetime_zoned" -> value.toLongOrNull()?.let { Moment(it, zone) }
                    else -> null
                }
            } catch (_: DateTimeParseException) {
                null
            }
        }
    }
}

/** What orders a page of tasks, by the Store's own tokens. */
enum class TaskSort(val token: String) {
    Due("due"), Priority("priority"), Modified("modified"), Manual("manual");

    companion object {
        fun of(token: String?): TaskSort = entries.firstOrNull { it.token == token } ?: Due
    }
}

/**
 * How a page of tasks is shown: its order, and whether what was ticked since
 * yesterday stays where it was, struck through, instead of leaving the page.
 * It shapes the rows only; a queue's count is still its open work.
 */
data class TaskViewOptions(val sort: TaskSort = TaskSort.Due, val recentlyCompleted: Boolean = false) {
    /** `due|0`: the form kept across a rotation. */
    val saved: String get() = "${sort.token}|${if (recentlyCompleted) 1 else 0}"

    companion object {
        fun restore(saved: String?): TaskViewOptions {
            val parts = saved?.split('|') ?: return TaskViewOptions()
            return TaskViewOptions(TaskSort.of(parts.getOrNull(0)), parts.getOrNull(1) == "1")
        }
    }
}

/**
 * The board with one row drawn ticked or unticked, ahead of the Store's own
 * answer. A row that is done is never late.
 */
fun TaskBoard.withCompleted(task: String, completed: Boolean): TaskBoard =
    copy(rows = rows.map { if (it.task == task) it.copy(completed = completed, overdue = it.overdue && !completed) else it })

data class TaskBucketCount(val bucket: TaskBucket, val count: Int, val overdue: Int)

data class TaskListRow(
    val id: String,
    val name: String,
    val parentId: String?,
    val depth: Int,
    val count: Int,
    val overdue: Int,
    val color: String?,
)

data class TaskRow(
    /** `task:<workspace>:<document>:<node>`: the row's identity and cursor. */
    val task: String,
    val documentId: DocumentId,
    val nodeId: String,
    val title: String,
    val breadcrumb: String,
    val completed: Boolean,
    val documentTrashed: Boolean,
    val due: TaskDue?,
    val priority: String?,
    val listId: String?,
    val overdue: Boolean,
)

/**
 * One answer about a workspace's tasks. [buckets] and [lists] are filled on a
 * first page and empty on a later one; [rows] is empty when no page was named.
 */
data class TaskBoard(
    val buckets: List<TaskBucketCount> = emptyList(),
    val lists: List<TaskListRow> = emptyList(),
    val rows: List<TaskRow> = emptyList(),
    /** False while the Store's read model has not reached this workspace. */
    val projected: Boolean = true,
    val nextAfter: String? = null,
) {
    fun count(bucket: TaskBucket): TaskBucketCount =
        buckets.firstOrNull { it.bucket == bucket } ?: TaskBucketCount(bucket, 0, 0)

    /** This board with a later page's rows added after its own. */
    fun plus(later: TaskBoard): TaskBoard = copy(
        rows = rows + later.rows.filter { row -> rows.none { it.task == row.task } },
        projected = projected && later.projected,
        nextAfter = later.nextAfter,
    )
}
