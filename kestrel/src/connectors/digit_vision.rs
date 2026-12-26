//! Pure-Rust digit / number reader for ACR stack & bet amounts (upright white-on-dark font).
//!
//! Ported from the validated spike. Segments a number region into connected components,
//! normalizes each glyph to 64×64 (the same `fit_to_canvas` the card reader uses, so template
//! sets are comparable), classifies each by Dice vs harvested `0-9` (+ `$`) templates, and
//! reassembles the number with decimal-point detection. No OCR.
//!
//! Money-safety: a number is only returned (`reliable`, `value: Some`) when every tall glyph was
//! confidently a digit (or the leading `$`) AND the decimal point could be placed unambiguously.
//! Anything else makes the whole read unreliable with `value: None` — no read beats a wrong read.
//! Three layers keep it honest:
//!   1. COMPLETENESS. A missing digit reads as its nearest neighbour however wide the margin
//!      (measured: a missing template wins by ~0.09 while a correct-but-confusable digit can win
//!      by as little as 0.037 — the wrong read looks *more* confident), so a complete, validated
//!      `0-9` set is mandatory; `margin` cannot substitute for it.
//!   2. MARGIN. GIVEN a complete set, a thin best-minus-runner-up means two digits are genuinely
//!      confusable (0/8, 5/6); rejecting is then the safe call (see `DigitConfig::margin`).
//!   3. DECIMAL. ACR amounts have 0 or exactly 2 decimals. Among dot components between the first
//!      and last digit: exactly one that genuinely sits with 2 digits to its right (and ≥1 to its
//!      left) → split there; zero → integer, but a 4+ digit integer is a missed point → reject; a
//!      dot in any other position (misplaced, a thousands comma, noise) or more than one → reject.
//!
//! verify-after-act on money fields remains the backstop for whatever slips through.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use image::{imageops::FilterType, GrayImage, Luma, RgbImage};
use imageproc::contrast::otsu_level;
use imageproc::region_labelling::{connected_components, Connectivity};

use super::card_vision::{dice, fit_to_canvas, resize_scale};

/// acceptance thresholds for the digit reader.
#[derive(Clone, Copy, Debug)]
pub struct DigitConfig {
    /// drop a glyph that matches no template at least this well.
    pub threshold: f64,
    /// best-minus-runner-up required; a mild tie-breaker only (see the money-safety note).
    pub margin: f64,
    /// Opt out of the mandatory complete-`0-9` check in [`DigitReader::load`]. Set this ONLY for a
    /// reader whose connector has RAISED `threshold` above the measured nearest-impostor score for
    /// an absent digit, so a missing glyph SAFE-REJECTS (reads `None`) instead of matching a nearest
    /// neighbour — the ACR spin pot/bet readers do exactly this (threshold `0.85` > impostor `~0.77`,
    /// proven by the harvest tools' leave-one-digit-out test). Default `false`: an incomplete set is
    /// refused unless the author has acknowledged the threshold-based safe-reject here.
    pub allow_incomplete: bool,
}

impl Default for DigitConfig {
    fn default() -> Self {
        // margin rejects genuinely confusable digits (e.g. 0/8, 5/6) GIVEN a complete template
        // set; it is NOT a substitute for completeness — a missing digit still reads as its
        // nearest neighbour however wide the margin. Tuned so money-safe rejects beat wrong reads.
        DigitConfig {
            threshold: 0.70,
            margin: 0.08,
            allow_incomplete: false,
        }
    }
}

/// Money-safety floor for `allow_incomplete`: an incomplete set opts out of the completeness check,
/// so its missing-digit SAFE-REJECT relies entirely on the threshold being above the nearest-impostor
/// score. `DigitReader::load` refuses an incomplete, opted-in set whose `threshold` is below this.
/// 0.85 = the value the ACR spin connectors proved safe (measured impostor ~0.77 + headroom); a
/// reader that needs a lower threshold must complete its 0-9 set instead of opting out.
const INCOMPLETE_THRESHOLD_FLOOR: f64 = 0.85;

/// Money-safety (COMPLETENESS, read-level): reject the read when at least this fraction of the
/// region's foreground pixels land in components the segmenter DROPS — i.e. neither a tall glyph
/// nor a baseline decimal dot. A dropped glyph-sized chunk of ink means a digit was silently lost
/// and the surviving digits would read confident-WRONG (e.g. a slanted italic "1" fragments into a
/// dropped piece, leaving a lone "0" that reads as 0). Calibrated on the ACR spin bet set: clean
/// active-bet reads leave 0.000 unaccounted, while the fragmenting italic "1" leaves 0.188 — 0.10
/// sits in that gap with wide margin on both sides (tolerates anti-aliasing speckle, catches a lost
/// glyph). Complements, not replaces, the per-glyph threshold/margin and COMPLETENESS guards above.
const DROPPED_FG_FLOOR: f64 = 0.10;

/// Preprocessing for the WHITE-ITALIC pot font (ACR spin "Total : N": white italic digits with an
/// orange drop-shadow, on a dark pill). Isolates the glyphs by a per-pixel "white" test — bright
/// AND achromatic — which drops the orange shadow (big channel spread), the dark/green/blue felt
/// (low min channel), AND, via the high brightness floor, the faint anti-aliased pixels that bridge
/// adjacent italic digits (the glyph cores sit ~255; the inter-digit bridge is dimmer). Dropping the
/// bridge is what lets the connected-component splitter see one component per digit — upright-font
/// Otsu thresholding keeps the bridge and merges touching digits into one unreadable blob.
#[derive(Clone, Copy, Debug)]
pub struct ItalicPrep {
    /// min(R,G,B) must be ≥ this. High (keeps near-white cores, drops the dimmer inter-digit bridge).
    pub white_min: u8,
    /// max(R,G,B) − min(R,G,B) must be ≤ this (achromatic: drops the high-spread orange shadow).
    pub spread_max: u8,
}

impl Default for ItalicPrep {
    fn default() -> Self {
        // Calibrated against the spin-pot capture set (values 10/20/30/45/50/80/131): white_min 240
        // is the lowest floor that separates EVERY touching 2-digit pair into two components while
        // the glyph cores (~255) survive intact — measured bridge brightness tops out ~234, so 240
        // sits in the gap with headroom. spread_max 45 admits the near-grey anti-aliased glyph edges
        // yet still rejects the orange shadow (spread ~240). A merge that slips through still reads
        // as an over-wide blob that fails the Dice threshold → null (money-safe), never a wrong value.
        ItalicPrep {
            white_min: 240,
            spread_max: 45,
        }
    }
}

/// Binary mask (255 = white glyph pixel, 0 = background) of a COLOUR crop by the [`ItalicPrep`]
/// "white" test. Used by the white-italic read/harvest path; see [`ItalicPrep`].
pub fn white_mask(color: &RgbImage, prep: ItalicPrep) -> GrayImage {
    let mut out = GrayImage::new(color.width(), color.height());
    for (o, p) in out.pixels_mut().zip(color.pixels()) {
        let (r, g, b) = (p[0], p[1], p[2]);
        let mn = r.min(g).min(b);
        let mx = r.max(g).max(b);
        o[0] = if mn >= prep.white_min && mx - mn <= prep.spread_max {
            255
        } else {
            0
        };
    }
    out
}

/// result of reading one number region.
#[derive(Clone, Debug, Default)]
pub struct NumberReading {
    /// parsed value, or `None` when the read was rejected (money-safe).
    pub value: Option<f64>,
    /// rendered digits (with `.`) even when rejected, for logging/debugging.
    pub text: String,
    /// true only when every tall glyph was a confident digit/`$`.
    pub reliable: bool,
}

/// digit template set (`0-9` and `$`) and thresholds.
pub struct DigitReader {
    templates: Vec<(char, GrayImage)>,
    cfg: DigitConfig,
}

impl DigitReader {
    /// load 64×64 glyph templates from a directory. Label = file name up to the first `_`;
    /// a single digit char `0`-`9`, or `dollar` → `$`. Other files are ignored.
    pub fn load(dir: &Path, cfg: DigitConfig) -> Result<Self, String> {
        let templates = load_digit_dir(dir)?;
        if templates.is_empty() {
            return Err(format!("no digit templates in {}", dir.display()));
        }
        // Money-safety (COMPLETENESS, layer 1): a missing digit classifies as its nearest neighbour
        // with a confident margin (the module note measures the wrong read winning by ~0.09), so
        // `margin` cannot substitute for a full 0-9 set — a reader built from an incomplete directory
        // would emit confident-WRONG stack/pot/bet values.
        let present: std::collections::BTreeSet<char> = templates
            .iter()
            .map(|t| t.0)
            .filter(|c| c.is_ascii_digit())
            .collect();
        let missing: String = ('0'..='9').filter(|d| !present.contains(d)).collect();
        if !missing.is_empty() {
            // Refuse the incomplete set UNLESS the caller opts in via `allow_incomplete` (for a reader
            // whose connector has RAISED `threshold` above the missing-digit impostor so an absent
            // glyph SAFE-REJECTS; see `DigitConfig::allow_incomplete`).
            if !cfg.allow_incomplete {
                return Err(format!(
                    "incomplete digit template set in {}: missing {}",
                    dir.display(),
                    missing
                ));
            }
            // The opt-in's safe-reject depends ENTIRELY on the raised threshold, so enforce a floor —
            // otherwise a connector could disable the completeness guard yet keep a low threshold and
            // read confident-WRONG digits. Turn the author's discipline into an invariant.
            if cfg.threshold < INCOMPLETE_THRESHOLD_FLOOR {
                return Err(format!(
                    "digit set in {} is incomplete (missing {}) and allow_incomplete is set, but \
                     threshold {} is below the safe floor {} — raise the threshold above the \
                     missing-digit impostor, or complete the 0-9 set",
                    dir.display(),
                    missing,
                    cfg.threshold,
                    INCOMPLETE_THRESHOLD_FLOOR
                ));
            }
        }
        Ok(DigitReader { templates, cfg })
    }

    /// build from in-memory templates (for the harvest tool and tests).
    pub fn from_templates(templates: Vec<(char, GrayImage)>, cfg: DigitConfig) -> Self {
        DigitReader { templates, cfg }
    }

    /// which digit chars have at least one template (for completeness checks).
    pub fn coverage(&self) -> std::collections::BTreeSet<char> {
        self.templates
            .iter()
            .map(|t| t.0)
            .filter(|c| c.is_ascii_digit())
            .collect()
    }

    /// read one number region (grayscale, tightly cropped around the amount text, upright white-on-
    /// dark font).
    pub fn read(&self, region: &GrayImage) -> NumberReading {
        let (comps, dropped_frac) = segment(region);
        self.assemble(comps, dropped_frac)
    }

    /// read one WHITE-ITALIC number region (ACR spin "Total : N", cropped to just the digits, after
    /// the "Total :" prefix) from the COLOUR crop. The glyphs are isolated by the [`ItalicPrep`]
    /// white test; see [`segment_white_italic`]. Same money-safe acceptance as [`read`](Self::read):
    /// a glyph that cannot be confidently called a digit (e.g. an absent 6/7/9 template) rejects the
    /// whole read (`value: None`) rather than matching the nearest present digit.
    pub fn read_white_italic(&self, color: &RgbImage, prep: ItalicPrep) -> NumberReading {
        let (comps, dropped_frac) = segment_white_italic(color, prep);
        self.assemble(comps, dropped_frac)
    }

    /// Per-glyph diagnostic for the white-italic path: for each tall glyph (left→right), the best
    /// digit char, its Dice score, and the runner-up char's score. For calibrating the acceptance
    /// threshold/margin and auditing the missing-digit (6/7/9) safe-reject. Not used at read time.
    #[doc(hidden)]
    pub fn white_italic_glyph_scores(
        &self,
        color: &RgbImage,
        prep: ItalicPrep,
    ) -> Vec<(char, f64, f64)> {
        let mut comps = segment_white_italic(color, prep).0;
        comps.retain(|c| c.is_tall);
        comps
            .iter()
            .map(|c| classify(&c.glyph, &self.templates))
            .collect()
    }

    /// classify the segmented glyphs and assemble them into a number, with the money-safe decimal
    /// and completeness rules. Shared by [`read`](Self::read) and
    /// [`read_white_italic`](Self::read_white_italic) so both paths apply the identical acceptance.
    fn assemble(&self, comps: Vec<Comp>, dropped_frac: f64) -> NumberReading {
        let mut hits: Vec<(i64, char)> = Vec::new();
        let mut reliable = true;
        for c in comps.iter().filter(|c| c.is_tall) {
            let (ch, best, second) = classify(&c.glyph, &self.templates);
            if ch == '$' && best >= self.cfg.threshold {
                continue; // a confident dollar sign — drop it
            }
            // require the best match to clear the floor AND beat the runner-up by `margin`;
            // with a COMPLETE template set a thin margin means two digits are genuinely
            // confusable, so rejecting (unreliable) is the money-safe call.
            if ch.is_ascii_digit()
                && best >= self.cfg.threshold
                && (best - second) >= self.cfg.margin
            {
                hits.push((c.xc, ch));
            } else {
                reliable = false; // a tall glyph we cannot confidently call a digit
            }
        }
        hits.sort_by_key(|h| h.0);
        let chars: String = hits.iter().map(|h| h.1).collect();
        if chars.is_empty() {
            return NumberReading {
                value: None,
                text: String::new(),
                reliable: false,
            };
        }
        // decimal: ACR amounts have 0 or exactly 2 decimal places. Consider only dots sitting
        // strictly BETWEEN the first and last digit (drops edge artifacts left of the `$`).
        let (lo, hi) = (hits.first().unwrap().0, hits.last().unwrap().0);
        let dots: Vec<i64> = comps
            .iter()
            .filter(|c| c.is_dot && c.xc > lo && c.xc < hi)
            .map(|c| c.xc)
            .collect();
        let text = match dots.len() {
            // no decimal: a 1-3 digit round amount is plausible; a 4+ digit amount with no dot
            // is almost certainly a MISSED decimal point (a $43128 stack is absurd at these
            // stakes) — reject rather than emit a 100x-wrong integer.
            0 => {
                if chars.len() >= 4 {
                    reliable = false;
                }
                chars.clone()
            }
            // one candidate: accept ONLY if it genuinely sits with exactly 2 digits to its right
            // and at least one to its left (ACR cents are always 2 digits). Any other position is a
            // misplaced dot, a thousands comma, or noise — splitting by count alone would emit a
            // confident-wrong amount, so reject instead.
            1 => {
                let right = hits.iter().filter(|h| h.0 > dots[0]).count();
                let left = hits.len() - right;
                if right == 2 && left >= 1 {
                    let split = chars.len() - 2;
                    format!("{}.{}", &chars[..split], &chars[split..])
                } else {
                    reliable = false;
                    chars.clone()
                }
            }
            _ => {
                reliable = false; // multiple decimal candidates — cannot place the point safely
                chars.clone()
            }
        };
        // Read-level COMPLETENESS: if the segmenter dropped a glyph-sized chunk of foreground
        // (neither a tall glyph nor a baseline dot), a digit was silently lost and the surviving
        // digits would read confident-WRONG — reject. See `DROPPED_FG_FLOOR`.
        if dropped_frac >= DROPPED_FG_FLOOR {
            reliable = false;
        }
        let value = if reliable { text.parse().ok() } else { None };
        NumberReading {
            value,
            text,
            reliable,
        }
    }
}

// ---- segmentation ---------------------------------------------------------

struct Comp {
    xc: i64,
    is_tall: bool,
    is_dot: bool,
    /// Wider than tall, as glyphs that touch are.
    is_wide: bool,
    glyph: GrayImage, // normalized 64×64
}

/// foreground = BRIGHT pixels (digits are white on dark) → 255. (Opposite polarity to the card
/// reader's `otsu_inv`, which keys on dark glyphs.)
fn otsu_bright(img: &GrayImage) -> GrayImage {
    let t = otsu_level(img);
    let mut out = GrayImage::new(img.width(), img.height());
    for (o, p) in out.pixels_mut().zip(img.pixels()) {
        o[0] = if p[0] > t { 255 } else { 0 };
    }
    out
}

/// segment an upright white-on-dark number region: 4× CatmullRom upscale, bright-Otsu threshold,
/// then connected components.
fn segment(region: &GrayImage) -> (Vec<Comp>, f64) {
    let big = resize_scale(region, 4.0, 4.0, FilterType::CatmullRom);
    components(&otsu_bright(&big))
}

/// segment a WHITE-ITALIC number region (the ACR spin pot) from the COLOUR crop. The white test
/// runs at NATIVE resolution so the high brightness floor breaks the inter-digit bridge BEFORE any
/// interpolation; the 4× upscale then uses Nearest (CatmullRom would re-interpolate a bridge across
/// the gap). The 4× factor matches [`segment`] so [`components`]' area/height thresholds apply
/// unchanged, and templates harvested through this same path match what the reader produces.
fn segment_white_italic(color: &RgbImage, prep: ItalicPrep) -> (Vec<Comp>, f64) {
    let mask = white_mask(color, prep);
    let big = resize_scale(&mask, 4.0, 4.0, FilterType::Nearest);
    components(&big)
}

/// connected-component extraction shared by both segmenters: labels the bright pixels of an already-
/// binarized, 4×-upscaled region and returns the tall glyph / decimal-dot components, each normalized
/// to a 64×64 canvas.
fn components(binary: &GrayImage) -> (Vec<Comp>, f64) {
    let labels = connected_components(binary, Connectivity::Eight, Luma([0u8]));
    let h = binary.height() as i64;

    // per-label bbox + area
    let mut acc: BTreeMap<u32, (i64, i64, i64, i64, i64)> = BTreeMap::new();
    for y in 0..labels.height() {
        for x in 0..labels.width() {
            let l = labels.get_pixel(x, y)[0];
            if l == 0 {
                continue;
            }
            let (xi, yi) = (x as i64, y as i64);
            let e = acc.entry(l).or_insert((xi, yi, xi, yi, 0));
            e.0 = e.0.min(xi);
            e.1 = e.1.min(yi);
            e.2 = e.2.max(xi);
            e.3 = e.3.max(yi);
            e.4 += 1;
        }
    }

    // Track total vs KEPT foreground so the reader can reject a read that silently dropped a
    // glyph-sized chunk of ink (see `DROPPED_FG_FLOOR`).
    let total_fg: i64 = acc.values().map(|v| v.4).sum();
    let mut kept_fg = 0i64;
    let mut comps = Vec::new();
    for (label, (minx, miny, maxx, maxy, area)) in acc {
        let (cw, ch) = (maxx - minx + 1, maxy - miny + 1);
        let is_tall = (ch as f64) > 0.5 * h as f64;
        // a dot/decimal: short, modest area, not a noise sliver, and sitting on the BASELINE
        // (lower part of the row) — the position cut rejects mid/top-row texture specks. The
        // height floor is low because ACR's decimal point is tiny; a surviving spurious dot is
        // still caught in read() (must sit between the digits AND exactly 2 digits from the right).
        let center_y = (miny + maxy) as f64 / 2.0;
        let is_dot = !is_tall
            && (ch as f64) > 0.04 * h as f64
            && area > 10
            && (cw as f64) < 0.5 * h as f64
            && center_y > 0.45 * h as f64;
        if !is_tall && !is_dot {
            continue; // noise — its pixels count as DROPPED foreground (see DROPPED_FG_FLOOR)
        }
        kept_fg += area;
        let mut mask = GrayImage::new(cw as u32, ch as u32);
        for y in miny..=maxy {
            for x in minx..=maxx {
                if labels.get_pixel(x as u32, y as u32)[0] == label {
                    mask.put_pixel((x - minx) as u32, (y - miny) as u32, Luma([255]));
                }
            }
        }
        comps.push(Comp {
            xc: minx + cw / 2,
            is_tall,
            is_dot,
            is_wide: cw > ch,
            glyph: fit_to_canvas(&mask),
        });
    }
    comps.sort_by_key(|c| c.xc);
    let dropped_frac = if total_fg > 0 {
        (total_fg - kept_fg) as f64 / total_fg as f64
    } else {
        0.0
    };
    (comps, dropped_frac)
}

/// The left-to-right glyph kinds an upright white-on-dark region segments into: `true` = a tall glyph
/// (digit, `$`, `K`/`M`/`B` suffix), `false` = a baseline separator dot (`.`/`,`). This exposes the
/// separator POSITIONS, not just a tall count, so the structure witness can catch a dropped or added
/// decimal/thousands mark (a 10x/100x/1000x error that a bare count misses). `None` when the
/// segmentation is not clean: no tall glyph, one wide enough to be several touching, or a glyph-sized
/// chunk of ink dropped. `cfg` holds only classification thresholds, so it does not change the result.
// only the neural number reader's structure witness calls it (the solo gate in desktop.rs); a build
// with neither the feature nor tests has no caller.
#[cfg_attr(not(any(feature = "neural-reader", test)), allow(dead_code))]
pub(crate) fn segmented_glyph_kinds(region: &GrayImage, _cfg: &DigitConfig) -> Option<Vec<bool>> {
    if region.width() == 0 || region.height() == 0 {
        return None;
    }
    let (comps, dropped_frac) = segment(region);
    if dropped_frac >= DROPPED_FG_FLOOR {
        return None;
    }
    // `comps` is already x-sorted, and holds only tall glyphs and baseline dots (noise is dropped)
    let mut kinds = Vec::new();
    for c in &comps {
        if c.is_tall {
            if c.is_wide {
                return None; // a glyph wide enough to be several touching: not a clean count
            }
            kinds.push(true);
        } else {
            kinds.push(false); // a baseline separator dot
        }
    }
    kinds.iter().any(|&tall| tall).then_some(kinds)
}

/// best char + its score + the runner-up char's best score (best Dice per char).
fn classify(glyph: &GrayImage, templates: &[(char, GrayImage)]) -> (char, f64, f64) {
    let mut per: BTreeMap<char, f64> = BTreeMap::new();
    for (ch, t) in templates {
        let s = dice(glyph, t);
        let e = per.entry(*ch).or_insert(-1.0);
        if s > *e {
            *e = s;
        }
    }
    let (mut best, mut second) = ((' ', -1.0f64), -1.0f64);
    for (ch, s) in per {
        if s > best.1 {
            second = best.1;
            best = (ch, s);
        } else if s > second {
            second = s;
        }
    }
    (best.0, best.1, second)
}

// ---- harvest (produce templates matching this reader's normalization) ----

/// Harvest one normalized glyph per digit (and the leading `$`, if present) from an upright white-on-
/// dark number region whose value string is known. Appends to `into` (multiple samples per digit are
/// fine).
pub fn harvest_number(region: &GrayImage, value: &str, into: &mut Vec<(char, GrayImage)>) {
    harvest_comps(segment(region).0, value, into)
}

/// Harvest white-italic glyphs (ACR spin pot) from a labelled COLOUR number crop, through the SAME
/// [`segment_white_italic`] path the reader uses, so the templates match read-time glyphs. Pot values
/// are integers (no `$`/decimal), so this expects exactly one tall glyph per digit.
pub fn harvest_number_white_italic(
    color: &RgbImage,
    value: &str,
    prep: ItalicPrep,
    into: &mut Vec<(char, GrayImage)>,
) {
    harvest_comps(segment_white_italic(color, prep).0, value, into)
}

/// shared glyph harvester: align the tall components to the known digit string (accounting for a
/// leading `$`) and append each labelled 64×64 glyph. Skips rather than mislabels on a count mismatch.
fn harvest_comps(comps: Vec<Comp>, value: &str, into: &mut Vec<(char, GrayImage)>) {
    let tall: Vec<&Comp> = comps.iter().filter(|c| c.is_tall).collect();
    let digits: Vec<char> = value.chars().filter(|c| c.is_ascii_digit()).collect();
    if tall.len() < digits.len() {
        return; // segmentation under-counted — skip rather than mislabel
    }
    let offset = tall.len() - digits.len(); // 1 if a leading '$' is present, else 0
    if offset == 1 {
        into.push(('$', tall[0].glyph.clone()));
    } else if offset != 0 {
        return; // unexpected extra glyphs — don't guess
    }
    for (i, ch) in digits.iter().enumerate() {
        into.push((*ch, tall[i + offset].glyph.clone()));
    }
}

// ---- template loading -----------------------------------------------------

fn load_digit_dir(dir: &Path) -> Result<Vec<(char, GrayImage)>, String> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read digit template dir {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for p in files {
        let stem = match p.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        let head = stem.split('_').next().unwrap_or(&stem);
        let ch = if head == "dollar" {
            '$'
        } else if head.len() == 1 && head.chars().next().unwrap().is_ascii_digit() {
            head.chars().next().unwrap()
        } else {
            continue;
        };
        let img = match image::open(&p) {
            Ok(i) => i.to_luma8(),
            Err(_) => continue,
        };
        let img = image::imageops::resize(&img, 64, 64, FilterType::Nearest);
        let mut bin = GrayImage::new(64, 64);
        for (o, px) in bin.pixels_mut().zip(img.pixels()) {
            o[0] = if px[0] > 127 { 255 } else { 0 };
        }
        let fg = bin.pixels().filter(|p| p[0] != 255).count();
        if fg == 0 || fg == 64 * 64 {
            continue;
        }
        out.push((ch, bin));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// draw a white (bright) filled rectangle on a dark region.
    fn bar(region: &mut GrayImage, x0: u32, y0: u32, w: u32, h: u32) {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                region.put_pixel(x, y, Luma([255]));
            }
        }
    }

    #[test]
    fn otsu_bright_keys_on_white() {
        let mut r = GrayImage::from_pixel(20, 20, Luma([10]));
        bar(&mut r, 5, 5, 8, 8);
        let b = otsu_bright(&r);
        assert_eq!(b.get_pixel(8, 8)[0], 255); // bright patch -> fg
        assert_eq!(b.get_pixel(0, 0)[0], 0); // dark -> bg
    }

    /// A dark 60x30 region with bright bars at `(x, y, width, height)`.
    fn region_with(bars: &[(u32, u32, u32, u32)]) -> GrayImage {
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        for &(x, y, w, h) in bars {
            bar(&mut r, x, y, w, h);
        }
        r
    }

    fn kinds(region: &GrayImage) -> Option<Vec<bool>> {
        segmented_glyph_kinds(region, &DigitConfig::default())
    }

    fn glyph_count(region: &GrayImage) -> Option<usize> {
        kinds(region).map(|k| k.iter().filter(|&&tall| tall).count())
    }

    #[test]
    fn glyph_count_is_the_tall_glyphs_not_the_dot() {
        let r = region_with(&[(6, 4, 6, 22), (40, 4, 6, 22), (26, 22, 3, 3)]);
        assert_eq!(glyph_count(&r), Some(2));
    }

    #[test]
    fn glyph_kinds_place_the_separator_dot_among_the_glyphs() {
        // two tall bars with a baseline dot between them → tall, separator, tall (in x order)
        let r = region_with(&[(6, 4, 6, 22), (40, 4, 6, 22), (26, 22, 3, 3)]);
        assert_eq!(kinds(&r), Some(vec![true, false, true]));
        // no dot → just the two talls
        let r = region_with(&[(6, 4, 6, 22), (40, 4, 6, 22)]);
        assert_eq!(kinds(&r), Some(vec![true, true]));
    }

    #[test]
    fn glyph_count_is_unknown_when_glyphs_may_be_touching() {
        // one component wider than it is tall
        let r = region_with(&[(6, 4, 6, 22), (20, 4, 30, 22)]);
        assert_eq!(glyph_count(&r), None);
    }

    #[test]
    fn glyph_count_is_unknown_when_ink_is_dropped() {
        // a short block high in the row is neither a glyph nor a decimal point
        let r = region_with(&[(6, 4, 6, 22), (30, 2, 8, 8)]);
        assert_eq!(glyph_count(&r), None);
    }

    #[test]
    fn glyph_count_is_unknown_without_glyphs() {
        for r in [
            region_with(&[]),
            GrayImage::from_pixel(60, 30, Luma([200])),
            GrayImage::new(0, 30),
            GrayImage::new(60, 0),
        ] {
            assert_eq!(glyph_count(&r), None, "{:?}", r.dimensions());
        }
    }

    #[test]
    fn segment_counts_two_tall_glyphs() {
        // dark region with two tall white bars + one tiny dot between them
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut r, 6, 4, 6, 22); // tall
        bar(&mut r, 40, 4, 6, 22); // tall
        bar(&mut r, 26, 22, 3, 3); // low dot
        let (comps, _) = segment(&r);
        let tall = comps.iter().filter(|c| c.is_tall).count();
        assert_eq!(tall, 2, "expected 2 tall glyphs, got {tall}");
    }

    #[test]
    fn harvest_then_read_round_trips() {
        // two distinguishable glyphs: a thin bar ('1') and a wide block ('2')
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut r, 8, 4, 3, 22); // thin -> '1'
        bar(&mut r, 34, 4, 16, 22); // wide -> '2'
        let mut tmpl = Vec::new();
        harvest_number(&r, "12", &mut tmpl);
        assert!(tmpl.iter().any(|t| t.0 == '1') && tmpl.iter().any(|t| t.0 == '2'));
        let reader = DigitReader::from_templates(tmpl, DigitConfig::default());
        let out = reader.read(&r);
        assert!(out.reliable, "round-trip read should be reliable");
        assert_eq!(out.text, "12");
        assert_eq!(out.value, Some(12.0));
    }

    #[test]
    fn dropped_foreground_fragment_rejects_read() {
        // A clean tall block harvested as the '2' template, so it matches itself confidently.
        let mut clean = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut clean, 34, 4, 16, 22); // wide tall block -> '2'
        let mut tmpl = Vec::new();
        harvest_number(&clean, "2", &mut tmpl);
        let reader = DigitReader::from_templates(tmpl, DigitConfig::default());

        // Baseline: the clean region reads '2' reliably (no unaccounted foreground).
        let clean_out = reader.read(&clean);
        assert_eq!(clean_out.value, Some(2.0), "clean baseline read");
        assert!(clean_out.reliable);

        // Add a glyph-sized chunk that segments as NEITHER a tall glyph nor a baseline dot
        // (upper-left, short) -> dropped as unaccounted foreground. This is what a slanted
        // italic '1' fragments into (proven on the ACR d12 "10" frame: the dropped top piece
        // was 18.8% of the ink); the old reader silently returned the confident '2'/'0'.
        let mut frag = clean.clone();
        bar(&mut frag, 4, 2, 10, 10); // short + high -> not tall, not dot -> dropped
        let out = reader.read(&frag);
        assert_eq!(
            out.value, None,
            "a glyph-sized chunk of unaccounted foreground must reject (money-safe), got {:?}",
            out.value
        );
        assert!(!out.reliable);
    }

    #[test]
    fn empty_templates_reject() {
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut r, 8, 4, 6, 22);
        let reader = DigitReader::from_templates(Vec::new(), DigitConfig::default());
        let out = reader.read(&r);
        assert!(!out.reliable);
        assert_eq!(out.value, None);
    }

    #[test]
    fn load_rejects_incomplete_digit_set() {
        // Money-safety (COMPLETENESS, layer 1): a production reader built via `load` from a digit
        // dir missing a glyph must be REFUSED — a missing digit otherwise classifies as its nearest
        // neighbour with a confident margin (a wrong money read). The round-trip tests build
        // incomplete sets via `from_templates` on purpose; `load` is the production path and must
        // carry a full 0-9 set.
        use std::fs;
        // 64x64 glyph: white background with a dark block (passes load_digit_dir's fg!=0/all gate).
        let mut glyph = GrayImage::from_pixel(64, 64, Luma([255]));
        for y in 20..40 {
            for x in 20..40 {
                glyph.put_pixel(x, y, Luma([0]));
            }
        }
        let base = std::env::temp_dir().join(format!("kestrel-digit-cov-{}", std::process::id()));
        let incomplete = base.join("incomplete");
        let complete = base.join("complete");
        fs::create_dir_all(&incomplete).unwrap();
        fs::create_dir_all(&complete).unwrap();
        for d in '0'..='9' {
            glyph.save(complete.join(format!("{d}.png"))).unwrap();
            if d != '7' {
                glyph.save(incomplete.join(format!("{d}.png"))).unwrap();
            }
        }

        let got = DigitReader::load(&incomplete, DigitConfig::default());
        let err = got.err().expect("load must refuse an incomplete 0-9 set");
        assert!(
            err.contains('7'),
            "the error should name the missing digit: {err}"
        );

        let ok = DigitReader::load(&complete, DigitConfig::default());
        assert!(
            ok.is_ok(),
            "load must accept a complete 0-9 set: {:?}",
            ok.err()
        );

        // ...but the SAME incomplete dir loads when the reader opts in AND keeps the threshold above
        // the safe floor (a connector relying on threshold-based safe-reject for the missing digit).
        let opted_in = DigitReader::load(
            &incomplete,
            DigitConfig {
                allow_incomplete: true,
                threshold: 0.85,
                ..DigitConfig::default()
            },
        );
        assert!(
            opted_in.is_ok(),
            "allow_incomplete above the floor must accept an incomplete set: {:?}",
            opted_in.err()
        );

        // ...and opting out of completeness at a LOW threshold is REFUSED: the missing-digit
        // safe-reject depends on the raised threshold, so load enforces a floor (money-safety).
        let too_low = DigitReader::load(
            &incomplete,
            DigitConfig {
                allow_incomplete: true,
                threshold: 0.70,
                ..DigitConfig::default()
            },
        );
        assert!(
            too_low.is_err(),
            "allow_incomplete below the safe threshold floor must be refused"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn load_handles_the_real_incomplete_spin_template_dirs() {
        // Regression (PR #110): the committed ACR spin pot/bet template dirs are DELIBERATELY
        // incomplete (pot missing 6/7/9, bet missing 2/4/7/9) and made money-safe by a raised
        // threshold (0.85 > ~0.77 impostor). `load` must REFUSE them by default (so a careless
        // reader left at the default threshold can't emit confident-wrong digits) yet ACCEPT them
        // with the explicit opt-in the spin connectors set — otherwise the live spin connectors
        // fail to construct, which is the regression this test guards.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crate dir has a parent (the repo root)");
        for sub in ["pot_digits", "bet_digits"] {
            let dir = root.join("connectors/acr-desktop/templates").join(sub);
            if !dir.is_dir() {
                continue; // templates not present in this build tree — don't false-fail
            }
            let strict = DigitReader::load(&dir, DigitConfig::default());
            assert!(
                strict.is_err(),
                "{sub} is expected to be an incomplete set refused by default"
            );
            let opted_in = DigitReader::load(
                &dir,
                DigitConfig {
                    allow_incomplete: true,
                    threshold: 0.85,
                    ..DigitConfig::default()
                },
            );
            assert!(
                opted_in.is_ok(),
                "{sub} must load with allow_incomplete above the floor: {:?}",
                opted_in.err()
            );
        }
    }

    // ---- white-italic (ACR spin pot) path -------------------------------

    /// the per-pixel "white" test keeps near-white glyph pixels and drops BOTH the orange
    /// drop-shadow (high channel spread) and the dark/green felt (low min channel).
    #[test]
    fn white_mask_drops_orange_and_felt_keeps_white() {
        use image::{Rgb, RgbImage};
        let mut c = RgbImage::from_pixel(20, 20, Rgb([10, 60, 40])); // dark green felt
        for y in 4..16 {
            for x in 4..9 {
                c.put_pixel(x, y, Rgb([250, 250, 250])); // white glyph
            }
            for x in 10..15 {
                c.put_pixel(x, y, Rgb([250, 140, 10])); // orange drop-shadow
            }
        }
        let m = white_mask(&c, ItalicPrep::default());
        assert_eq!(m.get_pixel(6, 10)[0], 255, "white glyph kept");
        assert_eq!(m.get_pixel(12, 10)[0], 0, "orange shadow dropped");
        assert_eq!(m.get_pixel(0, 0)[0], 0, "green felt dropped");
    }

    /// harvest white-italic templates from a labelled colour number, then read it back: the orange
    /// drop-shadow trailing each glyph must be isolated out, not merged into the glyph.
    #[test]
    fn harvest_then_read_white_italic_round_trips_ignoring_orange() {
        use image::{Rgb, RgbImage};
        let white = Rgb([252, 252, 252]);
        let orange = Rgb([250, 140, 10]);
        let mut c = RgbImage::from_pixel(60, 30, Rgb([8, 40, 30])); // dark felt
        for y in 4..26 {
            for x in 8..11 {
                c.put_pixel(x, y, white); // thin bar -> '1'
            }
            for x in 11..13 {
                c.put_pixel(x, y, orange); // its drop-shadow
            }
            for x in 34..50 {
                c.put_pixel(x, y, white); // wide block -> '2'
            }
            for x in 50..52 {
                c.put_pixel(x, y, orange); // its drop-shadow
            }
        }
        let prep = ItalicPrep::default();
        let mut tmpl = Vec::new();
        harvest_number_white_italic(&c, "12", prep, &mut tmpl);
        assert!(
            tmpl.iter().any(|t| t.0 == '1') && tmpl.iter().any(|t| t.0 == '2'),
            "harvested both white glyphs, got {:?}",
            tmpl.iter().map(|t| t.0).collect::<Vec<_>>()
        );
        let reader = DigitReader::from_templates(tmpl, DigitConfig::default());
        let out = reader.read_white_italic(&c, prep);
        assert!(
            out.reliable,
            "white-italic round-trip should be reliable: {out:?}"
        );
        assert_eq!(out.text, "12");
        assert_eq!(out.value, Some(12.0));
    }

    /// Local-only end-to-end check: harvest digit templates from labelled ACR stack regions in
    /// one frame and read the stacks in another (cross-frame), asserting zero wrong reads. Frames
    /// hold account data and are not committed. Run with:
    ///   KESTREL_GLANCE=/path/to/poker-apis cargo test -p kestrel-poker \
    ///     -- --ignored --nocapture digit_vision::tests::real_stacks
    #[test]
    #[ignore]
    fn real_stacks() {
        use std::path::PathBuf;
        let base = match std::env::var("KESTREL_GLANCE") {
            Ok(b) => PathBuf::from(b),
            Err(_) => {
                eprintln!("KESTREL_GLANCE unset — skipping");
                return;
            }
        };
        let frames = base.join(".secrets/vm_captures");
        let load = |frame: &str, r: (u32, u32, u32, u32)| -> Option<GrayImage> {
            let img = image::open(frames.join(frame)).ok()?.to_luma8();
            Some(image::imageops::crop_imm(&img, r.0, r.1, r.2 - r.0, r.3 - r.1).to_image())
        };
        // harvest set (frame, region, value) and read set
        let train = [
            (
                "6max_flop_8c9h3h_1280x800.png",
                (224, 242, 314, 264),
                "243.80",
            ),
            (
                "6max_flop_8c9h3h_1280x800.png",
                (596, 181, 686, 203),
                "334.50",
            ),
            (
                "6max_flop_8c9h3h_1280x800.png",
                (963, 242, 1053, 264),
                "185",
            ),
            (
                "6max_flop_8c9h3h_1280x800.png",
                (642, 653, 714, 676),
                "296.29",
            ),
        ];
        let test = [
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (224, 242, 314, 264),
                "242.80",
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (596, 181, 686, 203),
                "329.90",
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (963, 242, 1053, 264),
                "192.21",
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (642, 653, 714, 676),
                "362.29",
            ),
        ];
        let mut tmpl = Vec::new();
        for (f, r, v) in &train {
            if let Some(reg) = load(f, *r) {
                harvest_number(&reg, v, &mut tmpl);
            } else {
                eprintln!("missing {f} — skipping");
                return;
            }
        }
        let reader = DigitReader::from_templates(tmpl, DigitConfig::default());
        eprintln!("digit coverage: {:?}", reader.coverage());
        let mut wrong = 0;
        for (f, r, v) in &test {
            let reg = load(f, *r).unwrap();
            let out = reader.read(&reg);
            eprintln!(
                "truth={v:>8} read={:>8} val={:?} reliable={}",
                out.text, out.value, out.reliable
            );
            if out.reliable && out.text != *v {
                wrong += 1;
            }
        }
        assert_eq!(
            wrong, 0,
            "a confident-but-incorrect number read is a money-safety failure"
        );
    }
}
