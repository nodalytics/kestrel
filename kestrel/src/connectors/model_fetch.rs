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
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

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
///
/// The URL usually comes from a connector file, which is not trusted: it must be `https`,
/// redirects are not followed, and unless `allow_private` (for development and tests; never set
/// from a connector) it may not lead to a loopback, private or link-local address.
pub fn ensure_model(
    url: &str,
    sha256_hex: &str,
    cache_dir: &Path,
    allow_private: bool,
) -> Result<PathBuf, String> {
    ensure_model_with(url, sha256_hex, cache_dir, allow_private, |u| {
        download(u, allow_private)
    })
}

/// Refuses a path from a connector that is not a plain file or folder on this machine. Opening a
/// UNC path (`\\host\share\...`) talks SMB to a host the connector never disclosed, handing it the
/// user's Windows credentials hash, so UNC, device (`\\.\`, `\\?\`, `\??\`) and URL-like paths are
/// refused. Ordinary relative and absolute paths are fine. Judged on the text, so that a connector
/// is refused alike on every system. `field` names the path in the error.
pub fn check_local_path(field: &str, path: &str) -> Result<(), String> {
    // Windows takes either slash, in any mixture
    let p = path.replace('\\', "/");
    if p.is_empty() || p.starts_with("//") || p.starts_with("/??/") || p.contains("://") {
        // a refused path is not echoed: a URL may hold a token
        return Err(format!(
            "{field} must be a file or folder on this machine (no UNC, device or URL paths)"
        ));
    }
    Ok(())
}

/// [`check_local_path`] on every field of a desktop or vnc `transport` that names a file or folder.
/// A new such field belongs here.
pub fn check_transport_paths(transport: &serde_json::Value) -> Result<(), String> {
    for (section, keys) in [
        (
            "cards",
            &["model", "ranks_dir", "suits_dir", "hero_suits_dir"][..],
        ),
        (
            "numbers",
            &[
                "model",
                "digits_dir",
                "italic_digits_dir",
                "upright_white_digits_dir",
            ][..],
        ),
        ("ui", &["dir"][..]),
    ] {
        for key in keys {
            // a `cards.model` of {url, sha256} is not a string, and is checked as a URL
            if let Some(path) = transport[section][*key].as_str() {
                check_local_path(&format!("{section}.{key}"), path)?;
            }
        }
    }
    for (name, template) in transport["templates"].as_object().into_iter().flatten() {
        if let Some(path) = template["file"].as_str() {
            check_local_path(&format!("templates.{name}.file"), path)?;
        }
    }
    Ok(())
}

/// `host[:port]` of a URL, leaving out its credentials, path and query.
pub fn url_host(url: &str) -> Option<String> {
    let uri: Uri = url.parse().ok()?;
    let host = uri.host()?;
    Some(match uri.port_u16() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// Refuses a URL that may not be fetched, going by the URL alone (names are checked when they are
/// resolved, by [`PublicOnly`]). Gives the form of it that is safe to show: no credentials or query.
fn check_url(url: &str, allow_private: bool) -> Result<String, String> {
    // a refused URL is not echoed: it may hold a token
    let uri: Uri = url.parse().map_err(|_| "the model url is not a URL")?;
    if uri.scheme_str() != Some("https") {
        return Err("the model url must start with https://".into());
    }
    let (Some(host), Some(shown_host)) = (uri.host(), url_host(url)) else {
        return Err("the model url has no host".into());
    };
    let shown = format!("https://{shown_host}{}", uri.path());
    let name = host
        .trim_start_matches('[')
        .trim_end_matches([']', '.'])
        .to_ascii_lowercase();
    let local = name == "localhost"
        || name.ends_with(".localhost")
        || name.parse().is_ok_and(|ip| !is_public(ip));
    if local && !allow_private {
        return Err(format!(
            "model url {shown} is a loopback or private address"
        ));
    }
    Ok(shown)
}

/// Whether `ip` is an address on the public internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_multicast()
                || x == 0
                || x >= 240 // reserved, and the broadcast address
                || (x == 100 && (y & 0xc0) == 64) // carrier-grade NAT, 100.64/10
                || (x == 192 && y == 0 && z == 0))
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_public(v4.into());
            }
            let s = a.segments();
            let v4 = |hi: u16, lo: u16| {
                let bits = (u32::from(hi) << 16) | u32::from(lo);
                is_public(Ipv4Addr::from(bits).into())
            };
            // NAT64 and 6to4 lead to the IPv4 address they carry
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                v4(s[6], s[7])
            } else if s[0] == 0x2002 {
                v4(s[1], s[2])
            } else {
                // global unicast, 2000::/3: not ::, ::1, fc00::/7, fe80::/10 or multicast
                (s[0] & 0xe000) == 0x2000
            }
        }
    }
}

/// Resolves as ureq does, and refuses a name that leads anywhere but the public internet. The
/// connection is made to the addresses returned here, so a second DNS answer cannot change them.
#[derive(Debug, Default)]
struct PublicOnly(DefaultResolver);

impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = self.0.resolve(uri, config, timeout)?;
        if addresses.iter().any(|a| !is_public(a.ip())) {
            return Err(ureq::Error::Io(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "the host resolves to a loopback or private address",
            )));
        }
        Ok(addresses)
    }
}

fn download(url: &str, allow_private: bool) -> Result<Vec<u8>, String> {
    // ureq is built with no TLS provider of its own (see Cargo.toml); an Err here only says one
    // is already installed
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let config = ureq::Agent::config_builder()
        .https_only(true)
        // a redirect would lead to a host that `kestreld check` never named
        .max_redirects(0)
        // a proxy would resolve the host itself, past the address check
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .build();
    let agent = if allow_private {
        config.new_agent()
    } else {
        ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnly::default())
    };
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("http status {status} (redirects are not followed)"));
    }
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
    allow_private: bool,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<PathBuf, String> {
    // the hash names the cached file, so it must be nothing but a hash
    if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "model sha256 must be 64 hex digits: {sha256_hex:?}"
        ));
    }
    let shown_url = check_url(url, allow_private)?;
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
    let bytes = fetch(url).map_err(|e| format!("model download {shown_url}: {e}"))?;
    if !verify_sha256(&bytes, sha256_hex) {
        return Err(format!("model download {shown_url} fails its sha256"));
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

    const URL: &str = "https://models.example/cards.onnx";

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
        let got = ensure_model_with(URL, BLOB_SHA, dir.path(), false, no_fetch);
        assert_eq!(got, Ok(cached));
    }

    #[test]
    fn ensure_model_rejects_corrupt_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join(format!("{BLOB_SHA}.onnx"));
        std::fs::write(&cached, b"tampered").unwrap();
        let err = ensure_model_with(URL, BLOB_SHA, dir.path(), false, no_fetch).unwrap_err();
        assert!(err.contains("sha256"), "{err}");
        assert!(!cached.exists(), "the bad bytes must not be kept");
    }

    #[test]
    fn a_verified_download_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("new");
        let got = ensure_model_with(URL, BLOB_SHA, &cache, false, |_| Ok(BLOB.to_vec())).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), BLOB);
        assert_eq!(files(&cache), 1);
        assert_eq!(
            ensure_model_with(URL, BLOB_SHA, &cache, false, no_fetch),
            Ok(got)
        );
    }

    #[test]
    fn a_bad_or_failed_download_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let bad = ensure_model_with(URL, BLOB_SHA, dir.path(), false, |_| Ok(b"evil".to_vec()));
        assert!(bad.unwrap_err().contains("sha256"));
        let down = ensure_model_with(URL, BLOB_SHA, dir.path(), false, |_| Err("offline".into()));
        assert!(down.unwrap_err().contains("offline"));
        assert_eq!(files(dir.path()), 0);
    }

    #[test]
    fn a_hash_that_is_not_a_sha256_is_refused_before_anything_else() {
        let dir = tempfile::tempdir().unwrap();
        for sha in ["", "../../etc/passwd", &"g".repeat(64), &BLOB_SHA[1..]] {
            assert!(
                ensure_model_with(URL, sha, dir.path(), false, no_fetch).is_err(),
                "{sha}"
            );
        }
    }

    #[test]
    fn a_url_that_is_not_https_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        // even with the model already cached, and even where private addresses are allowed
        std::fs::write(dir.path().join(format!("{BLOB_SHA}.onnx")), BLOB).unwrap();
        for url in [
            "http://models.example/m",
            "file:///etc/passwd",
            "ftp://models.example/m",
            "models.example",
            "/m",
            "",
        ] {
            for allow in [false, true] {
                let got = ensure_model_with(url, BLOB_SHA, dir.path(), allow, no_fetch);
                assert!(got.is_err(), "{url}");
            }
        }
    }

    #[test]
    fn a_loopback_or_private_url_is_rejected_unless_allowed() {
        for host in [
            "127.0.0.1",
            "127.8.9.1:8443",
            "[::1]",
            "localhost",
            "a.LOCALHOST.",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "[fc00::1]",
            "[fd12::1]",
            "[fe80::1]",
            "[::ffff:127.0.0.1]",
            "user:pw@10.0.0.1",
        ] {
            let url = format!("https://{host}/m");
            let dir = tempfile::tempdir().unwrap();
            let got = ensure_model_with(&url, BLOB_SHA, dir.path(), false, no_fetch);
            assert!(got.unwrap_err().contains("private"), "{url}");
            let got = ensure_model_with(&url, BLOB_SHA, dir.path(), true, |_| Ok(BLOB.to_vec()));
            assert!(got.is_ok(), "{url}");
        }
    }

    #[test]
    fn only_public_addresses_are_public() {
        let public = |a: &str| is_public(a.parse().unwrap());
        for a in [
            "1.1.1.1",
            "172.32.0.1",
            "2606:4700::1111",
            "64:ff9b::101:101",
        ] {
            assert!(public(a), "{a}");
        }
        for a in [
            "100.100.100.200",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "ff02::1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
        ] {
            assert!(!public(a), "{a}");
        }
    }

    /// The address check is on what the connection itself resolves, so a host name that leads to a
    /// private address is caught there.
    #[test]
    fn the_download_does_not_connect_to_a_private_address() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let url = format!("https://{}/m", server.local_addr().unwrap());
        let err = download(&url, false).unwrap_err();
        assert!(err.contains("private"), "{err}");
        assert!(server.accept().is_err(), "a connection was made");

        // allowed: it connects (and then fails, as nothing here speaks TLS)
        server.set_nonblocking(false).unwrap();
        let accepted = std::thread::spawn(move || server.accept().map(drop));
        assert!(download(&url, true).is_err());
        assert!(accepted.join().unwrap().is_ok());
    }

    #[test]
    fn errors_and_disclosures_carry_no_credentials_or_query() {
        let url = "https://user:s3cret@models.example:8443/m.onnx?token=s3cret";
        assert_eq!(url_host(url).as_deref(), Some("models.example:8443"));
        assert_eq!(url_host(URL).as_deref(), Some("models.example"));
        let dir = tempfile::tempdir().unwrap();
        for reply in [Err("offline".to_string()), Ok(b"evil".to_vec())] {
            let err = ensure_model_with(url, BLOB_SHA, dir.path(), false, |_| reply).unwrap_err();
            assert!(err.contains("https://models.example:8443/m.onnx"), "{err}");
            assert!(!err.contains("s3cret") && !err.contains("user"), "{err}");
        }
    }
}
