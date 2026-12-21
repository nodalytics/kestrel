//! Pure-Rust UI-state template matching for the desktop connector's offline-gradeable fields.
//!
//! The card and digit readers recognise *content* at fixed slots; this reader recognises *UI
//! presence* at fixed slots — the dealer puck, the action bar ("to act") and the hand-finished
//! banner — by normalized cross-correlation (NCC) of a template against the slot crop. Like
//! `card_vision`/`digit_vision` it is pure `image` and runs on a static `GrayImage`, so the three
//! fields it derives (`button`/`to_act`/`finished`) are produced off a *saved frame* and graded by
//! the offline accuracy gate — not only on the live rustautogui screen, which needs a display.
//!
//! NCC (not Dice) because a UI indicator is a grayscale patch, not a thresholded glyph: NCC keys on
//! the pattern's shape and is invariant to uniform brightness, and a flat (featureless) crop
//! correlates with nothing and scores 0 — so an absent indicator never spuriously "matches".

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use image::{imageops, imageops::FilterType, GrayImage};

/// a set of named UI templates, matched against a slot crop by NCC.
pub struct UiMatcher {
    templates: HashMap<String, GrayImage>,
}

impl UiMatcher {
    /// load every `.png` in a directory as a grayscale template; the label is the file name up to
    /// the first `_` (so `dealer.png` and `dealer_6max.png` both label `dealer`; files are read in
    /// sorted order, last wins). Errors when the directory holds no usable template.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut files: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("cannot read ui template dir {}: {e}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
            .collect();
        files.sort();
        let mut templates = HashMap::new();
        for p in files {
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let label = stem.split('_').next().unwrap_or(stem).to_string();
            let img = match image::open(&p) {
                Ok(i) => i.to_luma8(),
                Err(_) => continue,
            };
            templates.insert(label, img);
        }
        if templates.is_empty() {
            return Err(format!("no ui templates in {}", dir.display()));
        }
        Ok(UiMatcher { templates })
    }

    /// build from in-memory `(label, template)` images (tests / harvest).
    pub fn from_templates(templates: HashMap<String, GrayImage>) -> Self {
        UiMatcher { templates }
    }

    /// NCC of the named template against `crop` (the crop is resized to the template's dimensions
    /// first), in `[-1, 1]`; `None` when no template carries that label. A flat (zero-variance)
    /// crop or template scores 0 — never a spurious match.
    pub fn score(&self, name: &str, crop: &GrayImage) -> Option<f64> {
        let t = self.templates.get(name)?;
        if t.width() == 0 || t.height() == 0 || crop.width() == 0 || crop.height() == 0 {
            return Some(0.0);
        }
        let resized = imageops::resize(crop, t.width(), t.height(), FilterType::Triangle);
        Some(ncc(&resized, t))
    }

    /// whether the named template matches `crop` at or above `threshold`. `None` (no such template)
    /// stays `None` — the caller emits that as a null read, never a fabricated `false`.
    pub fn matches(&self, name: &str, crop: &GrayImage, threshold: f64) -> Option<bool> {
        Some(self.score(name, crop)? >= threshold)
    }

    /// whether a template with this label is loaded.
    pub fn has(&self, name: &str) -> bool {
        self.templates.contains_key(name)
    }
}

/// normalized cross-correlation of two equal-size grayscale images, in `[-1, 1]`. Mean-subtracted,
/// so it is invariant to uniform brightness; either image being flat (zero variance) correlates
/// with nothing and scores 0.
pub(crate) fn ncc(a: &GrayImage, b: &GrayImage) -> f64 {
    if a.dimensions() != b.dimensions() {
        return 0.0;
    }
    let n = a.width() as f64 * a.height() as f64;
    if n == 0.0 {
        return 0.0;
    }
    let (mut sa, mut sb) = (0.0f64, 0.0f64);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        sa += pa[0] as f64;
        sb += pb[0] as f64;
    }
    let (ma, mb) = (sa / n, sb / n);
    let (mut num, mut va, mut vb) = (0.0f64, 0.0f64, 0.0f64);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        let da = pa[0] as f64 - ma;
        let db = pb[0] as f64 - mb;
        num += da * db;
        va += da * da;
        vb += db * db;
    }
    if va <= 0.0 || vb <= 0.0 {
        return 0.0;
    }
    (num / (va.sqrt() * vb.sqrt())).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// a small distinctive patch: dark field with a bright block in the lower half.
    fn bar_pattern() -> GrayImage {
        let mut t = GrayImage::from_pixel(8, 8, Luma([20]));
        for y in 4..8 {
            for x in 0..8 {
                t.put_pixel(x, y, Luma([235]));
            }
        }
        t
    }

    #[test]
    fn ncc_identical_is_one() {
        let a = bar_pattern();
        assert!((ncc(&a, &a) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn ncc_inverted_is_minus_one() {
        let a = bar_pattern();
        let mut b = a.clone();
        for p in b.pixels_mut() {
            p[0] = 255 - p[0]; // photo-negative: perfectly anti-correlated
        }
        assert!((ncc(&a, &b) + 1.0).abs() < 1e-9);
    }

    #[test]
    fn ncc_flat_is_zero() {
        let a = bar_pattern();
        let flat = GrayImage::from_pixel(8, 8, Luma([128])); // zero variance
        assert_eq!(ncc(&a, &flat), 0.0);
    }

    #[test]
    fn ncc_mismatched_dims_is_zero() {
        let a = bar_pattern();
        let b = GrayImage::from_pixel(4, 4, Luma([20]));
        assert_eq!(ncc(&a, &b), 0.0);
    }

    #[test]
    fn score_resizes_crop_then_correlates() {
        let tmpl = bar_pattern(); // 8x8
        let m = UiMatcher::from_templates(HashMap::from([("bar".to_string(), tmpl.clone())]));
        // a 2x-scaled copy of the template crop: resize brings it back to 8x8 and correlates ~1.
        let big = imageops::resize(&tmpl, 16, 16, FilterType::Triangle);
        assert!(m.score("bar", &big).unwrap() > 0.9);
        // a flat crop correlates with nothing.
        let flat = GrayImage::from_pixel(10, 10, Luma([128]));
        assert_eq!(m.score("bar", &flat).unwrap(), 0.0);
        // an unknown template label is None, never a fabricated score.
        assert!(m.score("missing", &big).is_none());
    }

    #[test]
    fn matches_applies_threshold() {
        let tmpl = bar_pattern();
        let m = UiMatcher::from_templates(HashMap::from([("bar".to_string(), tmpl.clone())]));
        assert_eq!(m.matches("bar", &tmpl, 0.9), Some(true));
        let flat = GrayImage::from_pixel(8, 8, Luma([128]));
        assert_eq!(m.matches("bar", &flat, 0.5), Some(false));
        assert_eq!(m.matches("missing", &tmpl, 0.5), None);
        assert!(m.has("bar") && !m.has("missing"));
    }
}
