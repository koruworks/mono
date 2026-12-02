// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import app.koru.mobile.R
import app.koru.mobile.ui.theme.KoruRadius
import app.koru.mobile.ui.theme.KoruTokens

/**
 * The pieces every screen of the mobile design is assembled from.
 *
 * They exist so a screen states *what* it shows — a section, a row, a card —
 * and the measurements live in one place. A screen that needs a new look for
 * one of these changes it here, where every other screen gets it too.
 */

/** The side margin of a tab's page. */
internal val PageMargin = 20.dp

/** The smallest thing a finger is asked to hit. */
internal val TouchTarget = 48.dp

/** Back, as an arrow. Its name is still the word, for a screen reader. */
@Composable
internal fun BackButton(onClick: () -> Unit) {
    IconButton(onClick = onClick) {
        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = stringResource(R.string.back))
    }
}

/** A page's bar: an arrow back and the page's name, flat on its ground. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun KoruTopBar(
    title: String,
    onBack: (() -> Unit)?,
    containerColor: Color = MaterialTheme.colorScheme.surface,
    actions: @Composable RowScope.() -> Unit = {},
) {
    TopAppBar(
        title = { Text(title, style = KoruTokens.type.barTitle, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        navigationIcon = { if (onBack != null) BackButton(onBack) },
        actions = actions,
        colors = TopAppBarDefaults.topAppBarColors(
            containerColor = containerColor,
            scrolledContainerColor = containerColor,
        ),
    )
}

/** The grey capital label over a group of rows. A heading, to a screen reader. */
@Composable
internal fun SectionLabel(text: String, modifier: Modifier = Modifier) {
    Text(
        text.uppercase(LocalConfiguration.current.locales[0]),
        modifier = modifier.semantics { heading() },
        style = KoruTokens.type.sectionLabel,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

/** A tab's name at the top of its page. */
@Composable
internal fun ScreenTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier = modifier.semantics { heading() },
        style = KoruTokens.type.screenTitle,
        color = MaterialTheme.colorScheme.onSurface,
    )
}

/** The rule between two rows. */
@Composable
internal fun Hairline(modifier: Modifier = Modifier) {
    HorizontalDivider(modifier, thickness = 1.dp, color = KoruTokens.colors.hairline)
}

/**
 * The square a profile, workspace or file is known by: its emoji when it has
 * one, otherwise the first letter of its name on its color.
 */
@Composable
internal fun EntityTile(
    label: String,
    modifier: Modifier = Modifier,
    emoji: String? = null,
    icon: ImageVector? = null,
    size: Dp = 28.dp,
    containerColor: Color = KoruTokens.colors.fill,
    contentColor: Color = MaterialTheme.colorScheme.onSurface,
) {
    Box(
        modifier.size(size).clip(RoundedCornerShape(size * 0.28f)).background(containerColor),
        contentAlignment = Alignment.Center,
    ) {
        when {
            emoji != null -> Text(emoji, style = KoruTokens.type.row)
            icon != null -> Icon(icon, contentDescription = null, tint = contentColor, modifier = Modifier.size(size * 0.58f))
            else -> Text(
                label.trim().firstOrNull()?.uppercase() ?: "?",
                style = KoruTokens.type.chip,
                color = contentColor,
            )
        }
    }
}

/** A small filled circle that says *on* or *off* before any word does. */
@Composable
internal fun StatusDot(color: Color, modifier: Modifier = Modifier) {
    Box(modifier.size(8.dp).clip(CircleShape).background(color))
}

/** A short word in a tinted capsule: *On*, *Recommended*. */
@Composable
internal fun Pill(text: String, containerColor: Color, contentColor: Color, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier = modifier.clip(CircleShape).background(containerColor).padding(horizontal = 9.dp, vertical = 3.dp),
        style = KoruTokens.type.caption,
        color = contentColor,
        maxLines = 1,
    )
}

/** A group of rows on a grouped screen. */
@Composable
internal fun KoruCard(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Column(
        modifier.fillMaxWidth().clip(RoundedCornerShape(KoruRadius.card)).background(KoruTokens.colors.card),
        content = content,
    )
}

/** The page's one filled action. */
@Composable
internal fun KoruPrimaryButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth().heightIn(min = TouchTarget),
        shape = RoundedCornerShape(KoruRadius.control),
    ) { Text(text, style = KoruTokens.type.button, textAlign = TextAlign.Center) }
}

/** The quieter action beside or under it. */
@Composable
internal fun KoruSecondaryButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    OutlinedButton(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth().heightIn(min = TouchTarget),
        shape = RoundedCornerShape(KoruRadius.control),
        border = BorderStroke(1.5.dp, MaterialTheme.colorScheme.outline),
        colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.onSurface),
    ) { Text(text, style = KoruTokens.type.button, textAlign = TextAlign.Center) }
}

/**
 * Two or three choices of which exactly one is current, drawn as one track.
 * A radio group to a screen reader, which is what it is.
 */
@Composable
internal fun KoruSegmented(
    options: List<String>,
    selected: Int,
    onSelect: (Int) -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(KoruRadius.control))
            .background(MaterialTheme.colorScheme.secondaryContainer)
            .padding(4.dp)
            .selectableGroup(),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        options.forEachIndexed { index, label ->
            val current = index == selected
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 40.dp)
                    .clip(RoundedCornerShape(KoruRadius.tile))
                    .background(if (current) KoruTokens.colors.card else Color.Transparent)
                    .selectable(selected = current, role = Role.RadioButton, onClick = { onSelect(index) })
                    .padding(horizontal = 6.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    label,
                    style = KoruTokens.type.chip,
                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                    textAlign = TextAlign.Center,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/** A grey box with an icon and one thing worth knowing. */
@Composable
internal fun InfoNote(icon: ImageVector, text: String, modifier: Modifier = Modifier) {
    Row(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(KoruRadius.field))
            .background(KoruTokens.colors.fill)
            .padding(14.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(icon, contentDescription = null, tint = KoruTokens.colors.textSecondary, modifier = Modifier.size(20.dp))
        Text(text, style = KoruTokens.type.bodySmall, color = KoruTokens.colors.textSecondary)
    }
}

/** A page with nothing to list yet, said in the middle of it. */
@Composable
internal fun PlaceholderState(
    icon: ImageVector,
    title: String,
    body: String,
    modifier: Modifier = Modifier,
    action: (@Composable () -> Unit)? = null,
) {
    Column(
        modifier.fillMaxSize().padding(horizontal = 32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(
            Modifier.size(56.dp).clip(CircleShape).background(KoruTokens.colors.fill),
            contentAlignment = Alignment.Center,
        ) { Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant) }
        Spacer(Modifier.height(16.dp))
        Text(title, style = KoruTokens.type.cardTitle, textAlign = TextAlign.Center)
        Spacer(Modifier.height(6.dp))
        Text(
            body,
            style = KoruTokens.type.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        if (action != null) {
            Spacer(Modifier.height(20.dp))
            action()
        }
    }
}

/** A row that leads somewhere: a label, and the accent that says it is a link. */
@Composable
internal fun LinkRow(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    color: Color = MaterialTheme.colorScheme.primary,
    trailing: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (icon != null) Icon(icon, contentDescription = null, tint = color, modifier = Modifier.size(20.dp))
        Text(label, Modifier.weight(1f), style = KoruTokens.type.rowStrong, color = color)
        trailing?.invoke()
    }
}
