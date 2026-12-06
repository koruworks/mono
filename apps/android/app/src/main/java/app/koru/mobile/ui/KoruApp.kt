// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.InsertDriveFile
import androidx.compose.material.icons.outlined.CloudQueue
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.PhoneAndroid
import androidx.compose.material.icons.outlined.OpenInNew
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.navigation.NavType
import androidx.navigation.compose.*
import androidx.navigation.navArgument
import app.koru.mobile.AppViewModel
import app.koru.mobile.AppUiState
import app.koru.mobile.ShareUiState
import app.koru.mobile.BuildConfig
import app.koru.mobile.R
import app.koru.mobile.domain.*
import app.koru.mobile.ui.editor.DocumentViewer
import app.koru.mobile.ui.editor.CloudCopyScreen
import app.koru.mobile.ui.run.RunScreen
import app.koru.mobile.ui.theme.KoruSpacing
import app.koru.mobile.ui.theme.AppearancePreferences
import app.koru.mobile.services.DeviceLinkState
import app.koru.mobile.services.AccountIntent
import app.koru.mobile.services.AccountScreenState
import app.koru.mobile.services.CloudSyncDetail
import app.koru.mobile.services.BlobTransferSnapshot
import app.koru.mobile.services.DeviceStateEvent
import app.koru.mobile.services.LinkedDevice
import app.koru.mobile.services.RelayState
import app.koru.mobile.services.RelayStatus
import app.koru.mobile.services.UpdateNotice
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Bitmap
import android.text.format.DateUtils
import android.widget.Toast
import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import kotlinx.coroutines.flow.distinctUntilChanged

/**
 * The app has two halves. First launch is a short line — *Welcome*, then
 * signing in or linking a computer, then *Ready*. Everything after is [Home]:
 * one workspace at a time behind four tabs, with the pages that hang off it.
 */
private object Routes {
    const val Welcome = "welcome"
    const val SignIn = "sign-in?onboarding={onboarding}"
    const val Link = "link?onboarding={onboarding}"
    const val Ready = "ready/{path}"
    const val Home = "home"
    const val Sync = "sync"
    fun signIn(onboarding: Boolean) = "sign-in?onboarding=$onboarding"
    fun link(onboarding: Boolean) = "link?onboarding=$onboarding"
    fun ready(path: ReadyPath) = "ready/${path.key}"
    const val Document = "document/{documentId}"
    const val Run = "run/{documentId}"
    const val Diagnostics = "diagnostics"
    const val Settings = "settings"
    const val Account = "account"
    const val CloudFiles = "cloud-files"
    const val CloudProgress = "cloud-progress/{profileId}"
    const val Licenses = "licenses"
    const val License = "license/{file}"
    fun license(file: String) = "license/$file"
    fun cloudProgress(id: ProfileId) = "cloud-progress/${id.value}"
    fun document(id: DocumentId) = "document/${id.value}"
    fun run(id: DocumentId) = "run/${id.value}"
}

@Composable
fun KoruApp(
    model: AppViewModel,
    implementation: String,
    appearance: AppearancePreferences,
    onShareFinished: () -> Unit = {},
    onAppearanceChanged: (AppearancePreferences) -> Unit,
) {
    val nav = rememberNavController()
    val state by model.state.collectAsState()
    val linkState by model.deviceLink.collectAsState()
    val share by model.share.collectAsState()
    val documentRemovals by model.documentRemovals.collectAsState()
    val purgedDocumentIds by model.purgedDocumentIds.collectAsState()
    val preparingRemovals by model.preparingRemovals.collectAsState()
    val failedRemovalPreparations by model.failedRemovalPreparations.collectAsState()
    LaunchedEffect(purgedDocumentIds, state.activeDocumentId) {
        state.activeDocumentId?.takeIf { it in purgedDocumentIds }?.let { document ->
            model.closeRemovedDocument(document)
            if (nav.currentBackStackEntry?.arguments?.getString("documentId") == document.value) nav.popBackStack()
        }
    }
    val contentSync by model.contentSyncStatus.collectAsState()
    if (share.receiving || share.pending != null) {
        val shareProfiles by model.visibleProfiles.collectAsState()
        val shareWorkspaces by model.shareWorkspaces.collectAsState()
        val shareRecentWorkspaces by model.shareRecentWorkspaces.collectAsState()
        ShareDestinationScreen(
            state = share,
            profiles = shareProfiles.rows,
            workspaces = shareWorkspaces,
            recentWorkspaces = shareRecentWorkspaces,
            onSelectProfile = model::selectShareProfile,
            onNameChange = model::setShareFileName,
            onNoteChange = model::setShareFileNote,
            onSave = model::saveSharedContent,
            onFinish = { model.clearShare(); onShareFinished() },
        )
        return
    }
    documentRemovals.firstOrNull()?.let { prompt ->
        LaunchedEffect(prompt.documentId, prompt.needsQuiescence) {
            model.closeRemovedDocument(prompt.documentId)
            // Back to wherever the document was opened from. There is no
            // per-workspace list to send somebody to any more: the tabs are
            // the list, and they are already underneath.
            if (nav.currentBackStackEntry?.arguments?.getString("documentId") == prompt.documentId.value) {
                nav.popBackStack()
            }
        }
        val unnamedDocument = stringResource(R.string.document_subtitle)
        val name = prompt.title.ifBlank { unnamedDocument }
        if (!prompt.needsQuiescence || prompt.documentId in failedRemovalPreparations) AlertDialog(
            onDismissRequest = {},
            title = { Text(stringResource(R.string.document_deleted_title)) },
            text = {
                if (prompt.needsQuiescence) Text(stringResource(R.string.document_delete_pending))
                else Text(stringResource(if (prompt.unknown) R.string.document_deleted_unknown else R.string.document_deleted_changed, name))
            },
            confirmButton = {
                if (prompt.needsQuiescence) {
                    if (prompt.documentId !in preparingRemovals) TextButton(onClick = { model.prepareDocumentRemoval(prompt) }) { Text(stringResource(R.string.retry)) }
                } else TextButton(onClick = { model.answerDocumentRemoval(prompt, true) }) { Text(stringResource(R.string.document_deleted_keep)) }
            },
            dismissButton = {
                if (!prompt.needsQuiescence) TextButton(onClick = { model.answerDocumentRemoval(prompt, false) }) { Text(stringResource(R.string.document_deleted_delete)) }
            },
        )
    }
    // Chosen once and saved with the back stack it belongs to. The first-launch
    // choice is made at most one time; finishing it must not hand a rotated or
    // restored Activity a different graph from the one its saved stack names.
    val start = rememberSaveable { if (model.onboarded) Routes.Home else Routes.Welcome }
    val goHome: () -> Unit = {
        if (!nav.popBackStack(Routes.Home, inclusive = false)) {
            nav.navigate(Routes.Home) {
                popUpTo(nav.graph.id) { inclusive = true }
                launchSingleTop = true
            }
        }
    }
    val enterKoru: () -> Unit = {
        model.finishOnboarding()
        goHome()
    }
    NavHost(navController = nav, startDestination = start) {
        composable(Routes.Welcome) {
            val visible by model.visibleProfiles.collectAsState()
            val account by model.account.collectAsState()
            // Somebody with content, an account or a linked device on this
            // phone already made this choice — on an earlier build, or through
            // a link that opened Koru. The question is not put to them again.
            val settled = visible.rows.isNotEmpty() || account.signedIn || linkState is DeviceLinkState.Linked
            LaunchedEffect(settled) { if (settled) enterKoru() }
            WelcomeScreen(
                accountAvailable = account.capable,
                onCloud = { nav.navigate(Routes.signIn(onboarding = true)) },
                onOffline = { nav.navigate(Routes.link(onboarding = true)) },
            )
        }
        composable(Routes.SignIn, arguments = listOf(navArgument("onboarding") { type = NavType.BoolType; defaultValue = false })) { entry ->
            val onboarding = entry.arguments?.getBoolean("onboarding") == true
            val account by model.account.collectAsState()
            val renderedScope = account.activeScope
            LaunchedEffect(account.signedIn) {
                if (!account.signedIn) return@LaunchedEffect
                if (onboarding) {
                    nav.navigate(Routes.ready(ReadyPath.Cloud)) { popUpTo(Routes.SignIn) { inclusive = true } }
                } else {
                    nav.popBackStack()
                }
            }
            SignInScreen(
                state = account,
                onAction = { intent -> model.accountAction(intent, appearance.language, renderedScope) },
                onBack = nav::popBackStack,
            )
        }
        composable(Routes.Link, arguments = listOf(navArgument("onboarding") { type = NavType.BoolType; defaultValue = false })) { entry ->
            val onboarding = entry.arguments?.getBoolean("onboarding") == true
            val startedLinked = remember { linkState is DeviceLinkState.Linked }
            // A phone that was already linked is linked before and after
            // adding another device, so for it the page leaves once an
            // attempt it watched begin has ended in a link.
            var sawLinking by remember { mutableStateOf(false) }
            LaunchedEffect(linkState) {
                if (linkState is DeviceLinkState.Linking) sawLinking = true
                if (linkState !is DeviceLinkState.Linked || (startedLinked && !sawLinking)) return@LaunchedEffect
                if (onboarding) {
                    nav.navigate(Routes.ready(ReadyPath.Linked)) { popUpTo(Routes.Link) { inclusive = true } }
                } else {
                    nav.popBackStack()
                }
            }
            LinkScreen(
                state = linkState,
                onBack = nav::popBackStack,
                onLink = model::linkDevice,
                startPairing = model::startPairing,
                cancelPairing = model::cancelPairing,
                onResetIdentity = model::resetDeviceIdentity,
                onSkip = if (onboarding) enterKoru else null,
            )
        }
        composable(Routes.Ready, arguments = listOf(navArgument("path") { type = NavType.StringType })) { entry ->
            val path = ReadyPath.fromKey(entry.arguments?.getString("path"))
            val account by model.account.collectAsState()
            val visible by model.visibleProfiles.collectAsState()
            val renderedScope = account.activeScope
            ReadyScreen(
                path = path,
                account = account,
                localProfiles = visible.rows,
                peerName = (linkState as? DeviceLinkState.Linked)?.peerName,
                // Every authorized Profile, which is what *All current
                // Profiles* submits on the Account screen: nothing is left
                // out, so nothing is removed.
                onSyncAll = {
                    model.accountAction(
                        AccountIntent.SelectProfiles,
                        appearance.language,
                        renderedScope,
                        profiles = account.profiles.map { it.id }.sortedBy { it.value },
                    )
                },
                onRefresh = { model.accountAction(AccountIntent.RefreshProfiles, appearance.language, renderedScope) },
                onChoose = { nav.navigate(Routes.Account) },
                onOpen = enterKoru,
            )
        }
        composable(Routes.Home) {
            HomeScreen(
                model = model,
                onOpenDocument = { nav.navigate(Routes.document(it)) },
                onSync = { nav.navigate(Routes.Sync) },
                onSettings = { nav.navigate(Routes.Settings) },
                onCloudProgress = { nav.navigate(Routes.cloudProgress(it)) },
            )
        }
        composable(Routes.Sync) {
            SyncScreen(
                model = model,
                locale = appearance.language,
                onBack = nav::popBackStack,
                onAccount = { nav.navigate(Routes.Account) },
                onSignIn = { nav.navigate(Routes.signIn(onboarding = false)) },
                onLinkDevice = { nav.navigate(Routes.link(onboarding = false)) },
                onCloudProgress = { nav.navigate(Routes.cloudProgress(it)) },
                onOpenDocument = { nav.navigate(Routes.document(it)) },
            )
        }
        composable(Routes.CloudProgress, arguments = listOf(navArgument("profileId") { type = NavType.StringType })) { entry ->
            val id = ProfileId(entry.arguments?.getString("profileId").orEmpty())
            val visible by model.visibleProfiles.collectAsState()
            val account by model.account.collectAsState()
            val cloudSync by model.cloudSync.collectAsState()
            val profile = visible.rows.firstOrNull { it.id == id }
            // The same answer the Cloud sync row gives for this Profile: bound
            // to the signed-in account, this build carries Cloud, and the
            // switch is on. Anything else is the Off screen, in that row's words.
            val row = profile?.let { cloudSync.row(it.id, it.boundAccountId(), account.activeAccountId) }
            val enabled = row?.on == true
            val unattached = row?.detail is CloudSyncDetail.Unattached
            val presenter = model.cloudProgress
            LaunchedEffect(id, enabled, unattached) { presenter.show(id, enabled, unattached) }
            // Reads only while the screen is visible: the poll runs under
            // STARTED and is cancelled with it, so a backgrounded app holds no
            // timer (D244). The reads themselves run on the IO dispatcher.
            val lifecycle = LocalLifecycleOwner.current.lifecycle
            LaunchedEffect(presenter, lifecycle) {
                lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { presenter.poll() }
            }
            val progress by presenter.state.collectAsStateWithLifecycle()
            CloudProgressScreen(
                pendingDocumentRemovals = contentSync.pendingDocumentRemovals,
                profileName = profile?.displayLabel.orEmpty(),
                state = progress,
                onToggle = presenter::toggle,
                onBack = nav::popBackStack,
            )
        }
        composable(Routes.Document, arguments = listOf(navArgument("documentId") { type = NavType.StringType })) { entry ->
            val id = DocumentId(entry.arguments?.getString("documentId").orEmpty())
            LaunchedEffect(id) { model.openDocument(id) }
            val document by model.document.collectAsState()
            val uri = LocalUriHandler.current
            DocumentViewer(document, model, nav::popBackStack) { reference ->
                when (reference) {
                    is EntityReference.Document -> nav.navigate(Routes.document(reference.id))
                    is EntityReference.Block -> reference.documentId?.let { nav.navigate(Routes.document(it)) }
                    is EntityReference.Run -> nav.navigate(Routes.run(reference.documentId))
                    is EntityReference.Url -> runCatching { uri.openUri(reference.value) }
                    is EntityReference.User, is EntityReference.Label -> Unit
                }
            }
        }
        composable(Routes.Run, arguments = listOf(navArgument("documentId") { type = NavType.StringType })) { entry ->
            val id = DocumentId(entry.arguments?.getString("documentId").orEmpty())
            LaunchedEffect(id) { model.openRun(id) }
            DisposableEffect(id) { onDispose { model.closeRun() } }
            val run by model.run.collectAsState()
            RunScreen(run, model::runTimeline, nav::popBackStack)
        }
        composable(Routes.Account) {
            val account by model.account.collectAsState()
            val cloudStorage by model.cloudStorage.collectAsStateWithLifecycle()
            DisposableEffect(model) {
                model.cloudStorageVisible(true)
                onDispose { model.cloudStorageVisible(false) }
            }
            val renderedScope = account.activeScope
            val localProfiles by model.visibleProfiles.collectAsState()
            AccountScreen(account, localProfiles.rows,
                onAction = { intent, profile -> model.accountAction(intent, appearance.language, renderedScope, profile) },
                onOffline = enterKoru,
                onBack = { nav.popBackStack() },
                onOpenLocal = { id ->
                    if (localProfiles.rows.any { it.id == id }) {
                        model.openHome(id, model.lastWorkspace(id))
                        enterKoru()
                    }
                },
                onSwitchAccount = { model.accountAction(AccountIntent.SwitchAccount, appearance.language, renderedScope, accountId = it) },
                hiddenProfileCount = localProfiles.hiddenCount,
                onSelectProfiles = { model.accountAction(AccountIntent.SelectProfiles, appearance.language, renderedScope, profiles = it) },
                cloudStorage = cloudStorage, onRefreshCloudStorage = model::refreshCloudStorage,
                onCloudFiles = { nav.navigate(Routes.CloudFiles) })
        }
        composable(Routes.CloudFiles) {
            val account by model.account.collectAsState()
            val inventory by model.cloudInventory.collectAsStateWithLifecycle()
            val copyState by model.cloudCopy.collectAsStateWithLifecycle()
            val owner = account.activeScope
            DisposableEffect(model) {
                model.cloudInventoryVisible(true)
                onDispose { model.cloudInventoryVisible(false); model.closeCloudCopy() }
            }
            val shownCopy = copyState.forAccount(owner, account.activeAccountId.takeIf { account.signedIn })
            val copyKey = shownCopy.key
            if (copyKey != null) {
                androidx.activity.compose.BackHandler { model.closeCloudCopy() }
                key(copyKey) {
                    CloudCopyScreen(copyKey, shownCopy.copy?.document, shownCopy.phase,
                        shownCopy.copy?.permittedNodes.orEmpty(), shownCopy.copy?.removableFiles?.mapValues { it.value.mode }.orEmpty(), shownCopy.copy?.files.orEmpty(),
                        shownCopy.copy?.trashedNodes.orEmpty(), shownCopy.copy?.structure.orEmpty(),
                        model::closeCloudCopy, model::reloadCloudCopy, model::removeCloudFile)
                }
            } else CloudInventoryScreen(inventory.forAccount(owner, account.activeAccountId.takeIf { account.signedIn }),
                account.profiles.associate { it.id.value to it.name }, nav::popBackStack,
                first = { model.cloudInventoryFirst(owner) }, next = { model.cloudInventoryNext(owner) },
                previous = { model.cloudInventoryPrevious(owner) }, workspaces = { model.cloudInventoryWorkspaces(owner) },
                documents = { model.cloudInventoryDocuments(it, owner) },
                inspect = { row, epoch -> model.openCloudCopy(row, epoch, owner) })
        }
        composable(Routes.Diagnostics) {
            val account by model.accountDiagnostics.collectAsState()
            DiagnosticsScreen(state, implementation, account, nav::popBackStack)
        }
        composable(Routes.Settings) {
            val picturesOnCellular by model.picturesOnCellular.collectAsState()
            SettingsScreen(
                appearance = appearance,
                onAppearanceChanged = onAppearanceChanged,
                onBack = nav::popBackStack,
                onDiagnostics = { nav.navigate(Routes.Diagnostics) },
                onAccount = { nav.navigate(Routes.Account) },
                onLicenses = { nav.navigate(Routes.Licenses) },
                picturesOnCellular = picturesOnCellular,
                onPicturesOnCellularChanged = model::setPicturesOnCellular,
            )
        }
        composable(Routes.Licenses) {
            OpenSourceLicensesScreen(onBack = nav::popBackStack, onOpen = { nav.navigate(Routes.license(it)) })
        }
        composable(Routes.License, arguments = listOf(navArgument("file") { type = NavType.StringType })) { entry ->
            val file = entry.arguments?.getString("file").orEmpty()
            OpenSourceLicenseDocumentScreen(file, nav::popBackStack)
        }
    }

    state.error?.let { failure ->
        AlertDialog(
            onDismissRequest = model::clearError,
            confirmButton = { TextButton(onClick = model::clearError) { Text(stringResource(R.string.ok)) } },
            title = { Text(stringResource(R.string.error_title)) },
            text = { Text(localizedFailure(failure)) },
        )
    }
}

/**
 * **The nightly's update notice** (TECHNICAL.final §5.5): a card at the foot
 * of the tabs. Download fetches and verifies the APK; Install hands it
 * to the system installer, which asks; Not now hides this build until a newer
 * one. Nothing at all in a build without updates, where the notice stays None.
 */
@Composable internal fun UpdateBanner(
    notice: UpdateNotice,
    onDownload: () -> Unit,
    onInstall: () -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val offer = when (notice) {
        is UpdateNotice.Available -> notice.offer
        is UpdateNotice.Downloading -> notice.offer
        is UpdateNotice.Ready -> notice.offer
        is UpdateNotice.Failed -> notice.offer
        UpdateNotice.None -> return
    }
    val uri = LocalUriHandler.current
    Card(
        modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(KoruSpacing.md)
            .semantics { liveRegion = LiveRegionMode.Polite },
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.secondaryContainer),
    ) {
        Column(Modifier.padding(horizontal = KoruSpacing.md, vertical = KoruSpacing.sm)) {
            Text(
                when (notice) {
                    is UpdateNotice.Downloading -> stringResource(R.string.update_downloading, offer.version)
                    is UpdateNotice.Ready -> stringResource(R.string.update_ready, offer.version)
                    is UpdateNotice.Failed -> stringResource(R.string.update_failed)
                    else -> stringResource(R.string.update_available, offer.version)
                },
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSecondaryContainer,
            )
            if (notice is UpdateNotice.Downloading) {
                Spacer(Modifier.height(KoruSpacing.sm))
                LinearProgressIndicator(Modifier.fillMaxWidth())
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                offer.notesUrl?.let { url ->
                    TextButton(onClick = { runCatching { uri.openUri(url) } }) {
                        Text(stringResource(R.string.update_whats_new))
                    }
                }
                if (notice !is UpdateNotice.Downloading) {
                    TextButton(onClick = onDismiss) { Text(stringResource(R.string.update_not_now)) }
                }
                when (notice) {
                    is UpdateNotice.Available -> TextButton(onClick = onDownload) { Text(stringResource(R.string.update_download)) }
                    is UpdateNotice.Failed -> TextButton(onClick = onDownload) { Text(stringResource(R.string.update_retry)) }
                    is UpdateNotice.Ready -> TextButton(onClick = onInstall) { Text(stringResource(R.string.update_install)) }
                    else -> Unit
                }
            }
        }
    }
}

/**
 * The device-identity mismatch, named rather than hidden behind a disabled
 * button, with the one action that leads out of it.
 *
 * Three things it has to say and does: the identity is what broke, the content
 * is not, and relinking is the fix. The last of those is why the confirmation
 * mentions the other devices — the old entry stays listed offline on every one
 * of them and this phone has no key left to sign a revocation with, so nobody
 * else will tell them.
 *
 * *Start over* is reached only from here, and here appears only in the
 * mismatch state — plus a confirmation, so the destructive-sounding label is
 * never one stray tap away. Two guards below this one make it safe rather than
 * merely awkward: it destroys nothing (the old identity is moved aside on
 * disk) and the native host refuses it outright on a healthy device.
 */
@Composable internal fun IdentityMismatchBanner(onStartOver: () -> Unit) {
    var confirming by remember { mutableStateOf(false) }
    Column(
        Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.errorContainer)
            .padding(horizontal = KoruSpacing.md, vertical = KoruSpacing.sm),
    ) {
        Text(
            stringResource(R.string.identity_mismatch),
            style = MaterialTheme.typography.titleSmall,
            color = MaterialTheme.colorScheme.onErrorContainer,
        )
        Spacer(Modifier.height(KoruSpacing.xs))
        Text(
            stringResource(R.string.identity_mismatch_explainer),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onErrorContainer,
        )
        TextButton(
            onClick = { confirming = true },
            colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error),
        ) { Text(stringResource(R.string.start_over_as_new_device)) }
    }
    if (confirming) {
        AlertDialog(
            onDismissRequest = { confirming = false },
            title = { Text(stringResource(R.string.start_over_as_new_device)) },
            text = { Text(stringResource(R.string.start_over_explainer)) },
            confirmButton = {
                TextButton(onClick = { confirming = false; onStartOver() }) {
                    Text(
                        stringResource(R.string.start_over_confirm),
                        color = MaterialTheme.colorScheme.error,
                    )
                }
            },
            dismissButton = {
                TextButton(onClick = { confirming = false }) {
                    Text(stringResource(R.string.cancel))
                }
            },
        )
    }
}
/** The relay status row's text, the desktop tray's rendering word for word:
 *  `<host> — <state>`, the host never translated, the state word from the
 *  same translation table and the separator living here. Off carries no
 *  host worth naming — the switch beside it already says which switch — so
 *  it is the localized whole-row text alone. */
@Composable private fun relayStatusLine(status: RelayStatus): String = when (status.state) {
    RelayState.Off -> stringResource(R.string.relay_state_off)
    RelayState.Connecting -> "${status.host} — " + stringResource(R.string.relay_state_connecting)
    RelayState.Connected -> "${status.host} — " + stringResource(R.string.relay_state_connected)
    RelayState.Disconnected -> "${status.host} — " + stringResource(R.string.relay_state_disconnected)
}

/**
 * The device-local relay switch (iroh-relay roadmap, decision №6), and the
 * relink row beneath it when the account can offer one.
 *
 * The switch applies to the live host immediately, persists in
 * SharedPreferences and never syncs. Off leaves same-network and direct sync
 * working.
 */
@Composable internal fun RelayRows(
    relayEnabled: Boolean,
    relayStatus: RelayStatus?,
    setRelayEnabled: (Boolean) -> Unit,
    account: AccountScreenState,
    relinkAvailable: Boolean?,
    relinkDevices: () -> Unit,
) {
    val rowColors = ListItemDefaults.colors(containerColor = Color.Transparent)
    ListItem(
        colors = rowColors,
        headlineContent = { Text(stringResource(R.string.use_relay)) },
        supportingContent = {
            Column {
                Text(stringResource(R.string.use_relay_explainer))
                // The connection as the host reads it now, refreshed by the
                // same 1 s devices poll as the device rows — `<host> —
                // <state>`, the desktop tray's rendering; Off carries no host
                // worth naming, so the localized whole-row text stands alone.
                // Absent (an old host, or none yet) shows nothing rather than
                // a guess.
                relayStatus?.let { status -> Text(relayStatusLine(status)) }
            }
        },
        trailingContent = {
            Switch(checked = relayEnabled, onCheckedChange = setRelayEnabled)
        },
    )
    if (account.showRelinkDevices(relinkAvailable)) {
        Hairline()
        ListItem(
            colors = rowColors,
            headlineContent = { Text(stringResource(
                if (account.relinkWaiting) R.string.relink_devices_waiting_state
                else R.string.relink_devices,
            )) },
            supportingContent = {
                Text(stringResource(
                    when {
                        account.relinkWaiting -> R.string.relink_devices_waiting
                        account.relinkLoading(relinkAvailable) -> R.string.relink_devices_loading
                        else -> R.string.relink_devices_explainer
                    },
                ))
            },
            trailingContent = {
                if (account.relinkWaiting) {
                    CircularProgressIndicator(Modifier.size(24.dp))
                } else {
                    TextButton(
                        enabled = account.canRelinkDevices(relinkAvailable),
                        onClick = relinkDevices,
                    ) { Text(stringResource(R.string.relink_devices_action)) }
                }
            },
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        )
    }
}

/**
 * This device and the ones it is linked to, as rows for a card.
 *
 * A column rather than a lazy list: it sits inside the Sync screen's own
 * scroll, and a phone is linked to a handful of devices, not hundreds.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable internal fun LinkedDevicesContent(
    thisDevice: LinkedDevice?,
    devices: List<LinkedDevice>,
    renameThisDevice: (String) -> Unit,
    unlink: (String) -> Unit,
    loadHistory: suspend (String, Long?) -> app.koru.mobile.services.DeviceHistoryPage,
    onOpenDocument: (DocumentId) -> Unit,
) {
    var renaming by remember { mutableStateOf(false) }
    var selectedDevice by remember { mutableStateOf<LinkedDevice?>(null) }
    var history by remember { mutableStateOf<List<DeviceStateEvent>>(emptyList()) }
    var historyNext by remember { mutableStateOf<Long?>(null) }
    var historyLoading by remember { mutableStateOf(false) }
    var historyError by remember { mutableStateOf<String?>(null) }
    val rowColors = ListItemDefaults.colors(containerColor = Color.Transparent)
    Column(Modifier.fillMaxWidth()) {
        thisDevice?.let { device ->
            ListItem(
                colors = rowColors,
                // Long-press renames this device, the way a long-press
                // renames a workspace.
                modifier = Modifier.combinedClickable(
                    onClick = {},
                    onLongClick = { renaming = true },
                ),
                leadingContent = { EntityTile(device.displayName, icon = Icons.Outlined.PhoneAndroid, size = 32.dp) },
                headlineContent = { Text(device.displayName) },
                supportingContent = {
                    Text(
                        listOfNotNull(
                            stringResource(R.string.this_device),
                            device.buildLabel,
                            stringResource(R.string.long_press_to_rename),
                        ).joinToString(" · "),
                    )
                },
            )
            Hairline()
        }
        devices.forEach { device ->
            // `getRelativeTimeSpanString` reads `Locale.getDefault()`, which
            // `AppearanceStore.applyLanguage` sets — so "3 minutes ago"
            // follows the language chosen *in Koru*, not the phone's. The
            // sentence around it has to be a resource for the same reason:
            // word order is not the same in all eight.
            // `connection` is a wire value — "direct", "relay" — and drawing
            // it as it arrived is how an English word ends up inside a
            // Japanese sentence. iOS branches on the same two; a third value
            // this build has not heard of is shown as it came rather than
            // guessed at.
            val path = when (device.connection) {
                "direct" -> stringResource(R.string.connection_direct)
                "relay" -> stringResource(R.string.connection_relay)
                else -> device.connection
            }
            val presence = when {
                device.connected && path != null ->
                    stringResource(R.string.device_online_via, path)
                device.connected -> stringResource(R.string.device_online)
                device.lastSeenMillis != null -> stringResource(
                    R.string.device_offline_last_seen,
                    DateUtils.getRelativeTimeSpanString(device.lastSeenMillis).toString(),
                )
                else -> stringResource(R.string.device_offline)
            }
            // Two devices on different peer protocol numbers do not sync: that
            // leads the line and names the side the update is on. Then the
            // relationship, then what the device runs — a device that never
            // said shows nothing rather than a guess.
            val notSyncing = when (device.updateNeededOn) {
                null -> null
                "this_device" -> stringResource(R.string.not_syncing_update_this_device)
                else -> stringResource(R.string.not_syncing_update_peer, device.displayName)
            }
            val anotherInstallation = isAnotherInstallation(thisDevice, device)
            // Both sides localized the line that base hardcoded as "via $it".
            // Ours is dev's sentence plus where to undo it, so it keeps both
            // intents: `device_via_unlink`, not `introduced_by`.
            val introduced = device.introducedBy?.let { stringResource(R.string.device_via_unlink, it) }
            val status = listOfNotNull(notSyncing, presence, introduced, device.buildLabel).joinToString(" · ")
            val sync = device.lastSyncMillis?.let {
                stringResource(
                    R.string.last_synced,
                    DateUtils.getRelativeTimeSpanString(it).toString(),
                )
            } ?: stringResource(R.string.no_state_changes)
            ListItem(
                colors = rowColors,
                modifier = Modifier.clickable { selectedDevice = device },
                leadingContent = { EntityTile(device.displayName, icon = Icons.Outlined.Devices, size = 32.dp) },
                headlineContent = {
                    Text(if (anotherInstallation) {
                        stringResource(R.string.device_another_installation, device.displayName)
                    } else device.displayName)
                },
                supportingContent = {
                    // A minor version apart in the tertiary accent (Material
                    // has no warning slot), a major apart or incompatible in
                    // the error color. The row itself is the same row.
                    val color = when (device.buildSeverity) {
                        "danger" -> MaterialTheme.colorScheme.error
                        "warning" -> MaterialTheme.colorScheme.tertiary
                        else -> Color.Unspecified
                    }
                    Text("$status\n$sync", color = color)
                },
                // A transitive device arrived through someone else's pairing, so
                // it offers no Unlink here — it disappears when the introducing
                // relationship is revoked.
                trailingContent = if (device.introducedBy == null) {
                    { TextButton(onClick = { unlink(device.deviceId) }) { Text(stringResource(R.string.unlink_device)) } }
                } else null,
            )
            Hairline()
        }
    }
    if (renaming && thisDevice != null) {
        RenameDeviceDialog(
            current = thisDevice.displayName,
            dismiss = { renaming = false },
            rename = { name ->
                renaming = false
                renameThisDevice(name)
            },
        )
    }
    selectedDevice?.let { device ->
        LaunchedEffect(device.deviceId) {
            history = emptyList()
            historyNext = null
            historyError = null
            historyLoading = true
            runCatching { loadHistory(device.deviceId, null) }
                .onSuccess { page ->
                    history = page.events
                    historyNext = page.nextBefore
                }
                .onFailure { historyError = it.message ?: "history_unavailable" }
            historyLoading = false
        }
        ModalBottomSheet(onDismissRequest = { selectedDevice = null }) {
            Column(Modifier.fillMaxWidth().padding(horizontal = KoruSpacing.xl)) {
                Text(device.displayName, style = MaterialTheme.typography.titleLarge)
                Text(
                    device.lastSyncMillis?.let {
                        stringResource(
                            R.string.last_synced,
                            DateUtils.getRelativeTimeSpanString(it).toString(),
                        )
                    } ?: stringResource(R.string.no_state_changes),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.height(KoruSpacing.md))
                if (historyLoading && history.isEmpty()) {
                    CircularProgressIndicator()
                } else if (historyError != null && history.isEmpty()) {
                    Text(
                        stringResource(R.string.history_unavailable),
                        color = MaterialTheme.colorScheme.error,
                    )
                } else if (history.isEmpty()) {
                    Text(stringResource(R.string.history_empty))
                } else {
                    val historyList = rememberLazyListState()
                    LaunchedEffect(historyList, device.deviceId) {
                        snapshotFlow {
                            Triple(
                                historyList.layoutInfo.visibleItemsInfo.lastOrNull()?.index,
                                historyNext,
                                historyLoading,
                            )
                        }
                            .distinctUntilChanged()
                            .collect { (last, before, loading) ->
                                if (before != null && last != null && last >= history.lastIndex - 2 && !loading) {
                                    historyLoading = true
                                    runCatching { loadHistory(device.deviceId, before) }
                                        .onSuccess { page ->
                                            val known = history.mapNotNull { it.eventId }.toSet()
                                            history = history + page.events.filter { it.eventId !in known }
                                            historyNext = page.nextBefore
                                        }
                                        .onFailure {
                                            historyError = it.message ?: "history_unavailable"
                                            historyNext = null
                                        }
                                    historyLoading = false
                                }
                            }
                    }
                    LazyColumn(Modifier.fillMaxWidth().heightIn(max = 440.dp), state = historyList) {
                        items(history) { event ->
                            val linkedDocument = event.documentId
                                ?.takeIf { event.kind == "document_updated" }
                            ListItem(
                                modifier = Modifier.clickable(enabled = linkedDocument != null) {
                                    selectedDevice = null
                                    onOpenDocument(DocumentId(linkedDocument!!))
                                },
                                headlineContent = { Text(deviceEventLabel(event)) },
                                supportingContent = {
                                    Text(DateUtils.getRelativeTimeSpanString(event.atMillis).toString())
                                },
                                colors = ListItemDefaults.colors(
                                    headlineColor = if (linkedDocument != null) {
                                        MaterialTheme.colorScheme.primary
                                    } else {
                                        MaterialTheme.colorScheme.onSurface
                                    },
                                ),
                            )
                            HorizontalDivider()
                        }
                        if (historyLoading) item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
                    }
                }
                Spacer(Modifier.height(KoruSpacing.xl))
            }
        }
    }
}

/** Clearing app storage creates a new physical DeviceId. A same-named peer is
 * therefore another installation, never this one resurrected from gossip. */
internal fun isAnotherInstallation(current: LinkedDevice?, peer: LinkedDevice): Boolean =
    current != null && current.deviceId != peer.deviceId && current.displayName == peer.displayName

/**
 * One history row's sentence.
 *
 * `event.kind` is the semantic value — it arrives on the wire and is what the
 * `when` branches on; the words beside it are drawn from resources and never
 * stored. The last arm is the honest gap: a kind this build has not heard of
 * is printed as its own identifier rather than as a guessed sentence, which is
 * the same choice `unsupported_block` makes.
 */
@Composable
private fun deviceEventLabel(event: DeviceStateEvent): String {
    if (event.kind == "document_updated") {
        val name = event.documentName?.takeIf { it.isNotBlank() }
            ?: stringResource(R.string.untitled)
        val updated = stringResource(R.string.event_document_updated_named, name)
        val operations = event.items
            ?.let { pluralStringResource(R.plurals.operation_count, it, it) }
            ?: return updated
        return "$updated · $operations"
    }
    if (event.kind == "catalog_reconciled" && event.detail != null) {
        return stringResource(R.string.event_catalog_reconciled_detail, event.detail)
    }
    val target = when {
        event.documentId != null -> event.documentId.take(8)
        event.workspaceId != null -> event.workspaceId.take(8)
        event.profileId != null -> event.profileId.take(8)
        event.blobHash != null -> event.blobHash.take(12)
        else -> null
    }
    val kindLabel = when (event.kind) {
        "catalog_reconciled" -> R.string.event_catalog_reconciled
        "profile_created" -> R.string.event_profile_created
        "profile_updated" -> R.string.event_profile_updated
        "workspace_created" -> R.string.event_workspace_created
        "workspace_updated" -> R.string.event_workspace_updated
        "document_created" -> R.string.event_document_created
        "document_updated" -> R.string.event_document_updated
        "blob_stored" -> R.string.event_blob_stored
        else -> null
    }
    val label = kindLabel?.let { stringResource(it) }
        ?: event.kind.replace('_', ' ').replaceFirstChar(Char::uppercase)
    return target?.let { "$label · $it" } ?: label
}

@Composable
private fun RenameDeviceDialog(current: String, dismiss: () -> Unit, rename: (String) -> Unit) {
    var value by remember { mutableStateOf(current) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(stringResource(R.string.rename_device)) },
        text = {
            OutlinedTextField(
                value = value,
                onValueChange = { value = it },
                label = { Text(stringResource(R.string.device_name)) },
                singleLine = true,
            )
        },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
        confirmButton = {
            TextButton(
                onClick = { rename(value.trim()) },
                enabled = value.isNotBlank() && value.trim() != current,
            ) { Text(stringResource(R.string.rename)) }
        },
    )
}

internal fun qrBitmap(payload: String): Bitmap {
    val matrix = QRCodeWriter().encode(payload, BarcodeFormat.QR_CODE, 720, 720)
    return Bitmap.createBitmap(matrix.width, matrix.height, Bitmap.Config.ARGB_8888).also { bitmap ->
        for (y in 0 until matrix.height) for (x in 0 until matrix.width) bitmap.setPixel(x, y, if (matrix[x, y]) android.graphics.Color.BLACK else android.graphics.Color.WHITE)
    }
}

@Composable
internal fun WorkspaceActionRow(
    label: String,
    icon: ImageVector,
    destructive: Boolean,
    onClick: () -> Unit,
) {
    val color = if (destructive) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface
    ListItem(
        headlineContent = { Text(label, color = color) },
        leadingContent = { Icon(icon, contentDescription = null, tint = color) },
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
    )
}

/** The per-Profile Cloud sync switch, with the one line that says what Koru
 *  Cloud is actually doing for this Profile underneath it. A refusal shows its
 *  stable code verbatim — it is what a person reads back to us, so translating
 *  or prettifying it would lose the only thing it is for. */
/** The one line under a Profile's Cloud sync switch, wherever that switch is
 *  drawn. Null when there is nothing further to say than off. */
@Composable
internal fun cloudSyncDetailText(detail: CloudSyncDetail): String? = when (detail) {
    is CloudSyncDetail.Idle -> null
    is CloudSyncDetail.Working -> stringResource(R.string.account_cloud_sync_working)
    is CloudSyncDetail.Complete -> stringResource(R.string.account_cloud_sync_complete)
    is CloudSyncDetail.Partial ->
        stringResource(R.string.account_cloud_sync_partial, detail.synced, detail.total)
    is CloudSyncDetail.Failed ->
        if (detail.code == "cloud_free_capacity_full") {
            stringResource(R.string.account_cloud_sync_free_full)
        } else {
            detail.code
        }
    is CloudSyncDetail.Unattached -> stringResource(R.string.account_cloud_sync_unattached)
}

@Composable
internal fun CloudSyncActionRow(
    row: app.koru.mobile.services.CloudSyncRow,
    onChange: (Boolean) -> Unit,
) {
    val detail = cloudSyncDetailText(row.detail)
    val color = if (row.interactive) {
        MaterialTheme.colorScheme.onSurface
    } else {
        MaterialTheme.colorScheme.onSurfaceVariant
    }
    ListItem(
        headlineContent = { Text(stringResource(R.string.account_cloud_sync), color = color) },
        supportingContent = detail?.let {
            {
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (row.detail is CloudSyncDetail.Failed) {
                        MaterialTheme.colorScheme.error
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
                )
            }
        },
        leadingContent = { Icon(Icons.Outlined.CloudQueue, contentDescription = null, tint = color) },
        trailingContent = {
            Switch(checked = row.on, onCheckedChange = onChange, enabled = row.interactive)
        },
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
internal fun WorkspaceDebugDialog(workspace: Workspace, dismiss: () -> Unit) {
    val context = LocalContext.current
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(workspace.displayTitle) },
        text = {
            Column {
                DebugRow(stringResource(R.string.workspace_id), workspace.id.value)
                DebugRow(stringResource(R.string.profile_id), workspace.profileId.value)
                DebugRow(
                    stringResource(R.string.archived),
                    stringResource(if (workspace.archived) R.string.yes else R.string.no),
                )
                DebugRow(
                    stringResource(R.string.deleted),
                    workspace.deletedAtMillis
                        ?.let { DateUtils.getRelativeTimeSpanString(it).toString() }
                        ?: stringResource(R.string.no),
                )
                DebugRow(
                    stringResource(R.string.modified),
                    if (workspace.modifiedAtMillis > 0) {
                        DateUtils.getRelativeTimeSpanString(workspace.modifiedAtMillis).toString()
                    } else {
                        "—"
                    },
                )
                DebugRow(stringResource(R.string.icon), workspace.icon ?: "—")
                DebugRow(stringResource(R.string.color), workspace.color ?: "—")
            }
        },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
        confirmButton = {
            TextButton(onClick = {
                (context.getSystemService(ClipboardManager::class.java))
                    .setPrimaryClip(ClipData.newPlainText("Koru workspace id", workspace.id.value))
                Toast.makeText(context, R.string.workspace_id_copied, Toast.LENGTH_SHORT).show()
            }) { Text(stringResource(R.string.copy_workspace_id)) }
        },
    )
}

@Composable
private fun DebugRow(label: String, value: String) {
    Row(Modifier.fillMaxWidth().padding(vertical = KoruSpacing.xs)) {
        Text(label, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.weight(1f))
        Text(value, style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
internal fun RenameProfileDialog(profile: Profile, dismiss: () -> Unit, rename: (String) -> Unit) {
    // Seeded with the raw name, not the display label, so a leading emoji is
    // part of what the person edits rather than something the rename drops.
    var value by remember(profile.id) { mutableStateOf(profile.displayName) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(stringResource(R.string.rename_profile)) },
        text = {
            OutlinedTextField(
                value = value,
                onValueChange = { value = it },
                label = { Text(stringResource(R.string.name_or_title)) },
                singleLine = true,
            )
        },
        confirmButton = {
            TextButton(
                onClick = { rename(value) },
                enabled = value.isNotBlank(),
            ) { Text(stringResource(R.string.rename)) }
        },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
    )
}

@Composable
internal fun RenameWorkspaceDialog(workspace: Workspace, dismiss: () -> Unit, rename: (String) -> Unit) {
    var value by remember(workspace.id) { mutableStateOf(workspace.title) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(stringResource(R.string.rename_workspace)) },
        text = {
            OutlinedTextField(
                value = value,
                onValueChange = { value = it },
                label = { Text(stringResource(R.string.name_or_title)) },
                singleLine = true,
            )
        },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
        confirmButton = {
            TextButton(
                onClick = { rename(value.trim()) },
                enabled = value.isNotBlank() && value.trim() != workspace.title,
            ) { Text(stringResource(R.string.rename)) }
        },
    )
}

@Composable
internal fun DeleteWorkspaceDialog(workspace: Workspace, dismiss: () -> Unit, delete: () -> Unit) {
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(stringResource(R.string.delete_workspace_named, workspace.title)) },
        text = { Text(stringResource(R.string.delete_workspace_message)) },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
        confirmButton = {
            TextButton(
                onClick = delete,
                colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error),
            ) { Text(stringResource(R.string.delete)) }
        },
    )
}

internal enum class WorkspaceAction {
    Rename,
    Archive,
    Unarchive,
    Delete,
    Restore,
    DebugInfo,
}

internal fun workspaceActions(workspace: Workspace): List<WorkspaceAction> = when {
    workspace.deletedAtMillis != null -> listOf(WorkspaceAction.Restore, WorkspaceAction.DebugInfo)
    workspace.archived -> listOf(WorkspaceAction.Rename, WorkspaceAction.Unarchive, WorkspaceAction.Delete, WorkspaceAction.DebugInfo)
    else -> listOf(WorkspaceAction.Rename, WorkspaceAction.Archive, WorkspaceAction.Delete, WorkspaceAction.DebugInfo)
}

@Composable
internal fun WorkspaceFilterRow(label: String, checked: Boolean, onCheckedChange: (Boolean) -> Unit) {
    ListItem(
        headlineContent = { Text(label) },
        trailingContent = { Switch(checked = checked, onCheckedChange = onCheckedChange) },
        modifier = Modifier
            .fillMaxWidth()
            .clickable { onCheckedChange(!checked) },
    )
}

@Composable
internal fun WorkspaceSortRow(label: String, selected: Boolean, onSelect: () -> Unit) {
    ListItem(
        headlineContent = { Text(label) },
        leadingContent = { RadioButton(selected = selected, onClick = null) },
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onSelect),
    )
}

internal enum class WorkspaceSort {
    LastModified,
    TitleAscending,
    TitleDescending,
}

internal fun sortWorkspaces(rows: List<Workspace>, sort: WorkspaceSort): List<Workspace> {
    val lifecycle = compareBy<Workspace> {
        when {
            it.deletedAtMillis != null -> 2
            it.archived -> 1
            else -> 0
        }
    }
    val titleAscending = compareBy<Workspace, String>(String.CASE_INSENSITIVE_ORDER) { it.title }
        .thenBy { it.title }
        .thenBy { it.id.value }
    val withinLifecycle = when (sort) {
        WorkspaceSort.LastModified -> compareByDescending<Workspace> { it.modifiedAtMillis }
            .then(titleAscending)
        WorkspaceSort.TitleAscending -> titleAscending
        WorkspaceSort.TitleDescending -> titleAscending.reversed()
    }
    return rows.sortedWith(lifecycle.then(withinLifecycle))
}

internal fun workspaceVisible(workspace: Workspace, showArchived: Boolean, showDeleted: Boolean) =
    when {
        workspace.deletedAtMillis != null -> showDeleted
        workspace.archived -> showArchived
        else -> true
    }

internal enum class DocumentProjection { Documents, Files }

internal fun documentVisible(row: DocumentSummary, projection: DocumentProjection): Boolean =
    (projection == DocumentProjection.Files) == (row.kind == "file")

/**
 * Hand an exported file to whatever app the person has for it.
 *
 * **A `content://` URI under a one-shot grant, never a path.** Koru's storage
 * is private, so a path would be unreadable to the receiver; the provider
 * vends a URI scoped to the exports directory alone, and the grant flag means
 * the chosen app may read that one file and nothing else.
 *
 * @return false when nothing on the phone handles the type, which is a
 * sentence worth saying rather than an exception worth throwing.
 */
internal fun openExportedFile(
    context: android.content.Context,
    file: java.io.File,
    mimeType: String,
    share: Boolean,
): Boolean {
    val uri = androidx.core.content.FileProvider.getUriForFile(
        context,
        context.packageName + ".fileprovider",
        file,
    )
    val type = mimeType.ifBlank { "application/octet-stream" }
    val intent = if (share) {
        android.content.Intent(android.content.Intent.ACTION_SEND)
            .setType(type)
            .putExtra(android.content.Intent.EXTRA_STREAM, uri)
    } else {
        android.content.Intent(android.content.Intent.ACTION_VIEW).setDataAndType(uri, type)
    }
    intent.addFlags(android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
    val chooser = android.content.Intent.createChooser(intent, null)
        .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
    return runCatching { context.startActivity(chooser) }.isSuccess
}

/**
 * What the desktop's context pane says about a selected file, on a phone.
 *
 * **Details before actions, and the details are facts rather than reassurance.**
 * Type and size come from the blob the file *is*; where the bytes are comes
 * from the same [BlobLoadState] the picture path already produces, so a
 * transfer held back by a metered connection says so here in the same words it
 * says everywhere else rather than looking like a file that failed.
 *
 * The blob is read when the sheet opens, not carried on every row: a list
 * should not pay for a detail one sheet shows.
 */
@Composable
internal fun FileSheetDetails(
    document: DocumentSummary,
    transfers: BlobTransferSnapshot?,
    fileDetails: suspend (DocumentSummary) -> BlobReference?,
    onOpenFile: (DocumentSummary) -> Unit,
    onShareFile: (DocumentSummary) -> Unit,
) {
    val reference by produceState<BlobReference?>(null, document.id) {
        value = runCatching { fileDetails(document) }.getOrNull()
    }
    val details = reference
    if (details != null) {
        ListItem(
            headlineContent = {
                Text(
                    stringResource(
                        R.string.file_details,
                        app.koru.mobile.services.resolveMimeType(details.mimeType, document.title)
                            .ifBlank { stringResource(R.string.file_type_unknown) },
                        android.text.format.Formatter.formatShortFileSize(
                            androidx.compose.ui.platform.LocalContext.current,
                            details.size,
                        ),
                    ),
                )
            },
            supportingContent = { FileWhereabouts(transfers) },
            leadingContent = {
                Icon(Icons.AutoMirrored.Outlined.InsertDriveFile, contentDescription = null)
            },
        )
    }
    // Offered while the details are still loading: the export waits for the
    // bytes itself, so tapping early is a slower open rather than a failure.
    WorkspaceActionRow(
        label = stringResource(R.string.open_file),
        icon = Icons.Outlined.OpenInNew,
        destructive = false,
        onClick = { onOpenFile(document) },
    )
    WorkspaceActionRow(
        label = stringResource(R.string.share_file),
        icon = Icons.Outlined.Share,
        destructive = false,
        onClick = { onShareFile(document) },
    )
}

/**
 * Whether opening this file will have to fetch it, and what is holding that up.
 *
 * **Deliberately not `observeBlob`.** That answers with the bytes, so asking it
 * where a video is would download the video to draw a caption — the exact cost
 * `export` exists to avoid. The Workspace's transfer status is integers the
 * engine already holds, and the one thing worth saying before somebody taps
 * *Open* is whether transfers are moving at all.
 *
 * It is a Workspace-wide answer, not a per-file one. Saying "on this device"
 * about *this* blob needs a presence probe the host does not expose yet, and
 * guessing it from a count would be a sentence that is sometimes wrong.
 */
@Composable
private fun FileWhereabouts(transfers: BlobTransferSnapshot?) {
    val hold = transfers?.pendingReason.orEmpty()
    val text = when {
        hold.isEmpty() -> stringResource(R.string.file_opens_from_cloud)
        else -> stringResource(R.string.file_transfers_held, hold)
    }
    Text(text, style = MaterialTheme.typography.bodySmall)
}

@Composable
internal fun RenameDocumentDialog(
    document: DocumentSummary,
    dismiss: () -> Unit,
    rename: (String) -> Unit,
) {
    var value by remember(document.id) { mutableStateOf(document.title) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(stringResource(R.string.rename_document)) },
        text = {
            OutlinedTextField(
                value = value,
                onValueChange = { value = it },
                label = { Text(stringResource(R.string.name_or_title)) },
                singleLine = true,
            )
        },
        dismissButton = { TextButton(onClick = dismiss) { Text(stringResource(R.string.cancel)) } },
        confirmButton = {
            TextButton(
                onClick = { rename(value.trim()) },
                enabled = value.isNotBlank() && value.trim() != document.title,
            ) { Text(stringResource(R.string.rename)) }
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable private fun ShareDestinationScreen(
    state: ShareUiState,
    profiles: List<Profile>,
    workspaces: List<Workspace>,
    recentWorkspaces: List<Workspace>,
    onSelectProfile: (ProfileId) -> Unit,
    onNameChange: (Int, String) -> Unit,
    onNoteChange: (Int, String) -> Unit,
    onSave: (WorkspaceId) -> Unit,
    onFinish: () -> Unit,
) {
    BackHandler(onBack = onFinish)
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.save_to_koru)) },
                navigationIcon = { TextButton(onClick = onFinish) { Text(stringResource(R.string.cancel)) } },
            )
        },
    ) { padding ->
        when {
            state.receiving -> Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) {
                CircularProgressIndicator()
            }
            state.savedFiles.isNotEmpty() -> Column(
                Modifier.fillMaxSize().padding(padding).padding(KoruSpacing.xl),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(stringResource(R.string.saved_to_files), style = MaterialTheme.typography.headlineSmall)
                Spacer(Modifier.height(KoruSpacing.sm))
                Text(
                    pluralStringResource(R.plurals.saved_file_count, state.savedFiles.size, state.savedFiles.size),
                    style = MaterialTheme.typography.bodyLarge,
                )
                Spacer(Modifier.height(KoruSpacing.lg))
                Button(onClick = onFinish) { Text(stringResource(R.string.done)) }
            }
            state.pending != null -> {
                val files = state.pending.files
                // The recorded destinations that are still real: the workspace
                // exists in the live inventory, is neither archived nor
                // deleted, and the recorded profile still owns it.
                val recents = state.recents.mapNotNull { recent ->
                    val workspace = recentWorkspaces.firstOrNull { it.id == recent.workspaceId }
                        ?: return@mapNotNull null
                    if (workspace.profileId != recent.profileId || workspace.archived || workspace.deletedAtMillis != null) {
                        return@mapNotNull null
                    }
                    val profile = profiles.firstOrNull { it.id == recent.profileId }
                        ?: return@mapNotNull null
                    Triple(profile, workspace, recent)
                }
                LazyColumn(
                    Modifier.fillMaxSize().padding(padding),
                    contentPadding = PaddingValues(KoruSpacing.md),
                    verticalArrangement = Arrangement.spacedBy(KoruSpacing.xs),
                ) {
                    if (recents.isNotEmpty()) {
                        item {
                            Text(stringResource(R.string.recent_destinations), style = MaterialTheme.typography.titleMedium)
                        }
                        items(recents, key = { "recent-${it.third.workspaceId.value}" }) { (profile, workspace, recent) ->
                            // One tap saves — that is the section's point. The
                            // profile is selected first because saving checks
                            // the workspace against it.
                            val save = {
                                onSelectProfile(recent.profileId)
                                onSave(recent.workspaceId)
                            }
                            ListItem(
                                headlineContent = { Text(workspace.title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                supportingContent = { Text(profile.displayLabel, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                trailingContent = {
                                    Button(onClick = save, enabled = !state.saving && workspace.openability.canOpen) {
                                        Text(stringResource(R.string.save))
                                    }
                                },
                                modifier = Modifier.fillMaxWidth().clickable(enabled = !state.saving && workspace.openability.canOpen) { save() },
                            )
                        }
                        item { Spacer(Modifier.height(KoruSpacing.md)) }
                    }
                    item {
                        Text(
                            pluralStringResource(R.plurals.shared_file_count, files.size, files.size),
                            style = MaterialTheme.typography.titleMedium,
                        )
                    }
                    // Every item's save name and optional note are editable,
                    // prefilled with the reader's defaults. Unkeyed on purpose:
                    // an edit changes the name, and a name key would recreate
                    // the field and drop the keyboard focus mid-word.
                    items(files.size) { index ->
                        OutlinedTextField(
                            value = state.names.getOrElse(index) { files[index].name },
                            onValueChange = { onNameChange(index, it) },
                            label = { Text(stringResource(R.string.name_or_title)) },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Spacer(Modifier.height(KoruSpacing.xs))
                        OutlinedTextField(
                            value = state.notes.getOrElse(index) { files[index].note.orEmpty() },
                            onValueChange = { onNoteChange(index, it) },
                            label = { Text(stringResource(R.string.note_optional)) },
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    item {
                        Spacer(Modifier.height(KoruSpacing.md))
                        Text(stringResource(R.string.choose_profile), style = MaterialTheme.typography.titleMedium)
                    }
                    items(profiles, key = { it.id.value }) { profile ->
                        ListItem(
                            headlineContent = { Text(profile.displayName) },
                            leadingContent = { RadioButton(state.selectedProfileId == profile.id, { onSelectProfile(profile.id) }) },
                            modifier = Modifier.fillMaxWidth(),
                            trailingContent = { TextButton(onClick = { onSelectProfile(profile.id) }) { Text(stringResource(R.string.select)) } },
                        )
                    }
                    if (profiles.isEmpty()) item { Text(stringResource(R.string.no_profiles_for_share)) }
                    if (state.selectedProfileId != null) {
                        item {
                            Spacer(Modifier.height(KoruSpacing.md))
                            Text(stringResource(R.string.choose_workspace), style = MaterialTheme.typography.titleMedium)
                        }
                        items(workspaces.filter { it.openability.canOpen }, key = { it.id.value }) { workspace ->
                            ListItem(
                                headlineContent = { Text(workspace.title) },
                                trailingContent = {
                                    Button(onClick = { onSave(workspace.id) }, enabled = !state.saving && workspace.openability.canOpen) {
                                        Text(stringResource(R.string.save))
                                    }
                                },
                            )
                        }
                        if (workspaces.isEmpty()) item { Text(stringResource(R.string.no_workspaces_for_share)) }
                        if (state.saving) item {
                            Box(Modifier.fillMaxWidth().padding(KoruSpacing.md), contentAlignment = Alignment.Center) {
                                CircularProgressIndicator()
                            }
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable private fun DiagnosticsScreen(state: AppUiState, implementation: String, account: app.koru.mobile.services.AccountDiagnostics, onBack: () -> Unit) {
    val configuration = LocalConfiguration.current
    Scaffold(topBar = { KoruTopBar(stringResource(R.string.developer), onBack) }) { padding ->
        val values = listOf(
            stringResource(R.string.platform) to "Android ${android.os.Build.VERSION.RELEASE}",
            stringResource(R.string.app_version) to "${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE})",
            stringResource(R.string.contract_version) to "koru.v1",
            stringResource(R.string.active_profile) to (state.activeProfileId?.value ?: "—"),
            stringResource(R.string.active_workspace) to (state.activeWorkspaceId?.value ?: "—"),
            stringResource(R.string.active_document) to (state.activeDocumentId?.value ?: "—"),
            stringResource(R.string.locale) to configuration.locales[0].toLanguageTag(),
            stringResource(R.string.service_implementation) to implementation,
            stringResource(R.string.account_worker) to listOfNotNull(account.stage, account.enrollment, account.profileId,
                account.failure, account.retryAtMillis?.toString(), account.enrollmentFailure, account.enrollmentRetryAtMillis?.toString(),
                account.enrollments.takeIf { it.isNotEmpty() }?.joinToString("; ") { row ->
                    listOfNotNull(row.profileId, row.stage, row.failure, row.retryAtMillis?.toString()).joinToString(" · ") },
                if (account.stage == "signed_out") stringResource(R.string.account_sign_in_again) else null).joinToString(" · "),
        )
        LazyColumn(Modifier.padding(padding)) { items(values) { (label, value) -> ListItem(headlineContent = { Text(label) }, supportingContent = { Text(value) }); HorizontalDivider() } }
    }
}

@Composable private fun localizedFailure(failure: AppFailure) = when (failure.code) {
    AppErrorCode.BlobHeld -> failure.message.orEmpty().let { code ->
        stringResource(app.koru.mobile.services.blobHeldMessage(code), code)
    }
    else -> localizedError(failure.code)
}

@Composable private fun localizedError(code: AppErrorCode) = when (code) {
    AppErrorCode.NotFound -> stringResource(R.string.error_not_found)
    AppErrorCode.PermissionDenied -> stringResource(R.string.error_permission)
    AppErrorCode.Unavailable -> stringResource(R.string.error_unavailable)
    AppErrorCode.InvalidData -> stringResource(R.string.error_invalid)
    AppErrorCode.Unsupported -> stringResource(R.string.error_unsupported)
    AppErrorCode.WorkspaceUpdateNeeded -> stringResource(R.string.workspace_update_needed)
    AppErrorCode.Unknown -> stringResource(R.string.error_unknown)
    AppErrorCode.BlobHeld -> stringResource(R.string.error_unavailable)
}
