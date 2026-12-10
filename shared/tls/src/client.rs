//! The TLS 1.3 client (RFC 8446), without its own I/O: the app passes in
//! what the server sent ([`Client::received`]) and sends what the client
//! returns. Three cipher suites (ChaCha20-Poly1305, AES-128-GCM and
//! AES-256-GCM; see [`Suite`]), one key exchange (X25519), server certificates checked against trusted roots;
//! no resumption, no client certificates, no early data.

use crate::aead;
use crate::aes::Gcm;
use crate::hash::Alg;
use crate::x509::{self, Key, SigAlg};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const HANDSHAKE: u8 = 22;
const APPLICATION: u8 = 23;
const ALERT: u8 = 21;
const CHANGE_CIPHER_SPEC: u8 = 20;
const X25519: u16 = 0x001d;
/// ServerHello.random of a HelloRetryRequest.
const RETRY: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// A cipher suite: how records are enciphered and which hash the key
/// schedule uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suite {
    ChaCha20Poly1305Sha256,
    Aes128GcmSha256,
    Aes256GcmSha384,
}

impl Suite {
    /// In the order the client offers them: ChaCha20 first, which this
    /// code does several times faster than AES (the AES here does
    /// without the processor's own instructions).
    pub const ALL: [Suite; 3] = [
        Suite::ChaCha20Poly1305Sha256,
        Suite::Aes128GcmSha256,
        Suite::Aes256GcmSha384,
    ];

    /// Its number in the protocol.
    pub fn id(self) -> u16 {
        match self {
            Suite::Aes128GcmSha256 => 0x1301,
            Suite::Aes256GcmSha384 => 0x1302,
            Suite::ChaCha20Poly1305Sha256 => 0x1303,
        }
    }

    pub fn from_id(id: u16) -> Option<Suite> {
        Suite::ALL.into_iter().find(|s| s.id() == id)
    }

    pub fn hash(self) -> Alg {
        match self {
            Suite::Aes256GcmSha384 => Alg::Sha384,
            _ => Alg::Sha256,
        }
    }

    fn key_len(self) -> usize {
        match self {
            Suite::Aes128GcmSha256 => 16,
            _ => 32,
        }
    }

    /// As the standard writes it.
    pub fn name(self) -> &'static str {
        match self {
            Suite::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            Suite::Aes256GcmSha384 => "TLS_AES_256_GCM_SHA384",
            Suite::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }
}

enum Cipher {
    ChaCha([u8; 32]),
    Gcm(Gcm),
}

/// Keys of one direction.
pub(crate) struct Keys {
    suite: Suite,
    pub(crate) secret: Vec<u8>,
    cipher: Cipher,
    iv: [u8; 12],
    seq: u64,
}

impl Keys {
    pub(crate) fn new(suite: Suite, secret: Vec<u8>) -> Keys {
        let h = suite.hash();
        let key = h.expand_label(&secret, "key", &[], suite.key_len());
        let cipher = match (suite, Gcm::new(&key)) {
            (Suite::ChaCha20Poly1305Sha256, _) | (_, None) => {
                let mut k = [0u8; 32];
                k.copy_from_slice(&key[..32.min(key.len())]);
                Cipher::ChaCha(k)
            }
            (_, Some(g)) => Cipher::Gcm(g),
        };
        let mut iv = [0u8; 12];
        iv.copy_from_slice(&h.expand_label(&secret, "iv", &[], 12));
        Keys {
            suite,
            secret,
            cipher,
            iv,
            seq: 0,
        }
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut n = self.iv;
        for (b, s) in n[4..].iter_mut().zip(self.seq.to_be_bytes()) {
            *b ^= s;
        }
        self.seq += 1;
        n
    }

    /// Enciphers `data` in place as the next record and puts its tag
    /// after it.
    pub(crate) fn seal(&mut self, aad: &[u8], data: &mut Vec<u8>) {
        let nonce = self.nonce();
        match &self.cipher {
            Cipher::ChaCha(key) => aead::seal(key, &nonce, aad, data),
            Cipher::Gcm(g) => *data = g.seal(&nonce, aad, data),
        }
    }

    /// Checks the next record's tag and deciphers it in place.
    pub(crate) fn open(&mut self, aad: &[u8], data: &mut Vec<u8>) -> bool {
        let nonce = self.nonce();
        match &self.cipher {
            Cipher::ChaCha(key) => aead::open(key, &nonce, aad, data),
            Cipher::Gcm(g) => match g.open(&nonce, aad, data) {
                Some(plain) => {
                    *data = plain;
                    true
                }
                None => false,
            },
        }
    }

    pub(crate) fn update(&mut self) {
        let h = self.suite.hash();
        *self = Keys::new(
            self.suite,
            h.expand_label(&self.secret, "traffic upd", &[], h.size()),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    ServerHello,
    EncryptedExtensions,
    Certificate,
    CertificateVerify,
    Finished,
    Connected,
    Closed,
}

/// A connection to one server.
pub struct Client<'r> {
    host: String,
    roots: &'r [&'r [u8]],
    secret: [u8; 32],
    /// What the server chose (the first one until it has).
    suite: Suite,
    state: State,
    transcript: Vec<u8>,
    /// Bytes received, not yet a whole record.
    input: Vec<u8>,
    /// Handshake bytes, not yet a whole message.
    hs: Vec<u8>,
    read: Option<Keys>,
    write: Option<Keys>,
    handshake_secret: Vec<u8>,
    chain: Vec<Vec<u8>>,
    /// Application data received.
    plain: Vec<u8>,
    /// Bytes to send.
    out: Vec<u8>,
    now: Option<i64>,
}

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes([
        *b.get(i)?,
        *b.get(i + 1)?,
    ])))
}

fn u24_at(b: &[u8], i: usize) -> Option<usize> {
    Some(
        usize::from(*b.get(i)?) << 16
            | usize::from(*b.get(i + 1)?) << 8
            | usize::from(*b.get(i + 2)?),
    )
}

fn push16(v: &mut Vec<u8>, n: usize) {
    v.extend_from_slice(&(n as u16).to_be_bytes());
}

/// `body` with a two-byte length in front.
fn vec16(body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(body.len() + 2);
    push16(&mut v, body.len());
    v.extend_from_slice(body);
    v
}

fn extension(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut v = kind.to_be_bytes().to_vec();
    v.extend(vec16(body));
    v
}

fn alert_text(code: u8) -> &'static str {
    match code {
        0 => "the server closed the connection",
        40 => "the server refused the handshake",
        42..=46 => "a certificate was refused",
        47 => "the server found a bad value",
        48 => "unknown certificate authority",
        50 => "the server could not decode a message",
        51 => "the server could not decrypt",
        70 => "the server does not speak TLS 1.3",
        71 => "the server wants stronger security",
        80 => "the server had an internal error",
        109 => "the server lacks an extension",
        112 => "the server does not know this name",
        116 => "the server wants a client certificate",
        120 => "no common application protocol",
        _ => "the server sent an alert",
    }
}

impl<'r> Client<'r> {
    /// Starts a connection to `host` with 64 random bytes (32 for the
    /// hello, 32 for the key), the time in seconds since 1970 (`None`
    /// when unknown: certificate dates are then not checked) and the
    /// trusted roots (DER) for the certificates. Send
    /// [`Client::take_output`] next.
    pub fn new(
        host: &str,
        random: [u8; 64],
        now: Option<i64>,
        roots: &'r [&'r [u8]],
    ) -> Client<'r> {
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&random[32..]);
        let public = crate::x25519::public(&secret);
        let mut ext = Vec::new();
        // server_name
        let mut sni = alloc::vec![0u8];
        sni.extend(vec16(host.as_bytes()));
        ext.extend(extension(0, &vec16(&sni)));
        ext.extend(extension(10, &vec16(&X25519.to_be_bytes())));
        // signature_algorithms: ECDSA P-256/P-384, RSA-PSS, RSA PKCS #1
        // (certificates only).
        let algs: &[u16] = &[
            0x0403, 0x0503, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601,
        ];
        let algs: Vec<u8> = algs.iter().flat_map(|a| a.to_be_bytes()).collect();
        ext.extend(extension(13, &vec16(&algs)));
        ext.extend(extension(43, &[2, 3, 4]));
        let mut share = X25519.to_be_bytes().to_vec();
        share.extend(vec16(&public));
        ext.extend(extension(51, &vec16(&share)));
        let mut body = alloc::vec![3, 3];
        body.extend_from_slice(&random[..32]);
        body.push(0); // legacy_session_id
        let suites: Vec<u8> = Suite::ALL
            .iter()
            .flat_map(|s| s.id().to_be_bytes())
            .collect();
        body.extend(vec16(&suites));
        body.extend_from_slice(&[1, 0]);
        body.extend(vec16(&ext));
        let mut msg = alloc::vec![1];
        msg.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        msg.extend(body);
        let mut c = Client {
            host: host.to_string(),
            roots,
            secret,
            suite: Suite::ALL[0],
            state: State::ServerHello,
            transcript: msg.clone(),
            input: Vec::new(),
            hs: Vec::new(),
            read: None,
            write: None,
            handshake_secret: Vec::new(),
            chain: Vec::new(),
            plain: Vec::new(),
            out: Vec::new(),
            now,
        };
        c.record(HANDSHAKE, &msg, 0x0301);
        c
    }

    /// The cipher suite in use (once the server has chosen).
    pub fn suite(&self) -> Suite {
        self.suite
    }

    /// The handshake is done: application data can flow.
    pub fn connected(&self) -> bool {
        self.state == State::Connected
    }

    /// The server closed (close_notify).
    pub fn closed(&self) -> bool {
        self.state == State::Closed
    }

    /// Bytes to send to the server.
    pub fn take_output(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.out)
    }

    /// Application data received so far.
    pub fn take_plain(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.plain)
    }

    /// Sends application data (after the handshake).
    pub fn send(&mut self, data: &[u8]) {
        for chunk in data.chunks(16_000) {
            self.encrypted(APPLICATION, chunk);
        }
    }

    /// Ends the connection politely.
    pub fn close(&mut self) {
        if self.write.is_some() {
            self.encrypted(ALERT, &[1, 0]);
        }
    }

    fn record(&mut self, kind: u8, body: &[u8], version: u16) {
        self.out.push(kind);
        self.out.extend_from_slice(&version.to_be_bytes());
        push16(&mut self.out, body.len());
        self.out.extend_from_slice(body);
    }

    fn encrypted(&mut self, kind: u8, body: &[u8]) {
        let Some(k) = self.write.as_mut() else { return };
        let mut data = body.to_vec();
        data.push(kind);
        let header = [
            APPLICATION,
            3,
            3,
            ((data.len() + 16) >> 8) as u8,
            (data.len() + 16) as u8,
        ];
        k.seal(&header, &mut data);
        self.out.extend_from_slice(&header);
        self.out.extend(data);
    }

    /// Takes bytes from the server. An error ends the connection.
    pub fn received(&mut self, data: &[u8]) -> Result<(), String> {
        self.input.extend_from_slice(data);
        loop {
            if self.input.len() < 5 {
                return Ok(());
            }
            let len = u16_at(&self.input, 3).unwrap_or(0);
            if len > 16_384 + 256 {
                return Err("the server sent a record that is too long".into());
            }
            if self.input.len() < 5 + len {
                return Ok(());
            }
            let record: Vec<u8> = self.input.drain(..5 + len).collect();
            let (kind, body) = (record[0], &record[5..]);
            match kind {
                CHANGE_CIPHER_SPEC => {}
                APPLICATION => {
                    let Some(k) = self.read.as_mut() else {
                        return Err("encrypted data before the keys".into());
                    };
                    let mut data = body.to_vec();
                    if !k.open(&record[..5], &mut data) {
                        return Err("a record from the server failed its check".into());
                    }
                    while data.last() == Some(&0) {
                        data.pop();
                    }
                    let inner = data.pop().ok_or("an empty record")?;
                    self.inner(inner, &data)?;
                }
                HANDSHAKE | ALERT if self.read.is_none() => self.inner(kind, body)?,
                _ => return Err(format!("the server sent record type {kind}")),
            }
            if self.state == State::Closed {
                return Ok(());
            }
        }
    }

    fn inner(&mut self, kind: u8, body: &[u8]) -> Result<(), String> {
        match kind {
            HANDSHAKE => {
                self.hs.extend_from_slice(body);
                while self.hs.len() >= 4 {
                    let len = u24_at(&self.hs, 1).unwrap_or(0);
                    if self.hs.len() < 4 + len {
                        break;
                    }
                    let msg: Vec<u8> = self.hs.drain(..4 + len).collect();
                    self.handshake(&msg)?;
                }
                Ok(())
            }
            APPLICATION if self.state == State::Connected => {
                self.plain.extend_from_slice(body);
                Ok(())
            }
            ALERT => {
                let code = *body.get(1).unwrap_or(&80);
                if code == 0 {
                    self.state = State::Closed;
                    Ok(())
                } else {
                    Err(format!("{} (alert {code})", alert_text(code)))
                }
            }
            _ => Err("the server sent data out of order".into()),
        }
    }

    fn handshake(&mut self, msg: &[u8]) -> Result<(), String> {
        let (kind, body) = (msg[0], &msg[4..]);
        let bad = || String::from("the server sent a malformed handshake");
        let h = self.suite.hash();
        match (self.state, kind) {
            (State::ServerHello, 2) => {
                if body.get(2..34) == Some(&RETRY[..]) {
                    return Err("the server wants a key exchange other than X25519".into());
                }
                let sid = usize::from(*body.get(34).ok_or_else(bad)?);
                let at = 35 + sid;
                self.suite = u16_at(body, at)
                    .and_then(|id| Suite::from_id(id as u16))
                    .ok_or("the server chose a cipher suite that was not offered")?;
                let h = self.suite.hash();
                let ext_len = u16_at(body, at + 3).ok_or_else(bad)?;
                let mut ext = body.get(at + 5..at + 5 + ext_len).ok_or_else(bad)?;
                let (mut version, mut share) = (false, None);
                while ext.len() >= 4 {
                    let (t, l) = (
                        u16_at(ext, 0).ok_or_else(bad)?,
                        u16_at(ext, 2).ok_or_else(bad)?,
                    );
                    let v = ext.get(4..4 + l).ok_or_else(bad)?;
                    match t {
                        43 => version = v == [3, 4],
                        51 if u16_at(v, 0) == Some(usize::from(X25519))
                            && u16_at(v, 2) == Some(32) =>
                        {
                            let mut k = [0u8; 32];
                            k.copy_from_slice(v.get(4..36).ok_or_else(bad)?);
                            share = Some(k);
                        }
                        _ => {}
                    }
                    ext = &ext[4 + l..];
                }
                if !version {
                    return Err("the server does not speak TLS 1.3".into());
                }
                let share = share.ok_or("the server sent no X25519 key")?;
                let shared = crate::x25519::x25519(&self.secret, &share);
                if shared == [0u8; 32] {
                    return Err("the server's key is not usable".into());
                }
                self.transcript.extend_from_slice(msg);
                let th = h.hash(&[&self.transcript]);
                let early = h.extract(&[], &alloc::vec![0u8; h.size()]);
                let derived = h.derive_secret(&early, "derived", &h.hash(&[]));
                let hs = h.extract(&derived, &shared);
                self.read = Some(Keys::new(
                    self.suite,
                    h.derive_secret(&hs, "s hs traffic", &th),
                ));
                self.write = Some(Keys::new(
                    self.suite,
                    h.derive_secret(&hs, "c hs traffic", &th),
                ));
                self.handshake_secret = hs;
                self.state = State::EncryptedExtensions;
                return Ok(());
            }
            (State::EncryptedExtensions, 8) => self.state = State::Certificate,
            (State::Certificate, 13) => {
                return Err("the server wants a client certificate".into());
            }
            (State::Certificate, 11) => {
                let ctx = usize::from(*body.first().ok_or_else(bad)?);
                let total = u24_at(body, 1 + ctx).ok_or_else(bad)?;
                let mut list = body.get(4 + ctx..4 + ctx + total).ok_or_else(bad)?;
                while !list.is_empty() {
                    let l = u24_at(list, 0).ok_or_else(bad)?;
                    self.chain
                        .push(list.get(3..3 + l).ok_or_else(bad)?.to_vec());
                    let el = u16_at(list, 3 + l).ok_or_else(bad)?;
                    list = list.get(5 + l + el..).ok_or_else(bad)?;
                }
                let chain: Vec<&[u8]> = self.chain.iter().map(Vec::as_slice).collect();
                x509::verify_chain(&chain, &self.host, self.now, self.roots)?;
                self.state = State::CertificateVerify;
            }
            (State::CertificateVerify, 15) => {
                let alg = u16_at(body, 0).ok_or_else(bad)? as u16;
                let len = u16_at(body, 2).ok_or_else(bad)?;
                let sig = body.get(4..4 + len).ok_or_else(bad)?;
                let leaf = self.chain.first().ok_or("the server sent no certificate")?;
                let cert = x509::parse(leaf).ok_or("the server's certificate cannot be read")?;
                let alg = match (alg, cert.key) {
                    (0x0403, Key::P256(_)) => SigAlg::Ecdsa(Alg::Sha256),
                    (0x0503, Key::P384(_)) => SigAlg::Ecdsa(Alg::Sha384),
                    (0x0804, Key::Rsa { .. }) => SigAlg::RsaPss(Alg::Sha256),
                    (0x0805, Key::Rsa { .. }) => SigAlg::RsaPss(Alg::Sha384),
                    (0x0806, Key::Rsa { .. }) => SigAlg::RsaPss(Alg::Sha512),
                    _ => return Err(format!("the server signed with algorithm {alg:#06x}")),
                };
                let mut signed = alloc::vec![0x20u8; 64];
                signed.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
                signed.extend(h.hash(&[&self.transcript]));
                if !x509::verify(&cert.key, alg, &signed, sig) {
                    return Err("the server's signature does not match its certificate".into());
                }
                self.state = State::Finished;
            }
            (State::Finished, 20) => {
                let server = &self.read.as_ref().ok_or_else(bad)?.secret;
                let fk = h.expand_label(server, "finished", &[], h.size());
                if h.hmac(&fk, &[&h.hash(&[&self.transcript])]) != body {
                    return Err("the server's Finished does not match".into());
                }
                self.transcript.extend_from_slice(msg);
                let th = h.hash(&[&self.transcript]);
                // Our Finished, under the handshake keys.
                let client = &self.write.as_ref().ok_or_else(bad)?.secret;
                let fk = h.expand_label(client, "finished", &[], h.size());
                let verify = h.hmac(&fk, &[&th]);
                let mut fin = alloc::vec![20, 0, 0, verify.len() as u8];
                fin.extend(verify);
                self.encrypted(HANDSHAKE, &fin);
                let derived = h.derive_secret(&self.handshake_secret, "derived", &h.hash(&[]));
                let master = h.extract(&derived, &alloc::vec![0u8; h.size()]);
                self.read = Some(Keys::new(
                    self.suite,
                    h.derive_secret(&master, "s ap traffic", &th),
                ));
                self.write = Some(Keys::new(
                    self.suite,
                    h.derive_secret(&master, "c ap traffic", &th),
                ));
                self.state = State::Connected;
                return Ok(());
            }
            (State::Connected, 4) => return Ok(()), // NewSessionTicket: no resumption
            (State::Connected, 24) => {
                if let Some(k) = self.read.as_mut() {
                    k.update();
                }
                if body.first() == Some(&1) {
                    self.encrypted(HANDSHAKE, &[24, 0, 0, 1, 0]);
                    if let Some(k) = self.write.as_mut() {
                        k.update();
                    }
                }
                return Ok(());
            }
            (_, k) => {
                return Err(format!(
                    "the server sent handshake message {k} out of order"
                ));
            }
        }
        self.transcript.extend_from_slice(msg);
        Ok(())
    }
}
