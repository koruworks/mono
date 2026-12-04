// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import app.koru.mobile.domain.DocumentId
import app.koru.mobile.domain.TaskBoard
import app.koru.mobile.domain.TaskBucket
import app.koru.mobile.domain.TaskBucketCount
import app.koru.mobile.domain.TaskDays
import app.koru.mobile.domain.TaskDue
import app.koru.mobile.domain.TaskPage
import app.koru.mobile.domain.TaskRow
import app.koru.mobile.domain.TaskSort
import app.koru.mobile.domain.TaskViewOptions
import app.koru.mobile.domain.withCompleted
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.ZonedDateTime

class TasksPresentationTest {
    private fun row(task: String) = TaskRow(
        task = task, documentId = DocumentId("d"), nodeId = "n", title = task, breadcrumb = "",
        completed = false, documentTrashed = false, due = null, priority = null, listId = null, overdue = false,
    )

    @Test
    fun the_days_are_the_readers_own_and_each_ends_where_the_next_starts() {
        val zone = ZoneId.of("America/New_York")
        // 23:30 on the 30th in New York is already the 1st in UTC.
        val now = ZonedDateTime.of(2026, 11, 30, 23, 30, 0, 0, zone).toInstant()

        val days = TaskDays.at(now, zone)

        assertEquals(LocalDate.of(2026, 11, 30), days.today)
        assertEquals(LocalDate.of(2026, 12, 7), days.horizon)
        assertEquals(LocalDate.of(2026, 12, 30), days.upcomingHorizon)
        assertEquals(LocalDate.of(2026, 10, 31), days.completedOnOrAfter)
        assertEquals(ZonedDateTime.of(2026, 12, 1, 0, 0, 0, 0, zone).toInstant().toEpochMilli(), days.todayEndsMillis)
        assertEquals(ZonedDateTime.of(2026, 12, 8, 0, 0, 0, 0, zone).toInstant().toEpochMilli(), days.horizonEndsMillis)
        assertEquals(ZonedDateTime.of(2026, 12, 31, 0, 0, 0, 0, zone).toInstant().toEpochMilli(), days.upcomingEndsMillis)
        assertEquals(now.toEpochMilli(), days.nowMillis)
        // What the host receives: strict YYYY-MM-DD.
        assertEquals("2026-11-30", days.today.toString())
    }

    @Test
    fun a_day_that_loses_an_hour_still_ends_at_the_next_midnight() {
        val zone = ZoneId.of("America/New_York")
        // Clocks go forward on 2026-03-08: the day is 23 hours long.
        val days = TaskDays.at(ZonedDateTime.of(2026, 3, 8, 12, 0, 0, 0, zone).toInstant(), zone)

        val starts = ZonedDateTime.of(2026, 3, 8, 0, 0, 0, 0, zone).toInstant().toEpochMilli()
        assertEquals(23 * 60 * 60 * 1000L, days.todayEndsMillis - starts)
    }

    @Test
    fun an_open_page_survives_being_saved_and_nonsense_restores_to_the_counts() {
        for (page in listOf(TaskPage.Queue(TaskBucket.Upcoming), TaskPage.InList("7e2e0f0e-5a51-4b5e-9d0a-0d6a8f0c2a11"))) {
            assertEquals(page, TaskPage.restore(page.saved))
        }
        for (nonsense in listOf(null, "", "queue:someday", "list:", "today")) {
            assertNull(nonsense, TaskPage.restore(nonsense))
        }
    }

    @Test
    fun a_due_is_read_in_its_own_kind_and_an_unreadable_one_is_no_due() {
        assertEquals(TaskDue.Day(LocalDate.of(2026, 12, 4)), TaskDue.parse("date", "2026-12-04", null))
        assertEquals(
            TaskDue.Floating(LocalDateTime.of(2026, 12, 4, 9, 0, 0)),
            TaskDue.parse("datetime_floating", "2026-12-04T09:00:00", null),
        )
        assertEquals(
            TaskDue.Moment(1_796_050_000_000, "Europe/Zurich"),
            TaskDue.parse("datetime_zoned", "1796050000000", "Europe/Zurich"),
        )
        assertNull(TaskDue.parse(null, null, null))
        assertNull(TaskDue.parse("date", "next week", null))
        assertNull(TaskDue.parse("datetime_zoned", "soon", null))
        assertNull(TaskDue.parse("a_kind_from_the_future", "2026-12-04", null))
    }

    @Test
    fun a_calendar_day_is_worded_from_its_noon_and_only_a_clock_time_is_timed() {
        val zone = ZoneId.of("Pacific/Kiritimati") // UTC+14: the far edge of the date line.
        val (day, dayTimed) = taskDueInstant(TaskDue.Day(LocalDate.of(2026, 12, 4)), zone)
        assertEquals(LocalDate.of(2026, 12, 4), Instant.ofEpochMilli(day).atZone(zone).toLocalDate())
        assertEquals(false, dayTimed)

        val (clock, clockTimed) = taskDueInstant(TaskDue.Floating(LocalDateTime.of(2026, 12, 4, 9, 0)), zone)
        assertEquals(9, Instant.ofEpochMilli(clock).atZone(zone).hour)
        assertEquals(true, clockTimed)

        assertEquals(1_796_050_000_000 to true, taskDueInstant(TaskDue.Moment(1_796_050_000_000, null), zone))
    }

    @Test
    fun a_tasks_place_leaves_out_the_workspace_it_is_shown_under() {
        assertEquals("Launch plan / Week 1", taskPlace("Demo / Launch plan / Week 1"))
        assertEquals("Launch plan", taskPlace("Demo / Launch plan"))
        assertEquals("Demo", taskPlace("Demo"))
        assertEquals("", taskPlace(""))
    }

    @Test
    fun a_later_page_adds_its_rows_once_and_moves_the_cursor() {
        val first = TaskBoard(
            buckets = listOf(TaskBucketCount(TaskBucket.Later, 3, 0)),
            rows = listOf(row("a"), row("b")),
            nextAfter = "b",
        )
        val later = TaskBoard(rows = listOf(row("b"), row("c")), nextAfter = null)

        val joined = first.plus(later)

        assertEquals(listOf("a", "b", "c"), joined.rows.map { it.task })
        assertNull(joined.nextAfter)
        // The counts are the first page's: a later page carries rows only.
        assertEquals(3, joined.count(TaskBucket.Later).count)
        assertEquals(0, joined.count(TaskBucket.Today).count)
    }

    @Test
    fun view_options_survive_being_saved_and_nonsense_restores_to_the_defaults() {
        val chosen = TaskViewOptions(TaskSort.Manual, recentlyCompleted = true)

        assertEquals(chosen, TaskViewOptions.restore(chosen.saved))
        assertEquals(TaskViewOptions(), TaskViewOptions.restore(TaskViewOptions().saved))
        assertEquals(TaskViewOptions(), TaskViewOptions.restore(null))
        assertEquals(TaskViewOptions(), TaskViewOptions.restore("alphabetical|yes"))
        // The tokens are the Store's, and *recently* reaches back one day.
        assertEquals(listOf("due", "priority", "modified", "manual"), TaskSort.entries.map { it.token })
        val days = TaskDays.at(ZonedDateTime.of(2026, 11, 30, 9, 0, 0, 0, ZoneId.of("UTC")).toInstant(), ZoneId.of("UTC"))
        assertEquals("2026-11-29", days.recentlyCompletedSince.toString())
    }

    @Test
    fun a_tick_is_drawn_on_its_own_row_and_a_done_row_is_never_late() {
        val board = TaskBoard(rows = listOf(row("a").copy(overdue = true), row("b").copy(overdue = true)))

        val ticked = board.withCompleted("a", true)

        assertEquals(listOf(true, false), ticked.rows.map { it.completed })
        assertEquals(listOf(false, true), ticked.rows.map { it.overdue })
        // Unticking does not invent lateness: the Store's next answer says.
        assertEquals(listOf(false, false), ticked.withCompleted("a", false).rows.map { it.completed })
        assertEquals(board, board.withCompleted("missing", true))
    }
}
