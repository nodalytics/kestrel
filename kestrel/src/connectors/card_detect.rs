//! Neural card detector for the desktop connector: a YOLOv8 ONNX model finds and names the cards on
//! a whole frame, so no per-slot calibration is needed.
//!
//! The pixel and tensor work (letterbox, decode, NMS) is plain Rust. All code that uses `ort` goes
//! under `#[cfg(feature = "neural-reader")]`, so the default build compiles without it.

#[cfg(any(feature = "neural-reader", test))]
use image::{imageops, RgbImage};

#[cfg(feature = "neural-reader")]
pub(super) use runtime::open_session;
#[cfg(feature = "neural-reader")]
pub use runtime::CardDetector;

/// One card found on a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    /// The model's class name: rank then suit, e.g. `AH` or `10C`.
    pub label: String,
    /// `x1, y1, x2, y2` in frame pixels.
    pub bbox: [f32; 4],
    pub conf: f32,
}

/// Where the detector runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Device {
    #[default]
    Cpu,
    /// Needs a CUDA build of the onnxruntime library; loading fails without one.
    Cuda,
}

/// The model's classes, in its output order.
#[cfg(any(feature = "neural-reader", test))]
#[rustfmt::skip]
const CARD_NAMES: [&str; 52] = [
    "10C", "10D", "10H", "10S", "2C", "2D", "2H", "2S", "3C", "3D", "3H", "3S", "4C",
    "4D", "4H", "4S", "5C", "5D", "5H", "5S", "6C", "6D", "6H", "6S", "7C", "7D",
    "7H", "7S", "8C", "8D", "8H", "8S", "9C", "9D", "9H", "9S", "AC", "AD", "AH",
    "AS", "JC", "JD", "JH", "JS", "KC", "KD", "KH", "KS", "QC", "QD", "QH", "QS",
];

/// [`CARD_NAMES`] as an Ultralytics export writes it in the model's `names` metadata. A model with
/// another class list would name cards wrongly, so it is checked at load.
#[cfg(any(feature = "neural-reader", test))]
fn names_metadata() -> String {
    let entries: Vec<String> = CARD_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| format!("{i}: '{name}'"))
        .collect();
    format!("{{{}}}", entries.join(", "))
}

/// How a frame was fitted into the model's square input: scaled to fit, then centred on gray.
#[cfg(any(feature = "neural-reader", test))]
#[derive(Debug, Clone, Copy)]
struct Letterbox {
    scale: f32,
    width: u32,
    height: u32,
    pad_x: u32,
    pad_y: u32,
}

#[cfg(any(feature = "neural-reader", test))]
impl Letterbox {
    fn new(frame_width: u32, frame_height: u32, size: u32) -> Self {
        let scale = (size as f32 / frame_width as f32).min(size as f32 / frame_height as f32);
        let fit = |side: u32| ((side as f32 * scale).round() as u32).clamp(1, size);
        let (width, height) = (fit(frame_width), fit(frame_height));
        Letterbox {
            scale,
            width,
            height,
            pad_x: (size - width) / 2,
            pad_y: (size - height) / 2,
        }
    }

    /// Maps `x1, y1, x2, y2` from the model's input back to frame pixels.
    fn to_frame(self, [x1, y1, x2, y2]: [f32; 4]) -> [f32; 4] {
        let x = |v: f32| (v - self.pad_x as f32) / self.scale;
        let y = |v: f32| (v - self.pad_y as f32) / self.scale;
        [x(x1), y(y1), x(x2), y(y2)]
    }
}

/// The model input for a frame: `3 x size x size` values in `0..=1`, channels first (R, G, B).
#[cfg(any(feature = "neural-reader", test))]
fn preprocess(frame: &RgbImage, size: u32) -> (Vec<f32>, Letterbox) {
    let lb = Letterbox::new(frame.width(), frame.height(), size);
    let resized = imageops::resize(frame, lb.width, lb.height, imageops::FilterType::Triangle);
    let side = size as usize;
    let mut data = vec![114.0 / 255.0; 3 * side * side];
    for (x, y, pixel) in resized.enumerate_pixels() {
        let at = (y + lb.pad_y) as usize * side + (x + lb.pad_x) as usize;
        for (channel, &value) in pixel.0.iter().enumerate() {
            data[channel * side * side + at] = f32::from(value) / 255.0;
        }
    }
    (data, lb)
}

/// Accepts only a YOLOv8 detect output, `[1, 4 + classes, anchors]`. Other heads (segmentation,
/// oriented boxes) and a transposed layout can have a length that also divides into rows, and read
/// that way would give confident wrong cards.
#[cfg(any(feature = "neural-reader", test))]
fn check_output_shape(shape: &[i64], classes: usize) -> Result<(), String> {
    let rows = 4 + classes as i64;
    match *shape {
        [1, r, anchors] if r == rows && anchors > 0 => Ok(()),
        _ => Err(format!(
            "model output has shape {shape:?}, expected [1, {rows}, anchors]"
        )),
    }
}

/// Reads the values of a YOLOv8 detect output (row major: centre x, centre y, width, height, then
/// one score per class) into the boxes whose best class reaches `conf_floor`. The caller checks the
/// tensor's shape with [`check_output_shape`]; here only a length that is not a whole number of
/// rows gives nothing.
#[cfg(any(feature = "neural-reader", test))]
fn decode(out: &[f32], names: &[&str], lb: &Letterbox, conf_floor: f32) -> Vec<Detection> {
    let rows = 4 + names.len();
    if !out.len().is_multiple_of(rows) {
        return Vec::new();
    }
    let anchors = out.len() / rows;
    let at = |row: usize, anchor: usize| out[row * anchors + anchor];
    (0..anchors)
        .filter_map(|a| {
            let (class, conf) = (0..names.len())
                .map(|c| (c, at(4 + c, a)))
                .max_by(|x, y| x.1.total_cmp(&y.1))?;
            if conf.is_nan() || conf < conf_floor {
                return None;
            }
            let (cx, cy, w, h) = (at(0, a), at(1, a), at(2, a), at(3, a));
            Some(Detection {
                label: names[class].to_string(),
                bbox: lb.to_frame([cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0]),
                conf,
            })
        })
        .collect()
}

/// Intersection over union of two `x1, y1, x2, y2` boxes.
pub(super) fn iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let area = |r: [f32; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let inter = area([
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]);
    let union = area(a) + area(b) - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

/// Non-maximum suppression within each class: highest confidence first, dropping any box that
/// overlaps a kept box of the same label by more than `max_iou`.
#[cfg(any(feature = "neural-reader", test))]
fn nms(mut dets: Vec<Detection>, max_iou: f32) -> Vec<Detection> {
    dets.sort_by(|a, b| b.conf.total_cmp(&a.conf));
    let mut kept: Vec<Detection> = Vec::new();
    for d in dets {
        let repeat = |k: &Detection| k.label == d.label && iou(k.bbox, d.bbox) > max_iou;
        if !kept.iter().any(repeat) {
            kept.push(d);
        }
    }
    kept
}

#[cfg(feature = "neural-reader")]
mod runtime {
    use std::path::Path;
    use std::sync::{Mutex, PoisonError};

    use ort::environment::Environment;
    use ort::session::Session;
    use ort::value::TensorRef;

    use super::{
        check_output_shape, decode, names_metadata, nms, preprocess, Detection, Device, RgbImage,
        CARD_NAMES,
    };

    /// The side of the model's square input.
    const INPUT_SIZE: u32 = 1280;
    const NMS_IOU: f32 = 0.45;

    /// The one onnxruntime environment of the process (ort allows no second one).
    fn environment() -> Result<Environment, String> {
        static ENV: Mutex<Option<Environment>> = Mutex::new(None);
        let mut slot = ENV.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(env) = slot.as_ref() {
            return Ok(env.clone());
        }
        // load the library here: left to its first use, ort panics when it is missing
        let library = std::env::var_os("ORT_DYLIB_PATH")
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| {
                use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
                format!("{DLL_PREFIX}onnxruntime{DLL_SUFFIX}").into()
            });
        let env = ort::init_from(&library)
            .map_err(|e| format!("onnxruntime library {}: {e}", library.to_string_lossy()))?
            .with_name("kestrel-cards")
            .build()
            .map_err(|e| format!("onnxruntime environment: {e}"))?;
        Ok(slot.insert(env).clone())
    }

    /// Loads an ONNX model on `device`, in the process's onnxruntime environment.
    pub(in crate::connectors) fn open_session(
        model_path: &Path,
        device: Device,
    ) -> Result<Session, String> {
        let env = environment()?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let mut builder = Session::builder(&env)
            .map_err(|e| e.to_string())?
            .with_intra_threads(threads)
            .map_err(|e| e.to_string())?;
        if device == Device::Cuda {
            // without `error_on_failure` ort would fall back to the CPU and say nothing
            builder = builder
                .with_execution_providers([ort::ep::CUDA::default().build().error_on_failure()])
                .map_err(|e| e.to_string())?;
        }
        builder
            .commit_from_file(model_path)
            .map_err(|e| e.to_string())
    }

    /// A loaded card detection model.
    pub struct CardDetector {
        // running a session needs `&mut`
        session: Mutex<Session>,
    }

    impl CardDetector {
        /// Loads a YOLOv8 ONNX export of the 52-card detector. The onnxruntime library is found
        /// through `ORT_DYLIB_PATH`, else by its usual name.
        pub fn load(model_path: &Path, device: Device) -> Result<Self, String> {
            let fail = |e: String| format!("card model {}: {e}", model_path.display());
            let session = open_session(model_path, device).map_err(fail)?;
            let names = session
                .metadata()
                .map_err(|e| fail(e.to_string()))?
                .custom("names");
            if names != Some(names_metadata()) {
                return Err(fail(format!(
                    "its class names are not the 52 cards in the expected order: {names:?}"
                )));
            }
            Ok(CardDetector {
                session: Mutex::new(session),
            })
        }

        /// The cards on a frame with at least `conf_floor` confidence, most confident first. An
        /// inference error is reported on stderr and reads as no cards.
        ///
        /// NMS is per class and each anchor takes its best class, so one physical card can come
        /// back under two labels (e.g. `JH` and `JD`) from neighbouring anchors: the caller must
        /// treat overlapping boxes with different labels as ambiguous.
        pub fn detect(&self, frame: &RgbImage, conf_floor: f32) -> Vec<Detection> {
            if frame.width() == 0 || frame.height() == 0 {
                return Vec::new();
            }
            self.infer(frame, conf_floor).unwrap_or_else(|e| {
                eprintln!("card detector: inference failed: {e}");
                Vec::new()
            })
        }

        fn infer(&self, frame: &RgbImage, conf_floor: f32) -> Result<Vec<Detection>, String> {
            let (data, lb) = preprocess(frame, INPUT_SIZE);
            let side = INPUT_SIZE as usize;
            let input = TensorRef::from_array_view(([1, 3, side, side], data.as_slice()))
                .map_err(|e| e.to_string())?;
            let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
            let outputs = session
                .run(ort::inputs![input])
                .map_err(|e| e.to_string())?;
            let (shape, out) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            check_output_shape(shape, CARD_NAMES.len())?;
            Ok(nms(decode(out, &CARD_NAMES, &lb, conf_floor), NMS_IOU))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Needs the model, the onnxruntime library and private frames, so it runs on demand:
        /// `KESTREL_CARD_MODEL=.. KESTREL_CARD_FRAMES=<dir> ORT_DYLIB_PATH=.. cargo test
        /// --features neural-reader card_detect -- --ignored --nocapture`
        #[test]
        #[ignore = "needs the card model, onnxruntime and private frames"]
        fn smoke_reads_the_gold_frames() {
            let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
            let model = var("KESTREL_CARD_MODEL");
            let frames = var("KESTREL_CARD_FRAMES");
            let detector = CardDetector::load(Path::new(&model), Device::Cpu).unwrap();
            // the boxes are those of the runtime bake-off's model on these frames
            type Card = (&'static str, [f32; 4]);
            let gold: [(&str, &[Card]); 3] = [
                (
                    "live_3h_Jh7d_herobtn.png",
                    &[
                        ("7D", [658.0, 557.5, 679.3, 604.7]),
                        ("JH", [594.8, 561.7, 616.7, 604.9]),
                    ],
                ),
                (
                    "heroturn_3c9c_headsup.png",
                    &[
                        ("3C", [602.8, 560.4, 625.4, 608.8]),
                        ("9C", [667.8, 557.1, 689.6, 605.0]),
                    ],
                ),
                ("live_3h_sitout_1530.png", &[]),
            ];
            for (file, expected) in gold {
                let frame = image::open(Path::new(&frames).join(file))
                    .unwrap()
                    .to_rgb8();
                let start = std::time::Instant::now();
                let mut found = detector.detect(&frame, 0.25);
                println!("{file}: {:?} {found:#?}", start.elapsed());
                found.sort_by(|a, b| a.label.cmp(&b.label));
                let labels: Vec<&str> = found.iter().map(|d| d.label.as_str()).collect();
                let wanted: Vec<&str> = expected.iter().map(|card| card.0).collect();
                assert_eq!(labels, wanted, "{file}");
                for (d, (label, bbox)) in found.iter().zip(expected) {
                    let near = d.bbox.iter().zip(bbox).all(|(a, b)| (a - b).abs() <= 3.0);
                    assert!(near, "{file} {label}: {:?} != {bbox:?}", d.bbox);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1.0;

    fn close(a: [f32; 4], b: [f32; 4]) {
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= EPS, "{a:?} != {b:?}");
        }
    }

    fn det(label: &str, conf: f32, bbox: [f32; 4]) -> Detection {
        Detection {
            label: label.into(),
            bbox,
            conf,
        }
    }

    #[test]
    fn letterbox_roundtrips_coords() {
        // 1280x800 into a 1280 square: scale 1, 240 px of padding above and below
        let lb = Letterbox::new(1280, 800, 1280);
        close(
            lb.to_frame([100.0, 290.0, 200.0, 390.0]),
            [100.0, 50.0, 200.0, 150.0],
        );
        // scaled down, padded left and right: 1000x2000 -> 640x1280, 320 px each side
        let lb = Letterbox::new(1000, 2000, 1280);
        close(
            lb.to_frame([384.0, 64.0, 448.0, 128.0]),
            [100.0, 100.0, 200.0, 200.0],
        );
    }

    #[test]
    fn preprocess_pads_gray_and_lays_out_channels_first() {
        let frame = RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 51]));
        let (data, _) = preprocess(&frame, 4);
        assert_eq!(data.len(), 3 * 4 * 4);
        let gray = 114.0 / 255.0;
        // one padded row, two image rows, one padded row
        for (channel, value) in [1.0, 0.0, 0.2].into_iter().enumerate() {
            let plane = &data[channel * 16..][..16];
            assert!(plane[..4].iter().chain(&plane[12..]).all(|&v| v == gray));
            assert!(plane[4..12].iter().all(|&v| (v - value).abs() < 1e-6));
        }
    }

    #[test]
    fn preprocess_pads_a_tall_frame_left_and_right() {
        let frame = RgbImage::from_pixel(2, 4, image::Rgb([255, 0, 51]));
        let (data, _) = preprocess(&frame, 4);
        let gray = 114.0 / 255.0;
        // every row: one padded column, two image columns, one padded column
        for (channel, value) in [1.0, 0.0, 0.2].into_iter().enumerate() {
            for row in data[channel * 16..][..16].chunks(4) {
                assert_eq!([row[0], row[3]], [gray, gray]);
                assert!(row[1..3].iter().all(|&v| (v - value).abs() < 1e-6));
            }
        }
    }

    #[test]
    fn nms_suppresses_overlap() {
        let kept = nms(
            vec![
                det("AH", 0.6, [1.0, 0.0, 11.0, 10.0]),
                det("AH", 0.9, [0.0, 0.0, 10.0, 10.0]),
                det("KD", 0.5, [0.0, 0.0, 10.0, 10.0]),
                det("AH", 0.4, [50.0, 0.0, 60.0, 10.0]),
            ],
            0.45,
        );
        let got: Vec<_> = kept.iter().map(|d| (d.label.as_str(), d.conf)).collect();
        assert_eq!(got, [("AH", 0.9), ("KD", 0.5), ("AH", 0.4)]);
    }

    #[test]
    fn decode_filters_below_floor() {
        // [4 + 2 classes, 3 anchors], row major
        #[rustfmt::skip]
        let out = [
            100.0, 300.0, 500.0, // cx
            290.0, 290.0, 290.0, // cy
             20.0,  20.0,  20.0, // w
             40.0,  40.0,  40.0, // h
              0.8,   0.1,   0.2, // class 0
              0.3,   0.2,   0.7, // class 1
        ];
        let lb = Letterbox::new(1280, 800, 1280);
        let got = decode(&out, &["AH", "KD"], &lb, 0.25);
        assert_eq!(
            got,
            [
                det("AH", 0.8, [90.0, 30.0, 110.0, 70.0]),
                det("KD", 0.7, [490.0, 30.0, 510.0, 70.0]),
            ]
        );
    }

    #[test]
    fn only_the_detect_heads_output_shape_is_accepted() {
        assert_eq!(check_output_shape(&[1, 56, 33600], 52), Ok(()));
        for shape in [
            &[1, 33600, 56][..], // transposed
            &[1, 88, 33600],     // segmentation: 32 mask coefficients more
            &[1, 57, 33600],     // oriented boxes: an angle more
            &[2, 56, 33600],
            &[56, 33600],
            &[1, 56, 33600, 1],
            &[1, 56, 0],
        ] {
            assert!(check_output_shape(shape, 52).is_err(), "{shape:?}");
        }
    }

    #[test]
    fn decode_rejects_a_length_that_is_not_whole_rows() {
        let lb = Letterbox::new(1280, 800, 1280);
        assert!(decode(&[0.9; 13], &["AH", "KD"], &lb, 0.25).is_empty());
    }

    #[test]
    fn class_list_is_the_models_metadata_form() {
        let names = names_metadata();
        assert!(names.starts_with("{0: '10C', 1: '10D', "));
        assert!(names.ends_with(", 50: 'QH', 51: 'QS'}"));
    }
}
