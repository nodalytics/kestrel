//! Installed models (`models.cpp`): packages from research/scripts/model_pipeline.py (a <name>/ folder with model.json,
//! the weights, net.bin/net.json and test vectors), checked file by file against the sha256 in model.json.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// SHA-256 (FIPS 180-4)
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    len: usize,
    bits: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Sha256 {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            len: 0,
            bits: 0,
        }
    }

    fn block(h: &mut [u32; 8], p: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([p[4 * i], p[4 * i + 1], p[4 * i + 2], p[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut k] = *h;
        for i in 0..64 {
            let t1 = k
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let t2 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
                .wrapping_add((a & b) ^ (a & c) ^ (b & c));
            k = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, k]) {
            *x = x.wrapping_add(y);
        }
    }

    fn update(&mut self, p: &[u8]) {
        self.bits = self.bits.wrapping_add(p.len() as u64 * 8);
        for &x in p {
            self.buf[self.len] = x;
            self.len += 1;
            if self.len == 64 {
                Self::block(&mut self.h, &self.buf);
                self.len = 0;
            }
        }
    }

    fn hex(mut self) -> String {
        let total = self.bits;
        self.update(&[0x80]);
        while self.len != 56 {
            self.update(&[0]);
        }
        self.update(&total.to_be_bytes());
        self.h.iter().map(|x| format!("{x:08x}")).collect()
    }
}

/// a file's SHA-256 as 64 lower-case hex digits
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|_| format!("cannot read {}", path.display()))?;
    let mut s = Sha256::new();
    let mut b = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut b)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        s.update(&b[..n]);
    }
    Ok(s.hex())
}

/// $XDG_DATA_HOME/kestrel/models, else ~/.local/share/kestrel/models
pub fn default_models_dir() -> String {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|x| !x.is_empty()) {
        return format!("{}/kestrel/models", x.to_string_lossy()); // empty: unset
    }
    let h = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    format!(
        "{}/.local/share/kestrel/models",
        h.map_or(".".into(), |h| h.to_string_lossy().into_owned())
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    pub version: String,
    pub game: String,
    pub about: String,
    pub dir: String,
    pub players: i32,
    pub verified: bool,
    /// why it does not verify
    pub problem: String,
}

pub fn verify_model(dir: &Path) -> ModelInfo {
    let mut m = ModelInfo {
        dir: dir.display().to_string(),
        ..Default::default()
    };
    let mj = dir.join("model.json");
    if !mj.exists() {
        m.name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        m.problem = "no model.json".into();
        return m;
    }
    let Some(j) = std::fs::read(&mj)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        m.problem = "model.json is not JSON".into();
        return m;
    };
    let text = |k: &str| j.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    m.name = text("name");
    m.version = text("version");
    m.game = text("game");
    m.about = text("about");
    m.players = j.get("players").and_then(Value::as_i64).unwrap_or(0) as i32;
    let Some(files) = j
        .get("files")
        .and_then(Value::as_object)
        .filter(|f| !f.is_empty())
    else {
        m.problem = "model.json lists no files".into();
        return m;
    };
    for (file, want) in files {
        if file.contains("..") || file.contains('/') {
            m.problem = format!("bad file name in model.json: {file}");
            return m;
        }
        let p = dir.join(file);
        if !p.exists() {
            m.problem = format!("missing {file}");
            return m;
        }
        if sha256_file(&p).ok().as_deref() != want.as_str() {
            m.problem = format!("{file} does not match its sha256");
            return m;
        }
    }
    m.verified = true;
    m
}

/// every model folder under dir, verified, by name
pub fn list_models(dir: &Path) -> Vec<ModelInfo> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && p.join("model.json").exists() {
                out.push(verify_model(&p));
            }
        }
    }
    let mut order: Vec<usize> = (0..out.len()).collect();
    super::random::std_sort(&mut order, |&a, &b| out[a].name < out[b].name);
    order.into_iter().map(|k| out[k].clone()).collect()
}

#[cfg(not(windows))]
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn quote(s: &str) -> String {
    format!("\"{s}\"")
}

fn run(cmd: &str) -> bool {
    #[cfg(windows)]
    let st = std::process::Command::new("cmd")
        .arg("/C")
        .arg(cmd)
        .status();
    #[cfg(not(windows))]
    let st = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(cmd)
        .status();
    st.map(|s| s.success()).unwrap_or(false)
}

/// std::filesystem::weakly_canonical: the longest existing prefix made canonical, the rest appended and normalised
fn weakly_canonical(p: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let comps: Vec<Component> = abs.components().collect();
    let mut k = comps.len();
    let mut base = None;
    while k > 0 {
        let pre: PathBuf = comps[..k].iter().collect();
        if let Ok(c) = pre.canonicalize() {
            base = Some(c);
            break;
        }
        k -= 1;
    }
    let mut out = base.unwrap_or_default();
    for c in &comps[k..] {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &t)?;
        } else {
            std::fs::copy(e.path(), t)?;
        }
    }
    Ok(())
}

/// checks PACKAGE.tar.gz against PACKAGE.tar.gz.sha256, unpacks it, verifies every file, then puts it in dir/<name>
/// (replacing an older version of the same name); Err with the reason when anything does not match
pub fn install_model(package: &Path, dir: &Path) -> Result<ModelInfo, String> {
    let pkg = package.display().to_string();
    if !package.exists() {
        return Err(format!("no {pkg}"));
    }
    let side = format!("{pkg}.sha256");
    if !Path::new(&side).exists() {
        return Err(format!(
            "no {side}: a package is installed only with its checksum"
        ));
    }
    let want = std::fs::read_to_string(&side).unwrap_or_default();
    if sha256_file(package)? != want.split_whitespace().next().unwrap_or("") {
        return Err(format!("{pkg} does not match its .sha256"));
    }
    let tmp = std::env::temp_dir().join(format!("kestrel-model-{}", super::headsup::os_random()));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let fail = |msg: String| {
        let _ = std::fs::remove_dir_all(&tmp);
        Err(msg)
    };
    if !run(&format!(
        "tar -xzf {} -C {}",
        quote(&pkg),
        quote(&tmp.display().to_string())
    )) {
        return fail(format!("could not unpack {pkg}"));
    }
    let mut inner = None;
    if let Ok(rd) = std::fs::read_dir(&tmp) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                inner = Some(e.path());
            }
        }
    }
    let Some(inner) = inner else {
        return fail(format!("{pkg} holds no model folder"));
    };
    let mut m = verify_model(&inner);
    if !m.verified {
        return fail(format!("{pkg}: {}", m.problem));
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if m.name.is_empty()
        || !m.name.as_bytes()[0].is_ascii_alphanumeric()
        || m.name.len() > 64
        || !m.name.chars().all(ok)
    {
        return fail(format!("bad model name in {pkg}"));
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        return fail(format!("{}: {e}", dir.display()));
    }
    let dest = dir.join(&m.name);
    if weakly_canonical(&dest).parent() != Some(weakly_canonical(dir).as_path()) {
        return fail(format!("model name leaves the models folder: {}", m.name));
    }
    let _ = std::fs::remove_dir_all(&dest);
    if std::fs::rename(&inner, &dest).is_err() {
        if let Err(e) = copy_dir(&inner, &dest) {
            return fail(format!("{}: {e}", dest.display()));
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    m.dir = dest.display().to_string();
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_values() {
        let h = |b: &[u8]| {
            let mut s = Sha256::new();
            s.update(b);
            s.hex()
        };
        assert_eq!(
            h(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            h(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
