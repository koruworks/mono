// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import app.koru.mobile.domain.Profile
import app.koru.mobile.domain.ProfileId
import app.koru.mobile.services.AccountIntent
import app.koru.mobile.services.AccountPhase
import app.koru.mobile.services.AccountScreenState
import app.koru.mobile.services.AuthorizedProfile
import app.koru.mobile.services.ProfileEnrollment
import app.koru.mobile.services.ProfileEnrollmentProgress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** What *Ready* says about each profile, and when it offers to sync them all. */
class ReadyPresentationTest {
    private val first = ProfileId("10000000-0000-4000-8000-000000000001")
    private val second = ProfileId("20000000-0000-4000-8000-000000000002")
    private val third = ProfileId("30000000-0000-4000-8000-000000000003")

    private fun signedIn(
        profiles: List<AuthorizedProfile>,
        enrollments: List<ProfileEnrollmentProgress> = emptyList(),
        pending: AccountIntent? = null,
    ) = AccountScreenState(
        phase = AccountPhase.SignedIn, capable = true, displayName = "Fixture account",
        profilesLoaded = true, profiles = profiles, enrollments = enrollments, pending = pending,
    )

    @Test
    fun a_completed_enrollment_is_done_only_once_the_content_is_here() {
        // Enrollment receipt is trust, not proof content has arrived.
        val account = signedIn(
            profiles = listOf(
                AuthorizedProfile(first, "Koru", local = true, remote = true),
                AuthorizedProfile(second, "Personal", local = false, remote = true),
                AuthorizedProfile(third, "Unlok", local = false, remote = true),
            ),
            enrollments = listOf(
                ProfileEnrollmentProgress(first, ProfileEnrollment.Complete),
                ProfileEnrollmentProgress(second, ProfileEnrollment.Complete),
                ProfileEnrollmentProgress(third, ProfileEnrollment.Enrolling),
            ),
        )

        assertEquals(
            listOf(ReadyState.Done, ReadyState.Arriving, ReadyState.Syncing),
            readyRows(ReadyPath.Cloud, account, emptyList()).map { it.state },
        )
    }

    @Test
    fun the_store_holding_a_profile_counts_as_here_even_before_the_account_says_so() {
        val account = signedIn(
            profiles = listOf(AuthorizedProfile(first, "Koru", local = false, remote = true)),
            enrollments = listOf(ProfileEnrollmentProgress(first, ProfileEnrollment.Complete)),
        )
        val local = listOf(Profile(first, "Koru", "en"))

        assertEquals(ReadyState.Done, readyRows(ReadyPath.Cloud, account, local).single().state)
    }

    @Test
    fun without_an_enrollment_a_profile_is_simply_here_or_not() {
        val account = signedIn(
            profiles = listOf(
                AuthorizedProfile(first, "Koru", local = true, remote = true),
                AuthorizedProfile(second, "Personal", local = false, remote = true),
            ),
        )

        assertEquals(
            listOf(ReadyState.OnPhone, ReadyState.NotOnPhone),
            readyRows(ReadyPath.Cloud, account, emptyList()).map { it.state },
        )
    }

    @Test
    fun waiting_and_failed_are_said_as_they_are() {
        val account = signedIn(
            profiles = listOf(
                AuthorizedProfile(first, "Koru", local = false, remote = true),
                AuthorizedProfile(second, "Personal", local = false, remote = true),
            ),
            enrollments = listOf(
                ProfileEnrollmentProgress(first, ProfileEnrollment.Waiting),
                ProfileEnrollmentProgress(second, ProfileEnrollment.Failed, failure = "enrollment_rate_limited"),
            ),
        )

        assertEquals(
            listOf(ReadyState.Waiting, ReadyState.Failed),
            readyRows(ReadyPath.Cloud, account, emptyList()).map { it.state },
        )
    }

    @Test
    fun the_linked_path_lists_what_the_store_holds_and_ignores_the_account() {
        val account = signedIn(profiles = listOf(AuthorizedProfile(second, "Personal", local = false, remote = true)))
        val local = listOf(Profile(first, "Koru", "en", displayLabel = "Koru"))

        val rows = readyRows(ReadyPath.Linked, account, local)

        assertEquals(listOf(ReadyRow(first, "Koru", ReadyState.OnPhone)), rows)
    }

    @Test
    fun sync_all_is_offered_only_before_a_choice_and_while_something_is_missing() {
        val missing = listOf(
            AuthorizedProfile(first, "Koru", local = true, remote = true),
            AuthorizedProfile(second, "Personal", local = false, remote = true),
        )
        assertTrue(offersSyncAll(ReadyPath.Cloud, signedIn(missing)))

        // Nothing is missing.
        assertFalse(offersSyncAll(ReadyPath.Cloud, signedIn(missing.map { it.copy(local = true) })))
        // A choice was already made: the Account page is where it changes.
        assertFalse(
            offersSyncAll(
                ReadyPath.Cloud,
                signedIn(missing, enrollments = listOf(ProfileEnrollmentProgress(second, ProfileEnrollment.Waiting))),
            ),
        )
        // The account is busy with something else.
        assertFalse(offersSyncAll(ReadyPath.Cloud, signedIn(missing, pending = AccountIntent.RefreshProfiles)))
        // Linking a computer involves no account at all.
        assertFalse(offersSyncAll(ReadyPath.Linked, signedIn(missing)))
    }

    @Test
    fun an_unknown_route_argument_reads_as_the_path_that_needs_no_account() {
        assertEquals(ReadyPath.Cloud, ReadyPath.fromKey("cloud"))
        assertEquals(ReadyPath.Linked, ReadyPath.fromKey("linked"))
        assertEquals(ReadyPath.Linked, ReadyPath.fromKey(null))
        assertEquals(ReadyPath.Linked, ReadyPath.fromKey("fresh"))
    }
}
