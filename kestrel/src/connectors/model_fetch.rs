//! Locates and fetches the model files the neural card reader loads.
//!
//! A model is named by URL and SHA-256. The hash is what is trusted: a file is returned only if
//! its bytes match it, whether it came from the cache or the network.
//!
//! TODO(production model): no URL or SHA-256 is built in. They are filled in when our own card
//! model is trained; a third-party AGPL model must never become a shipped default.
//!
//! Export recipe for a model this reader accepts (an Ultralytics YOLOv8 detector whose classes are
//! [`CARD_NAMES`](super::card_detect::CARD_NAMES), with a 1280 square input):
//! `yolo export model=best.pt format=onnx imgsz=1280`, then `sha256sum best.onnx`.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The largest model file that is downloaded.
const MAX_MODEL_BYTES: u64 = 512 << 20;

/// Whether the SHA-256 of `bytes` is `expected_hex` (either letter case).
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    hex.eq_ignore_ascii_case(expected_hex)
}

/// The path of the model with hash `sha256_hex`, downloaded from `url` into `cache_dir` unless it
/// is already there. Any mismatch is an error: a corrupt cached file is removed (the next call
/// downloads afresh) and a bad download is never written.
pub fn ensure_model(url: &str, sha256_hex: &str, cache_dir: &Path) -> Result<PathBuf, String> {
    ensure_model_with(url, sha256_hex, cache_dir, download)
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    // ureq is built with no TLS provider of its own (see Cargo.toml); an Err here only says one
    // is already installed
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .build()
        .new_agent();
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_MODEL_BYTES)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

/// [`ensure_model`] with the download passed in, so that tests need no network.
fn ensure_model_with(
    url: &str,
    sha256_hex: &str,
    cache_dir: &Path,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<PathBuf, String> {
    // the hash names the cached file, so it must be nothing but a hash
    if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "model sha256 must be 64 hex digits: {sha256_hex:?}"
        ));
    }
    let path = cache_dir.join(format!("{}.onnx", sha256_hex.to_ascii_lowercase()));
    let shown = path.display();
    match std::fs::read(&path) {
        Ok(bytes) if verify_sha256(&bytes, sha256_hex) => return Ok(path),
        Ok(_) => {
            std::fs::remove_file(&path)
                .map_err(|e| format!("cached model {shown} fails its sha256, not removed: {e}"))?;
            return Err(format!("cached model {shown} fails its sha256; removed it"));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cached model {shown}: {e}")),
    }
    let bytes = fetch(url).map_err(|e| format!("model download {url}: {e}"))?;
    if !verify_sha256(&bytes, sha256_hex) {
        return Err(format!("model download {url} fails its sha256"));
    }
    // written beside the target and renamed, so a half-written model is never found
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(cache_dir)?;
        let mut file = tempfile::NamedTempFile::new_in(cache_dir)?;
        file.write_all(&bytes)?;
        file.persist(&path)?;
        Ok(())
    };
    save().map_err(|e| format!("cannot save model {shown}: {e}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOB: &[u8] = b"abc";
    /// SHA-256 of `abc` (FIPS 180-2 test vector).
    const BLOB_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn no_fetch(_: &str) -> Result<Vec<u8>, String> {
        panic!("a download was attempted")
    }

    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn verify_sha256_accepts_correct() {
        assert!(verify_sha256(BLOB, BLOB_SHA));
        assert!(verify_sha256(BLOB, &BLOB_SHA.to_uppercase()));
    }

    #[test]
    fn verify_sha256_rejects_wrong() {
        assert!(!verify_sha256(b"abd", BLOB_SHA));
        assert!(!verify_sha256(BLOB, &BLOB_SHA[..62]));
        assert!(!verify_sha256(BLOB, ""));
    }

    #[test]
    fn ensure_model_returns_cached_when_hash_matches() {
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join(format!("{BLOB_SHA}.onnx"));
        std::fs::write(&cached, BLOB).unwrap();
        let got = ensure_model_with("unused", BLOB_SHA, dir.path(), no_fetch);
        assert_eq!(got, Ok(cached));
    }

    #[test]
    fn ensure_model_rejects_corrupt_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join(format!("{BLOB_SHA}.onnx"));
        std::fs::write(&cached, b"tampered").unwrap();
        let err = ensure_model_with("unused", BLOB_SHA, dir.path(), no_fetch).unwrap_err();
        assert!(err.contains("sha256"), "{err}");
        assert!(!cached.exists(), "the bad bytes must not be kept");
    }

    #[test]
    fn a_verified_download_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("new");
        let got = ensure_model_with("u", BLOB_SHA, &cache, |_| Ok(BLOB.to_vec())).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), BLOB);
        assert_eq!(files(&cache), 1);
        assert_eq!(ensure_model_with("u", BLOB_SHA, &cache, no_fetch), Ok(got));
    }

    #[test]
    fn a_bad_or_failed_download_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let bad = ensure_model_with("u", BLOB_SHA, dir.path(), |_| Ok(b"evil".to_vec()));
        assert!(bad.unwrap_err().contains("sha256"));
        let down = ensure_model_with("u", BLOB_SHA, dir.path(), |_| Err("offline".into()));
        assert!(down.unwrap_err().contains("offline"));
        assert_eq!(files(dir.path()), 0);
    }

    #[test]
    fn a_hash_that_is_not_a_sha256_is_refused_before_anything_else() {
        let dir = tempfile::tempdir().unwrap();
        for sha in ["", "../../etc/passwd", &"g".repeat(64), &BLOB_SHA[1..]] {
            assert!(
                ensure_model_with("u", sha, dir.path(), no_fetch).is_err(),
                "{sha}"
            );
        }
    }
}
