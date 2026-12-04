// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import app.koru.mobile.domain.DocumentId
import app.koru.mobile.domain.DocumentSummary
import app.koru.mobile.domain.ProfileId
import app.koru.mobile.domain.Workspace
import app.koru.mobile.domain.WorkspaceId
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Where the tabs open, and what they list. The rules are pure so the two
 * things that would be embarrassing on a phone — reopening somewhere else
 * every launch, and showing one workspace's rows on another's page — are
 * pinned without a device.
 */
class HomePlaceTest {
    private val first = ProfileId("10000000-0000-4000-8000-000000000001")
    private val second = ProfileId("20000000-0000-4000-8000-000000000002")
    private val home = WorkspaceId("30000000-0000-4000-8000-000000000003")

    private fun workspace(
        name: String,
        archived: Boolean = false,
        deletedAtMillis: Long? = null,
        modifiedAtMillis: Long = 0,
    ) = Workspace(WorkspaceId("ws-$name"), first, name, archived, deletedAtMillis, modifiedAtMillis)

    private fun page(title: String, updatedAtMillis: Long = 0, kind: String = "document") =
        DocumentSummary(DocumentId("doc-$title"), home, title, kind = kind, updatedAtMillis = updatedAtMillis)

    @Test
    fun an_empty_inventory_keeps_the_remembered_profile() {
        // The inventory starts empty and fills a moment later. Forgetting the
        // choice in that moment would reopen the app somewhere else each time.
        assertEquals(second, chooseHomeProfile(emptyList(), second))
        assertNull(chooseHomeProfile(emptyList(), null))
    }

    @Test
    fun a_profile_that_is_no_longer_shown_gives_way_to_the_first_that_is() {
        assertEquals(second, chooseHomeProfile(listOf(first, second), second))
        assertEquals(first, chooseHomeProfile(listOf(first), second))
        assertEquals(first, chooseHomeProfile(listOf(first, second), null))
    }

    @Test
    fun the_remembered_workspace_stands_while_it_can_be_opened() {
        val kept = workspace("kept", archived = true, modifiedAtMillis = 1)
        val newer = workspace("newer", modifiedAtMillis = 99)
        // Archived can still be opened, so it is not replaced by a newer one.
        assertEquals(kept.id, chooseHomeWorkspace(listOf(newer, kept), kept.id))
    }

    @Test
    fun a_deleted_or_missing_workspace_gives_way_to_the_most_recent_live_one() {
        val gone = workspace("gone", deletedAtMillis = 5, modifiedAtMillis = 100)
        val archived = workspace("archived", archived = true, modifiedAtMillis = 90)
        val older = workspace("older", modifiedAtMillis = 10)
        val newer = workspace("newer", modifiedAtMillis = 20)
        val rows = listOf(older, gone, archived, newer)

        assertEquals(newer.id, chooseHomeWorkspace(rows, gone.id))
        assertEquals(newer.id, chooseHomeWorkspace(rows, WorkspaceId("never-arrived")))
        assertEquals(newer.id, chooseHomeWorkspace(rows, null))
    }

    @Test
    fun rows_that_have_not_arrived_keep_the_remembered_workspace() {
        assertEquals(home, chooseHomeWorkspace(emptyList(), home))
        assertNull(chooseHomeWorkspace(emptyList(), null))
    }

    @Test
    fun a_profile_with_only_archived_and_deleted_workspaces_opens_none() {
        val rows = listOf(workspace("a", archived = true), workspace("b", deletedAtMillis = 1))
        assertNull(chooseHomeWorkspace(rows, null))
    }

    @Test
    fun recent_is_pages_with_a_recorded_time_newest_first() {
        val rows = listOf(
            page("old", updatedAtMillis = 10),
            page("never"),
            page("picture.png", updatedAtMillis = 999, kind = "file"),
            page("new", updatedAtMillis = 30),
            page("middle", updatedAtMillis = 20),
        )

        assertEquals(listOf("new", "middle", "old"), recentPages(rows).map { it.title })
        assertEquals(listOf("new", "middle"), recentPages(rows, limit = 2).map { it.title })
    }

    @Test
    fun the_docs_search_matches_titles_whatever_their_case() {
        val rows = listOf(page("Top Priorities"), page("Notes Mobile design"), page("priorities.pdf", kind = "file"))

        assertEquals(rows, matchingDocuments(rows, "  "))
        assertEquals(listOf("Top Priorities", "priorities.pdf"), matchingDocuments(rows, " PRIOR ").map { it.title })
        assertEquals(emptyList<DocumentSummary>(), matchingDocuments(rows, "absent"))
    }

    @Test
    fun a_file_tile_shows_a_short_extension_or_nothing() {
        assertEquals("PNG", fileExtensionLabel("youtubebanner.png"))
        assertEquals("PDF", fileExtensionLabel("[Untitled].pdf"))
        assertNull(fileExtensionLabel("No extension"))
        assertNull(fileExtensionLabel("archive.backup-2026"))
        assertNull(fileExtensionLabel("trailing."))
    }

    @Test
    fun a_change_under_a_minute_old_or_stamped_ahead_of_the_clock_is_just_now() {
        val now = 1_000_000_000L

        assertEquals(true, changedJustNow(now, now))
        assertEquals(true, changedJustNow(now - 59_999, now))
        // A row that arrived after the clock was read: never "in 0 minutes".
        assertEquals(true, changedJustNow(now + 4_000, now))
        assertEquals(false, changedJustNow(now - 60_000, now))
    }

    @Test
    fun the_sync_mark_names_cloud_first_then_linked_devices() {
        assertEquals(SyncGlance.Cloud, syncGlance(cloudActive = true, linkedDevices = 0))
        assertEquals(SyncGlance.Cloud, syncGlance(cloudActive = true, linkedDevices = 2))
        assertEquals(SyncGlance.Devices, syncGlance(cloudActive = false, linkedDevices = 1))
        assertEquals(SyncGlance.Local, syncGlance(cloudActive = false, linkedDevices = 0))
    }
}
