// SPDX-License-Identifier: MPL-2.0

//! Locale-aware formatting for user-visible whole numbers.
//!
//! Token counts are integers, so this deliberately covers only decimal digits
//! and thousands grouping. It does not grow the dependency-free string table
//! into a general-purpose locale framework.

use crate::strings::{Key, t};
use crate::{Lang, fill};

/// Format an unsigned decimal integer for one of Koru's supported languages.
///
/// Arabic uses Arabic-Indic digits and the Arabic thousands separator. French
/// uses a narrow no-break space; the remaining locales use their conventional
/// comma or full-stop grouping separator.
pub fn decimal(lang: Lang, value: u64) -> String {
    let ascii = value.to_string();
    let separator = match lang {
        Lang::En | Lang::ZhHans | Lang::Ja => ',',
        Lang::Es | Lang::PtBr | Lang::De => '.',
        Lang::Fr => '\u{202f}',
        Lang::Ar => '\u{066c}',
    };

    let mut out = String::with_capacity(ascii.len() + ascii.len() / 3);
    for (index, digit) in ascii.bytes().enumerate() {
        if index != 0 && (ascii.len() - index).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(localize_digit(lang, digit));
    }
    out
}

/// A byte count, as a person reads one — **rough on purpose**.
///
/// *4.2 MB* answers the question a size column is asked; a digit-exact
/// count answers a different one. Binary steps (1024), because that is what
/// a filesystem reports and what the register path rule read.
///
/// The unit word comes from the table (so Arabic and French are not
/// English), the digits from [`localize_digit`], and the decimal separator
/// from the locale — a comma where a comma is the decimal mark, and never
/// the same character as the grouping separator in the same language.
pub fn bytes(lang: Lang, value: u64) -> String {
    const STEP: f64 = 1024.0;
    const UNITS: [Key; 3] = [Key::SizeKilobytes, Key::SizeMegabytes, Key::SizeGigabytes];
    if value < 1024 {
        return fill(t(lang, Key::SizeBytes), &[&decimal(lang, value)]);
    }
    let mut scaled = value as f64 / STEP;
    let mut unit = 0;
    while scaled >= STEP && unit + 1 < UNITS.len() {
        scaled /= STEP;
        unit += 1;
    }
    // One decimal below ten, none above: the second digit of *4.2* carries
    // information and the second digit of *420* does not.
    let number = if scaled < 10.0 {
        let tenths = (scaled * 10.0).round() as u64;
        let mut spelled = decimal(lang, tenths / 10);
        spelled.push(decimal_separator(lang));
        spelled.push(localize_digit(lang, b'0' + (tenths % 10) as u8));
        spelled
    } else {
        decimal(lang, scaled.round() as u64)
    };
    fill(t(lang, UNITS[unit]), &[&number])
}

/// A byte count formatted in decimal (SI, 1,000-step) units (`B`, `KB`, `MB`,
/// `GB`) for Cloud storage quotas and usage, where 1 GB is 1,000,000,000 bytes.
///
/// Uses integer arithmetic (`u128`) so large values never lose precision to
/// `f64`, shows one decimal place below 100 (omitting a trailing `.0`), and
/// promotes values that round up to 1,000 into the next unit.
pub fn decimal_bytes(lang: Lang, value: u64) -> String {
    const UNITS: [(u128, Key); 3] = [
        (1_000, Key::SizeKilobytes),
        (1_000_000, Key::SizeMegabytes),
        (1_000_000_000, Key::SizeGigabytes),
    ];
    si_steps(lang, value, &UNITS)
        .unwrap_or_else(|| fill(t(lang, Key::SizeBytes), &[&decimal(lang, value)]))
}

/// **A count, short** — *41.2k*, *1.3M* — for a run's tokens (Steven,
/// 2026-12-03: the run's details). Rounded exactly as
/// [`decimal_bytes`] rounds a storage size, so the two read alike; below a
/// thousand it is the whole number.
pub fn compact(lang: Lang, value: u64) -> String {
    const UNITS: [(u128, Key); 3] = [
        (1_000, Key::CountThousands),
        (1_000_000, Key::CountMillions),
        (1_000_000_000, Key::CountBillions),
    ];
    si_steps(lang, value, &UNITS).unwrap_or_else(|| decimal(lang, value))
}

/// `value` in the largest of `units` (1,000 steps) it reaches, one decimal
/// below 100, filled into that unit's words; `None` below the first step.
fn si_steps(lang: Lang, value: u64, units: &[(u128, Key); 3]) -> Option<String> {
    let v = u128::from(value);
    if v < units[0].0 {
        return None;
    }
    let mut idx = if v >= units[2].0 {
        2
    } else if v >= units[1].0 {
        1
    } else {
        0
    };
    loop {
        let div = units[idx].0;
        if v < div * 100 {
            let tenths = (v * 10 + div / 2) / div;
            if tenths >= 1_000 {
                let whole = (v + div / 2) / div;
                if whole >= 1_000 && idx + 1 < units.len() {
                    idx += 1;
                    continue;
                }
                return Some(fill(t(lang, units[idx].1), &[&decimal(lang, whole as u64)]));
            }
            let whole = (tenths / 10) as u64;
            let frac = (tenths % 10) as u8;
            let number = if frac == 0 {
                decimal(lang, whole)
            } else {
                let mut spelled = decimal(lang, whole);
                spelled.push(decimal_separator(lang));
                spelled.push(localize_digit(lang, b'0' + frac));
                spelled
            };
            return Some(fill(t(lang, units[idx].1), &[&number]));
        }
        let whole = (v + div / 2) / div;
        if whole >= 1_000 && idx + 1 < units.len() {
            idx += 1;
            continue;
        }
        return Some(fill(t(lang, units[idx].1), &[&decimal(lang, whole as u64)]));
    }
}

/// Seconds to a tenth — *2.1 s*, *30.0 s* — for a tool call's time, where
/// the tenth is what tells two quick calls apart. From a minute up it is
/// [`crate::time::elapsed`].
pub fn seconds_tenths(lang: Lang, ms: u64) -> String {
    if ms >= 60_000 {
        return crate::time::elapsed(lang, ms);
    }
    let tenths = (ms + 50) / 100;
    let mut spelled = decimal(lang, tenths / 10);
    spelled.push(decimal_separator(lang));
    spelled.push(localize_digit(lang, b'0' + (tenths % 10) as u8));
    fill(t(lang, Key::RunDurationSeconds), &[&spelled])
}

/// Format a nonnegative fractional setting with at most two decimal places.
pub fn fraction(lang: Lang, value: f32) -> String {
    let ascii = format!("{value:.2}");
    ascii
        .trim_end_matches('0')
        .trim_end_matches('.')
        .chars()
        .map(|ch| {
            if ch == '.' {
                decimal_separator(lang)
            } else if ch.is_ascii_digit() {
                localize_digit(lang, ch as u8)
            } else {
                ch
            }
        })
        .collect()
}

/// The decimal mark, which is **not** the grouping separator: a language
/// that groups with `.` marks decimals with `,` and the other way round,
/// and one function using the other's character would spell *1.234* as a
/// thousand.
fn decimal_separator(lang: Lang) -> char {
    match lang {
        Lang::En | Lang::ZhHans | Lang::Ja => '.',
        Lang::Es | Lang::PtBr | Lang::De | Lang::Fr => ',',
        Lang::Ar => '\u{066b}',
    }
}

fn localize_digit(lang: Lang, ascii: u8) -> char {
    const ARABIC_INDIC: [char; 10] = ['٠', '١', '٢', '٣', '٤', '٥', '٦', '٧', '٨', '٩'];
    match lang {
        Lang::Ar => ARABIC_INDIC[usize::from(ascii - b'0')],
        _ => char::from(ascii),
    }
}

#[cfg(test)]
mod tests {
    use super::{bytes, compact, decimal, decimal_bytes, seconds_tenths};
    use crate::Lang;

    #[test]
    fn decimal_goldens_cover_every_supported_language() {
        let cases = [
            (Lang::En, "1,234,567"),
            (Lang::Es, "1.234.567"),
            (Lang::PtBr, "1.234.567"),
            (Lang::De, "1.234.567"),
            (Lang::Fr, "1\u{202f}234\u{202f}567"),
            (Lang::Ar, "١٬٢٣٤٬٥٦٧"),
            (Lang::ZhHans, "1,234,567"),
            (Lang::Ja, "1,234,567"),
        ];

        assert_eq!(cases.len(), Lang::ALL.len());
        for (lang, expected) in cases {
            assert_eq!(decimal(lang, 1_234_567), expected, "{}", lang.tag());
        }
    }

    #[test]
    fn decimal_handles_grouping_boundaries_and_zero() {
        assert_eq!(decimal(Lang::En, 0), "0");
        assert_eq!(decimal(Lang::En, 999), "999");
        assert_eq!(decimal(Lang::En, 1_000), "1,000");
        assert_eq!(decimal(Lang::Ar, 0), "٠");
        assert_eq!(decimal(Lang::Ar, 999), "٩٩٩");
        assert_eq!(decimal(Lang::Ar, 1_000), "١٬٠٠٠");
    }

    /// The unit is the language's own word, the digits are the language's
    /// own digits, and the decimal mark is never the grouping separator.
    #[test]
    fn a_size_reads_in_every_language() {
        assert_eq!(bytes(Lang::En, 0), "0 B");
        assert_eq!(bytes(Lang::En, 1_023), "1,023 B");
        assert_eq!(bytes(Lang::En, 1_024), "1.0 KB");
        assert_eq!(bytes(Lang::En, 4_404_019), "4.2 MB");
        assert_eq!(bytes(Lang::En, 1024 * 1024 * 100), "100 MB");
        assert_eq!(bytes(Lang::En, 1024u64.pow(3) * 3), "3.0 GB");
        // Above the last step it keeps scaling in that unit rather than
        // inventing one the table has no word for.
        assert_eq!(bytes(Lang::En, 1024u64.pow(4) * 2), "2,048 GB");

        assert_eq!(bytes(Lang::De, 4_404_019), "4,2 MB");
        assert_eq!(bytes(Lang::Fr, 4_404_019), "4,2 Mo");
        assert_eq!(bytes(Lang::Fr, 512), "512 o");
        assert_eq!(
            bytes(Lang::Ar, 512),
            "\u{665}\u{661}\u{662} \u{628}\u{627}\u{64a}\u{62a}"
        );
        assert!(bytes(Lang::Ar, 4_404_019).starts_with("\u{664}\u{66b}\u{662}"));
        assert_eq!(bytes(Lang::Ja, 4_404_019), "4.2 MB");
        // Every language answers something, and none of them answers with
        // a stray placeholder.
        for lang in Lang::ALL {
            for value in [0, 1, 1_023, 1_024, 4_404_019, u64::MAX] {
                let spelled = bytes(lang, value);
                assert!(!spelled.contains("{}"), "{} {spelled}", lang.tag());
                assert!(!spelled.trim().is_empty());
            }
        }
    }

    #[test]
    fn decimal_bytes_uses_si_steps_and_localizes_every_language() {
        assert_eq!(decimal_bytes(Lang::En, 0), "0 B");
        assert_eq!(decimal_bytes(Lang::En, 999), "999 B");
        assert_eq!(decimal_bytes(Lang::En, 1_000), "1 KB");
        assert_eq!(decimal_bytes(Lang::En, 1_540), "1.5 KB");
        assert_eq!(decimal_bytes(Lang::En, 99_950), "100 KB");
        assert_eq!(decimal_bytes(Lang::En, 999_500), "1 MB");
        assert_eq!(decimal_bytes(Lang::En, 13_551_616), "13.6 MB");
        assert_eq!(decimal_bytes(Lang::En, 986_448_384), "986 MB");
        assert_eq!(decimal_bytes(Lang::En, 1_000_000_000), "1 GB");
        assert_eq!(decimal_bytes(Lang::En, 100_000_000_000), "100 GB");
        assert_eq!(
            decimal_bytes(Lang::En, 9_007_199_254_740_993),
            "9,007,199 GB"
        );
        assert_eq!(decimal_bytes(Lang::De, 13_551_616), "13,6 MB");
        assert_eq!(decimal_bytes(Lang::Fr, 13_551_616), "13,6 Mo");
        assert_eq!(decimal_bytes(Lang::Fr, 1_000_000_000), "1 Go");

        for lang in Lang::ALL {
            for value in [0, 999, 1_000, 13_551_616, 1_000_000_000, u64::MAX] {
                let spelled = decimal_bytes(lang, value);
                assert!(!spelled.contains("{}"), "{} {spelled}", lang.tag());
                assert!(!spelled.trim().is_empty());
            }
        }
    }

    #[test]
    fn decimal_handles_u64_max() {
        assert_eq!(decimal(Lang::En, u64::MAX), "18,446,744,073,709,551,615");
        assert_eq!(decimal(Lang::Ar, u64::MAX), "١٨٬٤٤٦٬٧٤٤٬٠٧٣٬٧٠٩٬٥٥١٬٦١٥");
    }

    /// **A run's tokens, short** (2026-12-03): rounded as a storage size
    /// is, below a thousand whole.
    #[test]
    fn a_count_reads_short_in_every_language() {
        assert_eq!(compact(Lang::En, 0), "0");
        assert_eq!(compact(Lang::En, 999), "999");
        assert_eq!(compact(Lang::En, 1_000), "1k");
        assert_eq!(compact(Lang::En, 41_234), "41.2k");
        assert_eq!(compact(Lang::En, 36_000), "36k");
        assert_eq!(compact(Lang::En, 999_500), "1M");
        assert_eq!(compact(Lang::En, 1_250_000), "1.3M");
        assert_eq!(compact(Lang::De, 41_234), "41,2 Tsd.");
        for lang in Lang::ALL {
            for value in [0, 999, 1_000, 41_234, 1_250_000, u64::MAX] {
                let spelled = compact(lang, value);
                assert!(!spelled.contains("{}"), "{} {spelled}", lang.tag());
                assert!(!spelled.trim().is_empty());
            }
        }
    }

    #[test]
    fn a_tool_call_reads_to_the_tenth_of_a_second() {
        assert_eq!(seconds_tenths(Lang::En, 2_100), "2.1s");
        assert_eq!(seconds_tenths(Lang::En, 30_000), "30.0s");
        assert_eq!(seconds_tenths(Lang::En, 260), "0.3s");
        assert_eq!(seconds_tenths(Lang::De, 4_800), "4,8 s");
        assert_eq!(
            seconds_tenths(Lang::En, 61_000),
            crate::time::elapsed(Lang::En, 61_000)
        );
    }
}
