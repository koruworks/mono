// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.services

import app.koru.mobile.domain.*
import kotlinx.coroutines.test.*
import org.junit.Assert.*
import org.junit.Test

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class WorkspaceOpenabilityTest {
    @Test fun absentAndFutureStatusNeverAuthorizeOpen() {
        for (raw in listOf(0, 2, 3, -1, 99)) {
            val workspace = Workspace(WorkspaceId.new(), ProfileId.new(), "Retained",
                openability = WorkspaceOpenability.fromWire(raw))
            assertFalse(workspace.openability.canOpen)
            assertTrue(runCatching { workspace.requireOpen() }.isFailure)
        }
        assertTrue(WorkspaceOpenability.fromWire(1).canOpen)
        assertFalse(Workspace(WorkspaceId.new(), ProfileId.new(), "Unknown").openability.canOpen)
    }

    @Test fun compatibilityRefusalRetainsDraftAndStopsAutomaticRetry() = runTest {
        val document = DocumentId.new()
        val key = BlockEditKey(document, BlockId.new())
        var calls = 0
        val edits = DocumentEdits(this) { _, _ -> calls++; error("workspace_update_needed") }
        edits.change(key, RichText("base"), "local draft")
        edits.flush(document)
        runCurrent()
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(1, calls)
        assertEquals("local draft", edits.drafts.value.getValue(key).text)
        assertEquals("workspace_update_needed", edits.drafts.value.getValue(key).error)
    }
}
