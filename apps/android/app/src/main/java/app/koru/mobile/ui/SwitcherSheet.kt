// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.BugReport
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.MoreHoriz
import androidx.compose.material.icons.outlined.RestoreFromTrash
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Sync
import androidx.compose.material.icons.outlined.Unarchive
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.koru.mobile.BuildConfig
import app.koru.mobile.R
import app.koru.mobile.domain.*
import app.koru.mobile.services.CloudSyncState
import app.koru.mobile.ui.theme.KoruRadius
import app.koru.mobile.ui.theme.KoruSpacing
import app.koru.mobile.ui.theme.KoruTokens

/**
 * The release version, quiet and out of the way — the one answer "which build
 * is on this phone?" should never need Developer → Diagnostics for. The branch
 * is what tells two installs apart when they share a version; it is empty only
 * when git was unavailable at build time, and then the label just ends.
 */
internal fun buildVersionLabel(): String {
    val branch = BuildConfig.GIT_BRANCH.takeIf { it.isNotBlank() }?.let { " - $it" }.orEmpty()
    return "v${BuildConfig.VERSION_NAME} #${BuildConfig.VERSION_CODE}$branch"
}

/** The ink that reads on an entity's own color: white on the light palette's
 *  deep tones, the ground on the dark palette's pale ones. */
@Composable
internal fun inkOnEntityColor(): Color =
    if (MaterialTheme.colorScheme.background.luminance() < 0.5f) MaterialTheme.colorScheme.background else Color.White

/**
 * **Where you are, and where else you could be**: every profile on this phone
 * across the top, the way to the Sync page and to Settings under them, and
 * the current profile's workspaces below.
 *
 * It replaces two whole screens, so it carries what they carried. A
 * long-press on a profile or a workspace opens the same actions the old lists
 * offered, and the workspace options — archived, deleted, the sort — are
 * behind the mark beside the heading.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SwitcherSheet(
    profiles: List<Profile>,
    hiddenProfiles: Int,
    activeProfile: ProfileId?,
    workspaces: List<Workspace>,
    activeWorkspace: WorkspaceId?,
    throttled: Boolean,
    cloudSync: CloudSyncState,
    activeAccountId: String?,
    glance: SyncGlance,
    linkedDevices: Int,
    onPickProfile: (ProfileId) -> Unit,
    onPickWorkspace: (WorkspaceId) -> Unit,
    onRenameProfile: (ProfileId, String) -> Unit,
    onSetCloudSync: (ProfileId, Boolean) -> Unit,
    onSyncStatus: (ProfileId) -> Unit,
    onRenameWorkspace: (WorkspaceId, String) -> Unit,
    onArchive: (WorkspaceId, Boolean) -> Unit,
    onDelete: (WorkspaceId) -> Unit,
    onRestore: (WorkspaceId) -> Unit,
    onSync: () -> Unit,
    onSettings: () -> Unit,
    onDismiss: () -> Unit,
) {
    var showArchived by remember { mutableStateOf(false) }
    var showDeleted by remember { mutableStateOf(false) }
    var showOptions by remember { mutableStateOf(false) }
    var sort by remember { mutableStateOf(WorkspaceSort.LastModified) }
    var actionProfile by remember { mutableStateOf<Profile?>(null) }
    var profileForRename by remember { mutableStateOf<Profile?>(null) }
    var actionWorkspace by remember { mutableStateOf<Workspace?>(null) }
    var debugWorkspace by remember { mutableStateOf<Workspace?>(null) }
    var workspaceForRename by remember { mutableStateOf<Workspace?>(null) }
    var workspaceForDelete by remember { mutableStateOf<Workspace?>(null) }
    val visible = sortWorkspaces(workspaces.filter { workspaceVisible(it, showArchived, showDeleted) }, sort)
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f
    val muted = MaterialTheme.colorScheme.onSurfaceVariant

    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = MaterialTheme.colorScheme.surface) {
        SectionLabel(stringResource(R.string.switcher_profile), Modifier.padding(start = PageMargin, end = PageMargin, top = 4.dp))
        LazyRow(
            Modifier.fillMaxWidth().padding(top = 10.dp),
            contentPadding = PaddingValues(horizontal = PageMargin),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(profiles, key = { it.id.value }) { profile ->
                val current = profile.id == activeProfile
                val colors = profileTileColors(profile.color, profile.id.value, dark, MaterialTheme.colorScheme.onSurface)
                Row(
                    Modifier
                        .heightIn(min = TouchTarget)
                        .widthIn(min = 96.dp, max = 220.dp)
                        .clip(RoundedCornerShape(KoruRadius.field))
                        .background(if (current) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface)
                        .border(
                            BorderStroke(1.5.dp, if (current) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outline),
                            RoundedCornerShape(KoruRadius.field),
                        )
                        .semantics { selected = current }
                        .combinedClickable(
                            role = Role.Button,
                            onClick = { onPickProfile(profile.id) },
                            onLongClick = { actionProfile = profile },
                        )
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    EntityTile(
                        label = profile.displayName,
                        emoji = profile.icon ?: profile.leadingEmoji,
                        size = 24.dp,
                        containerColor = colors.background,
                        contentColor = colors.foreground,
                    )
                    Text(profile.displayLabel, style = KoruTokens.type.chip, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
        if (hiddenProfiles > 0) {
            Text(
                stringResource(R.string.account_switcher_hidden, hiddenProfiles),
                Modifier.padding(start = PageMargin, end = PageMargin, top = 8.dp),
                style = KoruTokens.type.caption,
                color = muted,
            )
        }

        // Sync and Settings, directly under the profiles: the two places this
        // sheet leads to that are not a profile or a workspace. They were a
        // mark in the header and a row at the foot of the Sync page.
        Column(
            Modifier
                .padding(start = 16.dp, end = 16.dp, top = 12.dp)
                .fillMaxWidth()
                .clip(RoundedCornerShape(KoruRadius.field))
                .background(KoruTokens.colors.groupedBackground),
        ) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .clickable(role = Role.Button, onClick = onSync)
                    .padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
                    StatusDot(if (glance == SyncGlance.Local) muted else KoruTokens.colors.success)
                }
                Column(Modifier.weight(1f)) {
                    Text(stringResource(R.string.sync_title), style = KoruTokens.type.rowStrong)
                    Text(
                        syncGlanceText(glance) + " · " + stringResource(R.string.sync_glance_device_count, linkedDevices),
                        style = KoruTokens.type.caption,
                        color = muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Icon(Icons.AutoMirrored.Outlined.KeyboardArrowRight, contentDescription = null, tint = muted, modifier = Modifier.size(20.dp))
            }
            Hairline(Modifier.padding(start = 46.dp))
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .clickable(role = Role.Button, onClick = onSettings)
                    .padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Icon(Icons.Outlined.Settings, contentDescription = null, tint = muted, modifier = Modifier.size(20.dp))
                Text(stringResource(R.string.settings), Modifier.weight(1f), style = KoruTokens.type.rowStrong)
                Icon(Icons.AutoMirrored.Outlined.KeyboardArrowRight, contentDescription = null, tint = muted, modifier = Modifier.size(20.dp))
            }
        }

        Row(
            Modifier.fillMaxWidth().padding(start = PageMargin, end = 8.dp, top = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            SectionLabel(stringResource(R.string.switcher_workspaces, visible.size), Modifier.weight(1f))
            IconButton(onClick = { showOptions = true }) {
                Icon(Icons.Outlined.MoreHoriz, contentDescription = stringResource(R.string.workspace_options), tint = muted)
            }
        }
        if (workspaces.isEmpty()) {
            Text(
                stringResource(if (throttled) R.string.account_enrollment_throttled else R.string.workspaces_sync_empty),
                Modifier.padding(horizontal = PageMargin, vertical = 12.dp),
                style = KoruTokens.type.body,
                color = muted,
            )
        }
        LazyColumn(Modifier.weight(1f, fill = false), contentPadding = PaddingValues(horizontal = 12.dp)) {
            items(visible, key = { it.id.value }) { workspace ->
                val current = workspace.id == activeWorkspace
                val color = workspaceTileColor(workspace.color, dark)
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = TouchTarget)
                        .clip(RoundedCornerShape(KoruRadius.control))
                        .background(if (current) KoruTokens.colors.selectedRow else Color.Transparent)
                        .semantics { selected = current }
                        .combinedClickable(
                            role = Role.Button,
                            // A deleted workspace can be restored from its
                            // actions, not opened.
                            onClick = { if (workspace.deletedAtMillis == null) onPickWorkspace(workspace.id) else actionWorkspace = workspace },
                            onLongClick = { actionWorkspace = workspace },
                        )
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    EntityTile(
                        label = workspace.title,
                        emoji = workspace.icon ?: workspace.leadingEmoji,
                        size = 28.dp,
                        containerColor = color ?: KoruTokens.colors.fill,
                        contentColor = if (color != null) inkOnEntityColor() else MaterialTheme.colorScheme.onSurface,
                    )
                    Column(Modifier.weight(1f)) {
                        Text(workspace.displayTitle, style = KoruTokens.type.rowStrong, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        val lifecycle = when {
                            workspace.deletedAtMillis != null -> stringResource(R.string.deleted)
                            workspace.archived -> stringResource(R.string.archived)
                            // A shared workspace this build cannot open says so
                            // here; picking it answers with the same reason.
                            workspace.openability == WorkspaceOpenability.SharedUnsupported -> stringResource(R.string.workspace_update_needed)
                            !workspace.openability.canOpen -> stringResource(R.string.error_unavailable)
                            else -> null
                        }
                        if (lifecycle != null) Text(lifecycle, style = KoruTokens.type.caption, color = muted)
                    }
                    if (current) Icon(
                        Icons.Outlined.Check,
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
        }

        Text(
            buildVersionLabel(),
            Modifier.fillMaxWidth().padding(horizontal = PageMargin, vertical = 10.dp),
            style = KoruTokens.type.caption,
            color = muted,
        )
    }

    if (showOptions) {
        ModalBottomSheet(onDismissRequest = { showOptions = false }) {
            Text(
                stringResource(R.string.workspace_options),
                modifier = Modifier.padding(horizontal = KoruSpacing.lg, vertical = KoruSpacing.sm),
                style = MaterialTheme.typography.titleLarge,
            )
            WorkspaceFilterRow(
                label = stringResource(R.string.show_archived),
                checked = showArchived,
                onCheckedChange = { showArchived = it },
            )
            WorkspaceFilterRow(
                label = stringResource(R.string.show_deleted),
                checked = showDeleted,
                onCheckedChange = { showDeleted = it },
            )
            HorizontalDivider(Modifier.padding(vertical = KoruSpacing.sm))
            Text(
                stringResource(R.string.sort_by),
                modifier = Modifier.padding(horizontal = KoruSpacing.lg, vertical = KoruSpacing.sm),
                style = MaterialTheme.typography.titleMedium,
            )
            WorkspaceSortRow(
                label = stringResource(R.string.last_modified),
                selected = sort == WorkspaceSort.LastModified,
                onSelect = { sort = WorkspaceSort.LastModified },
            )
            WorkspaceSortRow(
                label = stringResource(R.string.sort_az),
                selected = sort == WorkspaceSort.TitleAscending,
                onSelect = { sort = WorkspaceSort.TitleAscending },
            )
            WorkspaceSortRow(
                label = stringResource(R.string.sort_za),
                selected = sort == WorkspaceSort.TitleDescending,
                onSelect = { sort = WorkspaceSort.TitleDescending },
            )
            Spacer(Modifier.height(KoruSpacing.lg))
        }
    }

    actionProfile?.let { profile ->
        ModalBottomSheet(onDismissRequest = { actionProfile = null }) {
            Text(
                profile.displayLabel,
                modifier = Modifier.padding(horizontal = KoruSpacing.lg, vertical = KoruSpacing.sm),
                style = MaterialTheme.typography.titleLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            WorkspaceActionRow(
                label = stringResource(R.string.rename_profile),
                icon = Icons.Outlined.Edit,
                destructive = false,
                onClick = {
                    actionProfile = null
                    profileForRename = profile
                },
            )
            // Flipping the switch leaves the sheet open: the answer belongs to
            // this row, and the other rows stay usable while it is in flight.
            cloudSync.row(profile.id, profile.boundAccountId(), activeAccountId)?.let { row ->
                CloudSyncActionRow(
                    row = row,
                    onChange = { enabled -> onSetCloudSync(profile.id, enabled) },
                )
            }
            // For every Profile, not only a synced one: the screen is where a
            // person learns that this Profile has no Cloud sync, too.
            WorkspaceActionRow(
                label = stringResource(R.string.cloud_progress_row),
                icon = Icons.Outlined.Sync,
                destructive = false,
                onClick = {
                    actionProfile = null
                    onSyncStatus(profile.id)
                },
            )
            Spacer(Modifier.height(KoruSpacing.lg))
        }
    }
    profileForRename?.let { profile ->
        RenameProfileDialog(
            profile = profile,
            dismiss = { profileForRename = null },
            rename = { displayName ->
                profileForRename = null
                onRenameProfile(profile.id, displayName)
            },
        )
    }

    actionWorkspace?.let { workspace ->
        ModalBottomSheet(onDismissRequest = { actionWorkspace = null }) {
            Text(
                workspace.title,
                modifier = Modifier.padding(horizontal = KoruSpacing.lg, vertical = KoruSpacing.sm),
                style = MaterialTheme.typography.titleLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            workspaceActions(workspace).forEach { action ->
                val label = when (action) {
                    WorkspaceAction.Rename -> stringResource(R.string.rename_workspace)
                    WorkspaceAction.Archive -> stringResource(R.string.archive_workspace)
                    WorkspaceAction.Unarchive -> stringResource(R.string.unarchive_workspace)
                    WorkspaceAction.Delete -> stringResource(R.string.delete_workspace)
                    WorkspaceAction.Restore -> stringResource(R.string.restore_workspace)
                    WorkspaceAction.DebugInfo -> stringResource(R.string.debug_info)
                }
                val icon = when (action) {
                    WorkspaceAction.Rename -> Icons.Outlined.Edit
                    WorkspaceAction.Archive -> Icons.Outlined.Archive
                    WorkspaceAction.Unarchive -> Icons.Outlined.Unarchive
                    WorkspaceAction.Delete -> Icons.Outlined.Delete
                    WorkspaceAction.Restore -> Icons.Outlined.RestoreFromTrash
                    WorkspaceAction.DebugInfo -> Icons.Outlined.BugReport
                }
                WorkspaceActionRow(
                    label = label,
                    icon = icon,
                    destructive = action == WorkspaceAction.Delete,
                    onClick = {
                        actionWorkspace = null
                        when (action) {
                            WorkspaceAction.Rename -> workspaceForRename = workspace
                            WorkspaceAction.Archive -> onArchive(workspace.id, true)
                            WorkspaceAction.Unarchive -> onArchive(workspace.id, false)
                            WorkspaceAction.Delete -> workspaceForDelete = workspace
                            WorkspaceAction.Restore -> onRestore(workspace.id)
                            WorkspaceAction.DebugInfo -> debugWorkspace = workspace
                        }
                    },
                )
            }
            Spacer(Modifier.height(KoruSpacing.lg))
        }
    }
    debugWorkspace?.let { workspace ->
        WorkspaceDebugDialog(workspace = workspace, dismiss = { debugWorkspace = null })
    }
    workspaceForRename?.let { workspace ->
        RenameWorkspaceDialog(
            workspace = workspace,
            dismiss = { workspaceForRename = null },
            rename = { title ->
                workspaceForRename = null
                onRenameWorkspace(workspace.id, title)
            },
        )
    }
    workspaceForDelete?.let { workspace ->
        DeleteWorkspaceDialog(
            workspace = workspace,
            dismiss = { workspaceForDelete = null },
            delete = {
                workspaceForDelete = null
                onDelete(workspace.id)
            },
        )
    }
}
