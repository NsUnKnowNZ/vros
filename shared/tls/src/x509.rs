//! X.509 certificates (RFC 5280) as far as a TLS client checks them, and
//! the check of a server's chain against a list of trusted roots.

use crate::der::{self, Der, Element};
use crate::ec::Curve;
use crate::hash::Alg;
use crate::rsa;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// How a certificate (or a TLS message) is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigAlg {
    RsaPkcs1(Alg),
    RsaPss(Alg),
    Ecdsa(Alg),
    Unknown,
}

/// A public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key<'a> {
    Rsa { n: &'a [u8], e: &'a [u8] },
    P256(&'a [u8]),
    P384(&'a [u8]),
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Cert<'a> {
    pub tbs: &'a [u8],
    pub sig_alg: SigAlg,
    pub signature: &'a [u8],
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    /// Seconds since 1970.
    pub not_before: i64,
    pub not_after: i64,
    pub key: Key<'a>,
    /// Subject alternative names (DNS).
    pub dns_names: Vec<&'a [u8]>,
    /// Subject alternative names (IP addresses, 4 or 16 bytes).
    pub ip_names: Vec<&'a [u8]>,
    pub common_name: Option<&'a [u8]>,
    pub ca: bool,
}

const RSA_PKCS1_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const RSA_PKCS1_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const RSA_PKCS1_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
const RSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
const RSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const ECDSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
const SAN: &[u8] = &[0x55, 0x1d, 0x11];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const CN: &[u8] = &[0x55, 0x04, 0x03];

fn hash_of(oid: &[u8]) -> Option<Alg> {
    match oid {
        SHA256 => Some(Alg::Sha256),
        SHA384 => Some(Alg::Sha384),
        SHA512 => Some(Alg::Sha512),
        _ => None,
    }
}

fn sig_alg(e: &Element<'_>) -> SigAlg {
    let mut d = e.inner();
    let Some(oid) = d.expect(der::OID) else {
        return SigAlg::Unknown;
    };
    match oid.contents {
        RSA_PKCS1_SHA256 => SigAlg::RsaPkcs1(Alg::Sha256),
        RSA_PKCS1_SHA384 => SigAlg::RsaPkcs1(Alg::Sha384),
        RSA_PKCS1_SHA512 => SigAlg::RsaPkcs1(Alg::Sha512),
        ECDSA_SHA256 => SigAlg::Ecdsa(Alg::Sha256),
        ECDSA_SHA384 => SigAlg::Ecdsa(Alg::Sha384),
        ECDSA_SHA512 => SigAlg::Ecdsa(Alg::Sha512),
        RSA_PSS => {
            // RSASSA-PSS-params: [0] hashAlgorithm; MGF1 and salt are
            // taken to match it (what CAs use).
            let alg = d
                .expect(der::SEQUENCE)
                .and_then(|p| p.inner().optional(0xa0))
                .and_then(|h| h.inner().expect(der::SEQUENCE))
                .and_then(|h| h.inner().expect(der::OID))
                .and_then(|o| hash_of(o.contents));
            alg.map_or(SigAlg::Unknown, SigAlg::RsaPss)
        }
        _ => SigAlg::Unknown,
    }
}

/// Days from 1970-01-01 to a date (proleptic Gregorian).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn time(e: &Element<'_>) -> Option<i64> {
    let s = core::str::from_utf8(e.contents).ok()?;
    let s = s.strip_suffix('Z')?;
    let (year, rest) = match e.tag {
        0x17 => {
            let y: i64 = s.get(..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, s.get(2..)?)
        }
        0x18 => (s.get(..4)?.parse().ok()?, s.get(4..)?),
        _ => return None,
    };
    let n = |i: usize| rest.get(i..i + 2)?.parse::<i64>().ok();
    let (mo, d, h, mi, se) = (n(0)?, n(2)?, n(4)?, n(6)?, n(8).unwrap_or(0));
    Some(days(year, mo, d) * 86_400 + h * 3600 + mi * 60 + se)
}

fn key<'a>(spki: &Element<'a>) -> Key<'a> {
    let mut d = spki.inner();
    let (Some(alg), Some(bits)) = (d.expect(der::SEQUENCE), d.expect(der::BIT_STRING)) else {
        return Key::Unknown;
    };
    let mut a = alg.inner();
    let oid = a.expect(der::OID).map(|o| o.contents);
    let bits = bits.contents.get(1..).unwrap_or(&[]);
    match oid {
        Some(RSA_KEY) => {
            let mut k = Der::new(bits);
            let Some(seq) = k.expect(der::SEQUENCE) else {
                return Key::Unknown;
            };
            let mut s = seq.inner();
            match (s.expect(der::INTEGER), s.expect(der::INTEGER)) {
                (Some(n), Some(e)) => Key::Rsa {
                    n: der::unsigned(n.contents),
                    e: der::unsigned(e.contents),
                },
                _ => Key::Unknown,
            }
        }
        Some(EC_KEY) => match a.expect(der::OID).map(|o| o.contents) {
            Some(P256) => Key::P256(bits),
            Some(P384) => Key::P384(bits),
            _ => Key::Unknown,
        },
        _ => Key::Unknown,
    }
}

fn common_name<'a>(name: &Element<'a>) -> Option<&'a [u8]> {
    let mut rdns = name.inner();
    let mut found = None;
    while let Some(set) = rdns.read() {
        let mut s = set.inner();
        while let Some(atv) = s.read() {
            let mut a = atv.inner();
            if a.expect(der::OID).map(|o| o.contents) == Some(CN) {
                found = a.read().map(|v| v.contents);
            }
        }
    }
    found
}

/// Reads a certificate.
pub fn parse(data: &[u8]) -> Option<Cert<'_>> {
    let cert = Der::new(data).expect(der::SEQUENCE)?;
    let mut c = cert.inner();
    let tbs = c.expect(der::SEQUENCE)?;
    let alg = c.expect(der::SEQUENCE)?;
    let sig = c.expect(der::BIT_STRING)?;
    let mut t = tbs.inner();
    t.optional(0xa0); // version
    t.expect(der::INTEGER)?; // serial
    t.expect(der::SEQUENCE)?; // signature algorithm (again)
    let issuer = t.expect(der::SEQUENCE)?;
    let validity = t.expect(der::SEQUENCE)?;
    let subject = t.expect(der::SEQUENCE)?;
    let spki = t.expect(der::SEQUENCE)?;
    let mut v = validity.inner();
    let not_before = time(&v.read()?)?;
    let not_after = time(&v.read()?)?;
    let mut dns_names = Vec::new();
    let mut ip_names = Vec::new();
    let mut ca = false;
    t.optional(0x81);
    t.optional(0x82);
    if let Some(ext) = t.optional(0xa3) {
        let mut exts = ext.inner().expect(der::SEQUENCE)?.inner();
        while let Some(e) = exts.read() {
            let mut e = e.inner();
            let oid = e.expect(der::OID)?.contents;
            e.optional(der::BOOLEAN);
            let value = e.expect(der::OCTET_STRING)?.contents;
            match oid {
                SAN => {
                    let mut names = Der::new(value).expect(der::SEQUENCE)?.inner();
                    while let Some(n) = names.read() {
                        match n.tag {
                            0x82 => dns_names.push(n.contents),
                            0x87 => ip_names.push(n.contents),
                            _ => {}
                        }
                    }
                }
                BASIC_CONSTRAINTS => {
                    let mut bc = Der::new(value).expect(der::SEQUENCE)?.inner();
                    ca = bc
                        .optional(der::BOOLEAN)
                        .is_some_and(|b| b.contents.first().is_some_and(|&x| x != 0));
                }
                _ => {}
            }
        }
    }
    Some(Cert {
        tbs: tbs.whole,
        sig_alg: sig_alg(&alg),
        signature: sig.contents.get(1..)?,
        issuer: issuer.whole,
        subject: subject.whole,
        not_before,
        not_after,
        key: key(&spki),
        dns_names,
        ip_names,
        common_name: common_name(&subject),
        ca,
    })
}

/// Checks `sig` over `msg` with `key`; for ECDSA `sig` is DER `(r, s)`.
pub fn verify(key: &Key<'_>, alg: SigAlg, msg: &[u8], sig: &[u8]) -> bool {
    let ecdsa = |curve: Option<Curve>, point: &[u8], h: Alg| {
        let Some(curve) = curve else { return false };
        let Some(seq) = Der::new(sig).expect(der::SEQUENCE) else {
            return false;
        };
        let mut s = seq.inner();
        match (s.expect(der::INTEGER), s.expect(der::INTEGER)) {
            (Some(r), Some(sv)) => curve.verify(
                point,
                &h.hash(&[msg]),
                der::unsigned(r.contents),
                der::unsigned(sv.contents),
            ),
            _ => false,
        }
    };
    match (key, alg) {
        (Key::Rsa { n, e }, SigAlg::RsaPkcs1(h)) => {
            rsa::verify_pkcs1(n, e, h, &h.hash(&[msg]), sig)
        }
        (Key::Rsa { n, e }, SigAlg::RsaPss(h)) => rsa::verify_pss(n, e, h, &h.hash(&[msg]), sig),
        (Key::P256(p), SigAlg::Ecdsa(h)) => ecdsa(Curve::p256(), p, h),
        (Key::P384(p), SigAlg::Ecdsa(h)) => ecdsa(Curve::p384(), p, h),
        _ => false,
    }
}

/// Whether a certificate name (`*.example.com` allowed) covers `host`.
pub fn name_matches(pattern: &[u8], host: &str) -> bool {
    let Ok(p) = core::str::from_utf8(pattern) else {
        return false;
    };
    let (p, h) = (p.to_ascii_lowercase(), host.to_ascii_lowercase());
    let (p, h) = (p.trim_end_matches('.'), h.trim_end_matches('.'));
    match p.strip_prefix("*.") {
        Some(rest) => h.split_once('.').is_some_and(|(label, h_rest)| {
            !label.is_empty() && h_rest == rest && rest.contains('.')
        }),
        None => p == h,
    }
}

/// Checks a server's chain (leaf first, as sent) for `host` at `now`
/// (seconds since 1970; `None` when the machine does not know the date,
/// which leaves validity dates unchecked) against trusted roots (DER).
pub fn verify_chain(
    chain: &[&[u8]],
    host: &str,
    now: Option<i64>,
    roots: &[&[u8]],
) -> Result<(), String> {
    let certs: Vec<Cert<'_>> = chain
        .iter()
        .map(|c| parse(c).ok_or_else(|| String::from("a certificate cannot be read")))
        .collect::<Result<_, _>>()?;
    let leaf = certs.first().ok_or("the server sent no certificate")?;
    let ip: Option<[u8; 4]> = {
        let parts: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
        (parts.len() == 4 && host.split('.').count() == 4)
            .then(|| [parts[0], parts[1], parts[2], parts[3]])
    };
    let named = if let Some(ip) = ip {
        leaf.ip_names.contains(&&ip[..])
    } else if leaf.dns_names.is_empty() {
        leaf.common_name.is_some_and(|n| name_matches(n, host))
    } else {
        leaf.dns_names.iter().any(|n| name_matches(n, host))
    };
    if !named {
        return Err(format!("the certificate is not for {host}"));
    }
    let mut at = leaf.clone();
    for _ in 0..8 {
        if let Some(now) = now
            && (now < at.not_before || now > at.not_after)
        {
            return Err(String::from(
                "a certificate in the chain has expired or is not yet valid (is the clock right?)",
            ));
        }
        // A trusted root that signed it ends the chain.
        for r in roots {
            if let Some(root) = parse(r)
                && root.subject == at.issuer
                && verify(&root.key, at.sig_alg, at.tbs, at.signature)
            {
                return Ok(());
            }
        }
        let next = certs
            .iter()
            .skip(1)
            .find(|c| {
                c.subject == at.issuer && c.ca && verify(&c.key, at.sig_alg, at.tbs, at.signature)
            })
            .ok_or("the certificate is not signed by a trusted authority")?;
        at = next.clone();
    }
    Err(String::from("the certificate chain is too long"))
}
