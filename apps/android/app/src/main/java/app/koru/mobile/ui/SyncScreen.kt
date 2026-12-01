// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.koru.mobile.AppViewModel
import app.koru.mobile.R
import app.koru.mobile.domain.DocumentId
import app.koru.mobile.domain.ProfileId
import app.koru.mobile.domain.boundAccountId
import app.koru.mobile.services.AccountIntent
import app.koru.mobile.services.CloudSyncDetail
import app.koru.mobile.services.DeviceLinkState
import app.koru.mobile.ui.theme.KoruTokens

/**
 * **Sync & devices**: the one page that says how this phone's content gets
 * anywhere else, and lets a person change it.
 *
 * It answers three questions in the order somebody asks them. Is Koru Cloud
 * on, and as whom? Which of the profiles here does it carry? Which devices
 * does this phone sync with directly? Everything else an account can do —
 * switching accounts, choosing Profiles, storage — stays on the Account page
 * one tap behind the first card.
 */
@Composable
internal fun SyncScreen(
    model: AppViewModel,
    locale: String,
    onBack: () -> Unit,
    onAccount: () -> Unit,
    onSignIn: () -> Unit,
    onLinkDevice: () -> Unit,
    onCloudProgress: (ProfileId) -> Unit,
    onOpenDocument: (DocumentId) -> Unit,
) {
    val account by model.account.collectAsState()
    val cloudSync by model.cloudSync.collectAsState()
    val contentSync by model.contentSyncStatus.collectAsState()
    val visible by model.visibleProfiles.collectAsState()
    val linkState by model.deviceLink.collectAsState()
    val devices by model.linkedDevices.collectAsState()
    val thisDevice by model.thisDevice.collectAsState()
    val relinkAvailable by model.relinkAvailable.collectAsState()
    val relayEnabled by model.relayEnabled.collectAsState()
    val relayStatus by model.relayStatus.collectAsState()
    var confirmingSignOut by remember { mutableStateOf(false) }
    val colors = KoruTokens.colors
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f

    Scaffold(
        topBar = { KoruTopBar(stringResource(R.string.sync_title), onBack, containerColor = colors.groupedBackground) },
        containerColor = colors.groupedBackground,
    ) { padding ->
        Column(
            Modifier
                .padding(padding)
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(22.dp),
        ) {
            // None of linking, relinking or the device list can do its job
            // while the identity is unusable, so it leads the page.
            if (linkState is DeviceLinkState.IdentityMismatch) {
                KoruCard { IdentityMismatchBanner(model::resetDeviceIdentity) }
            }

            KoruCard {
                Column(Modifier.padding(16.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        StatusDot(if (contentSync.cloudActive) colors.success else muted)
                        Text(stringResource(R.string.sync_cloud), Modifier.weight(1f), style = KoruTokens.type.barTitle)
                        if (account.signedIn) {
                            Pill(stringResource(R.string.sync_on), colors.successContainer, colors.success)
                        } else {
                            Pill(stringResource(R.string.sync_off), MaterialTheme.colorScheme.secondaryContainer, muted)
                        }
                    }
                    Text(
                        when {
                            account.signedIn -> account.displayName?.takeIf { it.isNotBlank() }
                                ?: stringResource(R.string.account_unnamed)
                            !account.capable -> stringResource(R.string.account_unavailable)
                            else -> stringResource(R.string.sync_signed_out)
                        },
                        Modifier.padding(start = 18.dp, top = 6.dp),
                        style = KoruTokens.type.bodySmall,
                        color = colors.textSecondary,
                    )
                    // A build with no Cloud attached is a fact a person cannot
                    // discover anywhere else, so it is said under the name.
                    if (account.signedIn && !cloudSync.attached) {
                        Text(
                            stringResource(R.string.account_cloud_sync_unattached),
                            Modifier.padding(start = 18.dp, top = 2.dp),
                            style = KoruTokens.type.caption,
                            color = muted,
                        )
                    }
                }
                Hairline()
                if (account.signedIn || !account.canSignIn) {
                    LinkRow(
                        stringResource(R.string.account_title),
                        onClick = onAccount,
                        color = MaterialTheme.colorScheme.onSurface,
                        trailing = { Chevron() },
                    )
                } else {
                    LinkRow(stringResource(R.string.sync_sign_in), onClick = onSignIn)
                }
            }

            Column {
                SectionLabel(stringResource(R.string.sync_profiles), Modifier.padding(start = 4.dp, bottom = 8.dp))
                KoruCard {
                    if (visible.rows.isEmpty()) {
                        Text(
                            stringResource(R.string.empty_state),
                            Modifier.padding(16.dp),
                            style = KoruTokens.type.body,
                            color = muted,
                        )
                    }
                    visible.rows.forEachIndexed { index, profile ->
                        val row = cloudSync.row(profile.id, profile.boundAccountId(), account.activeAccountId)
                        val tile = profileTileColors(profile.color, profile.id.value, dark, MaterialTheme.colorScheme.onSurface)
                        if (index > 0) Hairline()
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .heightIn(min = 56.dp)
                                // How far this Profile's Cloud sync has got —
                                // and, for one with none, the page that says so.
                                .clickable(role = Role.Button) { onCloudProgress(profile.id) }
                                .padding(horizontal = 16.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            EntityTile(
                                label = profile.displayName,
                                emoji = profile.icon ?: profile.leadingEmoji,
                                containerColor = tile.background,
                                contentColor = tile.foreground,
                            )
                            Column(Modifier.weight(1f)) {
                                Text(profile.displayLabel, style = KoruTokens.type.rowStrong, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Text(
                                    row?.detail?.let { cloudSyncDetailText(it) } ?: stringResource(R.string.sync_glance_local),
                                    style = KoruTokens.type.caption,
                                    color = if (row?.detail is CloudSyncDetail.Failed) MaterialTheme.colorScheme.error else muted,
                                )
                            }
                            // Cloud sync is an account feature: with no
                            // signed-in account, or for a Profile that account
                            // does not own, there is no switch to show.
                            if (row != null) {
                                Switch(
                                    checked = row.on,
                                    onCheckedChange = { enabled -> model.setProfileCloudSync(profile.id, enabled, account.activeScope) },
                                    enabled = row.interactive,
                                )
                            }
                        }
                    }
                }
            }

            Column {
                SectionLabel(stringResource(R.string.linked_devices), Modifier.padding(start = 4.dp, bottom = 8.dp))
                KoruCard {
                    LinkedDevicesContent(
                        thisDevice = thisDevice,
                        devices = devices,
                        renameThisDevice = model::renameThisDevice,
                        unlink = model::unlinkDevice,
                        loadHistory = model::deviceHistory,
                        onOpenDocument = onOpenDocument,
                    )
                    LinkRow(stringResource(R.string.sync_link_device), onClick = onLinkDevice, icon = Icons.Outlined.Add)
                }
                Text(
                    stringResource(R.string.sync_devices_note),
                    Modifier.padding(start = 4.dp, end = 4.dp, top = 8.dp),
                    style = KoruTokens.type.caption,
                    color = muted,
                )
            }

            KoruCard {
                RelayRows(
                    relayEnabled = relayEnabled,
                    relayStatus = relayStatus,
                    setRelayEnabled = model::setRelayEnabled,
                    account = account,
                    relinkAvailable = relinkAvailable,
                    relinkDevices = {
                        model.accountAction(
                            AccountIntent.RelinkDevices,
                            locale,
                            account.activeScope,
                            profiles = account.profiles.map { it.id },
                        )
                    },
                )
            }

            if (account.signedIn) {
                KoruCard {
                    Text(
                        stringResource(R.string.sync_sign_out),
                        Modifier
                            .fillMaxWidth()
                            .heightIn(min = TouchTarget)
                            .clickable(
                                enabled = account.pending == null && !account.switchPending,
                                role = Role.Button,
                            ) { confirmingSignOut = true }
                            .padding(horizontal = 16.dp, vertical = 14.dp),
                        style = KoruTokens.type.rowStrong,
                        color = MaterialTheme.colorScheme.error,
                        textAlign = TextAlign.Center,
                    )
                }
            }

            Text(
                buildVersionLabel(),
                Modifier.fillMaxWidth(),
                style = KoruTokens.type.caption,
                color = muted,
                textAlign = TextAlign.Center,
            )
        }
    }

    if (confirmingSignOut) {
        AlertDialog(
            onDismissRequest = { confirmingSignOut = false },
            title = { Text(stringResource(R.string.sync_sign_out)) },
            text = { Text(stringResource(R.string.account_logout_note)) },
            confirmButton = {
                TextButton(onClick = {
                    confirmingSignOut = false
                    model.accountAction(AccountIntent.Logout, locale, account.activeScope)
                }) { Text(stringResource(R.string.account_logout), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = {
                TextButton(onClick = { confirmingSignOut = false }) { Text(stringResource(R.string.cancel)) }
            },
        )
    }
}

@Composable
private fun Chevron() {
    Icon(
        Icons.AutoMirrored.Outlined.KeyboardArrowRight,
        contentDescription = null,
        tint = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.size(20.dp),
    )
}
