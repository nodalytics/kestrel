//! The neural number reader: reads stacks, bets and pots. A confidently wrong amount costs money, so
//! everything doubtful is rejected.

// Nothing calls this outside tests until the reader is wired into the desktop connector.
#![cfg_attr(not(test), allow(dead_code))]

/// What a number slot shows. The connector spec declares it; it is never guessed from the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberFormat {
    /// Whole chips, with optional thousands commas.
    Chips,
    /// An optional leading `$`, thousands commas, cents, and a `K`, `M` or `B` suffix.
    Money,
    /// Big blinds: commas and a decimal point.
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
    /// The format has no point, or this many decimals is more likely a misread comma.
    PointNotAllowed,
    CurrencyNotAllowed,
}

/// The most decimals an unabbreviated amount shows: `1.250` is far more likely `1,250` misread.
const MAX_DECIMALS: usize = 2;

/// Parses `text` exactly as the slot's format allows, or rejects it.
pub fn parse_amount(text: &str, fmt: NumberFormat) -> Result<Amount, ParseReject> {
    let body = match text.strip_prefix('$') {
        Some(_) if fmt != NumberFormat::Money => return Err(ParseReject::CurrencyNotAllowed),
        Some(rest) => rest,
        None => text,
    };
    let (body, multiplier) = match body.char_indices().next_back() {
        Some((end, suffix @ ('K' | 'M' | 'B'))) => {
            if fmt != NumberFormat::Money {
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
        Some(_) if fmt == NumberFormat::Chips => return Err(ParseReject::PointNotAllowed),
        Some((_, decimals)) if decimals.contains('.') => return Err(ParseReject::TwoPoints),
        Some((whole, decimals)) if whole.is_empty() || decimals.is_empty() => {
            return Err(ParseReject::NoDigits)
        }
        Some(parts) => parts,
    };
    if decimals.contains(',') {
        return Err(ParseReject::BadCommaGroup);
    }
    if multiplier.is_none() && decimals.len() > MAX_DECIMALS {
        return Err(ParseReject::PointNotAllowed);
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
    let digits: f64 = digits.parse().map_err(|_| ParseReject::NoDigits)?;
    let scale = 10f64.powf(decimals.len() as f64);
    let unit = multiplier.unwrap_or(1.0);
    Ok(Amount {
        value: digits * unit / scale,
        precision: multiplier.map_or(0.0, |unit| unit / scale / 2.0),
    })
}

#[cfg(test)]
mod tests {
    use super::NumberFormat::{Bb, Chips, Money};
    use super::{parse_amount, Amount, NumberFormat, ParseReject};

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
            ("1.250M", 1_250_000.0, 500.0),
        ] {
            assert_eq!(
                parse_amount(text, Money),
                Ok(Amount { value, precision }),
                "{text:?}"
            );
        }
        assert_rejects(Chips, ParseReject::SuffixNotAllowed, &["1.2M", "5K"]);
        assert_rejects(Bb, ParseReject::SuffixNotAllowed, &["5K", "37.5BB"]);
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
}
