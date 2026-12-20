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

use image::{imageops::FilterType, GrayImage, Luma};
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
}

impl Default for DigitConfig {
    fn default() -> Self {
        // margin rejects genuinely confusable digits (e.g. 0/8, 5/6) GIVEN a complete template
        // set; it is NOT a substitute for completeness — a missing digit still reads as its
        // nearest neighbour however wide the margin. Tuned so money-safe rejects beat wrong reads.
        DigitConfig {
            threshold: 0.70,
            margin: 0.08,
        }
    }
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

    /// read one number region (grayscale, tightly cropped around the amount text).
    pub fn read(&self, region: &GrayImage) -> NumberReading {
        let comps = segment(region);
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

fn segment(region: &GrayImage) -> Vec<Comp> {
    let big = resize_scale(region, 4.0, 4.0, FilterType::CatmullRom);
    let binary = otsu_bright(&big);
    let labels = connected_components(&binary, Connectivity::Eight, Luma([0u8]));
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
            continue; // noise
        }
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
            glyph: fit_to_canvas(&mask),
        });
    }
    comps.sort_by_key(|c| c.xc);
    comps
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

/// Harvest one normalized glyph per digit (and the leading `$`, if present) from a number region
/// whose value string is known. Appends to `into` (multiple samples per digit are fine).
pub fn harvest_number(region: &GrayImage, value: &str, into: &mut Vec<(char, GrayImage)>) {
    let comps = segment(region);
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

    #[test]
    fn segment_counts_two_tall_glyphs() {
        // dark region with two tall white bars + one tiny dot between them
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut r, 6, 4, 6, 22); // tall
        bar(&mut r, 40, 4, 6, 22); // tall
        bar(&mut r, 26, 22, 3, 3); // low dot
        let comps = segment(&r);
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
    fn empty_templates_reject() {
        let mut r = GrayImage::from_pixel(60, 30, Luma([0]));
        bar(&mut r, 8, 4, 6, 22);
        let reader = DigitReader::from_templates(Vec::new(), DigitConfig::default());
        let out = reader.read(&r);
        assert!(!out.reliable);
        assert_eq!(out.value, None);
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
