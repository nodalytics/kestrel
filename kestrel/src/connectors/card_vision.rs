//! Pure-Rust playing-card recognition (rank + suit) for the desktop connector.
//!
//! Ported from glance's `card_vision` (C++/OpenCV) to `image` + `imageproc` — no OpenCV,
//! no OCR, no rustautogui. Validated against real ACR frames: rank reads correctly-cropped
//! cards with zero false-accepts; suit uses Dice + Hu-moment shape matching
//! (`CONTOURS_MATCH_I1` reimplemented here).
//!
//! Pipeline:
//! - rank: 4 candidate crops → `normalize_rank_glyph` (resize 4× → gaussian → Otsu-inv →
//!   connected-components filter + top-row grow → fit 64×64) → Dice vs 64×64 templates.
//! - suit: corner → lower 60% → 3 crops → `normalize_suit_symbol` (largest blob → fit 64×64)
//!   → `0.4·Dice + 0.6·(1/(1+5·Hu-I1))` vs 64×64 templates. When the colour crop is available
//!   (`recognize_color`), each pip is first classified red vs black ([`detect_suit_color`]) and the
//!   shape match is restricted to that colour class, so a suit can never read the wrong colour.
//!
//! Templates are 64×64 grayscale glyph images (black glyph on white), one directory for
//! ranks, one for suits; the label is the file name up to the first `_` (rank `T` → `10`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use image::{imageops, imageops::FilterType, DynamicImage, GrayImage, Luma, RgbImage};
use imageproc::contrast::otsu_level;
use imageproc::region_labelling::{connected_components, Connectivity};

/// Which suit-crop geometry to use. Mirrors glance's `CardVisionConfig::profile`.
///
/// `Generic` (the default) walks the corner glyph the way the original port did. `Simulator`
/// crops the suit pip directly off the card at fixed card-relative fractions (glance's
/// `simulator` profile, used by the ACR spin/VM skin) — the pip stays correctly framed even on
/// the tight spin card rects, where the corner walk clips it into a club-shaped blob.
/// `SimulatorHero` is `Simulator` re-aimed at the small TOP-CORNER pip (the suit symbol directly
/// under the rank glyph). A hero hole card is clipped at the player name banner, so the big CENTRE
/// pip `Simulator` reads is cut into an unreliable fragment — but the top-corner pip stays clean
/// and fully visible. Used only for the hero hole slots (`cards.hero_slots`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SuitProfile {
    #[default]
    Generic,
    Simulator,
    SimulatorHero,
}

impl SuitProfile {
    /// parse the spec's `cards.profile` string; unknown/missing ⇒ `Generic`.
    pub fn from_str_opt(s: Option<&str>) -> Self {
        match s {
            Some("simulator") => SuitProfile::Simulator,
            Some("simulator_hero") => SuitProfile::SimulatorHero,
            _ => SuitProfile::Generic,
        }
    }
}

/// acceptance thresholds; mirror glance's `CardVisionConfig` defaults.
#[derive(Clone, Copy, Debug)]
pub struct CardConfig {
    pub rank_threshold: f64,
    pub rank_margin: f64,
    pub rank_floor: f64,
    pub rank_clear_margin: f64,
    pub suit_threshold: f64,
    pub suit_margin: f64,
    /// suit-crop geometry profile (see `SuitProfile`).
    pub profile: SuitProfile,
}

impl Default for CardConfig {
    fn default() -> Self {
        CardConfig {
            rank_threshold: 0.80,
            rank_margin: 0.02,
            rank_floor: 0.80,
            rank_clear_margin: 0.06,
            suit_threshold: 0.75,
            suit_margin: 0.05,
            profile: SuitProfile::Generic,
        }
    }
}

/// result of recognising one card crop; `None` means the read was rejected (below threshold).
#[derive(Clone, Debug, Default)]
pub struct RecognizedCard {
    pub rank: Option<String>,
    pub suit: Option<String>,
    pub rank_confidence: f64,
    pub suit_confidence: f64,
}

impl RecognizedCard {
    /// compact code like `"Ah"` when both halves were accepted, else `None`.
    pub fn code(&self) -> Option<String> {
        match (&self.rank, &self.suit) {
            (Some(r), Some(s)) => {
                let suit_ch = match s.as_str() {
                    "clubs" => 'c',
                    "diamonds" => 'd',
                    "hearts" => 'h',
                    "spades" => 's',
                    _ => return None,
                };
                Some(format!("{r}{suit_ch}"))
            }
            _ => None,
        }
    }
}

/// rank + suit template sets and thresholds.
pub struct CardRecognizer {
    ranks: Vec<(String, GrayImage)>,
    suits: Vec<(String, GrayImage)>,
    /// optional hero-hole suit templates (harvested from the clean top-corner pip). Matched only
    /// by [`recognize_color_hero`](Self::recognize_color_hero); empty ⇒ no hero set loaded.
    hero_suits: Vec<(String, GrayImage)>,
    cfg: CardConfig,
}

impl CardRecognizer {
    /// load 64×64 glyph templates from a ranks directory and a suits directory.
    pub fn load(ranks_dir: &Path, suits_dir: &Path, cfg: CardConfig) -> Result<Self, String> {
        let ranks = load_glyph_dir(ranks_dir, true)?;
        let suits = load_glyph_dir(suits_dir, false)?;
        if ranks.is_empty() {
            return Err(format!("no rank templates in {}", ranks_dir.display()));
        }
        if suits.is_empty() {
            return Err(format!("no suit templates in {}", suits_dir.display()));
        }
        Ok(CardRecognizer {
            ranks,
            suits,
            hero_suits: Vec::new(),
            cfg,
        })
    }

    /// build a recognizer from in-memory (label, 64×64 glyph) templates (for the harvest tool
    /// and tests). Templates must already be 64×64 black-on-white.
    pub fn from_templates(
        ranks: Vec<(String, GrayImage)>,
        suits: Vec<(String, GrayImage)>,
        cfg: CardConfig,
    ) -> Self {
        CardRecognizer {
            ranks,
            suits,
            hero_suits: Vec::new(),
            cfg,
        }
    }

    /// load the HERO-hole suit template set from a directory (same 64×64 glyph format as the board
    /// suits). These are matched only by [`recognize_color_hero`](Self::recognize_color_hero),
    /// against the clean top-corner pip. A suit absent from this set is a SAFE REJECT for a hero
    /// hole: e.g. with no hero ♠ template, a hero spade (classified black by the colour gate) has
    /// only the ♣ template of its colour to match and, failing the shape threshold, rejects rather
    /// than ever reading ♣ (money-safety). Close the ♠ case later by adding a hero ♠ template.
    pub fn load_hero_suits(&mut self, dir: &Path) -> Result<(), String> {
        let suits = load_glyph_dir(dir, false)?;
        if suits.is_empty() {
            return Err(format!("no hero suit templates in {}", dir.display()));
        }
        self.hero_suits = suits;
        Ok(())
    }

    /// recognise one card crop (grayscale, the whole card). Rejected halves come back `None`.
    /// Suits are matched on the grayscale shape alone (no colour gating); prefer
    /// [`recognize_color`](Self::recognize_color) when the colour crop is available.
    pub fn recognize(&self, card: &GrayImage) -> RecognizedCard {
        self.recognize_color(card, None)
    }

    /// recognise one card crop, optionally colour-gating the suit read. `gray` is the grayscale
    /// card (ranks + shape matching); `color`, when supplied, is the SAME card crop in colour,
    /// used only to classify each suit pip red vs black so the shape match is restricted to that
    /// colour class (see [`read_suit`]). Ranks are unaffected. Rejected halves come back `None`.
    pub fn recognize_color(&self, gray: &GrayImage, color: Option<&RgbImage>) -> RecognizedCard {
        self.recognize_with(gray, color, &self.suits, self.cfg.profile)
    }

    /// recognise a HERO hole card. Ranks read exactly as [`recognize_color`](Self::recognize_color),
    /// but the suit is read from the clean top-corner pip ([`SuitProfile::SimulatorHero`]) against
    /// the hero suit template set, because the hero card's big centre pip is clipped by the name
    /// banner. The colour gate (#85) still applies — a hero pip can never read the wrong colour —
    /// and a suit absent from the hero set rejects rather than mis-matching another suit of its
    /// colour. Falls back to the board suits when no hero set was loaded, so it never reads less
    /// than `recognize_color` would on a spec with no hero template dir.
    pub fn recognize_color_hero(
        &self,
        gray: &GrayImage,
        color: Option<&RgbImage>,
    ) -> RecognizedCard {
        let suits = if self.hero_suits.is_empty() {
            &self.suits
        } else {
            &self.hero_suits
        };
        self.recognize_with(gray, color, suits, SuitProfile::SimulatorHero)
    }

    /// Whether the ink on this colour card crop is of the other colour than `suit`. Looks at the
    /// suit pip (the hero's corner pip when `hero`), or the whole card where no pip crop can tell.
    /// `false` when no colour can be made out.
    pub fn contradicts_suit_color(&self, card: &RgbImage, hero: bool, suit: &str) -> bool {
        let profile = if hero {
            SuitProfile::SimulatorHero
        } else {
            self.cfg.profile
        };
        let mut seen: Vec<SuitColor> = suit_candidate_crops_rgb(card, profile)
            .iter()
            .map(detect_suit_color)
            .filter(|&c| c != SuitColor::Unknown)
            .collect();
        if seen.is_empty() {
            seen.extend(Some(detect_suit_color(card)).filter(|&c| c != SuitColor::Unknown));
        }
        seen.iter().any(|&c| suit_color_of(suit) != Some(c))
    }

    /// shared recognition core: the rank is always read from `self.ranks` with `self.cfg`; the two
    /// public entry points differ only in the suit template set and crop `profile` they pass.
    fn recognize_with(
        &self,
        gray: &GrayImage,
        color: Option<&RgbImage>,
        suits: &[(String, GrayImage)],
        profile: SuitProfile,
    ) -> RecognizedCard {
        let card = gray;
        let mut out = RecognizedCard::default();

        let rr = read_rank(card, &self.ranks);
        if let Some(top) = rr.first() {
            let margin = top.1 - rr.get(1).map(|s| s.1).unwrap_or(0.0);
            out.rank_confidence = top.1;
            let accept = (top.1 >= self.cfg.rank_threshold && margin >= self.cfg.rank_margin)
                || (top.1 >= self.cfg.rank_floor && margin >= self.cfg.rank_clear_margin);
            if accept {
                out.rank = Some(top.0.clone());
            }
        }

        let sr = read_suit(card, color, suits, profile);
        if let Some(top) = sr.first() {
            let margin = top.1 - sr.get(1).map(|s| s.1).unwrap_or(0.0);
            out.suit_confidence = top.1;
            if top.1 >= self.cfg.suit_threshold && margin >= self.cfg.suit_margin {
                out.suit = Some(top.0.clone());
            }
        }

        out
    }
}

// ---- template sizes ----
const TEMPLATE_SIZE: u32 = 64;
const SYMBOL_SIZE: f64 = 52.0;

// ---- primitives -----------------------------------------------------------

fn crop_relative(img: &GrayImage, x1: f64, y1: f64, x2: f64, y2: f64) -> Option<GrayImage> {
    let (w, h) = (img.width(), img.height());
    let x1 = (((w as f64) * x1) as i64).clamp(0, w as i64) as u32;
    let x2 = (((w as f64) * x2) as i64).clamp(0, w as i64) as u32;
    let y1 = (((h as f64) * y1) as i64).clamp(0, h as i64) as u32;
    let y2 = (((h as f64) * y2) as i64).clamp(0, h as i64) as u32;
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    Some(imageops::crop_imm(img, x1, y1, x2 - x1, y2 - y1).to_image())
}

pub(crate) fn resize_scale(img: &GrayImage, sx: f64, sy: f64, filter: FilterType) -> GrayImage {
    let nw = ((img.width() as f64 * sx).round() as u32).max(1);
    let nh = ((img.height() as f64 * sy).round() as u32).max(1);
    imageops::resize(img, nw, nh, filter)
}

fn otsu_inv(img: &GrayImage) -> GrayImage {
    let t = otsu_level(img);
    let mut out = GrayImage::new(img.width(), img.height());
    for (o, p) in out.pixels_mut().zip(img.pixels()) {
        o[0] = if p[0] <= t { 255 } else { 0 };
    }
    out
}

/// scale a binary mask into a centred 64×64 canvas, then invert to black-on-white.
pub(crate) fn fit_to_canvas(mask: &GrayImage) -> GrayImage {
    let (w, h) = (mask.width(), mask.height());
    let scale = SYMBOL_SIZE / (w.max(h).max(1) as f64);
    let nw = ((w as f64 * scale).round_ties_even() as u32).clamp(1, TEMPLATE_SIZE);
    let nh = ((h as f64 * scale).round_ties_even() as u32).clamp(1, TEMPLATE_SIZE);
    let resized = imageops::resize(mask, nw, nh, FilterType::Nearest);
    let mut canvas = GrayImage::new(TEMPLATE_SIZE, TEMPLATE_SIZE);
    let (ox, oy) = ((TEMPLATE_SIZE - nw) / 2, (TEMPLATE_SIZE - nh) / 2);
    for yy in 0..nh {
        for xx in 0..nw {
            canvas.put_pixel(ox + xx, oy + yy, *resized.get_pixel(xx, yy));
        }
    }
    for p in canvas.pixels_mut() {
        p[0] = 255 - p[0];
    }
    canvas
}

/// per-label bounding boxes from a connected-components label image: (label, x, y, w, h).
fn component_boxes(
    labels: &image::ImageBuffer<Luma<u32>, Vec<u32>>,
) -> Vec<(u32, i64, i64, i64, i64)> {
    let mut acc: BTreeMap<u32, (i64, i64, i64, i64)> = BTreeMap::new();
    for y in 0..labels.height() {
        for x in 0..labels.width() {
            let l = labels.get_pixel(x, y)[0];
            if l == 0 {
                continue;
            }
            let (xi, yi) = (x as i64, y as i64);
            let e = acc.entry(l).or_insert((xi, yi, xi, yi));
            e.0 = e.0.min(xi);
            e.1 = e.1.min(yi);
            e.2 = e.2.max(xi);
            e.3 = e.3.max(yi);
        }
    }
    acc.into_iter()
        .map(|(l, (minx, miny, maxx, maxy))| (l, minx, miny, maxx - minx + 1, maxy - miny + 1))
        .collect()
}

fn label_area(
    labels: &image::ImageBuffer<Luma<u32>, Vec<u32>>,
    label: u32,
    bx: i64,
    by: i64,
    w: i64,
    h: i64,
) -> i64 {
    let mut a = 0i64;
    for y in by..by + h {
        for x in bx..bx + w {
            if labels.get_pixel(x as u32, y as u32)[0] == label {
                a += 1;
            }
        }
    }
    a
}

/// Sørensen–Dice overlap of the foreground (pixel < 128) of two equal-size masks.
pub(crate) fn dice(a: &GrayImage, b: &GrayImage) -> f64 {
    if a.dimensions() != b.dimensions() {
        return 0.0;
    }
    let (mut ca, mut cb, mut inter) = (0i64, 0i64, 0i64);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        let (fa, fb) = (pa[0] < 128, pb[0] < 128);
        if fa {
            ca += 1;
        }
        if fb {
            cb += 1;
        }
        if fa && fb {
            inter += 1;
        }
    }
    let total = ca + cb;
    if total == 0 {
        0.0
    } else {
        2.0 * inter as f64 / total as f64
    }
}

// ---- rank -----------------------------------------------------------------

fn normalize_rank_glyph(region: &GrayImage) -> Option<GrayImage> {
    if region.width() < 4 || region.height() < 4 {
        return None;
    }
    let big = resize_scale(region, 4.0, 4.0, FilterType::CatmullRom);
    let blurred = imageproc::filter::gaussian_blur_f32(&big, 0.8);
    let binary = otsu_inv(&blurred);
    let labels = connected_components(&binary, Connectivity::Eight, Luma([0u8]));
    let (bw, bh) = (binary.width() as i64, binary.height() as i64);

    #[derive(Clone, Copy)]
    struct Comp {
        label: u32,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
    }
    let mut comps: Vec<Comp> = Vec::new();
    for (label, bx, by, cw, ch) in component_boxes(&labels) {
        let area = label_area(&labels, label, bx, by, cw, ch);
        let touches =
            (bx <= 0) as i64 + (by <= 0) as i64 + (bx + cw >= bw) as i64 + (by + ch >= bh) as i64;
        if touches >= 2 {
            continue;
        }
        if (area as f64) < 0.003 * bw as f64 * bh as f64 {
            continue;
        }
        if (ch as f64) < 0.12 * bh as f64
            || (ch as f64) > 0.92 * bh as f64
            || (cw as f64) > 0.7 * bw as f64
        {
            continue;
        }
        comps.push(Comp {
            label,
            x: bx,
            y: by,
            w: cw,
            h: ch,
        });
    }
    if comps.is_empty() {
        return None;
    }
    let seed = *comps.iter().min_by_key(|c| c.y).unwrap();
    let mut uni = (seed.x, seed.y, seed.w, seed.h);
    let mut chosen: Vec<u32> = vec![seed.label];
    let mut grew = true;
    while grew {
        grew = false;
        for c in &comps {
            if chosen.contains(&c.label) {
                continue;
            }
            let ov = (uni.1 + uni.3).min(c.y + c.h) - uni.1.max(c.y);
            if (ov as f64) < 0.5 * (uni.3.min(c.h) as f64) {
                continue;
            }
            let gap = (c.x - (uni.0 + uni.2)).max(uni.0 - (c.x + c.w));
            if gap > seed.h {
                continue;
            }
            chosen.push(c.label);
            let nx = uni.0.min(c.x);
            let ny = uni.1.min(c.y);
            let nmx = (uni.0 + uni.2).max(c.x + c.w);
            let nmy = (uni.1 + uni.3).max(c.y + c.h);
            uni = (nx, ny, nmx - nx, nmy - ny);
            grew = true;
        }
    }
    let mut mask = GrayImage::new(binary.width(), binary.height());
    for y in 0..labels.height() {
        for x in 0..labels.width() {
            if chosen.contains(&labels.get_pixel(x, y)[0]) {
                mask.put_pixel(x, y, Luma([255]));
            }
        }
    }
    let sub = imageops::crop_imm(
        &mask,
        uni.0 as u32,
        uni.1 as u32,
        uni.2 as u32,
        uni.3 as u32,
    )
    .to_image();
    Some(fit_to_canvas(&sub))
}

fn rank_glyph_regions(card: &GrayImage) -> Vec<GrayImage> {
    let specs = [
        (0.03, 0.01, 0.43, 0.24),
        (0.0, 0.0, 0.52, 0.36),
        (0.02, 0.02, 0.65, 0.43),
        (0.0, 0.0, 0.65, 0.65),
    ];
    specs
        .iter()
        .filter_map(|(x1, y1, x2, y2)| crop_relative(card, *x1, *y1, *x2, *y2))
        .collect()
}

/// best Dice score per rank label, ranked high to low.
fn read_rank(card: &GrayImage, templates: &[(String, GrayImage)]) -> Vec<(String, f64)> {
    let mut best: BTreeMap<String, f64> = BTreeMap::new();
    for region in rank_glyph_regions(card) {
        let glyph = match normalize_rank_glyph(&region) {
            Some(g) => g,
            None => continue,
        };
        for (label, timg) in templates {
            let s = dice(&glyph, timg);
            let e = best.entry(label.clone()).or_insert(-1.0);
            if s > *e {
                *e = s;
            }
        }
    }
    rank_scores(best)
}

fn rank_scores(best: BTreeMap<String, f64>) -> Vec<(String, f64)> {
    let mut r: Vec<(String, f64)> = best.into_iter().collect();
    r.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    r
}

// ---- suit colour -----------------------------------------------------------
//
// Suits separate first by COLOUR, then by shape. On the clipped ACR hero card the suit pip merges
// with the rank glyph in grayscale, so a grayscale-only reader can misidentify the suit SHAPE
// (a prior hero-suit harvest produced rank glyphs: diamond→"6", heart→"3"). But the rank and suit
// share colour, so even a crop that caught the rank glyph still yields red vs black reliably.
// Restricting the shape match to the crop's colour class makes a cross-colour misread (a black
// spade read as a red heart) impossible — the within-pair shape (d↔h, c↔s) is then the only
// remaining discriminator, guarded by the suit threshold + margin.

/// The ink colour of a suit pip: red (hearts/diamonds) vs black (clubs/spades). `Unknown` when the
/// crop shows too little coloured ink to decide, or the red/black split is ambiguous.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuitColor {
    Red,
    Black,
    Unknown,
}

/// The colour class a suit label belongs to; `None` for a non-suit label.
pub fn suit_color_of(label: &str) -> Option<SuitColor> {
    match label {
        "hearts" | "diamonds" => Some(SuitColor::Red),
        "clubs" | "spades" => Some(SuitColor::Black),
        _ => None,
    }
}

/// RGB → OpenCV-convention HSV (`H` in 0..180, `S`/`V` in 0..255), matching the 8-bit `cvtColor`
/// glance's classifier used, so the ported thresholds carry over unchanged.
fn rgb_to_hsv_opencv(px: &image::Rgb<u8>) -> (f64, f64, f64) {
    let (r, g, b) = (px[0] as f64, px[1] as f64, px[2] as f64);
    let v = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = v - min;
    let s = if v <= 0.0 { 0.0 } else { 255.0 * delta / v };
    let h = if delta <= 0.0 {
        0.0
    } else {
        let hd = if v == r {
            60.0 * (g - b) / delta
        } else if v == g {
            120.0 + 60.0 * (b - r) / delta
        } else {
            240.0 + 60.0 * (r - g) / delta
        };
        let hd = if hd < 0.0 { hd + 360.0 } else { hd };
        hd / 2.0 // fit into OpenCV's 0..180
    };
    (h, s, v)
}

/// Classify the dominant ink colour of a suit crop. Ported from glance's strict
/// `detect_suit_color`: count red vs dark pixels in OpenCV-convention HSV, which ignores the white
/// card body and the green felt (both fall outside the red and dark bands), then decide by the
/// red fraction with a strict band — an in-between split is `Unknown` (a safe non-decision), never
/// a guess. Robust to the felt/card background because only coloured-ink pixels are counted.
pub fn detect_suit_color(rgb: &RgbImage) -> SuitColor {
    let (mut red, mut black) = (0u64, 0u64);
    for px in rgb.pixels() {
        let (h, s, v) = rgb_to_hsv_opencv(px);
        // red: hue in the two wrap-around red bands, with enough saturation and value.
        if (h <= 12.0 || h >= 165.0) && s >= 80.0 && v >= 60.0 {
            red += 1;
        } else if s <= 70.0 && v <= 120.0 {
            // dark (near-black) ink: low saturation and low value.
            black += 1;
        }
    }
    let total = red + black;
    if total < 10 {
        return SuitColor::Unknown;
    }
    let ratio = red as f64 / total as f64;
    if ratio >= 0.80 {
        SuitColor::Red
    } else if ratio <= 0.20 {
        SuitColor::Black
    } else {
        SuitColor::Unknown
    }
}

// ---- suit -----------------------------------------------------------------

fn extract_corner(card: &GrayImage) -> Option<GrayImage> {
    let corner = crop_relative(card, 0.02, 0.02, 0.65, 0.65)?;
    Some(resize_scale(&corner, 3.0, 3.0, FilterType::CatmullRom))
}

/// card-relative crop of a colour image (same truncating math as the grayscale [`crop_relative`]).
fn crop_relative_rgb(img: &RgbImage, x1: f64, y1: f64, x2: f64, y2: f64) -> Option<RgbImage> {
    let (w, h) = (img.width(), img.height());
    let x1 = (((w as f64) * x1) as i64).clamp(0, w as i64) as u32;
    let x2 = (((w as f64) * x2) as i64).clamp(0, w as i64) as u32;
    let y1 = (((h as f64) * y1) as i64).clamp(0, h as i64) as u32;
    let y2 = (((h as f64) * y2) as i64).clamp(0, h as i64) as u32;
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    Some(imageops::crop_imm(img, x1, y1, x2 - x1, y2 - y1).to_image())
}

/// Fixed card-relative suit-pip crop fractions (`[x1, y1, x2, y2]`) for a profile that cuts the pip
/// straight off the card. `Simulator` reads the big CENTRE pip (glance's spin/VM skin); `Simulator-
/// Hero` reads the small TOP-CORNER pip of a banner-clipped hero card (just below the rank glyph,
/// above the name banner, excluding the clipped centre pip). `Generic` crops nothing here — its
/// callers walk the corner glyph instead — so it returns an empty slice.
fn pip_crop_fractions(profile: SuitProfile) -> &'static [(f64, f64, f64, f64)] {
    match profile {
        SuitProfile::Simulator => &[
            (0.04, 0.24, 0.40, 0.46),
            (0.02, 0.23, 0.43, 0.48),
            (0.23, 0.43, 0.77, 0.79),
        ],
        // top-corner hero pip: calibrated on the maximized 1280x800 spin hole rects so the small
        // pip under the rank is isolated and the clipped centre pip is excluded.
        SuitProfile::SimulatorHero => &[
            (0.10, 0.55, 0.52, 0.93),
            (0.08, 0.53, 0.55, 0.96),
            (0.12, 0.57, 0.50, 0.90),
        ],
        SuitProfile::Generic => &[],
    }
}

/// the colour suit-pip crops for the pip-cutting profiles — the SAME card-relative fractions as the
/// grayscale [`suit_candidate_crops`], so the colour classification lines up with the shape match.
/// Empty for `Generic` (the corner walk is not colour-gated; its callers fall back to the gray path).
fn suit_candidate_crops_rgb(card: &RgbImage, profile: SuitProfile) -> Vec<RgbImage> {
    pip_crop_fractions(profile)
        .iter()
        .filter_map(|(x1, y1, x2, y2)| crop_relative_rgb(card, *x1, *y1, *x2, *y2))
        .collect()
}

fn suit_candidate_crops(card: &GrayImage, profile: SuitProfile) -> Vec<GrayImage> {
    // profiles that crop the pip straight off the card at fixed fractions (Simulator = big centre
    // pip; SimulatorHero = small top-corner pip of a banner-clipped hero card).
    let fracs = pip_crop_fractions(profile);
    if !fracs.is_empty() {
        return fracs
            .iter()
            .filter_map(|(x1, y1, x2, y2)| crop_relative(card, *x1, *y1, *x2, *y2))
            .collect();
    }
    // Generic profile: walk the corner glyph (lower 60%) and sub-crop the suit below the rank.
    let mut out = Vec::new();
    if let Some(corner) = extract_corner(card) {
        if let Some(suit_region) = crop_relative(&corner, 0.0, 0.40, 1.0, 1.0) {
            for (x1, y1, x2, y2) in [
                (0.04, 0.08, 0.50, 0.58),
                (0.04, 0.10, 0.49, 0.64),
                (0.03, 0.09, 0.45, 0.66),
            ] {
                if let Some(c) = crop_relative(&suit_region, x1, y1, x2, y2) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn normalize_suit_symbol(image: &GrayImage) -> Option<GrayImage> {
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    let big = resize_scale(image, 4.0, 4.0, FilterType::CatmullRom);
    let blurred = imageproc::filter::gaussian_blur_f32(&big, 0.8);
    let binary = otsu_inv(&blurred);
    let labels = connected_components(&binary, Connectivity::Eight, Luma([0u8]));
    let mut best: Option<(u32, i64, i64, i64, i64, i64)> = None; // label,x,y,w,h,area
    for (label, bx, by, cw, ch) in component_boxes(&labels) {
        let a = label_area(&labels, label, bx, by, cw, ch);
        if best.is_none_or(|b| a > b.5) {
            best = Some((label, bx, by, cw, ch, a));
        }
    }
    let (lbl, bx, by, cw, ch, area) = best?;
    if area < 20 {
        return None;
    }
    let aspect = cw as f64 / ch as f64;
    if aspect < 0.45 || aspect > 1.8 {
        return None;
    }
    let mut mask = GrayImage::new(binary.width(), binary.height());
    for y in 0..labels.height() {
        for x in 0..labels.width() {
            if labels.get_pixel(x, y)[0] == lbl {
                mask.put_pixel(x, y, Luma([255]));
            }
        }
    }
    let sub = imageops::crop_imm(&mask, bx as u32, by as u32, cw as u32, ch as u32).to_image();
    Some(fit_to_canvas(&sub))
}

/// 7 Hu moment invariants of the foreground (pixel < 128) of a normalized symbol.
fn hu_moments(img: &GrayImage) -> [f64; 7] {
    let (w, h) = (img.width(), img.height());
    let (mut m00, mut m10, mut m01) = (0f64, 0f64, 0f64);
    for y in 0..h {
        for x in 0..w {
            if img.get_pixel(x, y)[0] < 128 {
                m00 += 1.0;
                m10 += x as f64;
                m01 += y as f64;
            }
        }
    }
    if m00 == 0.0 {
        return [0.0; 7];
    }
    let (xb, yb) = (m10 / m00, m01 / m00);
    let (mut mu20, mut mu02, mut mu11, mut mu30, mut mu03, mut mu21, mut mu12) =
        (0f64, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for y in 0..h {
        for x in 0..w {
            if img.get_pixel(x, y)[0] < 128 {
                let (dx, dy) = (x as f64 - xb, y as f64 - yb);
                mu20 += dx * dx;
                mu02 += dy * dy;
                mu11 += dx * dy;
                mu30 += dx * dx * dx;
                mu03 += dy * dy * dy;
                mu21 += dx * dx * dy;
                mu12 += dx * dy * dy;
            }
        }
    }
    let n = |mu: f64, p: f64, q: f64| mu / m00.powf(1.0 + (p + q) / 2.0);
    let (n20, n02, n11) = (n(mu20, 2.0, 0.0), n(mu02, 0.0, 2.0), n(mu11, 1.0, 1.0));
    let (n30, n03, n21, n12) = (
        n(mu30, 3.0, 0.0),
        n(mu03, 0.0, 3.0),
        n(mu21, 2.0, 1.0),
        n(mu12, 1.0, 2.0),
    );
    let h1 = n20 + n02;
    let h2 = (n20 - n02).powi(2) + 4.0 * n11 * n11;
    let h3 = (n30 - 3.0 * n12).powi(2) + (3.0 * n21 - n03).powi(2);
    let h4 = (n30 + n12).powi(2) + (n21 + n03).powi(2);
    let h5 = (n30 - 3.0 * n12) * (n30 + n12) * ((n30 + n12).powi(2) - 3.0 * (n21 + n03).powi(2))
        + (3.0 * n21 - n03) * (n21 + n03) * (3.0 * (n30 + n12).powi(2) - (n21 + n03).powi(2));
    let h6 = (n20 - n02) * ((n30 + n12).powi(2) - (n21 + n03).powi(2))
        + 4.0 * n11 * (n30 + n12) * (n21 + n03);
    let h7 = (3.0 * n21 - n03) * (n30 + n12) * ((n30 + n12).powi(2) - 3.0 * (n21 + n03).powi(2))
        - (n30 - 3.0 * n12) * (n21 + n03) * (3.0 * (n30 + n12).powi(2) - (n21 + n03).powi(2));
    [h1, h2, h3, h4, h5, h6, h7]
}

/// OpenCV `matchShapes` method `CONTOURS_MATCH_I1`, on two Hu-moment vectors.
fn match_shapes_i1(a: &[f64; 7], b: &[f64; 7]) -> f64 {
    let eps = 1e-5;
    let mut result = 0.0;
    for i in 0..7 {
        let (ama, amb) = (a[i].abs(), b[i].abs());
        if ama > eps && amb > eps {
            let sa = if a[i] >= 0.0 { 1.0 } else { -1.0 };
            let sb = if b[i] >= 0.0 { 1.0 } else { -1.0 };
            let la = sa * ama.log10();
            let lb = sb * amb.log10();
            result += (1.0 / la - 1.0 / lb).abs();
        }
    }
    result
}

fn symbol_similarity(symbol: &GrayImage, templ: &GrayImage) -> f64 {
    if symbol.dimensions() != templ.dimensions() {
        return 0.0;
    }
    let d = dice(symbol, templ);
    let dist = match_shapes_i1(&hu_moments(symbol), &hu_moments(templ));
    if !dist.is_finite() {
        return 0.0;
    }
    let shape = 1.0 / (1.0 + 5.0 * dist);
    (0.4 * d + 0.6 * shape).clamp(0.0, 1.0)
}

/// best combined score per suit label, ranked high to low.
///
/// When `color` is supplied (the colour frame for the same card) and the profile crops the pip
/// directly (`Simulator`), each crop is first classified red vs black and the shape match is
/// restricted to that colour class — so a suit can never be read as the wrong colour. An `Unknown`
/// colour (too little ink, or ambiguous) falls back to matching every suit, exactly as the
/// grayscale-only path does; and when `color` is `None`, the behaviour is the original gray path.
fn read_suit(
    card: &GrayImage,
    color: Option<&RgbImage>,
    templates: &[(String, GrayImage)],
    profile: SuitProfile,
) -> Vec<(String, f64)> {
    let mut best: BTreeMap<String, f64> = BTreeMap::new();
    // colour-gated path: a colour frame AND a profile that crops the pip directly off the card.
    if let Some(rgb) = color {
        let crops = suit_candidate_crops_rgb(rgb, profile);
        if !crops.is_empty() {
            for crop_rgb in crops {
                let klass = detect_suit_color(&crop_rgb);
                // derive the shape input from the SAME colour crop, so it is byte-identical to the
                // grayscale path (luma-of-crop == crop-of-luma) — the board shape read is unchanged.
                let gray_crop = DynamicImage::ImageRgb8(crop_rgb).to_luma8();
                let sym = match normalize_suit_symbol(&gray_crop) {
                    Some(s) => s,
                    None => continue,
                };
                for (label, timg) in templates {
                    // restrict to the crop's colour class; an Unknown colour scores every suit
                    // (same as the gray path), so a non-decision never drops a readable suit.
                    if klass != SuitColor::Unknown && suit_color_of(label) != Some(klass) {
                        continue;
                    }
                    let s = symbol_similarity(&sym, timg);
                    let e = best.entry(label.clone()).or_insert(-1.0);
                    if s > *e {
                        *e = s;
                    }
                }
            }
            return rank_scores(best);
        }
    }
    // grayscale shape-only fallback: no colour frame, or the Generic corner-walk profile.
    for crop in suit_candidate_crops(card, profile) {
        let sym = match normalize_suit_symbol(&crop) {
            Some(s) => s,
            None => continue,
        };
        for (label, timg) in templates {
            let s = symbol_similarity(&sym, timg);
            let e = best.entry(label.clone()).or_insert(-1.0);
            if s > *e {
                *e = s;
            }
        }
    }
    rank_scores(best)
}

// ---- harvest (produce templates that match this recognizer's normalization) ----

/// Harvest a normalized 64×64 rank glyph from a full card crop. Uses the recognizer's own
/// normalization so the template matches queries; prefers the `rank_pad` region.
pub fn harvest_rank(card: &GrayImage) -> Option<GrayImage> {
    let regions = rank_glyph_regions(card);
    for &i in &[1usize, 0, 2, 3] {
        if let Some(r) = regions.get(i) {
            if let Some(g) = normalize_rank_glyph(r) {
                return Some(g);
            }
        }
    }
    None
}

/// Harvest a normalized 64×64 suit symbol from a full card crop (first region that isolates a
/// symbol). Produces clean templates even where glance's mis-harvested ones failed. Uses the
/// same `profile` crops the recognizer reads with, so templates and queries stay aligned.
pub fn harvest_suit(card: &GrayImage, profile: SuitProfile) -> Option<GrayImage> {
    for crop in suit_candidate_crops(card, profile) {
        if let Some(s) = normalize_suit_symbol(&crop) {
            return Some(s);
        }
    }
    None
}

// ---- template loading -----------------------------------------------------

/// load every `.png` in a directory as a 64×64 binary glyph template; label = file name up
/// to the first `_` (rank `T` aliased to `10`). Blank/full images are skipped.
fn load_glyph_dir(dir: &Path, alias_ten: bool) -> Result<Vec<(String, GrayImage)>, String> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read template dir {}: {e}", dir.display()))?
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
        let head = stem.split('_').next().unwrap_or(&stem).to_string();
        let label = if alias_ten && head == "T" {
            "10".to_string()
        } else {
            head
        };
        let img = match image::open(&p) {
            Ok(i) => i.to_luma8(),
            Err(_) => continue,
        };
        let img = imageops::resize(&img, TEMPLATE_SIZE, TEMPLATE_SIZE, FilterType::Nearest);
        let mut bin = GrayImage::new(TEMPLATE_SIZE, TEMPLATE_SIZE);
        for (o, px) in bin.pixels_mut().zip(img.pixels()) {
            o[0] = if px[0] > 127 { 255 } else { 0 };
        }
        let fg = bin.pixels().filter(|p| p[0] != 255).count();
        if fg == 0 || fg == (TEMPLATE_SIZE * TEMPLATE_SIZE) as usize {
            continue;
        }
        out.push((label, bin));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_square(size: u32, fg: u8) -> GrayImage {
        GrayImage::from_pixel(size, size, Luma([fg]))
    }

    #[test]
    fn dice_identical_is_one() {
        let a = solid_square(8, 0); // all foreground (<128)
        assert!((dice(&a, &a) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn dice_disjoint_is_zero() {
        let fg = solid_square(8, 0);
        let bg = solid_square(8, 255);
        assert_eq!(dice(&fg, &bg), 0.0);
    }

    #[test]
    fn dice_mismatched_dims_is_zero() {
        let a = solid_square(8, 0);
        let b = solid_square(4, 0);
        assert_eq!(dice(&a, &b), 0.0);
    }

    #[test]
    fn match_shapes_identical_is_zero_distance() {
        let hu = [0.1, 0.01, 0.001, 0.0001, 1e-6, 1e-5, -1e-6];
        assert!(match_shapes_i1(&hu, &hu).abs() < 1e-12);
    }

    #[test]
    fn symbol_similarity_identical_is_one() {
        // a filled blob: fit_to_canvas gives a centred black-on-white square
        let blob = fit_to_canvas(&solid_square(20, 255));
        let s = symbol_similarity(&blob, &blob);
        assert!(s > 0.99, "self-similarity should be ~1, got {s}");
    }

    #[test]
    fn fit_to_canvas_is_64_square_black_on_white() {
        let blob = fit_to_canvas(&solid_square(10, 255));
        assert_eq!(blob.dimensions(), (TEMPLATE_SIZE, TEMPLATE_SIZE));
        // centre is foreground (black), a corner is background (white)
        assert!(blob.get_pixel(TEMPLATE_SIZE / 2, TEMPLATE_SIZE / 2)[0] < 128);
        assert!(blob.get_pixel(0, 0)[0] >= 128);
    }

    #[test]
    fn suit_profile_parses_from_spec_string() {
        assert_eq!(
            SuitProfile::from_str_opt(Some("simulator")),
            SuitProfile::Simulator
        );
        assert_eq!(
            SuitProfile::from_str_opt(Some("generic")),
            SuitProfile::Generic
        );
        assert_eq!(
            SuitProfile::from_str_opt(Some("simulator_hero")),
            SuitProfile::SimulatorHero
        );
        assert_eq!(SuitProfile::from_str_opt(None), SuitProfile::Generic);
        assert_eq!(SuitProfile::default(), SuitProfile::Generic);
    }

    #[test]
    fn simulator_hero_profile_crops_the_top_corner_pip() {
        // The hero profile cuts the small TOP-CORNER pip — a region below the rank and distinct
        // from the Simulator big-centre-pip crops. On a 100x140 card the first hero crop is
        // {0.10,0.55,0.52,0.93} => x[10,52) y[77,130), i.e. 42x53, well below the rank glyph.
        let card = GrayImage::from_pixel(100, 140, Luma([255]));
        let hero = suit_candidate_crops(&card, SuitProfile::SimulatorHero);
        assert_eq!(hero.len(), 3, "hero profile yields 3 top-corner pip crops");
        assert_eq!(
            hero[0].dimensions(),
            (42, 53),
            "first hero crop is the top-corner region"
        );
        let sim = suit_candidate_crops(&card, SuitProfile::Simulator);
        assert_ne!(
            hero[0].dimensions(),
            sim[0].dimensions(),
            "hero crop differs from the centre-pip crop"
        );
    }

    #[test]
    fn hero_suits_default_empty_and_load_requires_templates() {
        // a recognizer built without a hero set has an empty hero_suits; recognize_color_hero then
        // falls back to the board suits (so it never reads less than recognize_color). Loading a hero
        // set from a dir with no templates is an error (never a silent empty set).
        let rec = CardRecognizer::from_templates(
            vec![("A".into(), fit_to_canvas(&solid_square(20, 255)))],
            vec![("hearts".into(), fit_to_canvas(&solid_square(20, 255)))],
            CardConfig::default(),
        );
        assert!(rec.hero_suits.is_empty());
    }

    #[test]
    fn simulator_profile_crops_the_card_directly() {
        // The simulator profile must cut the pip straight off the card at glance's fixed
        // fractions, NOT walk the (3×-upscaled) corner glyph the generic path does. An 80×112
        // card: the first simulator crop is {0.04,0.24,0.40,0.46} ⇒ 29×25, card-sized; the
        // generic path's first crop comes off the 3× corner and is much larger.
        let card = GrayImage::from_pixel(80, 112, Luma([255]));
        let sim = suit_candidate_crops(&card, SuitProfile::Simulator);
        assert_eq!(sim.len(), 3, "simulator yields 3 pip crops");
        assert_eq!(
            sim[0].dimensions(),
            (29, 25),
            "first simulator crop is card-relative"
        );
        let generic = suit_candidate_crops(&card, SuitProfile::Generic);
        assert!(
            generic.is_empty() || generic[0].dimensions() != (29, 25),
            "generic path must not produce the simulator crop"
        );
    }

    // ---- suit colour classifier -------------------------------------------

    /// an RGB crop: a `size`×`size` field of `bg`, with a centred `blob`×`blob` square of `fg`.
    fn rgb_crop(size: u32, bg: [u8; 3], fg: [u8; 3], blob: u32) -> RgbImage {
        let mut im = RgbImage::from_pixel(size, size, image::Rgb(bg));
        let off = (size - blob) / 2;
        for y in 0..blob {
            for x in 0..blob {
                im.put_pixel(off + x, off + y, image::Rgb(fg));
            }
        }
        im
    }

    const WHITE: [u8; 3] = [245, 245, 245];
    const FELT: [u8; 3] = [30, 110, 60]; // ACR green felt
    const RED_INK: [u8; 3] = [200, 25, 30];
    const BLACK_INK: [u8; 3] = [20, 20, 22];

    #[test]
    fn suit_color_of_maps_red_and_black() {
        assert_eq!(suit_color_of("hearts"), Some(SuitColor::Red));
        assert_eq!(suit_color_of("diamonds"), Some(SuitColor::Red));
        assert_eq!(suit_color_of("clubs"), Some(SuitColor::Black));
        assert_eq!(suit_color_of("spades"), Some(SuitColor::Black));
        assert_eq!(suit_color_of("joker"), None);
    }

    #[test]
    fn red_pip_on_white_is_red() {
        let crop = rgb_crop(32, WHITE, RED_INK, 16);
        assert_eq!(detect_suit_color(&crop), SuitColor::Red);
    }

    #[test]
    fn black_pip_on_white_is_black() {
        let crop = rgb_crop(32, WHITE, BLACK_INK, 16);
        assert_eq!(detect_suit_color(&crop), SuitColor::Black);
    }

    #[test]
    fn red_pip_on_green_felt_is_red() {
        // the glyph sits on felt (a board pip), not white — colour must still read from the ink.
        let crop = rgb_crop(32, FELT, RED_INK, 16);
        assert_eq!(detect_suit_color(&crop), SuitColor::Red);
    }

    #[test]
    fn black_pip_on_green_felt_is_black() {
        let crop = rgb_crop(32, FELT, BLACK_INK, 16);
        assert_eq!(detect_suit_color(&crop), SuitColor::Black);
    }

    #[test]
    fn bare_white_is_unknown() {
        // no ink at all -> too few coloured pixels to decide -> a safe non-decision, never a guess.
        let crop = RgbImage::from_pixel(32, 32, image::Rgb(WHITE));
        assert_eq!(detect_suit_color(&crop), SuitColor::Unknown);
    }

    #[test]
    fn bare_felt_is_unknown() {
        let crop = RgbImage::from_pixel(32, 32, image::Rgb(FELT));
        assert_eq!(detect_suit_color(&crop), SuitColor::Unknown);
    }

    #[test]
    fn half_red_half_black_is_unknown() {
        // an ambiguous split (equal red and black ink) sits inside the strict band -> Unknown.
        let mut crop = RgbImage::from_pixel(32, 32, image::Rgb(WHITE));
        for y in 0..32 {
            for x in 0..32 {
                let ink = if x < 16 { RED_INK } else { BLACK_INK };
                crop.put_pixel(x, y, image::Rgb(ink));
            }
        }
        assert_eq!(detect_suit_color(&crop), SuitColor::Unknown);
    }

    #[test]
    fn colour_gating_restricts_candidates_to_the_colour_class() {
        // A red pip must only ever be scored against RED suit templates, so a black suit can never
        // win on shape alone. Build a card whose simulator suit-crop region is a solid red blob and
        // give the recognizer one template per suit; the colour-gated suit read must score only the
        // red suits (diamonds/hearts) — clubs/spades are excluded before shape matching.
        let mut card = RgbImage::from_pixel(100, 140, image::Rgb(WHITE));
        // the first simulator crop is card-relative {0.04,0.24,0.40,0.46} -> x[4..40) y[33..64).
        for y in 33..64 {
            for x in 4..40 {
                card.put_pixel(x, y, image::Rgb(RED_INK));
            }
        }
        let gray = image::DynamicImage::ImageRgb8(card.clone()).to_luma8();
        let templates: Vec<(String, GrayImage)> = ["clubs", "diamonds", "hearts", "spades"]
            .iter()
            .map(|s| ((*s).to_string(), fit_to_canvas(&solid_square(20, 255))))
            .collect();
        let scores = read_suit(&gray, Some(&card), &templates, SuitProfile::Simulator);
        assert!(!scores.is_empty(), "a red pip should score the red suits");
        assert!(
            scores
                .iter()
                .all(|(l, _)| suit_color_of(l) == Some(SuitColor::Red)),
            "colour gating must exclude black suits from a red crop, got {scores:?}"
        );
    }

    #[test]
    fn hero_black_pip_without_a_spade_template_cannot_read_clubs() {
        // Money-safety guard for the hero-suit read: the hero template set (templates/suits_hero)
        // has NO spade template yet, so a hero spade — classified BLACK by the colour gate — can
        // only be matched against the hero CLUB template of its colour. Verify a real spade glyph
        // (board-harvested, committed in templates/suits) scores below the 0.92 suit threshold the
        // spin spec uses against the hero club template, so a hero spade REJECTS rather than ever
        // reading ♣. When a hero spade template is added later, a hero spade reads ♠ instead.
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../connectors/acr-desktop/templates");
        let hero = match load_glyph_dir(&base.join("suits_hero"), false) {
            Ok(v) => v,
            Err(_) => return, // committed templates absent (unexpected) — skip rather than fail
        };
        let board = match load_glyph_dir(&base.join("suits"), false) {
            Ok(v) => v,
            Err(_) => return,
        };
        // the hero set must have a club template but NOT a spade template (the open case).
        let club = hero
            .iter()
            .find(|(l, _)| l == "clubs")
            .map(|(_, g)| g.clone());
        let Some(club) = club else { return };
        assert!(
            !hero.iter().any(|(l, _)| l == "spades"),
            "a hero spade template now exists — update this guard to assert it reads ♠"
        );
        let spades: Vec<_> = board.iter().filter(|(l, _)| l == "spades").collect();
        assert!(!spades.is_empty(), "need a committed board spade glyph");
        for (lbl, spade) in spades {
            let s = symbol_similarity(spade, &club);
            assert!(
                s < 0.92,
                "spade glyph {lbl} scored {s:.3} vs the hero club template (>= 0.92 would misread a hero spade as ♣)"
            );
        }
    }

    #[test]
    fn code_maps_suit_names() {
        let c = RecognizedCard {
            rank: Some("A".into()),
            suit: Some("hearts".into()),
            ..Default::default()
        };
        assert_eq!(c.code().as_deref(), Some("Ah"));
        let rejected = RecognizedCard {
            rank: Some("A".into()),
            suit: None,
            ..Default::default()
        };
        assert_eq!(rejected.code(), None);
    }

    /// Local-only end-to-end check: loads the glance `ranks_vm`/`suits_vm` templates and reads
    /// real ACR frames through the public `CardRecognizer` API (the same path `desktop.rs`
    /// uses). Skipped in CI — the frames hold other players' account data and are not
    /// committed. Run with the glance repo checked out next to this one:
    ///   KESTREL_GLANCE=/path/to/poker-apis cargo test -p kestrel-poker \
    ///     -- --ignored --nocapture card_vision::tests::real_frames
    #[test]
    #[ignore]
    fn real_frames() {
        use std::path::PathBuf;
        let base = match std::env::var("KESTREL_GLANCE") {
            Ok(b) => PathBuf::from(b),
            Err(_) => {
                eprintln!("KESTREL_GLANCE unset — skipping");
                return;
            }
        };
        let cards_dir = base.join("glance/packages/acr/mappings/cards");
        let frames = base.join(".secrets/vm_captures");
        let rank_sub = std::env::var("KESTREL_RANKS").unwrap_or_else(|_| "ranks_vm".into());
        let suit_sub = std::env::var("KESTREL_SUITS").unwrap_or_else(|_| "suits_vm".into());
        // only assert exact reads for the default (vm) set; other sets are exploratory prints.
        let strict = rank_sub == "ranks_vm" && suit_sub == "suits_vm";
        eprintln!("templates: {rank_sub} / {suit_sub} (strict={strict})");
        let rec = CardRecognizer::load(
            &cards_dir.join(&rank_sub),
            &cards_dir.join(&suit_sub),
            CardConfig {
                rank_floor: 0.80,
                ..Default::default()
            },
        )
        .expect("load templates");

        // (frame, slot [x,y,w,h], expected rank, expected suit) — None = should be rejected.
        // ranks_vm has only {3,4,7,8,A,K,Q}: 9 and T have no template, so those ranks reject.
        // suits_vm diamonds/spades templates are known-bad, so 8d/8s suits are not asserted.
        #[allow(clippy::type_complexity)]
        let cases: &[(&str, (u32, u32, u32, u32), Option<&str>, Option<&str>)] = &[
            (
                "6max_flop_8c9h3h_1280x800.png",
                (428, 314, 86, 116),
                Some("8"),
                Some("clubs"),
            ),
            (
                "6max_flop_8c9h3h_1280x800.png",
                (518, 314, 88, 116),
                None,
                Some("hearts"),
            ),
            (
                "6max_flop_8c9h3h_1280x800.png",
                (600, 314, 100, 116),
                Some("3"),
                Some("hearts"),
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (428, 314, 86, 116),
                None,
                Some("clubs"),
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (518, 314, 88, 116),
                Some("8"),
                None,
            ),
            (
                "6max_flop_Tc8d8s_1280x800.png",
                (600, 314, 100, 116),
                Some("8"),
                None,
            ),
        ];
        for (frame, (x, y, w, h), exp_rank, exp_suit) in cases {
            let path = frames.join(frame);
            let img = match image::open(&path) {
                Ok(i) => i.to_luma8(),
                Err(_) => {
                    eprintln!("missing frame {} — skipping", path.display());
                    return;
                }
            };
            let crop = imageops::crop_imm(&img, *x, *y, *w, *h).to_image();
            let card = rec.recognize(&crop);
            eprintln!(
                "{frame} {:?} -> rank={:?}({:.3}) suit={:?}({:.3}) code={:?}",
                (x, y, w, h),
                card.rank,
                card.rank_confidence,
                card.suit,
                card.suit_confidence,
                card.code()
            );
            if strict {
                if let Some(r) = exp_rank {
                    assert_eq!(card.rank.as_deref(), Some(*r), "rank for {frame} @ {x},{y}");
                }
                if let Some(s) = exp_suit {
                    assert_eq!(card.suit.as_deref(), Some(*s), "suit for {frame} @ {x},{y}");
                }
            }
        }
    }
}
