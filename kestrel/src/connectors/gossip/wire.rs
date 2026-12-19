//! The wire: Bitcoin's message framing on QUIC streams. Every message is a 24-byte header (magic `KSTR`, a command of
//! up to 12 ASCII bytes padded with zeros, the payload's length, little-endian, and the first 4 bytes of its double
//! SHA-256) and a payload, postcard-encoded.

use super::body::Body;
use serde::{Deserialize, Serialize};

pub const MAGIC: [u8; 4] = *b"KSTR";
pub const PROTO: u32 = 1;
pub const ALPN: &[u8] = b"kestrel-gossip/1";
/// a control or event message; a model is sent raw after its header, not in a frame
pub const MAX_FRAME: usize = 16 << 20;

/// a Kestrel's id: the first 16 bytes of SHA-256 of its Ed25519 public key
pub type Node = [u8; 16];

/// the first message each way on a connection's control stream
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Version {
    pub proto: u32,
    pub node: Node,
    pub public: [u8; 32],
    /// host:port where it listens; empty: it is never called
    pub advertise: String,
    /// HMAC-SHA256 under the fleet key of hello(), bound to this TLS session
    pub mac: [u8; 32],
    /// Ed25519 over the same
    pub sig: Vec<u8>,
}

/// what a Kestrel holds: per origin, the highest seq seen
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Digest(pub Vec<(Node, u64)>);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Record {
    pub origin: Node,
    pub seq: u64,
    pub at: i64,
    pub key: String,
    pub body: Body,
    pub public: [u8; 32],
    pub sig: Vec<u8>,
}

/// records, and whether they were pushed as they happened (each must follow on from what the receiver holds) or
/// sent in answer to a digest
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Records {
    pub pushed: bool,
    pub list: Vec<Record>,
}

/// a live event: not stored, flooded to every Kestrel once (by id), signed by its origin
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Live {
    pub id: [u8; 16],
    pub origin: Node,
    pub topic: String,
    /// JSON text
    pub data: String,
    pub at: i64,
    /// relays left; not signed (each relay lowers it)
    pub hops: u8,
    pub public: [u8; 32],
    pub sig: Vec<u8>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GetModel {
    pub name: String,
}

/// followed on the stream by `size` bytes, the package (tar.gz); an error: size 0
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModelHeader {
    pub size: u64,
    pub error: String,
}

impl Record {
    /// the bytes its signature covers: every field but the signature, canonical (re-encoded from the values)
    pub fn signed_bytes(&self) -> Vec<u8> {
        postcard::to_stdvec(&(
            "kestrel-gossip-record",
            &self.origin,
            self.seq,
            self.at,
            &self.key,
            &self.body,
            &self.public,
        ))
        .unwrap_or_default()
    }
}

impl Live {
    pub fn signed_bytes(&self) -> Vec<u8> {
        postcard::to_stdvec(&(
            "kestrel-gossip-live",
            &self.id,
            &self.origin,
            &self.topic,
            &self.data,
            self.at,
            &self.public,
        ))
        .unwrap_or_default()
    }
}

/// what a hello's MAC and signature cover: who is speaking (c: dialled, s: answered), the TLS session's exporter
/// secret (so a hello cannot be relayed into another connection), and the Version's fields
pub fn hello(
    role: u8,
    exporter: &[u8; 32],
    node: &Node,
    public: &[u8; 32],
    advertise: &str,
) -> Vec<u8> {
    postcard::to_stdvec(&(
        "kestrel-gossip-hello",
        PROTO,
        role,
        exporter,
        node,
        public,
        advertise,
    ))
    .unwrap_or_default()
}

fn checksum(payload: &[u8]) -> [u8; 4] {
    let h = ring::digest::digest(&ring::digest::SHA256, payload);
    let h = ring::digest::digest(&ring::digest::SHA256, h.as_ref());
    [h.as_ref()[0], h.as_ref()[1], h.as_ref()[2], h.as_ref()[3]]
}

/// one message: the 24-byte header and the payload
pub fn frame(cmd: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + payload.len());
    out.extend_from_slice(&MAGIC);
    let mut c = [0u8; 12];
    c[..cmd.len().min(12)].copy_from_slice(&cmd.as_bytes()[..cmd.len().min(12)]);
    out.extend_from_slice(&c);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(payload));
    out.extend_from_slice(payload);
    out
}

pub fn encode<T: Serialize>(cmd: &str, msg: &T) -> Vec<u8> {
    frame(cmd, &postcard::to_stdvec(msg).unwrap_or_default())
}

/// a header's command and payload length, or why it is refused
pub fn header(h: &[u8; 24]) -> Result<(String, usize, [u8; 4]), String> {
    if h[..4] != MAGIC {
        return Err("not a Kestrel gossip message".into());
    }
    let c = &h[4..16];
    let end = c.iter().position(|b| *b == 0).unwrap_or(12);
    if c[end..].iter().any(|b| *b != 0) || !c[..end].iter().all(u8::is_ascii_lowercase) {
        return Err("a bad command".into());
    }
    let len = u32::from_le_bytes([h[16], h[17], h[18], h[19]]) as usize;
    if len > MAX_FRAME {
        return Err(format!("a message of {len} bytes"));
    }
    Ok((
        String::from_utf8_lossy(&c[..end]).into_owned(),
        len,
        [h[20], h[21], h[22], h[23]],
    ))
}

/// reads one message; Ok(None) at the end of the stream
pub async fn read(r: &mut quinn::RecvStream) -> Result<Option<(String, Vec<u8>)>, String> {
    let mut h = [0u8; 24];
    match r.read_exact(&mut h).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let (cmd, len, sum) = header(&h)?;
    let mut p = vec![0u8; len];
    r.read_exact(&mut p).await.map_err(|e| e.to_string())?;
    if checksum(&p) != sum {
        return Err(format!("{cmd}: a bad checksum"));
    }
    Ok(Some((cmd, p)))
}

pub fn decode<'a, T: Deserialize<'a>>(cmd: &str, p: &'a [u8]) -> Result<T, String> {
    postcard::from_bytes(p).map_err(|e| format!("{cmd}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_refuse_damage() {
        let f = encode("digest", &Digest(vec![([7u8; 16], 42)]));
        let h: [u8; 24] = f[..24].try_into().unwrap();
        let (cmd, len, sum) = header(&h).unwrap();
        assert_eq!((cmd.as_str(), len), ("digest", f.len() - 24));
        assert_eq!(sum, checksum(&f[24..]));
        let d: Digest = decode("digest", &f[24..]).unwrap();
        assert_eq!(d.0, vec![([7u8; 16], 42)]);
        let mut bad = h;
        bad[0] = b'X';
        assert!(header(&bad).is_err(), "the magic");
        let mut bad = h;
        bad[4] = b'D';
        assert!(header(&bad).is_err(), "an upper-case command");
        let mut bad = h;
        bad[16..20].copy_from_slice(&((MAX_FRAME as u32) + 1).to_le_bytes());
        assert!(header(&bad).is_err(), "too long");
        assert_ne!(checksum(b"a"), checksum(b"b"));
    }
}
