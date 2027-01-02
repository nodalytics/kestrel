//! The neural number reader: reads stacks, bets and pots. A confidently wrong amount costs money, so
//! everything doubtful is rejected.

// Nothing calls this outside tests until the reader is wired into the desktop connector.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeSet;

use image::GrayImage;
// `imageops` is used only by `preprocess_line`, which is gated the same way.
#[cfg(any(feature = "neural-reader", test))]
use image::imageops;

#[cfg(feature = "neural-reader")]
pub use runtime::OrtLineReader;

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
    /// The crop cuts the text off; the caller detects this, not [`classify_slot`]. The neural
    /// number loop constructs it from [`crop_is_clipped`].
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

/// A slot's `(value, reliable)`. Only an amount has a value, plus a positively empty slot that
/// reads as zero (`empty_is_zero`); a blind seat's posted chips are never fabricated as zero.
/// [`SlotState::Empty`] must mean a POSITIVELY blank crop: the caller confirms the crop holds no
/// ink (see [`crop_has_ink`]) before classifying, so a failed read on an inked crop is
/// [`SlotState::Unreadable`] here, never `Empty` → 0. Precision is dropped: an abbreviated amount
/// keeps `reliable: true` but the caller must carry [`Amount::precision`] on its output so a
/// consumer cannot size a bet off an inexact value.
pub fn resolve_slot_value(
    state: &SlotState,
    empty_is_zero: bool,
    is_blind: bool,
) -> (Option<f64>, bool) {
    match state {
        SlotState::Amount(amount) => (Some(amount.value), true),
        SlotState::Empty if empty_is_zero && !is_blind => (Some(0.0), true),
        // a status label is not an amount
        SlotState::Empty
        | SlotState::AllIn
        | SlotState::SittingOut
        | SlotState::Obscured
        | SlotState::Unreadable => (None, false),
    }
}

/// Chip conservation: whether the stacks and the pot add up to `table_chips` within `tol`. It only
/// confirms, so any missing value is `false`.
pub fn conservation_ok(
    stacks: &[Option<f64>],
    pot: Option<f64>,
    table_chips: Option<f64>,
    tol: f64,
) -> bool {
    let (Some(pot), Some(table_chips)) = (pot, table_chips) else {
        return false;
    };
    let seated: Option<f64> = stacks.iter().copied().sum();
    // no seats at all is missing data, even if the pot alone matches
    !stacks.is_empty() && seated.is_some_and(|sum| (sum + pot - table_chips).abs() <= tol)
}

/// What a recognizer read from a crop.
#[derive(Debug, Clone, PartialEq)]
pub struct LineRead {
    pub text: String,
    /// One confidence for each `char` of `text`.
    pub char_conf: Vec<f64>,
    /// For each `char` of `text`, its probability less the runner-up's.
    pub char_margin: Vec<f64>,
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

/// Stands for a step the model emitted but that cannot be named. No amount contains it, so the
/// read is rejected rather than shortened.
const UNKNOWN_GLYPH: char = '\u{FFFD}';

/// Greedy CTC decode: the best class of each timestep, repeats collapsed, `blank` dropped, the
/// rest named by `vocab`. A character's confidence is the softmax of the best class at the
/// timestep that emits it, and its margin is that less the second best's.
pub fn ctc_decode(logits: &[Vec<f32>], vocab: &[char], blank: usize) -> LineRead {
    let mut text = String::new();
    let mut char_conf: Vec<f64> = Vec::new();
    let mut char_margin: Vec<f64> = Vec::new();
    let mut previous = None;
    for row in logits {
        let best = (!row.iter().any(|v| v.is_nan()))
            .then(|| (0..row.len()).max_by(|&a, &b| row[a].total_cmp(&row[b])))
            .flatten();
        let (conf, margin) = best.map_or((0.0, 0.0), |best| {
            let max = f64::from(row[best]);
            let relative = |v: f32| (f64::from(v) - max).exp();
            let conf = 1.0 / row.iter().map(|&v| relative(v)).sum::<f64>();
            let second = (0..row.len())
                .filter(|&i| i != best)
                .map(|i| row[i])
                .max_by(f32::total_cmp);
            (conf, conf - second.map_or(0.0, |v| conf * relative(v)))
        });
        // a row with no best class (`None`) is always emitted, never merged or dropped
        if best.is_none() || (best != previous && best != Some(blank)) {
            let glyph = best.and_then(|i| vocab.get(i).copied());
            text.push(glyph.unwrap_or(UNKNOWN_GLYPH));
            char_conf.push(conf);
            char_margin.push(margin);
        }
        previous = best;
    }
    LineRead {
        text,
        char_conf,
        char_margin,
    }
}

/// Whether a read is sure enough to use: every character's confidence is at least `min_conf` and its
/// margin at least `margin`. A non-finite value, a character without both, or no characters fail.
pub fn confidence_ok(read: &LineRead, min_conf: f64, margin: f64) -> bool {
    let chars = read.text.chars().count();
    let clears = |values: &[f64], floor: f64| {
        values.len() == chars && values.iter().all(|&v| v.is_finite() && v >= floor)
    };
    chars > 0 && clears(&read.char_conf, min_conf) && clears(&read.char_margin, margin)
}

/// Whether an independent glyph count agrees with the model's read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Witness {
    Pass,
    Fail,
    /// The crop could not be segmented cleanly.
    Unavailable,
}

/// Compares the glyph-kind sequence the model read with the one segmented in the crop
/// (`digit_vision::segmented_glyph_kinds`): `true` = a tall glyph, `false` = a separator dot. The
/// sequences must match in LENGTH and in separator POSITION — a dropped or added decimal/thousands
/// mark (a 10x/100x/1000x error) is a position difference a bare count would miss. An unclean
/// segmentation (`None`) is `Unavailable`, which the caller must NOT treat as a pass.
pub fn structure_witness(predicted: &[bool], segmented: Option<&[bool]>) -> Witness {
    match segmented {
        Some(seg) if seg == predicted => Witness::Pass,
        Some(_) => Witness::Fail,
        None => Witness::Unavailable,
    }
}

/// The luma from which a pixel counts as text: the client draws bright text on darker ground.
const INK_LUMA: u8 = 160;

/// Whether any pixel reaches the ink level: a positively-blank slot has none. An empty recognizer
/// read on a crop that HAS ink is a failed read ([`SlotState::Unreadable`]), never an empty slot —
/// which would later count as a fabricated zero. The sibling check to [`crop_is_clipped`].
pub fn crop_has_ink(crop: &GrayImage) -> bool {
    crop.pixels().any(|p| p.0[0] >= INK_LUMA)
}

/// Whether text touches the left or right edge of the crop, so that a digit may be cut off. A
/// cut number reads as a confident wrong one.
pub fn crop_is_clipped(crop: &GrayImage) -> bool {
    let Some(right) = crop.width().checked_sub(1) else {
        return true;
    };
    (0..crop.height()).any(|y| {
        [0, right]
            .iter()
            .any(|&x| crop.get_pixel(x, y).0[0] >= INK_LUMA)
    })
}

/// The input height of a PP-OCR recognition model.
const LINE_HEIGHT: u32 = 48;
/// Narrower lines are padded to this width, as in training.
const MIN_LINE_WIDTH: u32 = 320;
/// Wider than any amount; a crop that scales past it is not a number slot.
const MAX_LINE_WIDTH: u32 = 3200;

/// The model input for a crop, `3 x 48 x width` values in `-1..=1`, and that width: the crop
/// scaled to the line height, aligned left and padded with zeros. `None` for an unusable crop.
#[cfg(any(feature = "neural-reader", test))]
fn preprocess_line(crop: &GrayImage) -> Option<(Vec<f32>, usize)> {
    if crop.width() == 0 || crop.height() == 0 {
        return None;
    }
    let scaled =
        (u64::from(crop.width()) * u64::from(LINE_HEIGHT)).div_ceil(u64::from(crop.height()));
    let scaled = u32::try_from(scaled)
        .ok()
        .filter(|&w| w <= MAX_LINE_WIDTH)?;
    let resized = imageops::resize(crop, scaled, LINE_HEIGHT, imageops::FilterType::Triangle);
    let (width, height) = (scaled.max(MIN_LINE_WIDTH) as usize, LINE_HEIGHT as usize);
    let mut data = vec![0.0; 3 * height * width];
    for (x, y, pixel) in resized.enumerate_pixels() {
        let value = f32::from(pixel.0[0]) / 127.5 - 1.0;
        for channel in 0..3 {
            data[(channel * height + y as usize) * width + x as usize] = value;
        }
    }
    Some((data, width))
}

/// A model output of `classes` values per timestep, as logits. PP-OCR exports end in a softmax, so
/// rows that are already probabilities are turned back: softmax of their logarithm is themselves.
#[cfg(any(feature = "neural-reader", test))]
fn to_logits(out: &[f32], classes: usize) -> Vec<Vec<f32>> {
    let probabilities = out.chunks(classes).all(|row| {
        row.iter().all(|v| (0.0..=1.0).contains(v)) && (row.iter().sum::<f32>() - 1.0).abs() < 1e-3
    });
    out.chunks(classes)
        .map(|row| {
            row.iter()
                .map(|&v| if probabilities { v.ln() } else { v })
                .collect()
        })
        .collect()
}

/// The glyph of each model class, from a PP-OCR dictionary (one entry per line): class 0 is the
/// CTC blank, then the dictionary, then a space in the exports that have one class more.
#[cfg(any(feature = "neural-reader", test))]
fn vocab_from_dict(dict: &str, classes: usize) -> Result<Vec<char>, String> {
    // class 0 is never emitted
    let mut vocab = vec![UNKNOWN_GLYPH];
    vocab.extend(dict.lines().map(|entry| {
        let mut chars = entry.chars();
        match (chars.next(), chars.next()) {
            (Some(glyph), None) => glyph,
            _ => UNKNOWN_GLYPH,
        }
    }));
    if classes == vocab.len() + 1 {
        vocab.push(' ');
    }
    if classes != vocab.len() {
        return Err(format!(
            "the model has {classes} classes, but its dictionary has {} entries",
            dict.lines().count()
        ));
    }
    Ok(vocab)
}

#[cfg(feature = "neural-reader")]
// as for the module: nothing loads a model until the reader is wired in
#[cfg_attr(test, allow(dead_code))]
mod runtime {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::{Mutex, PoisonError};

    use ort::session::Session;
    use ort::value::TensorRef;

    use super::{
        ctc_decode, preprocess_line, to_logits, vocab_from_dict, GrayImage, LineRead, NumberFinder,
        LINE_HEIGHT, UNKNOWN_GLYPH,
    };
    use crate::connectors::card_detect::{open_session, Device};

    /// The CTC blank's class in PP-OCR models.
    const BLANK: usize = 0;

    /// A loaded line recognition model (PP-OCR recognition layout).
    pub struct OrtLineReader {
        // running a session needs `&mut`
        session: Mutex<Session>,
        /// The glyph of each class; the blank's entry is a placeholder.
        vocab: Vec<char>,
    }

    impl OrtLineReader {
        /// Loads an ONNX recognizer that carries its dictionary in the `character` metadata entry.
        pub fn load(path: &Path, device: Device) -> Result<Self, String> {
            let fail = |e: String| format!("number model {}: {e}", path.display());
            let session = open_session(path, device).map_err(fail)?;
            let dict = session
                .metadata()
                .map_err(|e| fail(e.to_string()))?
                .custom("character")
                .ok_or_else(|| fail("no `character` dictionary in its metadata".into()))?;
            // the class count is the last dimension of the output, `[1, timesteps, classes]`
            let shape = session
                .outputs()
                .first()
                .and_then(|o| o.dtype().tensor_shape());
            let classes = shape
                .filter(|shape| shape.len() == 3)
                .and_then(|shape| usize::try_from(shape[2]).ok())
                .ok_or_else(|| fail(format!("unexpected output shape {shape:?}")))?;
            let vocab = vocab_from_dict(&dict, classes).map_err(fail)?;
            Ok(OrtLineReader {
                session: Mutex::new(session),
                vocab,
            })
        }

        fn infer(&self, crop: &GrayImage) -> Result<LineRead, String> {
            let (data, width) = preprocess_line(crop).ok_or("unusable crop size")?;
            let height = LINE_HEIGHT as usize;
            let input = TensorRef::from_array_view(([1, 3, height, width], data.as_slice()))
                .map_err(|e| e.to_string())?;
            let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
            let outputs = session
                .run(ort::inputs![input])
                .map_err(|e| e.to_string())?;
            let (shape, out) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            let classes = self.vocab.len();
            match shape[..] {
                [1, steps, c] if steps > 0 && usize::try_from(c) == Ok(classes) => {}
                _ => return Err(format!("model output has shape {shape:?}")),
            }
            Ok(ctc_decode(&to_logits(out, classes), &self.vocab, BLANK))
        }
    }

    impl NumberFinder for OrtLineReader {
        /// An inference error is reported on stderr and reads as an unknown glyph: empty text
        /// would say the slot is empty.
        fn recognize(&self, crop: &GrayImage) -> LineRead {
            self.infer(crop).unwrap_or_else(|e| {
                eprintln!("number reader: inference failed: {e}");
                LineRead {
                    text: UNKNOWN_GLYPH.to_string(),
                    char_conf: vec![0.0],
                    char_margin: vec![0.0],
                }
            })
        }

        fn charset(&self) -> BTreeSet<char> {
            self.vocab
                .iter()
                .enumerate()
                .filter(|&(class, &glyph)| class != BLANK && glyph != UNKNOWN_GLYPH)
                .map(|(_, &glyph)| glyph)
                .collect()
        }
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
        check_charset, classify_slot, confidence_ok, crop_has_ink, crop_is_clipped, ctc_decode,
        parse_amount, preprocess_line, required_charset, structure_witness, to_logits,
        vocab_from_dict, Amount, LineRead, NumberFinder, NumberFormat, ParseReject, SlotState,
        StubFinder, Witness,
    };
    use super::{conservation_ok, resolve_slot_value};
    use image::{GrayImage, Luma};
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
                char_margin: vec![0.8, 0.6, 0.4],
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
        assert_eq!(read.char_margin.len(), read.text.chars().count());
        assert_eq!(finder.charset(), required_charset(&[Chips]));
    }

    /// Class 10 of [`decode_path`]'s logits.
    const BLANK: usize = 10;

    /// Decodes logits whose best class at each timestep is the given one.
    fn decode_path(path: &[usize]) -> LineRead {
        let logits: Vec<Vec<f32>> = path
            .iter()
            .map(|&best| {
                let mut row = vec![0.0; BLANK + 1];
                row[best] = 10.0;
                row
            })
            .collect();
        let vocab: Vec<char> = ('0'..='9').collect();
        ctc_decode(&logits, &vocab, BLANK)
    }

    #[test]
    fn ctc_collapses_repeats_and_drops_blanks() {
        let read = decode_path(&[2, 2, BLANK, 0, 5]);
        assert_eq!(read.text, "205");
        assert_eq!(read.char_conf.len(), 3);
        let softmax = 1.0 / (1.0 + 10.0 * (-10f64).exp());
        assert!(read.char_conf.iter().all(|c| (c - softmax).abs() < 1e-9));
    }

    #[test]
    fn ctc_keeps_a_digit_doubled_across_a_blank() {
        assert_eq!(decode_path(&[2, BLANK, 2]).text, "22");
    }

    #[test]
    fn ctc_never_drops_a_step_it_cannot_name() {
        // a class outside the vocabulary and a NaN row: dropping either would shorten the amount
        let vocab = ['1'];
        for row in [vec![0.0, 0.0, 9.0], vec![f32::NAN, 1.0, 0.0]] {
            let read = ctc_decode(&[vec![9.0, 0.0, 0.0], row], &vocab, 1);
            assert_eq!(read.text, "1\u{FFFD}");
            assert_eq!(read.char_conf.len(), 2);
            assert_eq!(read.char_margin.len(), 2);
            assert_eq!(classify_slot(&read.text, Chips), SlotState::Unreadable);
        }
    }

    #[test]
    fn probability_rows_keep_their_confidence() {
        // PP-OCR ends in a softmax: a second one would flatten every confidence
        let logits = to_logits(&[0.9, 0.1, 0.0, 0.2, 0.8, 0.0], 3);
        let read = ctc_decode(&logits, &['1', '2'], 2);
        assert_eq!(read.text, "12");
        assert!((read.char_conf[0] - 0.9).abs() < 1e-6, "{read:?}");
        assert!((read.char_conf[1] - 0.8).abs() < 1e-6, "{read:?}");
        // real logits stay as they are
        assert_eq!(to_logits(&[3.0, -1.0], 2), [vec![3.0, -1.0]]);
    }

    #[test]
    fn dictionary_lines_up_with_the_models_classes() {
        // blank first, then the dictionary, then (in most PP-OCR exports) a space
        assert_eq!(vocab_from_dict("0\n1\n", 3), Ok(vec!['\u{FFFD}', '0', '1']));
        assert_eq!(
            vocab_from_dict("0\nab\n", 4),
            Ok(vec!['\u{FFFD}', '0', '\u{FFFD}', ' '])
        );
        assert!(vocab_from_dict("0\n1\n", 5).is_err());
        assert!(vocab_from_dict("0\n1\n", 2).is_err());
    }

    #[test]
    fn preprocess_scales_to_the_line_height_and_pads_on_the_right() {
        let crop = GrayImage::from_pixel(20, 24, Luma([255]));
        let (data, width) = preprocess_line(&crop).unwrap();
        assert_eq!((width, data.len()), (320, 3 * 48 * 320));
        assert_eq!([data[0], data[39], data[40]], [1.0, 1.0, 0.0]);
        let wide = GrayImage::new(400, 24);
        assert_eq!(preprocess_line(&wide).unwrap().1, 800);
        assert!(preprocess_line(&GrayImage::new(0, 24)).is_none());
        assert!(preprocess_line(&GrayImage::new(4000, 2)).is_none());
    }

    /// A dark crop with a bright block of `width` x `height` at `x`, `y`.
    fn crop_with_ink(x: u32, y: u32, width: u32, height: u32) -> GrayImage {
        let mut crop = GrayImage::from_pixel(30, 20, Luma([40]));
        for dy in 0..height {
            for dx in 0..width {
                crop.put_pixel(x + dx, y + dy, Luma([230]));
            }
        }
        crop
    }

    #[test]
    fn a_glyph_on_a_side_edge_is_clipped() {
        assert!(crop_is_clipped(&crop_with_ink(0, 0, 3, 20)));
        assert!(crop_is_clipped(&crop_with_ink(29, 8, 1, 1)));
        assert!(crop_is_clipped(&GrayImage::new(0, 0)));
    }

    #[test]
    fn ink_presence_tells_a_blank_crop_from_an_inked_one() {
        // a positively-blank crop has no ink; any glyph (even one not touching an edge) does. This
        // is what keeps an empty recognizer read on an INKED crop from being taken for an empty slot
        // (which would count as a fabricated zero).
        let dark = GrayImage::from_pixel(30, 20, Luma([40]));
        assert!(!crop_has_ink(&dark));
        assert!(crop_has_ink(&crop_with_ink(12, 4, 6, 12)));
        // ink on a side edge still counts as ink (clipped, but not blank)
        assert!(crop_has_ink(&crop_with_ink(0, 0, 3, 20)));
        // an empty crop holds no ink
        assert!(!crop_has_ink(&GrayImage::new(0, 0)));
    }

    #[test]
    fn a_centered_glyph_is_not_clipped() {
        assert!(!crop_is_clipped(&crop_with_ink(12, 4, 6, 12)));
        // the top and bottom edges do not cut a digit off the amount
        assert!(!crop_is_clipped(&crop_with_ink(12, 0, 6, 20)));
    }

    #[test]
    fn ctc_margin_is_the_best_probability_less_the_runner_up() {
        let logits = to_logits(&[0.7, 0.2, 0.1, 0.05, 0.5, 0.45], 3);
        let read = ctc_decode(&logits, &['1', '2', '3'], 3);
        assert_eq!(read.text, "12");
        assert!((read.char_margin[0] - 0.5).abs() < 1e-6, "{read:?}");
        assert!((read.char_margin[1] - 0.05).abs() < 1e-6, "{read:?}");
        // with one class there is no runner-up
        assert_eq!(ctc_decode(&[vec![2.0]], &['1'], 1).char_margin, [1.0]);
    }

    #[test]
    fn ctc_infinite_logits_never_pass_the_gate() {
        for row in [vec![f32::INFINITY, 0.0], vec![f32::NEG_INFINITY; 2]] {
            let read = ctc_decode(&[row], &['1', '2'], 2);
            assert!(!confidence_ok(&read, 0.0, 0.0), "{read:?}");
        }
    }

    fn read_with(char_conf: &[f64], char_margin: &[f64]) -> LineRead {
        LineRead {
            text: "205".to_string(),
            char_conf: char_conf.to_vec(),
            char_margin: char_margin.to_vec(),
        }
    }

    #[test]
    fn confidence_is_the_minimum_not_the_mean() {
        let margins = [0.9; 3];
        let read = read_with(&[0.99, 0.99, 0.6], &margins);
        assert!(!confidence_ok(&read, 0.8, 0.5));
        // the floors themselves pass
        assert!(confidence_ok(&read_with(&[0.8; 3], &[0.5; 3]), 0.8, 0.5));
    }

    #[test]
    fn confidence_needs_every_margin() {
        let read = read_with(&[0.99; 3], &[0.9, 0.4, 0.9]);
        assert!(!confidence_ok(&read, 0.8, 0.5));
    }

    #[test]
    fn confidence_rejects_non_finite_values() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let values = [0.9, bad, 0.9];
            assert!(!confidence_ok(&read_with(&values, &[0.9; 3]), 0.8, 0.5));
            assert!(!confidence_ok(&read_with(&[0.9; 3], &values), 0.8, 0.5));
        }
    }

    #[test]
    fn confidence_rejects_a_length_mismatch() {
        let (full, short) = ([0.9; 3], [0.9; 2]);
        let long = [0.9; 4];
        for (conf, margin) in [
            (&short[..], &short[..]),
            (&short[..], &full[..]),
            (&full[..], &short[..]),
            (&long[..], &long[..]),
        ] {
            let read = read_with(conf, margin);
            assert!(!confidence_ok(&read, 0.8, 0.5), "{read:?}");
        }
    }

    #[test]
    fn confidence_rejects_an_empty_read() {
        let read = LineRead {
            text: String::new(),
            char_conf: Vec::new(),
            char_margin: Vec::new(),
        };
        assert!(!confidence_ok(&read, 0.0, 0.0));
    }

    #[test]
    fn structure_witness_compares_the_glyph_sequences() {
        let digits3 = [true, true, true];
        assert_eq!(structure_witness(&digits3, Some(&digits3)), Witness::Pass);
        // a dropped glyph
        assert_eq!(
            structure_witness(&digits3, Some(&[true, true])),
            Witness::Fail
        );
        assert_eq!(structure_witness(&digits3, None), Witness::Unavailable);
        // separator POSITION matters: "1250" (all tall) vs a crop that shows "12.50" (a dot inside)
        let no_sep = [true, true, true, true];
        let with_sep = [true, true, false, true, true];
        assert_eq!(structure_witness(&no_sep, Some(&with_sep)), Witness::Fail);
        assert_eq!(structure_witness(&with_sep, Some(&with_sep)), Witness::Pass);
    }

    #[test]
    fn conservation_confirms_only_a_complete_matching_total() {
        let stacks = [Some(100.0), Some(400.0), Some(1000.0)];
        assert!(conservation_ok(&stacks, Some(0.0), Some(1500.0), 0.0));
        assert!(conservation_ok(&stacks, Some(1.0), Some(1500.0), 1.0));
        // a mismatch either way
        assert!(!conservation_ok(&stacks, Some(50.0), Some(1500.0), 0.0));
        assert!(!conservation_ok(&stacks, Some(0.0), Some(1600.0), 1.0));
    }

    #[test]
    fn conservation_never_confirms_on_missing_values() {
        let full = [Some(100.0), Some(400.0), Some(1000.0)];
        // the known seats alone reach the total, yet the unknown one still blocks
        let gap = [Some(500.0), Some(1000.0), None];
        assert!(!conservation_ok(&gap, Some(0.0), Some(1500.0), 0.0));
        assert!(!conservation_ok(&full, None, Some(1500.0), 0.0));
        assert!(!conservation_ok(&full, Some(0.0), None, 0.0));
        // no seats read at all is not a complete table
        assert!(!conservation_ok(&[], Some(1500.0), Some(1500.0), 0.0));
    }

    #[test]
    fn only_an_empty_non_blind_zeroing_slot_reads_as_zero() {
        let empty = SlotState::Empty;
        assert_eq!(resolve_slot_value(&empty, true, false), (Some(0.0), true));
        // the same slot, unreadable, stays null
        let unreadable = SlotState::Unreadable;
        assert_eq!(resolve_slot_value(&unreadable, true, false), (None, false));
        // a posted blind is never fabricated away
        assert_eq!(resolve_slot_value(&empty, true, true), (None, false));
        assert_eq!(resolve_slot_value(&empty, false, false), (None, false));
        assert_eq!(resolve_slot_value(&empty, false, true), (None, false));
    }

    #[test]
    fn only_an_amount_or_a_zeroing_empty_has_a_value() {
        let amount = classify_slot("1,500", Chips);
        for (empty_is_zero, is_blind) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            assert_eq!(
                resolve_slot_value(&amount, empty_is_zero, is_blind),
                (Some(1500.0), true)
            );
            for state in [
                SlotState::Unreadable,
                SlotState::Obscured,
                SlotState::AllIn,
                SlotState::SittingOut,
            ] {
                assert_eq!(
                    resolve_slot_value(&state, empty_is_zero, is_blind),
                    (None, false),
                    "{state:?}"
                );
            }
        }
    }
}
