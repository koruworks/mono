// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.services

import android.content.Context
import app.koru.mobile.domain.ProfileId
import app.koru.mobile.domain.WorkspaceId

/**
 * The profile and workspace the app's tabs are showing. The workspace is null
 * while its profile has none this device can open yet.
 */
data class HomePlace(val profileId: ProfileId, val workspaceId: WorkspaceId?)

/**
 * **Where the app opens**, remembered on this device only.
 *
 * The tabs show one workspace at a time, so a launch has to land somewhere
 * without a person choosing again. This holds the last choice, and the last
 * workspace of each profile so switching profile returns to where that profile
 * was left. It also holds the one bit that says the first-launch choice has
 * been made.
 *
 * It names ids and nothing else. What those ids mean is read from the Store
 * every time: an id that no longer names anything is simply not found there,
 * and the screen chooses again.
 */
interface HomePlaceStore {
    /** True once somebody has been through the first-launch choice, or the
     *  app found content already on this device. */
    val onboarded: Boolean
    fun markOnboarded()
    fun load(): HomePlace?
    fun save(place: HomePlace)
    /** The workspace [profile] was last left on. */
    fun workspaceFor(profile: ProfileId): WorkspaceId?
}

/** SharedPreferences, the way the `appearance` and `sharing` stores hold theirs. */
class AndroidHomePlaceStore(context: Context) : HomePlaceStore {
    private val store = context.getSharedPreferences(StoreName, Context.MODE_PRIVATE)

    override val onboarded: Boolean get() = store.getBoolean(Onboarded, false)

    override fun markOnboarded() {
        if (!onboarded) store.edit().putBoolean(Onboarded, true).apply()
    }

    override fun load(): HomePlace? {
        val profile = store.getString(Profile, null)?.takeIf { it.isNotBlank() } ?: return null
        return HomePlace(ProfileId(profile), workspaceFor(ProfileId(profile)))
    }

    override fun save(place: HomePlace) {
        val edit = store.edit().putString(Profile, place.profileId.value)
        // A profile with no workspace chosen keeps the one it had: the absence
        // is usually "not arrived yet", not "forget where I was".
        place.workspaceId?.let { edit.putString(WorkspacePrefix + place.profileId.value, it.value) }
        edit.apply()
    }

    override fun workspaceFor(profile: ProfileId): WorkspaceId? =
        store.getString(WorkspacePrefix + profile.value, null)?.takeIf { it.isNotBlank() }?.let(::WorkspaceId)

    private companion object {
        const val StoreName = "home"
        const val Onboarded = "onboarded"
        const val Profile = "profile"
        const val WorkspacePrefix = "workspace:"
    }
}
