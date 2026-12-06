// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.widget.Toast
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.CloudQueue
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material.icons.outlined.PhoneAndroid
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.koru.mobile.R
import app.koru.mobile.domain.Profile
import app.koru.mobile.domain.ProfileId
import app.koru.mobile.services.AccountIntent
import app.koru.mobile.services.AccountPhase
import app.koru.mobile.services.AccountScreenState
import app.koru.mobile.services.DeviceLinkState
import app.koru.mobile.services.PairingOffer
import app.koru.mobile.services.ProfileEnrollment
import app.koru.mobile.services.linkingBlocked
import app.koru.mobile.ui.theme.KoruRadius
import app.koru.mobile.ui.theme.KoruTokens

/**
 * First launch: one choice, then one page for whichever was chosen, then
 * *Ready*.
 *
 * The choice is between an account and none, and neither is a lesser Koru:
 * the offline path links a computer and syncs directly, with no account at
 * all. The same sign-in and link pages are reused later from the Sync page,
 * which is why neither of them knows it is part of a first launch — the
 * navigation graph decides where each one leads.
 */

/** Which door somebody came through, so *Ready* can say what is happening. */
internal enum class ReadyPath(val key: String) {
    Cloud("cloud"),
    Linked("linked");

    companion object {
        fun fromKey(value: String?) = entries.firstOrNull { it.key == value } ?: Linked
    }
}

/** What one profile is doing on its way to this phone. */
internal enum class ReadyState { Waiting, Syncing, Arriving, Done, Failed, OnPhone, NotOnPhone }

internal data class ReadyRow(val id: ProfileId, val name: String, val state: ReadyState)

/**
 * The profiles *Ready* lists, each with the one word that is true of it.
 *
 * An enrollment that completed is **trust, not proof content has arrived**:
 * a profile is `Done` only once the Store holds it, and `Arriving` until
 * then. With no enrollment at all it is simply here or not here.
 */
internal fun readyRows(path: ReadyPath, account: AccountScreenState, local: List<Profile>): List<ReadyRow> {
    if (path == ReadyPath.Linked) return local.map { ReadyRow(it.id, it.displayLabel, ReadyState.OnPhone) }
    return account.profiles.map { profile ->
        val here = profile.local || local.any { it.id == profile.id }
        val state = when (account.enrollments.firstOrNull { it.id == profile.id }?.state) {
            ProfileEnrollment.Enrolling -> ReadyState.Syncing
            ProfileEnrollment.Waiting -> ReadyState.Waiting
            ProfileEnrollment.Failed -> ReadyState.Failed
            ProfileEnrollment.Complete -> if (here) ReadyState.Done else ReadyState.Arriving
            ProfileEnrollment.Idle, null -> if (here) ReadyState.OnPhone else ReadyState.NotOnPhone
        }
        ReadyRow(profile.id, profile.name, state)
    }
}

/**
 * Whether *Ready* should offer to bring every profile down in one tap.
 *
 * Only while nothing has been chosen yet and something is still missing —
 * after that the Account page is where a selection is changed, because
 * narrowing one removes Profiles and that deserves its own page.
 */
internal fun offersSyncAll(path: ReadyPath, account: AccountScreenState): Boolean =
    path == ReadyPath.Cloud && account.canChoose && account.enrollments.isEmpty() &&
        account.profiles.any { !it.local }

/**
 * A single-purpose page: what it is about at the top, what to do about it at
 * the foot, and room in between on a tall phone. It scrolls rather than clips
 * when the type is large or the phone is short.
 */
@Composable
private fun OnboardingPage(
    onBack: (() -> Unit)?,
    top: @Composable ColumnScope.() -> Unit,
    bottom: @Composable ColumnScope.() -> Unit,
) {
    BoxWithConstraints(
        Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surface).systemBarsPadding().imePadding(),
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .heightIn(min = maxHeight)
                .padding(start = 24.dp, end = 24.dp, top = if (onBack != null) 4.dp else 40.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.SpaceBetween,
        ) {
            Column {
                if (onBack != null) {
                    Box(Modifier.offset(x = (-12).dp)) { BackButton(onBack) }
                    Spacer(Modifier.height(8.dp))
                }
                top()
            }
            Column(Modifier.padding(top = 24.dp), content = bottom)
        }
    }
}

@Composable
private fun PageTitle(text: String) {
    Text(text, Modifier.semantics { heading() }, style = KoruTokens.type.pageTitle)
}

@Composable
private fun PageBody(text: String) {
    Text(text, Modifier.padding(top = 8.dp), style = KoruTokens.type.body, color = KoruTokens.colors.textSecondary)
}

@Composable
internal fun WelcomeScreen(accountAvailable: Boolean, onCloud: () -> Unit, onOffline: () -> Unit) {
    OnboardingPage(
        onBack = null,
        top = {
            Box(
                Modifier.size(56.dp).clip(RoundedCornerShape(16.dp)).background(KoruTokens.colors.brandContainer),
                contentAlignment = Alignment.Center,
            ) {
                // The launcher's own foreground. It is drawn for an adaptive
                // icon, so the mark sits inside a wide safe margin; scaling it
                // up is what makes it fill a plain tile.
                Image(
                    painterResource(R.drawable.ic_launcher_foreground),
                    contentDescription = null,
                    modifier = Modifier.fillMaxSize().scale(1.5f),
                )
            }
            Text(
                stringResource(R.string.welcome_title),
                Modifier.padding(top = 24.dp).semantics { heading() },
                style = KoruTokens.type.hero,
            )
            Text(
                stringResource(R.string.welcome_body),
                Modifier.padding(top = 10.dp),
                style = KoruTokens.type.body,
                color = KoruTokens.colors.textSecondary,
            )
        },
        bottom = {
            SectionLabel(stringResource(R.string.welcome_choose), Modifier.padding(bottom = 12.dp))
            StartOption(
                icon = Icons.Outlined.CloudQueue,
                title = stringResource(R.string.welcome_cloud_title),
                body = stringResource(if (accountAvailable) R.string.welcome_cloud_body else R.string.account_unavailable),
                recommended = accountAvailable,
                enabled = accountAvailable,
                onClick = onCloud,
            )
            Spacer(Modifier.height(12.dp))
            StartOption(
                icon = Icons.Outlined.PhoneAndroid,
                title = stringResource(R.string.welcome_offline_title),
                body = stringResource(R.string.welcome_offline_body),
                recommended = false,
                enabled = true,
                onClick = onOffline,
            )
            Text(
                stringResource(R.string.welcome_note),
                Modifier.fillMaxWidth().padding(top = 20.dp),
                style = KoruTokens.type.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        },
    )
}

/** One of the two ways to start. The recommended one wears the accent. */
@Composable
private fun StartOption(
    icon: ImageVector,
    title: String,
    body: String,
    recommended: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    val accent = MaterialTheme.colorScheme.primary
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(KoruRadius.card))
            .background(if (recommended) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface)
            .border(
                BorderStroke(1.5.dp, if (recommended) accent else MaterialTheme.colorScheme.outline),
                RoundedCornerShape(KoruRadius.card),
            )
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .alpha(if (enabled) 1f else 0.6f)
            .padding(16.dp),
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(
            Modifier
                .size(40.dp)
                .clip(RoundedCornerShape(KoruRadius.field))
                .background(if (recommended) accent else MaterialTheme.colorScheme.secondaryContainer),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                icon,
                contentDescription = null,
                tint = if (recommended) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface,
                modifier = Modifier.size(22.dp),
            )
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(title, style = KoruTokens.type.cardTitle)
            if (recommended) {
                Pill(
                    stringResource(R.string.welcome_recommended),
                    containerColor = accent.copy(alpha = 0.16f),
                    contentColor = MaterialTheme.colorScheme.onPrimaryContainer,
                )
            }
            Text(body, style = KoruTokens.type.bodySmall.copy(lineHeight = KoruTokens.type.body.lineHeight), color = KoruTokens.colors.textSecondary)
        }
    }
}

/**
 * Sign in to Koru Cloud, with the account's whole journey on one page: the
 * providers, the wait, the question a brand-new account is asked, and what
 * went wrong when something did.
 *
 * A projection of the application-owned account worker, exactly as the
 * Account page is. The design shows an email code; the phone's host has no
 * email journey yet (`AccountPresentation` refuses the intent), so the two
 * providers it does have are what this page offers.
 */
@Composable
internal fun SignInScreen(state: AccountScreenState, onAction: (AccountIntent) -> Unit, onBack: () -> Unit) {
    val progressLabel = accountProgressLabel(state)
    OnboardingPage(
        onBack = onBack,
        top = {
            PageTitle(stringResource(R.string.signin_title))
            PageBody(stringResource(R.string.signin_body))
            Spacer(Modifier.height(28.dp))
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (!state.capable) {
                    Text(stringResource(R.string.account_unavailable), style = KoruTokens.type.body)
                }
                if (state.canSignIn) {
                    KoruPrimaryButton(stringResource(R.string.account_google), onClick = { onAction(AccountIntent.SignIn) })
                    AppleSignInButton(onClick = { onAction(AccountIntent.SignInWithApple) })
                    KoruSecondaryButton(stringResource(R.string.account_email), onClick = { onAction(AccountIntent.SignInWithEmail) })
                }
                if (state.phase == AccountPhase.AwaitingCreation) {
                    Column(
                        Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(stringResource(R.string.account_creation_title), style = KoruTokens.type.cardTitle)
                        Text(stringResource(R.string.account_creation_body), style = KoruTokens.type.body, color = KoruTokens.colors.textSecondary)
                        KoruPrimaryButton(
                            stringResource(R.string.account_creation_confirm),
                            onClick = { onAction(AccountIntent.ConfirmCreation) },
                            enabled = state.canDecideCreation,
                        )
                        KoruSecondaryButton(
                            stringResource(R.string.account_creation_cancel),
                            onClick = { onAction(AccountIntent.CancelCreation) },
                            enabled = state.canDecideCreation,
                        )
                    }
                }
                if (state.working || state.pending != null) {
                    Column(Modifier.semantics { liveRegion = LiveRegionMode.Polite }, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            if (state.pending == AccountIntent.Cancel) stringResource(R.string.account_cancel_pending) else progressLabel,
                            style = KoruTokens.type.body,
                        )
                        LinearProgressIndicator(Modifier.fillMaxWidth().semantics { contentDescription = progressLabel })
                    }
                }
                if (state.failure != null || state.phase == AccountPhase.Failed) {
                    Text(
                        accountFailureText(state),
                        Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        style = KoruTokens.type.body,
                        color = MaterialTheme.colorScheme.error,
                    )
                    if (state.phase == AccountPhase.Failed && state.retryAllowedForFailure) {
                        TextButton(enabled = state.canRetry, onClick = { onAction(AccountIntent.Retry) }) {
                            Text(stringResource(R.string.account_retry))
                        }
                    }
                }
                if (state.retryAtMillis != null) {
                    Text(stringResource(R.string.account_retry_scheduled), style = KoruTokens.type.bodySmall)
                }
                if (state.canCancel) {
                    TextButton(onClick = { onAction(AccountIntent.Cancel) }) { Text(stringResource(R.string.account_cancel)) }
                }
            }
        },
        bottom = { InfoNote(Icons.Outlined.Lock, stringResource(R.string.signin_note)) },
    )
}

/** Apple's Human Interface Guidelines button: black with a white mark and the
 *  title "Sign in with Apple", or white with a black mark on a dark screen. */
@Composable
private fun AppleSignInButton(onClick: () -> Unit) {
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f
    Button(
        onClick = onClick,
        modifier = Modifier.fillMaxWidth().heightIn(min = TouchTarget),
        shape = RoundedCornerShape(KoruRadius.control),
        colors = ButtonDefaults.buttonColors(
            containerColor = if (dark) Color.White else Color.Black,
            contentColor = if (dark) Color.Black else Color.White,
        ),
    ) {
        Icon(painterResource(R.drawable.ic_apple_logo), contentDescription = null, modifier = Modifier.size(ButtonDefaults.IconSize))
        Spacer(Modifier.size(ButtonDefaults.IconSpacing))
        Text(stringResource(R.string.account_apple), style = KoruTokens.type.button)
    }
}

/** The three ways two devices are linked, as the page's segmented choice. */
private enum class LinkMode { Scan, Code, Show }

/**
 * Link this phone and another device.
 *
 * Scanning the computer's code is the first way because it is the one with
 * nothing to type. Typing a code is the second. The third turns it around —
 * this phone shows a code for the other device to take — and is what somebody
 * linking a second phone uses, since neither side has a computer's screen.
 *
 * [onSkip] is offered on a first launch only: a person with no computer at
 * hand still gets into the app, and can link from the Sync page later.
 */
@Composable
internal fun LinkScreen(
    state: DeviceLinkState,
    onBack: () -> Unit,
    onLink: (String) -> Unit,
    startPairing: suspend () -> PairingOffer,
    cancelPairing: () -> Unit,
    onResetIdentity: () -> Unit,
    onSkip: (() -> Unit)?,
) {
    var mode by rememberSaveable { mutableStateOf(LinkMode.Scan) }
    var code by rememberSaveable { mutableStateOf("") }
    // `linkingBlocked` covers Linking and Unavailable as well as the identity
    // mismatch (ADR-413's guard), so it is the one condition rather than a
    // second spelling of part of it.
    val blocked = state.linkingBlocked
    val scan = rememberQrScan(enabled = !blocked, onScanned = onLink)
    OnboardingPage(
        onBack = onBack,
        top = {
            PageTitle(stringResource(R.string.link_page_title))
            PageBody(stringResource(R.string.link_page_body))
            // Above the choice rather than inside one mode: the mismatch is a
            // fact about the whole page — none of the three can do its job
            // while it holds.
            if (state is DeviceLinkState.IdentityMismatch) {
                Spacer(Modifier.height(16.dp))
                Box(Modifier.clip(RoundedCornerShape(KoruRadius.card))) { IdentityMismatchBanner(onResetIdentity) }
            }
            if (state is DeviceLinkState.Unavailable) {
                Text(
                    stringResource(R.string.native_unavailable),
                    Modifier.padding(top = 16.dp),
                    style = KoruTokens.type.body,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            Spacer(Modifier.height(24.dp))
            when (mode) {
                LinkMode.Scan -> ScanFrame(scan, enabled = !blocked)
                LinkMode.Code -> Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    OutlinedTextField(
                        value = code,
                        onValueChange = { code = it },
                        label = { Text(stringResource(R.string.link_code_label)) },
                        placeholder = { Text(stringResource(R.string.link_code_placeholder)) },
                        singleLine = true,
                        shape = RoundedCornerShape(KoruRadius.control),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    KoruPrimaryButton(
                        stringResource(R.string.link_device),
                        onClick = { onLink(code) },
                        enabled = code.isNotBlank() && !blocked,
                    )
                }
                LinkMode.Show -> PairingOfferPanel(startPairing, cancelPairing)
            }
            if (state is DeviceLinkState.Linking) {
                Column(Modifier.padding(top = 12.dp).semantics { liveRegion = LiveRegionMode.Polite }) {
                    Text(stringResource(R.string.linking_device), style = KoruTokens.type.bodySmall)
                    LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 6.dp))
                }
            }
            Spacer(Modifier.height(16.dp))
            KoruSegmented(
                options = listOf(
                    stringResource(R.string.scan_qr),
                    stringResource(R.string.enter_link_code),
                    stringResource(R.string.link_mode_show),
                ),
                selected = mode.ordinal,
                onSelect = { mode = LinkMode.entries[it] },
            )
            Spacer(Modifier.height(16.dp))
            InfoNote(Icons.Outlined.Computer, stringResource(R.string.link_where))
        },
        bottom = {
            if (onSkip != null) {
                KoruSecondaryButton(stringResource(R.string.link_skip), onClick = onSkip)
                Text(
                    stringResource(R.string.link_skip_note),
                    Modifier.fillMaxWidth().padding(top = 10.dp),
                    style = KoruTokens.type.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            }
        },
    )
}

/**
 * The dark frame that opens the scanner. It is a button drawn as a viewfinder
 * rather than a live camera, because the scanner is the system's own page.
 */
@Composable
private fun ScanFrame(scan: QrScan, enabled: Boolean) {
    val waiting = scan.busy && scan.preparing
    val label = stringResource(if (waiting) R.string.qr_preparing else R.string.link_scan_hint)
    Column {
        Box(
            Modifier
                .fillMaxWidth()
                .height(240.dp)
                .clip(RoundedCornerShape(18.dp))
                .background(Color(0xFF1C1C1E))
                .clickable(enabled = enabled && !scan.busy, onClickLabel = stringResource(R.string.scan_qr), role = Role.Button, onClick = scan.start),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                Modifier.size(150.dp).border(BorderStroke(3.dp, Color.White.copy(alpha = 0.9f)), RoundedCornerShape(14.dp)),
                contentAlignment = Alignment.Center,
            ) {
                if (waiting) CircularProgressIndicator(color = Color.White) else Icon(
                    Icons.Outlined.QrCodeScanner,
                    contentDescription = null,
                    tint = Color.White.copy(alpha = if (enabled) 0.9f else 0.4f),
                    modifier = Modifier.size(44.dp),
                )
            }
            Text(
                label,
                Modifier.align(Alignment.BottomCenter).padding(horizontal = 16.dp, vertical = 14.dp),
                style = KoruTokens.type.bodySmall,
                color = Color(0xFFE6E6E6),
                textAlign = TextAlign.Center,
            )
        }
        if (waiting) {
            TextButton(onClick = scan.cancel) { Text(stringResource(R.string.cancel)) }
        }
        if (scan.failed) {
            Text(
                stringResource(R.string.qr_unavailable),
                Modifier.padding(top = 8.dp),
                style = KoruTokens.type.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        }
    }
}

/**
 * This phone's own link code, as a QR and as text, for another device to take.
 * The offer is asked for when this panel appears and withdrawn when it leaves.
 */
@Composable
private fun PairingOfferPanel(startPairing: suspend () -> PairingOffer, cancelPairing: () -> Unit) {
    val context = LocalContext.current
    var offer by remember { mutableStateOf<PairingOffer?>(null) }
    var offerError by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
    LaunchedEffect(attempt) {
        runCatching { startPairing() }
            .onSuccess { offer = it; offerError = null }
            .onFailure { offerError = it.message ?: "unknown_error" }
    }
    DisposableEffect(Unit) { onDispose { cancelPairing() } }
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
        Text(stringResource(R.string.scan_this_code), style = KoruTokens.type.body, textAlign = TextAlign.Center)
        Spacer(Modifier.height(16.dp))
        val current = offer
        val error = offerError
        when {
            current != null -> {
                Image(
                    remember(current.payload) { qrBitmap(current.payload) }.asImageBitmap(),
                    stringResource(R.string.device_link_qr),
                    Modifier.size(220.dp).clip(RoundedCornerShape(KoruRadius.field)),
                )
                Spacer(Modifier.height(12.dp))
                KoruSecondaryButton(stringResource(R.string.copy_link_code), onClick = {
                    // The clip's *label* is a debugging aid the system shows
                    // in the clipboard editor, not a sentence anybody reads in
                    // Koru — it stays English on purpose, like a log line. The
                    // QR keeps the https://koru.do/link-device# link so a
                    // camera opens Koru; the clipboard gets the code alone.
                    context.getSystemService(ClipboardManager::class.java)
                        .setPrimaryClip(ClipData.newPlainText("Koru device link", current.payload.substringAfter('#')))
                    Toast.makeText(context, R.string.code_copied, Toast.LENGTH_SHORT).show()
                })
                // The count goes through the resource rather than a Kotlin
                // template, so the digits are the language's:
                // `Resources.getString` formats against the configuration's
                // locale and `"$n"` never does.
                Text(
                    pluralStringResource(R.plurals.code_expires_in, current.expiresInSeconds, current.expiresInSeconds),
                    Modifier.padding(top = 8.dp),
                    style = KoruTokens.type.caption,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            error != null -> {
                Text(
                    stringResource(R.string.link_code_failed, error),
                    style = KoruTokens.type.body,
                    color = MaterialTheme.colorScheme.error,
                    textAlign = TextAlign.Center,
                )
                TextButton(onClick = {
                    offerError = null
                    attempt += 1
                }) { Text(stringResource(R.string.try_again)) }
            }
            else -> CircularProgressIndicator()
        }
    }
}

/**
 * *You're all set*: what was connected, the profiles involved and what each is
 * doing, and the way into the app. Nothing here has to finish first — the
 * rest syncs in the background.
 */
@Composable
internal fun ReadyScreen(
    path: ReadyPath,
    account: AccountScreenState,
    localProfiles: List<Profile>,
    peerName: String?,
    onSyncAll: () -> Unit,
    onRefresh: () -> Unit,
    onChoose: () -> Unit,
    onOpen: () -> Unit,
) {
    val rows = readyRows(path, account, localProfiles)
    val syncAll = offersSyncAll(path, account)
    val colors = KoruTokens.colors
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    OnboardingPage(
        onBack = null,
        top = {
            Box(
                Modifier.size(56.dp).clip(CircleShape).background(colors.successContainer),
                contentAlignment = Alignment.Center,
            ) { Icon(Icons.Outlined.Check, contentDescription = null, tint = colors.success, modifier = Modifier.size(28.dp)) }
            Spacer(Modifier.height(24.dp))
            PageTitle(stringResource(R.string.ready_title))
            PageBody(
                when {
                    path == ReadyPath.Cloud -> stringResource(R.string.ready_cloud_body)
                    peerName.isNullOrBlank() -> stringResource(R.string.ready_linked_body_unnamed)
                    else -> stringResource(R.string.ready_linked_body, peerName)
                },
            )
            Spacer(Modifier.height(28.dp))
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(KoruRadius.card))
                    .border(BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant), RoundedCornerShape(KoruRadius.card))
                    .semantics { liveRegion = LiveRegionMode.Polite },
            ) {
                Text(
                    stringResource(if (path == ReadyPath.Cloud) R.string.ready_profiles else R.string.ready_on_phone),
                    Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainer).padding(horizontal = 16.dp, vertical = 12.dp),
                    style = KoruTokens.type.sectionLabel.copy(letterSpacing = KoruTokens.type.meta.letterSpacing),
                    color = muted,
                )
                Hairline()
                when {
                    rows.isNotEmpty() -> rows.forEachIndexed { index, row ->
                        if (index > 0) Hairline()
                        ReadyProfileRow(row)
                    }
                    path == ReadyPath.Linked -> ReadyMessage(stringResource(R.string.ready_linked_empty))
                    !account.profilesLoaded -> {
                        ReadyMessage(stringResource(R.string.account_loading_profiles))
                        if (account.pending == null && !account.switchPending) {
                            TextButton(onClick = onRefresh, modifier = Modifier.padding(horizontal = 8.dp)) {
                                Text(stringResource(R.string.account_refresh_profiles))
                            }
                        }
                    }
                    else -> ReadyMessage(stringResource(R.string.account_empty))
                }
            }
            Text(
                stringResource(R.string.ready_note),
                Modifier.padding(top = 12.dp),
                style = KoruTokens.type.bodySmall,
                color = muted,
            )
        },
        bottom = {
            if (syncAll) {
                KoruPrimaryButton(stringResource(R.string.ready_sync_all), onClick = onSyncAll)
                TextButton(onClick = onChoose, modifier = Modifier.fillMaxWidth()) {
                    Text(stringResource(R.string.account_choose), style = KoruTokens.type.rowStrong)
                }
                KoruSecondaryButton(stringResource(R.string.ready_open), onClick = onOpen)
            } else {
                KoruPrimaryButton(stringResource(R.string.ready_open), onClick = onOpen)
            }
        },
    )
}

@Composable
private fun ReadyMessage(text: String) {
    Text(
        text,
        Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
        style = KoruTokens.type.body,
        color = KoruTokens.colors.textSecondary,
    )
}

@Composable
private fun ReadyProfileRow(row: ReadyRow) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val word = stringResource(
        when (row.state) {
            ReadyState.Waiting -> R.string.ready_state_waiting
            ReadyState.Syncing -> R.string.ready_state_syncing
            ReadyState.Arriving -> R.string.ready_state_arriving
            ReadyState.Done -> R.string.ready_state_done
            ReadyState.Failed -> R.string.ready_state_failed
            ReadyState.OnPhone -> R.string.ready_on_phone
            ReadyState.NotOnPhone -> R.string.ready_state_not_here
        },
    )
    val name = row.name.ifBlank { stringResource(R.string.account_profile_unnamed) }
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        EntityTile(label = name, size = 32.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(name, Modifier.weight(1f), style = KoruTokens.type.rowStrong, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    word,
                    style = KoruTokens.type.meta,
                    color = if (row.state == ReadyState.Failed) MaterialTheme.colorScheme.error else muted,
                    maxLines = 1,
                )
            }
            // A bar that is full, moving or empty. There is no percentage to
            // draw: the host reports a profile's stage, not how far along it is.
            val bar = Modifier.fillMaxWidth().height(4.dp).clip(CircleShape)
            when (row.state) {
                ReadyState.Done, ReadyState.OnPhone ->
                    Box(bar.background(MaterialTheme.colorScheme.primary))
                ReadyState.Syncing, ReadyState.Arriving ->
                    LinearProgressIndicator(bar, trackColor = MaterialTheme.colorScheme.surfaceContainerHighest)
                ReadyState.Waiting, ReadyState.Failed, ReadyState.NotOnPhone ->
                    Box(bar.background(MaterialTheme.colorScheme.surfaceContainerHighest))
            }
        }
    }
}
