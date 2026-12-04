// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import android.text.format.DateUtils
import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.InsertDriveFile
import androidx.compose.material.icons.automirrored.outlined.NoteAdd
import androidx.compose.material.icons.automirrored.outlined.StickyNote2
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.CheckBox
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.ExpandMore
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.WbSunny
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import kotlinx.coroutines.launch
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import app.koru.mobile.AppViewModel
import app.koru.mobile.R
import app.koru.mobile.domain.*
import app.koru.mobile.services.BlobTransferSnapshot
import app.koru.mobile.services.ReleasedFiles
import app.koru.mobile.services.blobTransferReport
import app.koru.mobile.ui.theme.KoruRadius
import app.koru.mobile.ui.theme.KoruSpacing
import app.koru.mobile.ui.theme.KoruTokens

/**
 * The four tabs the everyday app is made of.
 *
 * `Tasks` and `Chat` are in the bar before either has anything to list: the
 * phone's host has no task query and no AI yet, and each tab says so in a
 * sentence rather than being hidden. A bar that grew a tab later would move
 * the other three under somebody's thumb.
 */
internal enum class HomeTab(@StringRes val label: Int, val icon: ImageVector) {
    Today(R.string.tab_today, Icons.Outlined.WbSunny),
    Docs(R.string.tab_docs, Icons.Outlined.Description),
    Tasks(R.string.tab_tasks, Icons.Outlined.CheckBox),
    Chat(R.string.tab_chat, Icons.Outlined.ChatBubbleOutline),
}

/** What the sync mark in the header is saying, before anybody opens it. */
internal enum class SyncGlance { Cloud, Devices, Local }

/**
 * `cloudActive` is the Cloud document transport's own readiness, never a
 * guess from being signed in; a linked device counts whether or not it is
 * online, because the link is what makes this phone more than a lone copy.
 */
internal fun syncGlance(cloudActive: Boolean, linkedDevices: Int): SyncGlance = when {
    cloudActive -> SyncGlance.Cloud
    linkedDevices > 0 -> SyncGlance.Devices
    else -> SyncGlance.Local
}

/**
 * The profile the tabs should show.
 *
 * An empty list keeps the remembered one: the inventory starts empty and
 * fills in a moment later, and forgetting the choice in that moment would
 * reopen the app somewhere else every launch.
 */
internal fun chooseHomeProfile(rows: List<ProfileId>, saved: ProfileId?): ProfileId? = when {
    rows.isEmpty() -> saved
    saved != null && saved in rows -> saved
    else -> rows.first()
}

/**
 * The workspace the tabs should show, given the profile's own rows.
 *
 * The remembered one stands while it can still be opened — archived counts,
 * deleted does not. Otherwise the most recently changed live workspace, which
 * is where somebody arriving from another device was most likely just working.
 */
internal fun chooseHomeWorkspace(rows: List<Workspace>, saved: WorkspaceId?): WorkspaceId? {
    if (rows.isEmpty()) return saved
    if (rows.any { it.id == saved && it.deletedAtMillis == null }) return saved
    return sortWorkspaces(
        rows.filter { workspaceVisible(it, showArchived = false, showDeleted = false) },
        WorkspaceSort.LastModified,
    ).firstOrNull()?.id
}

/** How many pages *Recent* shows: a glance, not a second Docs tab. */
internal const val RECENT_PAGE_LIMIT = 8

/**
 * The pages somebody most recently changed. A page nothing recorded a time
 * for is left out rather than sorted last, since *recent* is a claim about it.
 */
internal fun recentPages(rows: List<DocumentSummary>, limit: Int = RECENT_PAGE_LIMIT): List<DocumentSummary> =
    rows.filter { it.kind != "file" && it.updatedAtMillis > 0 }
        .sortedWith(compareByDescending<DocumentSummary> { it.updatedAtMillis }.thenBy { it.displayTitle })
        .take(limit)

/** The rows whose title holds what was typed, whatever its case. */
internal fun matchingDocuments(rows: List<DocumentSummary>, query: String): List<DocumentSummary> {
    val needle = query.trim()
    if (needle.isEmpty()) return rows
    return rows.filter { it.displayTitle.contains(needle, ignoreCase = true) || it.title.contains(needle, ignoreCase = true) }
}

/** `PDF`, `PNG`: a file's kind as its tile shows it, or null with no extension. */
internal fun fileExtensionLabel(title: String): String? =
    title.substringAfterLast('.', "").takeIf { it.length in 1..4 && it.all(Char::isLetterOrDigit) }?.uppercase()

@Composable
internal fun HomeScreen(
    model: AppViewModel,
    onOpenDocument: (DocumentId) -> Unit,
    onSync: () -> Unit,
    onSettings: () -> Unit,
    onCloudProgress: (ProfileId) -> Unit,
) {
    val visible by model.visibleProfiles.collectAsState()
    val home by model.home.collectAsState()
    val allWorkspaces by model.workspaces.collectAsState()
    val allDocuments by model.documents.collectAsState()
    val account by model.account.collectAsState()
    val cloudSync by model.cloudSync.collectAsState()
    val contentSync by model.contentSyncStatus.collectAsState()
    val devices by model.linkedDevices.collectAsState()
    val updateNotice by model.updateNotice.collectAsState()
    var tab by rememberSaveable { mutableStateOf(HomeTab.Today) }
    var switching by rememberSaveable { mutableStateOf(false) }
    // Which Tasks page is open, kept here so Today can open the tab on its
    // queue. A page belongs to a workspace: switching starts from the counts.
    var taskPage by rememberSaveable(home?.workspaceId?.value) { mutableStateOf<String?>(null) }
    // How task pages are ordered and whether just-ticked rows stay, for this
    // run of the app and every workspace alike.
    var taskView by rememberSaveable { mutableStateOf(TaskViewOptions().saved) }

    // The two lists are the active profile's and the active workspace's, and
    // each keeps its last value for a moment after the active one changes.
    // Filtering by owner is what keeps one place's rows off another's page.
    val workspaces = allWorkspaces.filter { it.profileId == home?.profileId }
    val documents = allDocuments.filter { it.workspaceId == home?.workspaceId }

    val profileIds = visible.rows.map { it.id }
    LaunchedEffect(profileIds, home?.profileId) {
        val chosen = chooseHomeProfile(profileIds, home?.profileId) ?: return@LaunchedEffect
        if (chosen != home?.profileId) model.openHome(chosen, model.lastWorkspace(chosen)) else model.showHome()
    }
    LaunchedEffect(workspaces, home) {
        val place = home ?: return@LaunchedEffect
        val chosen = chooseHomeWorkspace(workspaces, place.workspaceId)
        if (chosen != place.workspaceId) model.openHome(place.profileId, chosen)
    }

    val profile = visible.rows.firstOrNull { it.id == home?.profileId }
    val workspace = workspaces.firstOrNull { it.id == home?.workspaceId }
    val glance = syncGlance(contentSync.cloudActive, devices.size)
    val context = LocalContext.current
    // A task can live in a document no list shows (one added straight to a
    // list is written in the workspace's tasks document) and a task's page
    // can be in the trash. Neither opens, so neither row offers to.
    val canOpen: (DocumentId) -> Boolean = { id -> documents.any { it.id == id } }

    Scaffold(
        topBar = {
            HomeHeader(
                profile = profile,
                workspace = workspace,
                onSwitch = { switching = true },
            )
        },
        bottomBar = { HomeTabBar(tab) { tab = it } },
        containerColor = MaterialTheme.colorScheme.surface,
    ) { padding ->
        Box(Modifier.padding(padding).fillMaxSize()) {
            when (tab) {
                HomeTab.Today -> if (workspace == null) {
                    NoWorkspace(profile, account.throttled(profile?.id), onSync)
                } else {
                    // Re-read when the workspace's documents change, after the
                    // Store's projector has had its quiet half second.
                    var todayTasks by remember(workspace.id) { mutableStateOf<TaskBoard?>(null) }
                    var ticks by remember { mutableIntStateOf(0) }
                    val scope = rememberCoroutineScope()
                    LaunchedEffect(workspace.id, documents, ticks) {
                        if (todayTasks != null) kotlinx.coroutines.delay(TASKS_SETTLE_MILLIS)
                        model.taskBoard(workspace.id, TaskPage.Queue(TaskBucket.Today))?.let { todayTasks = it }
                    }
                    TodayTab(
                        documents = documents,
                        tasks = todayTasks,
                        canOpen = canOpen,
                        onOpen = onOpenDocument,
                        onToggle = { row, done ->
                            todayTasks = todayTasks?.withCompleted(row.task, done)
                            scope.launch {
                                model.setTaskCompleted(row, done)
                                ticks++
                            }
                        },
                        onAllTasks = {
                            taskPage = TaskPage.Queue(TaskBucket.Today).saved
                            tab = HomeTab.Tasks
                        },
                    )
                }
                HomeTab.Docs -> if (workspace == null) {
                    NoWorkspace(profile, account.throttled(profile?.id), onSync)
                } else {
                    // Collected with the lifecycle, so the read stops when the
                    // app stops: D244 says a phone holds no timer of its own
                    // while backgrounded.
                    val transfers by remember(workspace.id) { model.observeTransfers(workspace.id) }
                        .collectAsStateWithLifecycle(initialValue = null)
                    val lastRelease by model.lastRelease.collectAsState()
                    DocsTab(
                        rows = documents,
                        transfers = transfers,
                        onAllowOnCellular = { model.setPicturesOnCellular(true) },
                        onClearLocal = { model.clearLocalFiles(workspace.id) },
                        lastRelease = lastRelease,
                        onDismissRelease = model::dismissRelease,
                        onOpen = onOpenDocument,
                        onOpenNote = { file -> model.openFileNote(file, onOpenDocument) },
                        onRename = model::renameDocument,
                        onTrash = model::moveDocumentToTrash,
                        onDeletePermanently = model::deleteDocumentPermanently,
                        fileDetails = model::fileBlob,
                        // The export waits for the bytes, then Android chooses
                        // the handler. A phone with nothing that plays this
                        // MIME is a sentence, not a crash.
                        onOpenFile = { file ->
                            model.exportFile(file) { exported, mime ->
                                if (!openExportedFile(context, exported, mime, share = false)) model.reportNoHandler()
                            }
                        },
                        onShareFile = { file ->
                            model.exportFile(file) { exported, mime -> openExportedFile(context, exported, mime, share = true) }
                        },
                    )
                }
                HomeTab.Tasks -> if (workspace == null) {
                    NoWorkspace(profile, account.throttled(profile?.id), onSync)
                } else {
                    TasksTab(
                        workspaceId = workspace.id,
                        saved = taskPage,
                        onPage = { taskPage = it?.saved },
                        refresh = documents,
                        view = TaskViewOptions.restore(taskView),
                        onView = { taskView = it.saved },
                        load = { page, after -> model.taskBoard(workspace.id, page, after, TaskViewOptions.restore(taskView)) },
                        canOpen = canOpen,
                        onOpen = onOpenDocument,
                        setCompleted = model::setTaskCompleted,
                    )
                }
                HomeTab.Chat -> ComingTab(
                    title = stringResource(R.string.tab_chat),
                    icon = Icons.Outlined.ChatBubbleOutline,
                    heading = stringResource(R.string.chat_placeholder_title),
                    body = stringResource(R.string.chat_placeholder_body),
                )
            }
            // The nightly's update notice floats over the tabs only: it is
            // news, not an interruption, so it never covers a document.
            UpdateBanner(
                notice = updateNotice,
                onDownload = model::downloadUpdate,
                onInstall = { model.installUpdate(context) },
                onDismiss = model::dismissUpdate,
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }
    }

    if (switching) {
        SwitcherSheet(
            profiles = visible.rows,
            hiddenProfiles = visible.hiddenCount,
            activeProfile = home?.profileId,
            workspaces = workspaces,
            activeWorkspace = home?.workspaceId,
            throttled = account.throttled(home?.profileId),
            cloudSync = cloudSync,
            activeAccountId = account.activeAccountId,
            glance = glance,
            linkedDevices = devices.size,
            onPickProfile = { id -> model.openHome(id, model.lastWorkspace(id)) },
            onPickWorkspace = { id ->
                home?.let { model.openHome(it.profileId, id) }
                switching = false
            },
            onRenameProfile = model::renameProfile,
            onSetCloudSync = { id, enabled -> model.setProfileCloudSync(id, enabled, account.activeScope) },
            onSyncStatus = { id ->
                switching = false
                onCloudProgress(id)
            },
            onRenameWorkspace = model::renameWorkspace,
            onArchive = model::setWorkspaceArchived,
            onDelete = model::deleteWorkspace,
            onRestore = model::restoreWorkspace,
            onSync = {
                switching = false
                onSync()
            },
            onSettings = {
                switching = false
                onSettings()
            },
            onDismiss = { switching = false },
        )
    }
}

/** Whether Koru Cloud is holding this profile's enrollment back for now. */
private fun app.koru.mobile.services.AccountScreenState.throttled(profile: ProfileId?): Boolean =
    signedIn && enrollments.any { it.id == profile && it.failure == "enrollment_rate_limited" }

/**
 * The bar over every tab: where you are, as a button that changes it. Nothing
 * else: sync and settings are rows of the sheet that button opens.
 */
@Composable
private fun HomeHeader(
    profile: Profile?,
    workspace: Workspace?,
    onSwitch: () -> Unit,
) {
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f
    val name = workspace?.displayTitle ?: profile?.displayLabel ?: stringResource(R.string.app_name)
    val switchLabel = stringResource(R.string.home_switch)
    val tileColor = workspace?.let { workspaceTileColor(it.color, dark) }
    Row(
        Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface)
            .statusBarsPadding()
            .padding(start = 10.dp, end = 8.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            Modifier
                .weight(1f, fill = false)
                .clip(RoundedCornerShape(KoruRadius.control))
                .clickable(onClickLabel = switchLabel, role = Role.Button, onClick = onSwitch)
                .heightIn(min = TouchTarget)
                .padding(start = 6.dp, end = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            EntityTile(
                label = name,
                emoji = workspace?.let { it.icon ?: it.leadingEmoji },
                size = 26.dp,
                containerColor = tileColor ?: KoruTokens.colors.fill,
                contentColor = if (tileColor != null) inkOnEntityColor() else MaterialTheme.colorScheme.onSurface,
            )
            Text(
                name,
                Modifier.weight(1f, fill = false),
                style = KoruTokens.type.cardTitle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Icon(
                Icons.Outlined.ExpandMore,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(18.dp),
            )
        }
    }
}

@Composable
internal fun syncGlanceText(glance: SyncGlance): String = stringResource(
    when (glance) {
        SyncGlance.Cloud -> R.string.sync_glance_cloud
        SyncGlance.Devices -> R.string.sync_glance_devices
        SyncGlance.Local -> R.string.sync_glance_local
    },
)

/** The four tabs, with a rule above them and no pill behind the current one. */
@Composable
private fun HomeTabBar(selected: HomeTab, onSelect: (HomeTab) -> Unit) {
    Column(Modifier.background(MaterialTheme.colorScheme.surface)) {
        HorizontalDivider(thickness = 1.dp, color = MaterialTheme.colorScheme.outlineVariant)
        Row(
            Modifier.fillMaxWidth().navigationBarsPadding().height(60.dp).padding(horizontal = 8.dp).selectableGroup(),
        ) {
            HomeTab.entries.forEach { tab ->
                val current = tab == selected
                val color = if (current) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant
                Column(
                    Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .selectable(selected = current, role = Role.Tab, onClick = { onSelect(tab) }),
                    verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    Icon(tab.icon, contentDescription = null, tint = color, modifier = Modifier.size(24.dp))
                    Spacer(Modifier.height(3.dp))
                    Text(
                        stringResource(tab.label),
                        style = KoruTokens.type.navLabel,
                        fontWeight = if (current) FontWeight.SemiBold else FontWeight.Medium,
                        color = color,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

/**
 * Whether a change is too fresh to count in minutes. Under a minute old, and
 * anything stamped after [nowMillis] — a row that arrived since the clock was
 * read — which the platform formatter would otherwise word as "In 0 min.".
 */
internal fun changedJustNow(updatedAtMillis: Long, nowMillis: Long): Boolean =
    nowMillis - updatedAtMillis < DateUtils.MINUTE_IN_MILLIS

/** How many of today's tasks Today lists before pointing at the Tasks tab. */
internal const val TODAY_TASK_LIMIT = 5

/**
 * *Today · Nov 16*: what is due, then the pages somebody was last in. [tasks]
 * is the Today queue, or null until it has been read; the section is left out
 * rather than drawn empty while it is unknown.
 */
@Composable
private fun TodayTab(
    documents: List<DocumentSummary>,
    tasks: TaskBoard?,
    canOpen: (DocumentId) -> Boolean,
    onOpen: (DocumentId) -> Unit,
    onToggle: (TaskRow, Boolean) -> Unit,
    onAllTasks: () -> Unit,
) {
    val context = LocalContext.current
    // Read again whenever the rows change: a page that arrives after the tab
    // was first drawn is otherwise stamped later than a clock read once.
    val now = remember(documents) { System.currentTimeMillis() }
    val date = remember(now) {
        DateUtils.formatDateTime(
            context,
            now,
            DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH or DateUtils.FORMAT_NO_YEAR,
        )
    }
    val recent = remember(documents) { recentPages(documents) }
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    LazyColumn(contentPadding = PaddingValues(start = PageMargin, end = PageMargin, top = 4.dp, bottom = 24.dp)) {
        item("title") {
            Text(
                buildAnnotatedString {
                    append(stringResource(R.string.tab_today))
                    withStyle(SpanStyle(color = muted, fontWeight = FontWeight.SemiBold)) { append(" · $date") }
                },
                modifier = Modifier.padding(top = 8.dp),
                style = KoruTokens.type.screenTitle,
            )
        }
        if (tasks != null) {
            val due = tasks.count(TaskBucket.Today)
            item("tasks") {
                Row(Modifier.fillMaxWidth().padding(top = 28.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    SectionLabel(stringResource(R.string.tab_tasks), Modifier.weight(1f))
                    if (due.overdue > 0) {
                        Text(
                            stringResource(R.string.tasks_overdue_count, due.overdue),
                            style = KoruTokens.type.meta,
                            color = MaterialTheme.colorScheme.error,
                        )
                    }
                }
            }
            if (tasks.rows.isEmpty()) {
                item("tasks-empty") {
                    Text(
                        stringResource(R.string.today_tasks_empty),
                        Modifier.padding(vertical = 12.dp),
                        style = KoruTokens.type.body,
                        color = muted,
                    )
                }
            }
            taskRows(tasks.rows.take(TODAY_TASK_LIMIT), now, canOpen, onOpen, onToggle)
            if (due.count > TODAY_TASK_LIMIT) {
                item("tasks-all") {
                    TextButton(onClick = onAllTasks) { Text(stringResource(R.string.today_tasks_all, due.count)) }
                }
            }
        }
        item("recent") { SectionLabel(stringResource(R.string.today_recent), Modifier.padding(top = 28.dp, bottom = 4.dp)) }
        if (recent.isEmpty()) {
            item("empty") {
                Text(
                    stringResource(R.string.today_recent_empty),
                    Modifier.padding(vertical = 12.dp),
                    style = KoruTokens.type.body,
                    color = muted,
                )
            }
        }
        items(recent, key = { it.id.value }) { page ->
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = TouchTarget)
                    .clickable(role = Role.Button) { onOpen(page.id) },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                PageMark(page)
                Text(
                    page.displayTitle.ifBlank { stringResource(R.string.untitled) },
                    Modifier.weight(1f),
                    style = KoruTokens.type.row,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    if (changedJustNow(page.updatedAtMillis, now)) {
                        stringResource(R.string.today_just_now)
                    } else {
                        DateUtils.getRelativeTimeSpanString(
                            page.updatedAtMillis,
                            now,
                            DateUtils.MINUTE_IN_MILLIS,
                            DateUtils.FORMAT_ABBREV_RELATIVE,
                        ).toString()
                    },
                    style = KoruTokens.type.meta,
                    color = muted,
                    maxLines = 1,
                )
            }
            Hairline()
        }
    }
}

/** A page's own emoji, or the page glyph. */
@Composable
private fun PageMark(page: DocumentSummary) {
    Box(Modifier.size(24.dp), contentAlignment = Alignment.Center) {
        val emoji = page.leadingEmoji
        if (emoji != null) Text(emoji, style = KoruTokens.type.row) else Icon(
            Icons.Outlined.Description,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(20.dp),
        )
    }
}

/**
 * The workspace's pages and files.
 *
 * **Files are newest first; pages keep the order they arrive in.** A file list
 * is a record of what somebody saved, so the thing they just added is the
 * thing they are looking for. Pages are navigated by name and reordering them
 * under a person would move what they were reaching for.
 *
 * The search field filters the titles already on this page. It is not global
 * search, which the phone does not have (`docs/features/mobile/CATCHUP.md`).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun DocsTab(
    rows: List<DocumentSummary>,
    transfers: BlobTransferSnapshot?,
    onAllowOnCellular: () -> Unit,
    onClearLocal: () -> Unit,
    lastRelease: ReleasedFiles?,
    onDismissRelease: () -> Unit,
    onOpen: (DocumentId) -> Unit,
    onOpenNote: (DocumentSummary) -> Unit,
    onRename: (DocumentId, String) -> Unit,
    onTrash: (DocumentId) -> Unit,
    onDeletePermanently: (DocumentId) -> Unit,
    /** The file's details, read once the sheet is open. Null while it loads. */
    fileDetails: suspend (DocumentSummary) -> BlobReference?,
    onOpenFile: (DocumentSummary) -> Unit,
    onShareFile: (DocumentSummary) -> Unit,
) {
    var projection by rememberSaveable { mutableStateOf(DocumentProjection.Documents) }
    var query by rememberSaveable { mutableStateOf("") }
    var actionDocument by remember { mutableStateOf<DocumentSummary?>(null) }
    var documentForRename by remember { mutableStateOf<DocumentSummary?>(null) }
    var documentForPermanentDelete by remember { mutableStateOf<DocumentSummary?>(null) }
    val inProjection = rows.filter { row -> documentVisible(row, projection) }
        .let { filtered ->
            if (projection == DocumentProjection.Files) {
                filtered.sortedWith(
                    compareByDescending<DocumentSummary> { it.updatedAtMillis }
                        .thenBy { it.displayTitle.ifBlank { it.title } },
                )
            } else {
                filtered
            }
        }
    val shown = matchingDocuments(inProjection, query)
    val muted = MaterialTheme.colorScheme.onSurfaceVariant

    LazyColumn(contentPadding = PaddingValues(top = 4.dp, bottom = 24.dp)) {
        item("header") {
            Column(Modifier.padding(horizontal = PageMargin)) {
                ScreenTitle(stringResource(R.string.tab_docs), Modifier.padding(top = 8.dp))
                Spacer(Modifier.height(14.dp))
                SearchField(query, { query = it }, stringResource(R.string.docs_search))
                Spacer(Modifier.height(12.dp))
                KoruSegmented(
                    options = listOf(stringResource(R.string.docs_pages), stringResource(R.string.files)),
                    selected = projection.ordinal,
                    onSelect = { projection = DocumentProjection.entries[it] },
                )
                Spacer(Modifier.height(8.dp))
            }
        }
        // **Under the tabs, and only on Files.** It counts files and pictures,
        // so above them it read as a statement about the Workspace and sat
        // over a Pages tab it says nothing about.
        if (projection == DocumentProjection.Files && transfers != null) {
            item("transfers") {
                BlobTransferPanel(
                    report = blobTransferReport(transfers),
                    onAllowOnCellular = onAllowOnCellular,
                    onClearLocal = onClearLocal,
                    lastRelease = lastRelease,
                    onDismissRelease = onDismissRelease,
                )
            }
        }
        if (shown.isEmpty()) {
            item("empty") {
                Text(
                    if (query.isBlank()) stringResource(R.string.empty_state)
                    else stringResource(R.string.docs_no_match, query.trim()),
                    Modifier.padding(horizontal = PageMargin, vertical = 16.dp),
                    style = KoruTokens.type.body,
                    color = muted,
                )
            }
        }
        items(shown, key = { it.id.value }) { document ->
            val file = document.kind == "file"
            Column(Modifier.padding(horizontal = PageMargin)) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = if (file) 56.dp else 52.dp)
                        // A page opens. A file is not a node tree and has
                        // nothing to open into, so its row opens the sheet
                        // that says what it is and offers *Open file*.
                        .combinedClickable(
                            onClick = { if (file) actionDocument = document else onOpen(document.id) },
                            onLongClick = { actionDocument = document },
                        ),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (file) {
                        val extension = fileExtensionLabel(document.title)
                        Box(
                            Modifier.size(36.dp).clip(RoundedCornerShape(KoruRadius.tile)).background(MaterialTheme.colorScheme.secondaryContainer),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (extension != null) Text(
                                extension,
                                style = KoruTokens.type.navLabel,
                                fontWeight = FontWeight.Bold,
                                color = KoruTokens.colors.textSecondary,
                                maxLines = 1,
                            ) else Icon(
                                Icons.AutoMirrored.Outlined.InsertDriveFile,
                                contentDescription = null,
                                tint = KoruTokens.colors.textSecondary,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    } else {
                        PageMark(document)
                    }
                    Text(
                        document.displayTitle.ifBlank { stringResource(R.string.untitled) },
                        Modifier.weight(1f),
                        style = KoruTokens.type.row,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    // A file's note opens like any other page; back returns here.
                    if (document.noteId != null) {
                        IconButton(onClick = { onOpenNote(document) }) {
                            Icon(
                                Icons.AutoMirrored.Outlined.StickyNote2,
                                contentDescription = stringResource(R.string.open_note),
                                tint = muted,
                            )
                        }
                    }
                }
                Hairline()
            }
        }
    }

    actionDocument?.let { document ->
        ModalBottomSheet(onDismissRequest = { actionDocument = null }) {
            Text(
                document.title,
                modifier = Modifier.padding(horizontal = KoruSpacing.lg, vertical = KoruSpacing.sm),
                style = MaterialTheme.typography.titleLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (document.kind == "file") {
                FileSheetDetails(document, transfers, fileDetails, onOpenFile, onShareFile)
            }
            WorkspaceActionRow(
                label = stringResource(R.string.rename_document),
                icon = Icons.Outlined.Edit,
                destructive = false,
                onClick = {
                    actionDocument = null
                    documentForRename = document
                },
            )
            if (document.kind == "file" && document.noteId == null) {
                WorkspaceActionRow(
                    label = stringResource(R.string.add_note),
                    icon = Icons.AutoMirrored.Outlined.NoteAdd,
                    destructive = false,
                    onClick = {
                        actionDocument = null
                        onOpenNote(document)
                    },
                )
            }
            WorkspaceActionRow(
                label = stringResource(R.string.move_to_trash),
                icon = Icons.Outlined.Delete,
                destructive = true,
                onClick = {
                    actionDocument = null
                    onTrash(document.id)
                },
            )
            WorkspaceActionRow(
                label = stringResource(R.string.document_delete_forever_confirm),
                icon = Icons.Outlined.Delete,
                destructive = true,
                onClick = { actionDocument = null; documentForPermanentDelete = document },
            )
            Spacer(Modifier.height(KoruSpacing.lg))
        }
    }
    documentForPermanentDelete?.let { document ->
        AlertDialog(
            onDismissRequest = { documentForPermanentDelete = null },
            title = { Text(stringResource(R.string.document_delete_forever_title)) },
            text = { Text(stringResource(R.string.document_delete_forever_body, document.title)) },
            confirmButton = { TextButton(onClick = { documentForPermanentDelete = null; onDeletePermanently(document.id) }) { Text(stringResource(R.string.document_delete_forever_confirm)) } },
            dismissButton = { TextButton(onClick = { documentForPermanentDelete = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
    documentForRename?.let { document ->
        RenameDocumentDialog(
            document = document,
            dismiss = { documentForRename = null },
            rename = { title ->
                documentForRename = null
                onRename(document.id, title)
            },
        )
    }
}

/** The grey field at the top of a list that narrows it as you type. */
@Composable
private fun SearchField(value: String, onValueChange: (String) -> Unit, placeholder: String) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(KoruRadius.field))
            .background(KoruTokens.colors.fill)
            .padding(start = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(Icons.Outlined.Search, contentDescription = null, tint = muted, modifier = Modifier.size(18.dp))
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
            if (value.isEmpty()) Text(placeholder, style = KoruTokens.type.body, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
            BasicTextField(
                value = value,
                onValueChange = onValueChange,
                modifier = Modifier.fillMaxWidth().semantics { contentDescription = placeholder },
                singleLine = true,
                textStyle = KoruTokens.type.body.copy(color = MaterialTheme.colorScheme.onSurface),
                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            )
        }
        if (value.isNotEmpty()) {
            IconButton(onClick = { onValueChange("") }) {
                Icon(Icons.Outlined.Close, contentDescription = stringResource(R.string.clear), tint = muted, modifier = Modifier.size(18.dp))
            }
        } else {
            Spacer(Modifier.width(12.dp))
        }
    }
}

/** A tab whose content the phone does not have yet, saying so. */
@Composable
private fun ComingTab(title: String, icon: ImageVector, heading: String, body: String) {
    Column(Modifier.fillMaxSize()) {
        ScreenTitle(title, Modifier.padding(start = PageMargin, end = PageMargin, top = 12.dp))
        PlaceholderState(icon = icon, title = heading, body = body, modifier = Modifier.weight(1f))
    }
}

/**
 * Nothing to show yet: no profile on this phone, or a profile whose
 * workspaces have not arrived. Either way the next step is the Sync page.
 */
@Composable
private fun NoWorkspace(profile: Profile?, throttled: Boolean, onSync: () -> Unit) {
    PlaceholderState(
        icon = Icons.Outlined.Devices,
        title = stringResource(if (profile == null) R.string.home_empty_title else R.string.home_no_workspace_title),
        body = stringResource(
            when {
                profile == null -> R.string.home_empty_body
                throttled -> R.string.account_enrollment_throttled
                else -> R.string.workspaces_sync_empty
            },
        ),
        action = {
            TextButton(onClick = onSync) { Text(stringResource(R.string.sync_title), style = KoruTokens.type.rowStrong) }
        },
    )
}
