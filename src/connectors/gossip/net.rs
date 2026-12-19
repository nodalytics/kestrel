//! QUIC between Kestrels: one connection per peer, carrying a control stream (the handshake, digests and records,
//! in order), an events stream each way (live events, so a long sync never holds them up) and a stream per model
//! download. TLS 1.3 encrypts everything; the certificates are throwaway, since a peer proves itself in the
//! handshake: its fleet key's MAC and its node key's signature, both over this TLS session's exporter secret.

use super::wire::{self, GetModel, Live, ModelHeader, Node, Records, Version};
use super::{hex, lock, now_ms, random, Gossip, BATCH, MAX_MODEL, PER_DIGEST};
use ring::hmac;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::time::timeout;

const HANDSHAKE: Duration = Duration::from_secs(10);
/// a message in a records batch, at most
const BATCH_BYTES: usize = 4 << 20;

struct Peer {
    conn: quinn::Connection,
    ctl: UnboundedSender<Vec<u8>>,
    events: UnboundedSender<Vec<u8>>,
    advertise: String,
    since_ms: i64,
}

#[derive(Default, Clone)]
struct Dial {
    last_ms: i64,
    error: String,
}

pub(super) struct Net {
    rt: Option<tokio::runtime::Runtime>,
    endpoint: quinn::Endpoint,
    peers: Mutex<HashMap<Node, Peer>>,
    dials: Mutex<BTreeMap<String, Dial>>,
    quit: AtomicBool,
}

impl Drop for Net {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

/// any certificate: who a peer is comes from the handshake, not from a certificate authority. The handshake's own
/// signature is still checked, so the TLS session is the one its key holder made
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(10)));
    t.max_idle_timeout(Duration::from_secs(60).try_into().ok());
    t.max_concurrent_bidi_streams(32u32.into());
    t.max_concurrent_uni_streams(8u32.into());
    Arc::new(t)
}

impl Net {
    /// the runtime and the endpoint: listening on `listen` (host:port), or dialling out only when it is empty
    pub(super) fn new(listen: &str) -> Result<Net, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("gossip")
            .enable_all()
            .build()
            .map_err(|e| format!("gossip: {e}"))?;
        // ring, as the rest of Kestrel's TLS: aws-lc-rs (post-quantum key exchange) needs cmake and nasm on Windows
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls13 = [&rustls::version::TLS13];
        let mut client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&tls13)
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider.clone())))
            .with_no_client_auth();
        client.alpn_protocols = vec![wire::ALPN.to_vec()];
        let client =
            quinn::crypto::rustls::QuicClientConfig::try_from(client).map_err(|e| e.to_string())?;
        let mut client = quinn::ClientConfig::new(Arc::new(client));
        client.transport_config(transport());
        let _in_rt = rt.enter();
        let mut endpoint = if listen.is_empty() {
            quinn::Endpoint::client("0.0.0.0:0".parse().expect("an address"))
                .map_err(|e| format!("gossip: {e}"))?
        } else {
            let addr = std::net::ToSocketAddrs::to_socket_addrs(listen)
                .ok()
                .and_then(|mut a| a.next())
                .ok_or_else(|| format!("gossip: listen {listen}: host:port"))?;
            let cert = rcgen::generate_simple_self_signed(vec!["kestrel-gossip".into()])
                .map_err(|e| format!("gossip: {e}"))?;
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
            let mut server = rustls::ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(&tls13)
                .map_err(|e| e.to_string())?
                .with_no_client_auth()
                .with_single_cert(vec![cert.cert.der().clone()], key.into())
                .map_err(|e| e.to_string())?;
            server.alpn_protocols = vec![wire::ALPN.to_vec()];
            let server = quinn::crypto::rustls::QuicServerConfig::try_from(server)
                .map_err(|e| e.to_string())?;
            let mut server = quinn::ServerConfig::with_crypto(Arc::new(server));
            server.transport_config(transport());
            quinn::Endpoint::server(server, addr)
                .map_err(|e| format!("gossip: listen {listen}: {e}"))?
        };
        endpoint.set_default_client_config(client);
        drop(_in_rt);
        Ok(Net {
            rt: Some(rt),
            endpoint,
            peers: Mutex::new(HashMap::new()),
            dials: Mutex::new(BTreeMap::new()),
            quit: AtomicBool::new(false),
        })
    }

    pub(super) fn local_addr(&self) -> Option<SocketAddr> {
        self.endpoint.local_addr().ok()
    }

    fn handle(&self) -> tokio::runtime::Handle {
        self.rt
            .as_ref()
            .expect("the gossip runtime")
            .handle()
            .clone()
    }

    pub(super) fn snapshot(&self) -> (Vec<Value>, Vec<Value>) {
        let peers = lock(&self.peers)
            .iter()
            .map(|(n, p)| {
                json!({"node": hex(n), "addr": p.conn.remote_address().to_string(), "advertise": p.advertise,
                       "since_ms": p.since_ms, "rtt_ms": p.conn.rtt().as_secs_f64() * 1000.0})
            })
            .collect();
        let dials = lock(&self.dials)
            .iter()
            .map(|(a, d)| json!({"addr": a, "last_ms": d.last_ms, "error": d.error}))
            .collect();
        (peers, dials)
    }
}

impl Gossip {
    /// starts listening and dialling: the seeds at once, then every interval
    pub fn start(self: &Arc<Self>) {
        let h = self.net.handle();
        let g = self.clone();
        h.spawn(async move {
            while let Some(inc) = g.net.endpoint.accept().await {
                let g = g.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(conn)) = timeout(HANDSHAKE, inc).await {
                        let _ = g.answer(conn).await;
                    }
                });
            }
        });
        let g = self.clone();
        h.spawn(async move { g.maintain().await });
    }

    /// stops: every connection closed, nothing dialled
    pub fn stop(&self) {
        self.net.quit.store(true, Ordering::Relaxed);
        self.net.endpoint.close(0u32.into(), b"bye");
    }

    pub fn peer_count(&self) -> usize {
        lock(&self.net.peers).len()
    }

    async fn maintain(self: Arc<Self>) {
        let mut first = true;
        while !self.net.quit.load(Ordering::Relaxed) {
            if !first {
                let jitter = u64::from_le_bytes(random::<8>());
                let ms = self.interval.as_millis() as u64;
                tokio::time::sleep(Duration::from_millis(ms / 2 + jitter % ms.max(1))).await;
            }
            first = false;
            // anti-entropy: whatever a push missed
            if let Ok(d) = self.digest() {
                let f = wire::encode("digest", &wire::Digest(d));
                for p in lock(&self.net.peers).values() {
                    let _ = p.ctl.send(f.clone());
                }
            }
            for addr in self.dial_targets().await {
                let g = self.clone();
                tokio::spawn(async move {
                    let r = g.dial(addr.1).await;
                    let mut d = lock(&g.net.dials);
                    let e = d.entry(addr.0).or_default();
                    e.last_ms = now_ms();
                    e.error = r.err().unwrap_or_default();
                });
            }
        }
    }

    /// the seeds and every member's advertised address, resolved, without ourselves and those connected
    async fn dial_targets(&self) -> Vec<(String, SocketAddr)> {
        let mut addrs = self.seeds.clone();
        if let Ok(hs) = self.query("health", "", 1000) {
            for h in hs {
                if let super::Body::Health(b) = h.body {
                    if h.origin != self.node && !b.addr.is_empty() {
                        addrs.push(b.addr);
                    }
                }
            }
        }
        addrs.sort();
        addrs.dedup();
        let me = self.advertise();
        let local = self.net.local_addr();
        let mut out = vec![];
        for a in addrs {
            if a == me {
                continue;
            }
            let Ok(Some(sa)) = timeout(Duration::from_secs(5), tokio::net::lookup_host(a.clone()))
                .await
                .map(|r| r.ok().and_then(|mut it| it.next()))
            else {
                lock(&self.net.dials).entry(a).or_default().error = "cannot resolve".into();
                continue;
            };
            if Some(sa) == local {
                continue;
            }
            let connected = lock(&self.net.peers)
                .values()
                .any(|p| p.conn.remote_address() == sa || p.advertise == a);
            if !connected {
                out.push((a, sa));
            }
        }
        out
    }

    fn exporter(conn: &quinn::Connection) -> Result<[u8; 32], String> {
        let mut ex = [0u8; 32];
        conn.export_keying_material(&mut ex, b"kestrel-gossip", b"")
            .map_err(|_| "no TLS exporter".to_string())?;
        Ok(ex)
    }

    fn version(&self, conn: &quinn::Connection, role: u8) -> Result<Vec<u8>, String> {
        let ex = Self::exporter(conn)?;
        let adv = self.advertise();
        let m = wire::hello(role, &ex, &self.node, &self.public, &adv);
        let mut mac = [0u8; 32];
        mac.copy_from_slice(hmac::sign(&self.fleet, &m).as_ref());
        let v = Version {
            proto: wire::PROTO,
            node: self.node,
            public: self.public,
            advertise: adv,
            mac,
            sig: self.signer.sign(&m).as_ref().to_vec(),
        };
        Ok(wire::encode("version", &v))
    }

    /// the peer's Version: of this fleet (its MAC), of its node id (its key and signature), for this TLS session
    async fn their_version(
        &self,
        conn: &quinn::Connection,
        r: &mut quinn::RecvStream,
        role: u8,
    ) -> Result<Version, String> {
        let (cmd, p) = timeout(HANDSHAKE, wire::read(r))
            .await
            .map_err(|_| "no version in time".to_string())??
            .ok_or("the peer said nothing")?;
        if cmd != "version" {
            return Err(format!("{cmd} before version"));
        }
        let v: Version = wire::decode(&cmd, &p)?;
        let m = wire::hello(
            role,
            &Self::exporter(conn)?,
            &v.node,
            &v.public,
            &v.advertise,
        );
        if hmac::verify(&self.fleet, &m, &v.mac).is_err() {
            return Err("refused: not of this fleet".into());
        }
        if v.proto != wire::PROTO {
            return Err(format!(
                "protocol {} (this Kestrel speaks {})",
                v.proto,
                wire::PROTO
            ));
        }
        if super::node_of(&v.public) != v.node
            || v.sig.len() != 64
            || !super::verify(&v.public, &m, &v.sig)
        {
            return Err("refused: a node id it cannot prove".into());
        }
        if v.node == self.node {
            return Err("this is ourselves".into());
        }
        if !super::body::addr_ok(&v.advertise) {
            return Err("a bad advertised address".into());
        }
        {
            let g = self.lock();
            super::pin(&g.db, &v.node, &v.public)?;
        }
        Ok(v)
    }

    async fn verack(r: &mut quinn::RecvStream) -> Result<(), String> {
        match timeout(HANDSHAKE, wire::read(r)).await {
            Ok(Ok(Some((c, _)))) if c == "verack" => Ok(()),
            _ => Err("no verack".into()),
        }
    }

    async fn dial(self: &Arc<Self>, addr: SocketAddr) -> Result<Node, String> {
        let conn = timeout(
            HANDSHAKE,
            self.net
                .endpoint
                .connect(addr, "kestrel-gossip")
                .map_err(|e| e.to_string())?,
        )
        .await
        .map_err(|_| "no answer in time".to_string())?
        .map_err(|e| e.to_string())?;
        let shake = async {
            let (mut s, mut r) = conn.open_bi().await.map_err(|e| e.to_string())?;
            s.write_all(&self.version(&conn, b'c')?)
                .await
                .map_err(|e| e.to_string())?;
            let v = self.their_version(&conn, &mut r, b's').await?;
            Self::verack(&mut r).await?;
            s.write_all(&wire::frame("verack", &[]))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((s, r, v))
        };
        match shake.await {
            Ok((s, r, v)) => {
                let node = v.node;
                tokio::spawn(self.clone().run_peer(conn, s, r, v, true));
                Ok(node)
            }
            Err(e) => {
                conn.close(1u32.into(), b"refused");
                Err(e)
            }
        }
    }

    async fn answer(self: Arc<Self>, conn: quinn::Connection) -> Result<(), String> {
        let shake = async {
            let (mut s, mut r) = timeout(HANDSHAKE, conn.accept_bi())
                .await
                .map_err(|_| "no stream in time".to_string())?
                .map_err(|e| e.to_string())?;
            let v = self.their_version(&conn, &mut r, b'c').await?;
            s.write_all(&self.version(&conn, b's')?)
                .await
                .map_err(|e| e.to_string())?;
            s.write_all(&wire::frame("verack", &[]))
                .await
                .map_err(|e| e.to_string())?;
            Self::verack(&mut r).await?;
            Ok::<_, String>((s, r, v))
        };
        match shake.await {
            Ok((s, r, v)) => {
                self.run_peer(conn, s, r, v, false).await;
                Ok(())
            }
            Err(e) => {
                conn.close(1u32.into(), b"refused");
                Err(e)
            }
        }
    }

    /// pushes records to every connected peer but one (where they came from)
    pub(super) fn push(&self, list: &[wire::Record], except: Option<Node>) {
        if list.is_empty() {
            return;
        }
        let f = wire::encode(
            "records",
            &Records {
                pushed: true,
                list: list.to_vec(),
            },
        );
        for (n, p) in lock(&self.net.peers).iter() {
            if Some(*n) != except {
                let _ = p.ctl.send(f.clone());
            }
        }
    }

    pub(super) fn send_live(&self, l: &Live, except: Option<Node>) {
        let f = wire::encode("live", l);
        for (n, p) in lock(&self.net.peers).iter() {
            if Some(*n) != except {
                let _ = p.events.send(f.clone());
            }
        }
    }

    /// records a peer lacks, in messages of at most BATCH records and BATCH_BYTES
    fn answer_digest(&self, theirs: &[(Node, u64)]) -> Vec<Vec<u8>> {
        let mut out = vec![];
        let mut list = vec![];
        let mut bytes = 0;
        for r in self.missing(theirs, PER_DIGEST).unwrap_or_default() {
            let n = postcard::experimental::serialized_size(&r).unwrap_or(0);
            if !list.is_empty() && (list.len() >= BATCH || bytes + n > BATCH_BYTES) {
                out.push(wire::encode(
                    "records",
                    &Records {
                        pushed: false,
                        list: std::mem::take(&mut list),
                    },
                ));
                bytes = 0;
            }
            bytes += n;
            list.push(r);
        }
        if !list.is_empty() {
            out.push(wire::encode(
                "records",
                &Records {
                    pushed: false,
                    list,
                },
            ));
        }
        out
    }

    async fn run_peer(
        self: Arc<Self>,
        conn: quinn::Connection,
        mut send: quinn::SendStream,
        mut recv: quinn::RecvStream,
        v: Version,
        dialled: bool,
    ) {
        let peer = v.node;
        // of two connections between the same pair, the one the smaller node id dialled is kept
        let initiator = if dialled { self.node } else { peer };
        let (ctl, mut ctl_rx) = unbounded_channel::<Vec<u8>>();
        let (events, mut events_rx) = unbounded_channel::<Vec<u8>>();
        {
            let mut peers = lock(&self.net.peers);
            if let Some(old) = peers.get(&peer) {
                let smaller = self.node.min(peer);
                if old.conn.close_reason().is_none() && initiator != smaller {
                    conn.close(2u32.into(), b"duplicate");
                    return;
                }
                old.conn.close(2u32.into(), b"duplicate");
            }
            peers.insert(
                peer,
                Peer {
                    conn: conn.clone(),
                    ctl: ctl.clone(),
                    events,
                    advertise: v.advertise.clone(),
                    since_ms: now_ms(),
                },
            );
        }
        self.emit(
            json!({"type": "gossip", "event": "peer", "node": hex(&peer), "state": "up",
                         "addr": conn.remote_address().to_string(), "advertise": v.advertise}),
        );
        // control, out: in order
        tokio::spawn(async move {
            while let Some(f) = ctl_rx.recv().await {
                if send.write_all(&f).await.is_err() {
                    break;
                }
            }
        });
        // events, out: their own stream
        let c2 = conn.clone();
        tokio::spawn(async move {
            let Ok(mut s) = c2.open_uni().await else {
                return;
            };
            while let Some(f) = events_rx.recv().await {
                if s.write_all(&f).await.is_err() {
                    break;
                }
            }
        });
        // events, in
        let (g, c2) = (self.clone(), conn.clone());
        tokio::spawn(async move {
            while let Ok(mut s) = c2.accept_uni().await {
                let g = g.clone();
                tokio::spawn(async move {
                    while let Ok(Some((cmd, p))) = wire::read(&mut s).await {
                        if cmd == "live" {
                            if let Some(l) = wire::decode::<Live>(&cmd, &p)
                                .ok()
                                .and_then(|l| g.take_live(l))
                            {
                                g.send_live(&l, Some(peer));
                            }
                        }
                    }
                });
            }
        });
        // model downloads: a stream each
        let (g, c2) = (self.clone(), conn.clone());
        tokio::spawn(async move {
            while let Ok((s, r)) = c2.accept_bi().await {
                tokio::spawn(g.clone().serve_model(s, r));
            }
        });
        // control, in
        if let Ok(d) = self.digest() {
            let _ = ctl.send(wire::encode("digest", &wire::Digest(d)));
        }
        let g = self.clone();
        let reader = tokio::spawn(async move {
            loop {
                let Ok(Some((cmd, p))) = wire::read(&mut recv).await else {
                    break;
                };
                match cmd.as_str() {
                    "digest" => {
                        let Ok(d) = wire::decode::<wire::Digest>(&cmd, &p) else {
                            break;
                        };
                        let g2 = g.clone();
                        let frames = tokio::task::spawn_blocking(move || g2.answer_digest(&d.0))
                            .await
                            .unwrap_or_default();
                        for f in frames {
                            let _ = ctl.send(f);
                        }
                    }
                    "records" => {
                        let Ok(rs) = wire::decode::<Records>(&cmd, &p) else {
                            break;
                        };
                        let g2 = g.clone();
                        let pushed = rs.pushed;
                        let new =
                            tokio::task::spawn_blocking(move || g2.accept(&rs.list, rs.pushed))
                                .await
                                .ok()
                                .and_then(Result::ok)
                                .unwrap_or_default();
                        if pushed {
                            g.push(&new, Some(peer)); // relayed on as they happened
                        }
                    }
                    _ => {} // a command from a newer Kestrel: ignored
                }
            }
        });
        let _ = conn.closed().await;
        reader.abort();
        {
            let mut peers = lock(&self.net.peers);
            if peers
                .get(&peer)
                .is_some_and(|p| p.conn.stable_id() == conn.stable_id())
            {
                peers.remove(&peer);
            }
        }
        self.emit(json!({"type": "gossip", "event": "peer", "node": hex(&peer), "state": "down"}));
    }

    async fn serve_model(self: Arc<Self>, mut s: quinn::SendStream, mut r: quinn::RecvStream) {
        let Ok(Ok(Some((cmd, p)))) = timeout(HANDSHAKE, wire::read(&mut r)).await else {
            return;
        };
        let Ok(GetModel { name }) = wire::decode::<GetModel>(&cmd, &p) else {
            return;
        };
        if cmd != "getmodel" {
            return;
        }
        let dir = self.models.clone();
        let got = tokio::task::spawn_blocking(move || super::package_model(&dir, &name))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let (hdr, bytes) = match got {
            Ok(b) => (
                ModelHeader {
                    size: b.len() as u64,
                    error: String::new(),
                },
                b,
            ),
            Err(e) => (ModelHeader { size: 0, error: e }, vec![]),
        };
        if s.write_all(&wire::encode("model", &hdr)).await.is_ok()
            && s.write_all(&bytes).await.is_ok()
        {
            let _ = s.finish();
            let _ = s.stopped().await;
        }
    }

    /// a model package from a peer, over its connection (dialled at `addr` first if not connected)
    pub(super) fn fetch_model(
        self: &Arc<Self>,
        node: Node,
        addr: &str,
        name: &str,
    ) -> Result<Vec<u8>, String> {
        let g = self.clone();
        let (addr, name) = (addr.to_string(), name.to_string());
        self.net.handle().block_on(async move {
            let conn = lock(&g.net.peers).get(&node).map(|p| p.conn.clone());
            let conn = match conn {
                Some(c) => c,
                None => {
                    let sa = tokio::net::lookup_host(addr.clone())
                        .await
                        .ok()
                        .and_then(|mut a| a.next())
                        .ok_or_else(|| format!("{} has no address to reach", hex(&node)))?;
                    if g.dial(sa).await? != node {
                        return Err(format!("{addr} is not {}", hex(&node)));
                    }
                    lock(&g.net.peers)
                        .get(&node)
                        .map(|p| p.conn.clone())
                        .ok_or("the connection closed")?
                }
            };
            let (mut s, mut r) = conn.open_bi().await.map_err(|e| e.to_string())?;
            s.write_all(&wire::encode("getmodel", &GetModel { name: name.clone() }))
                .await
                .map_err(|e| e.to_string())?;
            let _ = s.finish();
            let (cmd, p) = timeout(Duration::from_secs(60), wire::read(&mut r))
                .await
                .map_err(|_| "no answer in time".to_string())??
                .ok_or("no answer")?;
            if cmd != "model" {
                return Err(format!("{cmd}, not model"));
            }
            let h: ModelHeader = wire::decode(&cmd, &p)?;
            if h.size == 0 {
                return Err(format!("{}: {}", hex(&node), h.error));
            }
            if h.size > MAX_MODEL {
                return Err(format!("{name}: {} bytes, over the limit", h.size));
            }
            let b = timeout(Duration::from_secs(600), r.read_to_end(h.size as usize))
                .await
                .map_err(|_| "the download took too long".to_string())?
                .map_err(|e| e.to_string())?;
            if b.len() as u64 != h.size {
                return Err(format!("{name}: {} of {} bytes", b.len(), h.size));
            }
            Ok(b)
        })
    }
}
