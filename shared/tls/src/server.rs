//! A small TLS 1.3 server for tests and the fuzzer: the other end of
//! [`crate::client::Client`], with X25519, ChaCha20-Poly1305 and an ECDSA
//! P-256 certificate. It is built step by step, so a test can change any
//! message before it is sent and the messages after it still fit (the
//! transcript is the one the client sees). Not for real use: the
//! signature's secret number is taken from the caller, and nothing here
//! is constant-time. Never built for VROS (feature `server`).

use crate::client::{Keys, Suite};
use crate::ec::Curve;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const HANDSHAKE: u8 = 22;
const APPLICATION: u8 = 23;

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes([
        *b.get(i)?,
        *b.get(i + 1)?,
    ])))
}

/// A handshake message: type, three-byte length, body.
pub fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![
        kind,
        (body.len() >> 16) as u8,
        (body.len() >> 8) as u8,
        body.len() as u8,
    ];
    m.extend_from_slice(body);
    m
}

/// A record that is not encrypted.
pub fn plain_record(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut r = vec![kind, 3, 3, (body.len() >> 8) as u8, body.len() as u8];
    r.extend_from_slice(body);
    r
}

fn der_integer(v: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = v.iter().copied().skip_while(|b| *b == 0).collect();
    if v.first().is_none_or(|b| b & 0x80 != 0) {
        v.insert(0, 0);
    }
    let mut out = vec![2, v.len() as u8];
    out.extend(v);
    out
}

/// One connection's server side.
pub struct Server {
    chain: Vec<Vec<u8>>,
    key: [u8; 32],
    random: [u8; 64],
    suite: Suite,
    transcript: Vec<u8>,
    handshake_secret: Vec<u8>,
    read: Option<Keys>,
    write: Option<Keys>,
    /// The client's application secret, used once its Finished came.
    next_read: Option<Vec<u8>>,
}

impl Server {
    /// A server with its certificates (leaf first, DER), the leaf's
    /// P-256 private key and 64 bytes that stand for its random numbers
    /// (32 for the key exchange, 32 for the hello and the signature).
    pub fn new(chain: &[&[u8]], key: [u8; 32], random: [u8; 64]) -> Server {
        Server {
            chain: chain.iter().map(|c| c.to_vec()).collect(),
            key,
            random,
            suite: Suite::ChaCha20Poly1305Sha256,
            transcript: Vec::new(),
            handshake_secret: Vec::new(),
            read: None,
            write: None,
            next_read: None,
        }
    }

    /// The cipher suite this server insists on (ChaCha20-Poly1305 if
    /// never told).
    pub fn with_suite(mut self, suite: Suite) -> Server {
        self.suite = suite;
        self
    }

    /// Reads the client's hello (its first bytes) and answers with the
    /// ServerHello message. Give it, changed or not, to
    /// [`Server::send_hello`].
    pub fn hello(&mut self, from_client: &[u8]) -> Result<Vec<u8>, String> {
        let len = u16_at(from_client, 3).ok_or("no record")?;
        let msg = from_client.get(5..5 + len).ok_or("a short record")?;
        if from_client.first() != Some(&HANDSHAKE) || msg.first() != Some(&1) {
            return Err("not a ClientHello".into());
        }
        let body = msg.get(4..).ok_or("a short hello")?;
        let sid_len = usize::from(*body.get(34).ok_or("a short hello")?);
        let sid = body.get(35..35 + sid_len).ok_or("a short hello")?;
        let mut at = 35 + sid_len;
        let suites_len = u16_at(body, at).ok_or("no cipher suites")?;
        let suites = body
            .get(at + 2..at + 2 + suites_len)
            .ok_or("short cipher suites")?;
        if !suites
            .as_chunks::<2>()
            .0
            .contains(&self.suite.id().to_be_bytes())
        {
            return Err(alloc::format!(
                "the client does not offer {}",
                self.suite.name()
            ));
        }
        let h = self.suite.hash();
        at += 2 + suites_len;
        at += 1 + usize::from(*body.get(at).ok_or("no compression")?);
        let ext_len = u16_at(body, at).ok_or("no extensions")?;
        let mut ext = body
            .get(at + 2..at + 2 + ext_len)
            .ok_or("short extensions")?;
        let mut share = None;
        while ext.len() >= 4 {
            let (t, l) = (u16_at(ext, 0).unwrap_or(0), u16_at(ext, 2).unwrap_or(0));
            let v = ext.get(4..4 + l).ok_or("a short extension")?;
            if t == 51 && u16_at(v, 2) == Some(0x1d) && u16_at(v, 4) == Some(32) {
                let mut k = [0u8; 32];
                k.copy_from_slice(v.get(6..38).ok_or("a short key share")?);
                share = Some(k);
            }
            ext = &ext[4 + l..];
        }
        let share = share.ok_or("no X25519 key share")?;
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&self.random[..32]);
        let public = crate::x25519::public(&secret);
        let shared = crate::x25519::x25519(&secret, &share);
        self.transcript.extend_from_slice(msg);

        let mut b = vec![3, 3];
        b.extend_from_slice(&self.random[32..]);
        b.push(sid.len() as u8);
        b.extend_from_slice(sid);
        b.extend_from_slice(&self.suite.id().to_be_bytes());
        b.push(0);
        let mut e = vec![0, 43, 0, 2, 3, 4, 0, 51, 0, 36, 0, 0x1d, 0, 32];
        e.extend_from_slice(&public);
        b.extend_from_slice(&(e.len() as u16).to_be_bytes());
        b.extend(e);
        let early = h.extract(&[], &vec![0u8; h.size()]);
        let derived = h.derive_secret(&early, "derived", &h.hash(&[]));
        self.handshake_secret = h.extract(&derived, &shared);
        Ok(message(2, &b))
    }

    /// The bytes that carry the ServerHello; the keys follow from it.
    pub fn send_hello(&mut self, hello: &[u8]) -> Vec<u8> {
        let h = self.suite.hash();
        self.transcript.extend_from_slice(hello);
        let th = h.hash(&[&self.transcript]);
        let hs = &self.handshake_secret;
        self.write = Some(Keys::new(
            self.suite,
            h.derive_secret(hs, "s hs traffic", &th),
        ));
        self.read = Some(Keys::new(
            self.suite,
            h.derive_secret(hs, "c hs traffic", &th),
        ));
        plain_record(HANDSHAKE, hello)
    }

    /// EncryptedExtensions with none.
    pub fn extensions(&self) -> Vec<u8> {
        message(8, &[0, 0])
    }

    /// The Certificate message with the chain.
    pub fn certificate(&self) -> Vec<u8> {
        let mut list = Vec::new();
        for c in &self.chain {
            list.extend_from_slice(&[(c.len() >> 16) as u8, (c.len() >> 8) as u8, c.len() as u8]);
            list.extend_from_slice(c);
            list.extend_from_slice(&[0, 0]);
        }
        let mut b = vec![
            0,
            (list.len() >> 16) as u8,
            (list.len() >> 8) as u8,
            list.len() as u8,
        ];
        b.extend(list);
        message(11, &b)
    }

    /// CertificateVerify over everything sent so far.
    pub fn certificate_verify(&self) -> Vec<u8> {
        let h = self.suite.hash();
        let mut signed = vec![0x20u8; 64];
        signed.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
        signed.extend(h.hash(&[&self.transcript]));
        let mut k = [0u8; 32];
        k.copy_from_slice(&self.random[32..]);
        // The signature's own hash is SHA-256 (ecdsa_secp256r1_sha256)
        // whatever the suite's is.
        // Below the group order whatever the bytes are, and not zero.
        k[0] &= 0x7f;
        k[31] |= 1;
        let sig = Curve::p256()
            .and_then(|c| c.sign(&self.key, &crate::hash::Alg::Sha256.hash(&[&signed]), &k))
            .map(|(r, s)| {
                let mut body = der_integer(&r);
                body.extend(der_integer(&s));
                let mut sig = vec![0x30, body.len() as u8];
                sig.extend(body);
                sig
            })
            .unwrap_or_default();
        let mut b = vec![4, 3, (sig.len() >> 8) as u8, sig.len() as u8];
        b.extend(sig);
        message(15, &b)
    }

    /// Finished over everything sent so far.
    pub fn finished(&self) -> Vec<u8> {
        let h = self.suite.hash();
        let secret = self
            .write
            .as_ref()
            .map(|k| k.secret.clone())
            .unwrap_or_default();
        let fk = h.expand_label(&secret, "finished", &[], h.size());
        message(20, &h.hmac(&fk, &[&h.hash(&[&self.transcript])]))
    }

    /// The record that carries a handshake message (changed or not); the
    /// message joins the transcript as it is.
    pub fn send(&mut self, msg: &[u8]) -> Vec<u8> {
        self.transcript.extend_from_slice(msg);
        self.seal(HANDSHAKE, msg)
    }

    /// After the Finished was sent: application keys for what the server
    /// sends next, and for what the client sends after its own Finished.
    pub fn established(&mut self) {
        let h = self.suite.hash();
        let th = h.hash(&[&self.transcript]);
        let derived = h.derive_secret(&self.handshake_secret, "derived", &h.hash(&[]));
        let master = h.extract(&derived, &vec![0u8; h.size()]);
        self.write = Some(Keys::new(
            self.suite,
            h.derive_secret(&master, "s ap traffic", &th),
        ));
        self.next_read = Some(h.derive_secret(&master, "c ap traffic", &th));
    }

    /// An encrypted record of `kind` under the current keys.
    pub fn seal(&mut self, kind: u8, body: &[u8]) -> Vec<u8> {
        let Some(k) = self.write.as_mut() else {
            return Vec::new();
        };
        let mut data = body.to_vec();
        data.push(kind);
        let n = data.len() + 16;
        let mut out = vec![APPLICATION, 3, 3, (n >> 8) as u8, n as u8];
        let aad = out.clone();
        k.seal(&aad, &mut data);
        out.extend(data);
        out
    }

    /// Application data for the client.
    pub fn data(&mut self, body: &[u8]) -> Vec<u8> {
        self.seal(APPLICATION, body)
    }

    /// A KeyUpdate (asking for the client's or not); what the server
    /// sends next uses the next keys.
    pub fn key_update(&mut self, ask: bool) -> Vec<u8> {
        let r = self.seal(HANDSHAKE, &[24, 0, 0, 1, u8::from(ask)]);
        if let Some(k) = self.write.as_mut() {
            k.update();
        }
        r
    }

    /// Opens what the client sent: each record's type and content. The
    /// client's Finished moves reading to its application keys; its
    /// KeyUpdate to the next ones.
    pub fn open(&mut self, mut from_client: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, String> {
        let mut out = Vec::new();
        while from_client.len() >= 5 {
            let len = u16_at(from_client, 3).unwrap_or(0);
            let record = from_client.get(..5 + len).ok_or("a short record")?;
            from_client = &from_client[5 + len..];
            if record[0] != APPLICATION {
                continue; // the hello, change_cipher_spec
            }
            let mut data = record[5..].to_vec();
            {
                let k = self.read.as_mut().ok_or("no keys yet")?;
                if !k.open(&record[..5], &mut data) {
                    return Err("a record from the client failed its check".into());
                }
            }
            let kind = data.pop().ok_or("an empty record")?;
            if kind == HANDSHAKE && data.first() == Some(&20) {
                if let Some(next) = self.next_read.take() {
                    self.read = Some(Keys::new(self.suite, next));
                }
            } else if kind == HANDSHAKE
                && data.first() == Some(&24)
                && let Some(k) = self.read.as_mut()
            {
                k.update();
            }
            out.push((kind, data));
        }
        Ok(out)
    }
}
