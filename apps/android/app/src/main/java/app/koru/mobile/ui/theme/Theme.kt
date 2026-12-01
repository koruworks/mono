// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui.theme

import android.content.Context
import android.graphics.Typeface as AndroidTypeface
import androidx.annotation.StringRes
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.*
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.koru.mobile.R
import java.util.Locale

object KoruSpacing {
    val xs = 4.dp
    val sm = 8.dp
    val md = 16.dp
    val lg = 24.dp
    val xl = 32.dp
}

/**
 * The three appearance choices. `key` is what is stored — a semantic value,
 * never the drawn word — and `labelRes` is what is drawn; the picker used to
 * print `name`, which is a Kotlin identifier and English by accident.
 */
enum class KoruThemePreference(val key: String, @StringRes val labelRes: Int) {
    System("system", R.string.appearance_system),
    Light("light", R.string.appearance_light),
    Dark("dark", R.string.appearance_dark);
    companion object { fun fromKey(value: String?) = entries.firstOrNull { it.key == value } ?: System }
}

/**
 * The font picker's six choices.
 *
 * `label` is the name **as it is written everywhere**: Inter and Manrope are
 * product names and are not translated, so they carry their own literal. The
 * four system families are described rather than named — "System serif" is a
 * sentence about the phone, not a typeface anybody calls that — so they carry
 * a resource id instead and `labelRes` is what the picker draws when it is
 * there. Two fields rather than one so the difference is visible: a null
 * `labelRes` says *this name is the same in every language*, which is a claim,
 * not an omission.
 */
enum class KoruFontChoice(
    val key: String,
    val label: String,
    @StringRes val labelRes: Int?,
    private val androidFamily: String,
) {
    Inter("inter", "Inter", null, "sans-serif"),
    Manrope("manrope", "Manrope", null, "sans-serif"),
    Sans("sans", "System sans", R.string.font_system_sans, "sans-serif"),
    Serif("serif", "System serif", R.string.font_system_serif, "serif"),
    Rounded("rounded", "System rounded", R.string.font_system_rounded, "sans-serif-rounded"),
    Mono("mono", "System mono", R.string.font_system_mono, "monospace");

    companion object { fun fromKey(value: String?) = entries.firstOrNull { it.key == value } ?: Inter }

    internal fun composeFamily(context: Context): FontFamily = when (this) {
        Inter -> FontFamily(
            Font("Inter-Regular.ttf", context.assets, FontWeight.Normal),
            Font("Inter-Medium.ttf", context.assets, FontWeight.Medium),
        )
        Manrope -> FontFamily(Font("Manrope-SemiBold.ttf", context.assets, FontWeight.SemiBold))
        else -> FontFamily(AndroidTypeface.create(androidFamily, AndroidTypeface.NORMAL))
    }
}

data class AppearancePreferences(
    val theme: KoruThemePreference = KoruThemePreference.System,
    val font: KoruFontChoice = KoruFontChoice.Inter,
    val language: String = Locale.getDefault().toLanguageTag(),
)

object AppearanceStore {
    private const val StoreName = "appearance"
    fun load(context: Context): AppearancePreferences {
        val store = context.getSharedPreferences(StoreName, Context.MODE_PRIVATE)
        return AppearancePreferences(
            theme = KoruThemePreference.fromKey(store.getString("theme", null)),
            font = KoruFontChoice.fromKey(store.getString("font", store.getString("app_font", null))),
            language = store.getString("language", null) ?: Locale.getDefault().toLanguageTag(),
        )
    }

    fun save(context: Context, value: AppearancePreferences) {
        context.getSharedPreferences(StoreName, Context.MODE_PRIVATE).edit()
            .putString("theme", value.theme.key)
            .putString("font", value.font.key)
            .putString("language", value.language)
            .apply()
    }

    @Suppress("DEPRECATION")
    fun applyLanguage(context: Context, language: String) {
        val locale = Locale.forLanguageTag(language)
        Locale.setDefault(locale)
        val configuration = context.resources.configuration
        if (configuration.locales[0] != locale) {
            configuration.setLocale(locale)
            context.resources.updateConfiguration(configuration, context.resources.displayMetrics)
        }
    }
}

@Composable fun rememberKoruFontFamily(choice: KoruFontChoice): FontFamily {
    val context = LocalContext.current
    return remember(choice, context.assets) { choice.composeFamily(context) }
}

/**
 * **The palette the mobile design is drawn in** (the "Koru Mobile" canvas,
 * 2026-11): a white ground, near-black ink, one blue accent, and greys that
 * separate rather than decorate. Light holds the design's own values. Dark is
 * derived from it — the design has no dark artboards — by keeping every role
 * and its contrast relationship and moving the ground to the old dark surface.
 *
 * `surfaceTint` is the surface itself on purpose: Material washes an elevated
 * surface with it, and the design's sheets and bars are flat.
 */
private val Light = lightColorScheme(
    background = Color.White, surface = Color.White,
    onBackground = Color(0xFF1F1F1F), onSurface = Color(0xFF1F1F1F),
    onSurfaceVariant = Color(0xFF6B6B6B),
    primary = Color(0xFF2F5FAF), onPrimary = Color.White,
    primaryContainer = Color(0xFFF4F7FC), onPrimaryContainer = Color(0xFF234A8A),
    secondary = Color(0xFF2F5FAF), onSecondary = Color.White,
    secondaryContainer = Color(0xFFF2F2F2), onSecondaryContainer = Color(0xFF1F1F1F),
    tertiary = Color(0xFFA15C00), onTertiary = Color.White,
    surfaceVariant = Color(0xFFF5F5F5),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color.White,
    surfaceContainer = Color(0xFFF7F7F7), surfaceContainerHigh = Color(0xFFF4F4F4),
    surfaceContainerHighest = Color(0xFFF0F0F0),
    outline = Color(0xFFD6D6D6), outlineVariant = Color(0xFFEBEBEB),
    error = Color(0xFFB3261E), onError = Color.White,
    errorContainer = Color(0xFFFBE9E8), onErrorContainer = Color(0xFF7A1D18),
    surfaceTint = Color.White, scrim = Color(0xFF1F1F1F),
)
private val Dark = darkColorScheme(
    background = Color(0xFF191919), surface = Color(0xFF191919),
    onBackground = Color(0xFFF2F2F2), onSurface = Color(0xFFF2F2F2),
    onSurfaceVariant = Color(0xFFA6A6A6),
    primary = Color(0xFF8CB0E8), onPrimary = Color(0xFF0F2444),
    primaryContainer = Color(0xFF1F2B3F), onPrimaryContainer = Color(0xFFC9DBF7),
    secondary = Color(0xFF8CB0E8), onSecondary = Color(0xFF0F2444),
    secondaryContainer = Color(0xFF2A2A2A), onSecondaryContainer = Color(0xFFF2F2F2),
    tertiary = Color(0xFFE0A050), onTertiary = Color(0xFF2B1A00),
    surfaceVariant = Color(0xFF262626),
    surfaceContainerLowest = Color(0xFF141414), surfaceContainerLow = Color(0xFF1F1F1F),
    surfaceContainer = Color(0xFF232323), surfaceContainerHigh = Color(0xFF282828),
    surfaceContainerHighest = Color(0xFF2E2E2E),
    outline = Color(0xFF4A4A4A), outlineVariant = Color(0xFF2E2E2E),
    error = Color(0xFFF2B8B5), onError = Color(0xFF601410),
    errorContainer = Color(0xFF3A1A18), onErrorContainer = Color(0xFFF9DEDC),
    surfaceTint = Color(0xFF191919), scrim = Color.Black,
)

/**
 * The roles the design uses that Material has no slot for. Read through
 * [KoruTokens.colors]; a screen never writes one of these values itself.
 */
@Immutable
data class KoruColors(
    /** Body copy under a title: darker than a label, lighter than ink. */
    val textSecondary: Color,
    /** The 1dp rule between rows. */
    val hairline: Color,
    /** A resting control's fill: the search field, a segmented track. */
    val fill: Color,
    /** The ground of a grouped screen, which cards sit on. */
    val groupedBackground: Color,
    /** A card on [groupedBackground]. */
    val card: Color,
    /** The current row in a list of choices. */
    val selectedRow: Color,
    val success: Color,
    val successContainer: Color,
    val warning: Color,
    /** The Koru mark and the tile it sits in. */
    val brand: Color,
    val brandContainer: Color,
)

private val LightKoruColors = KoruColors(
    textSecondary = Color(0xFF555555), hairline = Color(0xFFF0F0F0), fill = Color(0xFFF5F5F5),
    groupedBackground = Color(0xFFF6F6F6), card = Color.White, selectedRow = Color(0xFFF2F2F2),
    success = Color(0xFF1E7A47), successContainer = Color(0xFFE6F4EC), warning = Color(0xFFA15C00),
    brand = Color(0xFF3B4FD8), brandContainer = Color(0xFFEEF0FB),
)
private val DarkKoruColors = KoruColors(
    textSecondary = Color(0xFFC4C4C4), hairline = Color(0xFF2A2A2A), fill = Color(0xFF262626),
    groupedBackground = Color(0xFF141414), card = Color(0xFF1F1F1F), selectedRow = Color(0xFF2A2A2A),
    success = Color(0xFF6CC492), successContainer = Color(0xFF1B3326), warning = Color(0xFFE0A050),
    brand = Color(0xFF9AA6F2), brandContainer = Color(0xFF22263F),
)

/**
 * The type the app's own chrome is set in — titles, rows, labels, buttons.
 *
 * **Separate from `MaterialTheme.typography` on purpose.** A document's six
 * heading levels are drawn from Material's `headlineLarge` … `titleSmall`
 * (`DocumentEditor`), so retuning those slots to fit a screen title would
 * resize every heading in every document. Chrome has its own ramp instead, and
 * the Material one keeps the values documents were written against.
 *
 * Inter ships in two weights, Regular and Medium; the semibold and bold steps
 * here are synthesized from Medium by the platform until those files are
 * bundled.
 */
@Immutable
data class KoruType(
    /** *Welcome to Koru*: the first screen's only headline. */
    val hero: TextStyle,
    /** A tab's name at the top of its page. */
    val screenTitle: TextStyle,
    /** The headline of a single-purpose page: sign in, link, ready. */
    val pageTitle: TextStyle,
    /** The name beside a back arrow. */
    val barTitle: TextStyle,
    /** A grey capital label over a group of rows. */
    val sectionLabel: TextStyle,
    val cardTitle: TextStyle,
    val row: TextStyle,
    val rowStrong: TextStyle,
    val meta: TextStyle,
    val caption: TextStyle,
    val body: TextStyle,
    val bodySmall: TextStyle,
    val button: TextStyle,
    val chip: TextStyle,
    val navLabel: TextStyle,
)

private fun koruType(family: FontFamily) = KoruType(
    hero = TextStyle(fontFamily = family, fontWeight = FontWeight.Bold, fontSize = 30.sp, lineHeight = 36.sp, letterSpacing = (-0.4).sp),
    screenTitle = TextStyle(fontFamily = family, fontWeight = FontWeight.Bold, fontSize = 28.sp, lineHeight = 34.sp),
    pageTitle = TextStyle(fontFamily = family, fontWeight = FontWeight.Bold, fontSize = 26.sp, lineHeight = 32.sp),
    barTitle = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 17.sp, lineHeight = 24.sp),
    sectionLabel = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 13.sp, lineHeight = 18.sp, letterSpacing = 0.6.sp),
    cardTitle = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, lineHeight = 22.sp),
    row = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 15.sp, lineHeight = 21.sp),
    rowStrong = TextStyle(fontFamily = family, fontWeight = FontWeight.Medium, fontSize = 15.sp, lineHeight = 21.sp),
    meta = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 13.sp, lineHeight = 18.sp),
    caption = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 12.sp, lineHeight = 17.sp),
    body = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 15.sp, lineHeight = 22.sp),
    bodySmall = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 13.sp, lineHeight = 19.sp),
    button = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, lineHeight = 22.sp),
    chip = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 14.sp, lineHeight = 20.sp),
    navLabel = TextStyle(fontFamily = family, fontWeight = FontWeight.Medium, fontSize = 11.sp, lineHeight = 14.sp),
)

/** The corner radii the design repeats: a tile, a control, a card, a sheet. */
object KoruRadius {
    val tile = 8.dp
    val control = 10.dp
    val field = 12.dp
    val card = 14.dp
    val sheet = 20.dp
}

private val KoruShapes = Shapes(
    extraSmall = RoundedCornerShape(KoruRadius.tile),
    small = RoundedCornerShape(KoruRadius.control),
    medium = RoundedCornerShape(KoruRadius.field),
    large = RoundedCornerShape(KoruRadius.card),
    extraLarge = RoundedCornerShape(KoruRadius.sheet),
)

private val LocalKoruColors = staticCompositionLocalOf { LightKoruColors }
private val LocalKoruType = staticCompositionLocalOf { koruType(FontFamily.Default) }

@Composable fun KoruTheme(
    appearance: AppearancePreferences = AppearancePreferences(),
    content: @Composable () -> Unit,
) {
    val dark = when (appearance.theme) {
        KoruThemePreference.System -> isSystemInDarkTheme()
        KoruThemePreference.Light -> false
        KoruThemePreference.Dark -> true
    }
    val family = rememberKoruFontFamily(appearance.font)
    val base = Typography()
    val typography = base.copy(
        headlineSmall = TextStyle(fontFamily = family, fontWeight = FontWeight.SemiBold, fontSize = 24.sp, lineHeight = 32.sp),
        bodyLarge = TextStyle(fontFamily = family, fontWeight = FontWeight.Normal, fontSize = 16.sp, lineHeight = 24.sp),
        bodyMedium = TextStyle(fontFamily = family, fontWeight = FontWeight.Medium, fontSize = 14.sp, lineHeight = 20.sp),
        titleLarge = base.titleLarge.copy(fontFamily = family),
        titleMedium = base.titleMedium.copy(fontFamily = family),
        titleSmall = base.titleSmall.copy(fontFamily = family),
        labelLarge = base.labelLarge.copy(fontFamily = family),
        labelMedium = base.labelMedium.copy(fontFamily = family),
        labelSmall = base.labelSmall.copy(fontFamily = family),
    )
    val chrome = remember(family) { koruType(family) }
    CompositionLocalProvider(
        LocalKoruColors provides if (dark) DarkKoruColors else LightKoruColors,
        LocalKoruType provides chrome,
    ) {
        MaterialTheme(
            colorScheme = if (dark) Dark else Light,
            typography = typography,
            shapes = KoruShapes,
            content = content,
        )
    }
}

/** The design's own tokens, read beside `MaterialTheme`'s. */
object KoruTokens {
    val colors: KoruColors @Composable @ReadOnlyComposable get() = LocalKoruColors.current
    val type: KoruType @Composable @ReadOnlyComposable get() = LocalKoruType.current
}
