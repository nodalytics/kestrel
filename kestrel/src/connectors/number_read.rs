//! The neural number reader: reads stacks, bets and pots. A confidently wrong amount costs money, so
//! everything doubtful is rejected.

// Nothing calls this outside tests until the reader is wired into the desktop connector.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeSet;

/// What a number slot shows. The connector spec declares it; it is never guessed from the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberFormat {
    /// Chips: whole, with optional thousands commas, or abbreviated with `K`, `M` or `B` (`1.25M`).
    Chips,
    /// An optional leading `$`, thousands commas, cents, or abbreviated with `K`, `M` or `B`.
    Money,
    /// Big blinds: commas, a decimal point, and an optional `BB` unit.
    Bb,
}

/// A parsed amount.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Amount {
    pub value: f64,
    /// Half-width of the range an abbreviation stands for; `0.0` means exact.
    pub precision: f64,
}

/// Why a text is not an amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseReject {
    /// Also a redundant leading zero, which is what `0.50` becomes when its point is lost.
    UnknownChar,
    NoDigits,
    TwoPoints,
    BadCommaGroup,
    SuffixNotAllowed,
    /// No point allowed here, or this many decimals is more likely a misread comma.
    PointNotAllowed,
    CurrencyNotAllowed,
    /// More digits than any amount has, or than an `f64` holds exactly.
    TooLong,
}

/// The most decimals an amount shows: `1.250` is far more likely `1,250` misread.
const MAX_DECIMALS: usize = 2;

/// The most digits an amount may have; every integer this long is exact in an `f64`.
const MAX_DIGITS: usize = 15;

/// Parses `text` exactly as the slot's format allows, or rejects it.
pub fn parse_amount(text: &str, fmt: NumberFormat) -> Result<Amount, ParseReject> {
    let text = match fmt {
        NumberFormat::Bb => strip_bb_unit(text),
        _ => text,
    };
    let body = match text.strip_prefix('$') {
        Some(_) if fmt != NumberFormat::Money => return Err(ParseReject::CurrencyNotAllowed),
        Some(rest) => rest,
        None => text,
    };
    let (body, multiplier) = match body.char_indices().next_back() {
        Some((end, suffix @ ('K' | 'M' | 'B'))) => {
            if fmt == NumberFormat::Bb {
                return Err(ParseReject::SuffixNotAllowed);
            }
            let multiplier = match suffix {
                'K' => 1e3,
                'M' => 1e6,
                _ => 1e9,
            };
            (&body[..end], Some(multiplier))
        }
        _ => (body, None),
    };
    if body.contains(|c: char| !c.is_ascii_digit() && c != ',' && c != '.') {
        return Err(ParseReject::UnknownChar);
    }
    if !body.contains(|c: char| c.is_ascii_digit()) {
        return Err(ParseReject::NoDigits);
    }

    let (whole, decimals) = match body.split_once('.') {
        None => (body, ""),
        Some(_) if fmt == NumberFormat::Chips && multiplier.is_none() => {
            return Err(ParseReject::PointNotAllowed)
        }
        Some((_, decimals)) if decimals.contains('.') => return Err(ParseReject::TwoPoints),
        Some((whole, decimals)) if whole.is_empty() || decimals.is_empty() => {
            return Err(ParseReject::NoDigits)
        }
        Some(parts) => parts,
    };
    if decimals.contains(',') {
        return Err(ParseReject::BadCommaGroup);
    }
    if decimals.len() > MAX_DECIMALS {
        return Err(ParseReject::PointNotAllowed);
    }

    // an abbreviated amount is never grouped: `1,25M` is `1.25M` misread
    if multiplier.is_some() && whole.contains(',') {
        return Err(ParseReject::BadCommaGroup);
    }
    let mut groups = whole.split(',');
    let first = groups.next().unwrap_or_default();
    if whole.contains(',')
        && (!(1..=3).contains(&first.len())
            || first.starts_with('0')
            || groups.any(|group| group.len() != 3))
    {
        return Err(ParseReject::BadCommaGroup);
    }
    if first.len() > 1 && first.starts_with('0') {
        return Err(ParseReject::UnknownChar);
    }

    // All the digits as one integer, scaled once, so that `1.15M` comes out exact.
    let digits: String = whole
        .chars()
        .chain(decimals.chars())
        .filter(char::is_ascii_digit)
        .collect();
    if digits.len() > MAX_DIGITS {
        return Err(ParseReject::TooLong);
    }
    let digits: f64 = digits.parse().map_err(|_| ParseReject::NoDigits)?;
    let scale = 10f64.powf(decimals.len() as f64);
    let unit = multiplier.unwrap_or(1.0);
    Ok(Amount {
        value: digits * unit / scale,
        precision: multiplier.map_or(0.0, |unit| unit / scale / 2.0),
    })
}

/// `text` without one trailing `BB` unit, in either case, and the space before it.
fn strip_bb_unit(text: &str) -> &str {
    let Some(end) = text.len().checked_sub(2) else {
        return text;
    };
    match text.get(end..) {
        Some(unit) if unit.eq_ignore_ascii_case("bb") => {
            let rest = &text[..end];
            rest.strip_suffix(' ').unwrap_or(rest)
        }
        _ => text,
    }
}

/// What a number slot is showing. `Empty` and `Unreadable` stay distinct: a misread is never
/// taken for an empty slot, which would later count as zero.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SlotState {
    Amount(Amount),
    Empty,
    AllIn,
    SittingOut,
    /// The crop cuts the text off; the caller detects this, not [`classify_slot`].
    // nothing builds it until that caller exists
    #[cfg_attr(test, allow(dead_code))]
    Obscured,
    /// Something is there, but it is neither a known label nor an amount.
    Unreadable,
}

/// Classifies the text read from a slot whose amounts are written as `fmt`.
pub fn classify_slot(text: &str, fmt: NumberFormat) -> SlotState {
    // the known labels match whatever their case, spacing or hyphenation
    let label = text.replace([' ', '-'], "").to_ascii_lowercase();
    match label.as_str() {
        "allin" => SlotState::AllIn,
        "sittingout" => SlotState::SittingOut,
        _ if text.trim().is_empty() => SlotState::Empty,
        _ => parse_amount(text, fmt).map_or(SlotState::Unreadable, SlotState::Amount),
    }
}

/// What a recognizer read from a crop.
#[derive(Debug, Clone, PartialEq)]
pub struct LineRead {
    pub text: String,
    /// One confidence for each `char` of `text`.
    pub char_conf: Vec<f64>,
}

/// A model that reads the line of text in a crop.
pub trait NumberFinder {
    fn recognize(&self, crop: &image::GrayImage) -> LineRead;

    /// Every glyph the model can emit.
    fn charset(&self) -> BTreeSet<char>;
}

/// A recognizer that replays a scripted read, whatever the crop.
#[cfg(any(feature = "neural-reader", test))]
pub struct StubFinder {
    pub read: LineRead,
    pub charset: BTreeSet<char>,
}

#[cfg(any(feature = "neural-reader", test))]
impl NumberFinder for StubFinder {
    fn recognize(&self, _crop: &image::GrayImage) -> LineRead {
        self.read.clone()
    }

    fn charset(&self) -> BTreeSet<char> {
        self.charset.clone()
    }
}

/// Every glyph [`parse_amount`] accepts for `fmt`, digits aside.
fn format_glyphs(fmt: NumberFormat) -> &'static str {
    match fmt {
        NumberFormat::Chips => ",.KMB",
        NumberFormat::Money => ".,$KMB",
        // `B` and `b` spell the unit, not a multiplier
        NumberFormat::Bb => ".,Bb",
    }
}

/// The glyphs a model must be able to emit to read slots written as `formats`.
pub fn required_charset(formats: &[NumberFormat]) -> BTreeSet<char> {
    formats
        .iter()
        .flat_map(|&fmt| format_glyphs(fmt).chars())
        .chain('0'..='9')
        .collect()
}

/// Rejects a model that lacks a glyph of `formats`: it would read that glyph as some other one.
pub fn check_charset(model: &dyn NumberFinder, formats: &[NumberFormat]) -> Result<(), String> {
    let charset = model.charset();
    let missing: Vec<String> = required_charset(formats)
        .difference(&charset)
        .map(|glyph| format!("{glyph:?}"))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "number model cannot emit required glyphs: {}",
            missing.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::NumberFormat::{Bb, Chips, Money};
    use super::{
        check_charset, classify_slot, parse_amount, required_charset, Amount, LineRead,
        NumberFinder, NumberFormat, ParseReject, SlotState, StubFinder,
    };
    use std::collections::BTreeSet;

    fn exact(value: f64) -> Result<Amount, ParseReject> {
        Ok(Amount {
            value,
            precision: 0.0,
        })
    }

    fn assert_rejects(fmt: NumberFormat, reject: ParseReject, texts: &[&str]) {
        for text in texts {
            assert_eq!(parse_amount(text, fmt), Err(reject), "{text:?} as {fmt:?}");
        }
    }

    #[test]
    fn parse_plain_and_grouped_chips() {
        assert_eq!(parse_amount("205", Chips), exact(205.0));
        assert_eq!(parse_amount("0", Chips), exact(0.0));
        assert_eq!(parse_amount("1,500", Chips), exact(1500.0));
        assert_eq!(parse_amount("12,345,678", Chips), exact(12_345_678.0));
    }

    #[test]
    fn parse_rejects_bad_comma_groups() {
        assert_rejects(
            Chips,
            ParseReject::BadCommaGroup,
            &[
                "1,50,0", "1,50", "1,5000", "1500,000", ",500", "500,", "1,,500", "0,500",
            ],
        );
        assert_rejects(Money, ParseReject::BadCommaGroup, &["1.250,000", "$12,50"]);
    }

    #[test]
    fn parse_money_and_bb_decimals() {
        assert_eq!(parse_amount("$1,250.50", Money), exact(1250.50));
        assert_eq!(parse_amount("0.50", Money), exact(0.50));
        assert_eq!(parse_amount("37.5", Bb), exact(37.5));
    }

    #[test]
    fn parse_rejects_misplaced_points() {
        assert_rejects(Money, ParseReject::TwoPoints, &["1.2.3"]);
        assert_rejects(Chips, ParseReject::PointNotAllowed, &["0.50"]);
        // three decimals without a suffix is a comma read as a point: a 1000x error
        assert_rejects(Money, ParseReject::PointNotAllowed, &["1.250", "$12.500"]);
        assert_rejects(Bb, ParseReject::PointNotAllowed, &["1.250"]);
        assert_rejects(Money, ParseReject::NoDigits, &[".", ".50", "5.", "$.5"]);
    }

    #[test]
    fn parse_rejects_a_leading_zero() {
        // "0.50" with its point lost must not read as 50
        assert_rejects(Chips, ParseReject::UnknownChar, &["050", "00"]);
        assert_rejects(Money, ParseReject::UnknownChar, &["$050", "01.50"]);
    }

    #[test]
    fn parse_abbreviations_carry_their_precision() {
        for (text, value, precision) in [
            ("1.2M", 1_200_000.0, 50_000.0),
            ("1.15M", 1_150_000.0, 5_000.0),
            ("$12K", 12_000.0, 500.0),
            ("2B", 2_000_000_000.0, 500_000_000.0),
        ] {
            assert_eq!(
                parse_amount(text, Money),
                Ok(Amount { value, precision }),
                "{text:?}"
            );
        }
        assert_rejects(Bb, ParseReject::SuffixNotAllowed, &["5K", "37.5BBB"]);
    }

    #[test]
    fn parse_rejects_a_comma_with_a_suffix() {
        // one point read as a comma would turn 1.25M into 1250M
        for fmt in [Money, Chips] {
            assert_rejects(fmt, ParseReject::BadCommaGroup, &["1,250M", "12,500K"]);
            assert_rejects(fmt, ParseReject::PointNotAllowed, &["1.250M"]);
        }
    }

    #[test]
    fn parse_abbreviated_chip_counts() {
        for (text, value, precision) in [
            ("1.25M", 1_250_000.0, 5_000.0),
            ("1.2M", 1_200_000.0, 50_000.0),
            ("5K", 5_000.0, 500.0),
        ] {
            assert_eq!(
                parse_amount(text, Chips),
                Ok(Amount { value, precision }),
                "{text:?}"
            );
        }
        assert_rejects(Chips, ParseReject::PointNotAllowed, &["1.50"]);
        assert_rejects(Chips, ParseReject::CurrencyNotAllowed, &["$1.25M"]);
    }

    #[test]
    fn parse_bb_unit() {
        for text in ["37.5", "37.5 BB", "37.5BB", "37.5 bb", "37.5bb", "37.5 Bb"] {
            assert_eq!(parse_amount(text, Bb), exact(37.5), "{text:?}");
        }
        assert_rejects(Bb, ParseReject::UnknownChar, &["37.5  BB"]);
        assert_rejects(Money, ParseReject::UnknownChar, &["37.5 BB", "37.5BB"]);
        assert_rejects(Chips, ParseReject::UnknownChar, &["37 BB", "37BB"]);
    }

    #[test]
    fn parse_rejects_an_over_long_digit_run() {
        assert_eq!(
            parse_amount("999999999999999", Chips),
            exact(999_999_999_999_999.0)
        );
        let endless = "9".repeat(400);
        assert_rejects(
            Chips,
            ParseReject::TooLong,
            &["1000000000000000", "1,000,000,000,000,000", &endless],
        );
        assert_rejects(Money, ParseReject::TooLong, &["10000000000000.00"]);
    }

    #[test]
    fn parse_rejects_currency_outside_money() {
        assert_rejects(Chips, ParseReject::CurrencyNotAllowed, &["$5"]);
        assert_rejects(Bb, ParseReject::CurrencyNotAllowed, &["$5"]);
        assert_rejects(Money, ParseReject::UnknownChar, &["5$", "$$5"]);
    }

    #[test]
    fn parse_rejects_empty_and_unknown_text() {
        assert_rejects(Chips, ParseReject::NoDigits, &["", ","]);
        assert_rejects(Money, ParseReject::NoDigits, &["$", "K"]);
        assert_rejects(
            Chips,
            ParseReject::UnknownChar,
            &["2O5", "2 05", " 205", "-5", "١٢"],
        );
        assert_rejects(Money, ParseReject::UnknownChar, &["1.2m", "1K2", "1.2MK"]);
    }

    #[test]
    fn classify_known_literals_ignoring_case_and_spacing() {
        for text in ["All-In", "ALL IN", "allin"] {
            assert_eq!(classify_slot(text, Chips), SlotState::AllIn, "{text:?}");
        }
        for text in ["Sitting Out", "SittingOut", "sitting out"] {
            assert_eq!(
                classify_slot(text, Chips),
                SlotState::SittingOut,
                "{text:?}"
            );
        }
    }

    #[test]
    fn classify_empty_and_amount() {
        for text in ["", "   "] {
            assert_eq!(classify_slot(text, Chips), SlotState::Empty, "{text:?}");
        }
        assert_eq!(
            classify_slot("205", Chips),
            SlotState::Amount(Amount {
                value: 205.0,
                precision: 0.0,
            })
        );
    }

    #[test]
    fn classify_a_garbled_read_as_unreadable_never_empty() {
        // a misread taken for empty would later become a confidently wrong zero
        for text in ["2O5", "-", "All"] {
            assert_eq!(
                classify_slot(text, Chips),
                SlotState::Unreadable,
                "{text:?}"
            );
        }
    }

    fn stub(charset: BTreeSet<char>) -> StubFinder {
        StubFinder {
            read: LineRead {
                text: "205".to_string(),
                char_conf: vec![0.9, 0.8, 0.7],
            },
            charset,
        }
    }

    fn assert_holds(fmt: NumberFormat, glyphs: &str) {
        let required = required_charset(&[fmt]);
        for glyph in glyphs.chars() {
            assert!(required.contains(&glyph), "{fmt:?} lacks {glyph:?}");
        }
    }

    #[test]
    fn required_charset_is_exactly_what_each_format_accepts() {
        for (fmt, glyphs) in [
            (Chips, "0123456789,.KMB"),
            (Money, "0123456789.,$KMB"),
            (Bb, "0123456789.,Bb"),
        ] {
            assert_eq!(
                required_charset(&[fmt]),
                glyphs.chars().collect(),
                "{fmt:?}"
            );
        }
    }

    #[test]
    fn required_charset_is_the_union_of_the_formats() {
        let both: BTreeSet<char> = &required_charset(&[Chips]) | &required_charset(&[Bb]);
        assert_eq!(required_charset(&[Chips, Bb]), both);
        assert_holds(Bb, "0123456789.,Bb");
        assert_eq!(required_charset(&[]), ('0'..='9').collect());
    }

    #[test]
    fn check_charset_names_every_missing_glyph() {
        let mut charset = required_charset(&[Chips]);
        charset.remove(&'7');
        let error = check_charset(&stub(charset.clone()), &[Chips]).unwrap_err();
        assert!(error.contains("'7'"), "{error}");

        charset.remove(&',');
        let error = check_charset(&stub(charset), &[Chips]).unwrap_err();
        assert!(error.contains("',', '7'"), "{error}");
    }

    #[test]
    fn check_charset_accepts_a_complete_model() {
        let formats = [Chips, Money, Bb];
        let mut charset = required_charset(&formats);
        assert_eq!(check_charset(&stub(charset.clone()), &formats), Ok(()));
        charset.insert('€');
        assert_eq!(check_charset(&stub(charset), &formats), Ok(()));
    }

    #[test]
    fn stub_finder_replays_its_script() {
        let finder = stub(required_charset(&[Chips]));
        let read = finder.recognize(&image::GrayImage::new(1, 1));
        assert_eq!(read.text, "205");
        assert_eq!(read.char_conf.len(), read.text.chars().count());
        assert_eq!(finder.charset(), required_charset(&[Chips]));
    }
}
