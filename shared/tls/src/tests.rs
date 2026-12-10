use super::*;
use alloc::vec::Vec;

fn hex(s: &str) -> Vec<u8> {
    let s: alloc::string::String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

#[test]
fn poly1305_rfc8439() {
    // RFC 8439 §2.5.2.
    let key: [u8; 32] = hex("85:d6:be:78:57:55:6d:33:7f:44:52:fe:42:d5:06:a8:01:03:80:8a:fb:0d:b2:fd:4a:bf:f6:af:41:49:f5:1b")
        .try_into()
        .unwrap();
    let tag = aead::poly1305(&key, b"Cryptographic Forum Research Group");
    assert_eq!(
        tag.to_vec(),
        hex("a8:06:1d:c1:30:51:36:c6:c2:2b:8b:af:0c:01:27:a9")
    );
}

#[test]
fn chacha20_poly1305_rfc8439() {
    // RFC 8439 §2.8.2.
    let key: [u8; 32] = hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
        .try_into()
        .unwrap();
    let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
    let aad = hex("50515253c0c1c2c3c4c5c6c7");
    let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let mut data = plain.to_vec();
    aead::seal(&key, &nonce, &aad, &mut data);
    let n = plain.len();
    assert_eq!(
        data[n..].to_vec(),
        hex("1a:e1:0b:59:4f:09:e2:6a:7e:90:2e:cb:d0:60:06:91")
    );
    assert_eq!(data[..4].to_vec(), hex("d31a8d34"));
    assert!(aead::open(&key, &nonce, &aad, &mut data));
    assert_eq!(&data[..], &plain[..]);
    let mut bad = data.clone();
    aead::seal(&key, &nonce, &aad, &mut bad);
    bad[3] ^= 1;
    assert!(!aead::open(&key, &nonce, &aad, &mut bad));
}

#[test]
fn hkdf_rfc5869() {
    // RFC 5869 test case 1.
    let a = hash::Alg::Sha256;
    let prk = a.extract(&hex("000102030405060708090a0b0c"), &[0x0b; 22]);
    assert_eq!(
        prk,
        hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5")
    );
    let okm = a.expand(&prk, &hex("f0f1f2f3f4f5f6f7f8f9"), 42);
    assert_eq!(
        okm,
        hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
    );
}

// Made with Python `cryptography` (dev only) over MSG.
const MSG: &[u8] = b"vros tls test message";
const RSA_N: &str = "d6d2960b0f257a0feb94b801e61ec803f8b8b937b1c162ac65fe18258b9caf27b3a003e2d1a33a10617f83e57926c67d80c472d918ab377e46df46291fb8d1430cde28127d15b876d05d2d581e2848dc1cf272ccab4b38fbf33f74c47d0e87e8e7b27798011d77b4f3836be058e5f7ed4c075a450ffc427e553ceaafd440e4ef27122e21d4376fdde2db482920a6d7986119c42758759d7779e8cf0d93f791e1d6da3b73904fa6cd0aa741001798b19a5747150f046b06315a881cc0d6dba83dc5e2ae9d84ef45061a2a3a98b13e568f6964f00ee74f1b42c379b580d66e413b6ade9d7ecfecd4f0eeb82cb74018937aa7d51e02e509121f14858ee60de96683";
const RSA_PKCS1_SHA256: &str = "3996802a7c9e0fcd8fb329ed1a6c4440077ab4931e75723ff26c546021da6379c686d41001bd183e3859cd5c898e608cc3e19f837b8512690af9fa68320ffcd2956db97705c8fc47f0f7c472451f30ef69856b523b91f419dfa55c403a0490af90a32eecb5cc1fdf07cd1edcffadd21e38e8612e8ad81d67ad2ede05b260c6e74a6ed7e95f81123fe5517e3daf7148817231fea3fe5a492b1aa7c3285078f4c57a834bfefd78cda47ba1113866fb0e2201caa18c432edafb0fd2c647defba755686781a74d602aac23d6d3d822f12eaa47d402c47c9f703c2ea37fb801bdd95549674d36ee45af1cc41b7e5b28b8d37c9e31a0364228e8eeb318992ffdb1d3a0";
const RSA_PSS_SHA256: &str = "d1cca6d310f9b553fdeddb69d6652d513574df6c15ddc14a9317cd6ebd88e27721dc50dd7c50e3571c43a0d24b5a71d4f7a7bff3dfc55e732de2c523b6ded46e2c071f468132eb546da827cbacef7b23b1cef386be520edaa5658cc9c4ae2fbb2651693259752e58073a3b0ff3525079cf8009ee46a52e4355c77ebb0896ae60df6cf582324c22e835cfbb5f88a58a40ab6414da47162ffafbcf80ca88d108a0a148683e6780b677ae6c41e304cf3c616434c8c8998981c5bceb889fc0b6beedb874b0d7ba1cf2654d5aa5e4ba288d1014bae7aef8a928246c457d2c94feadd395eae1c2fc5e6c58612edc6fdeb15d94ae5e56c078576816543a266415044852";
const RSA3_N: &str = "aa3b278688529753697c66c704cd58b5cdca264e1c7f2d8e17ba4a5a23558b1ae684291c43d56d886aa00c16f4e76b6036b0caf1ea88219a454715872034b0e962c1e9a8562858f9fcb6b81758c3faddc68307613313e2d3051fff789e631941276277389d7d2b2f4cdd9f6ac012dfb7d955d8265cd290cf9c775574c079246c84dc1911bb3894c167d5c27f9d3051bd312592a332d6a86c2d3f88e2eb072c69c3973973d866c88fcd4a8261ff179e8050885420355f6166d0cfe72d104aa55614d54cc6fbc19c612425a053391ac1f5ffe3a306c032f58f26cfe34d28f48399c5d892c7b35271baf7c9a1c94ab74bd32a27508c9e5954fb414a31e7995fc2833e1889f321e8cb39e8186e6e9a523d89a0d5d12d547930d2e522914e5b153fc9d8a4bd9ca0d0afc2bce8ef94df5ffca7a1cfeed57f16a8ddc14073ce9c538a80e0bd3832c61621f674845f76b2c0bbc375c0cc1b997bd9131e283bf897c71c1b7249e2cead54773ac3acb55264c306a32b442d3d7d9a13045f1ccbc7457d6d67";
const RSA3_PSS_SHA384: &str = "7e2465284c4b5bcaa883477cad73a4111801bd5be6c197cd6804ab011916f4dace308e218c69ee335890e8778001904ba5560b360e4c94930285d621aebc11763406c4115c6f6a1babdeda90e0112959a2865fa5767675d41564d87226d19b9ba0c1065cfe4d05cfadc4096ef33c4ae4080f074880644a2de021bcaf59a7a80de6ff1f0ca89d9f34de8b88603d407a8f598410d1a8de74758b5bec2d20dcc9fb5760f24e286d85ca818acfe8af4bb84dfa99b114248e0d73d6559e5d645999d7288604bc681f05af8ae68751cb1331a71853c16e9877d779b0b97911edbae247731e0115f078145a4372573d13bd09a5087fe346e4ce6e8fecf7f38a96f4550fe34af63a256d3a35ae8a4cc67303f4f7492ad74396c1a144e4927327a442876fed964834d8923bb87d1906fc9b5b236455e43d8fd64da889836c45deb346212ce2d20ea861fac8041d3df4aee20c0d3f4f8800bd1101ac3189b613d4c07ebe85339c7d440e138f47cbc8307a59b45ac9ccd065bb79b54cc44945194fb5c76b24";
const P256_KEY: &str = "049d813596af199119597157f51fa391b68ba5090d73216aaeb7dcd0e90ba38b85cf3ec47f3d379d8cc27843885d7aec0f43207ccc320b41141c18453a3a2e0756";
const P256_R: &str = "15f8d748a0a54d6026724fa603b6c5133612922341bc403e5a722f8d59cb8526";
const P256_S: &str = "63199ef7d9caef70ef64cfaae0d485035e0d30f48ced066c3d15a0c00041547b";
const P384_KEY: &str = "046bf43903a3417710fe7ae1a208c03f0fdda4d1e738f39a3b0dc32f5df12af8c883750ad3de1c5912b286b9ca304a938db52ec3ac6042f9fa7eaeef8998e4f3bac4705835be3ea0097d769d15a98f66007c3a4a66b248cbe56bb101f77d77f59c";
const P384_R: &str = "d80725ddfe2eaf2be052b3d3a8455de9e163f41cfad88dad8c198660daea75b7caa13654e8c019c5b7f591cf5293b838";
const P384_S: &str = "d0c8df8a9cc073af2f3530d2f3a575819c8b1766f8bb5be66a987f9b2426515ca528bb242732dc0c59f18b52cea74781";
const P256_384_KEY: &str = "0491936e0d5bb397012c4bf919a4a6c9e0c8e1e3d51af9a868071c0faad83722890e7335d03b5a0f503dae845d87cb4d2ff273ffbf6688bb052fd8f244176133bc";
const P256_384_R: &str = "b6559c89dc1bdca16df6bda0f8eef17b2346b903ce26a3b1ad800383bbed288a";
const P256_384_S: &str = "975b967edf978f03ccb5c25bdb6151e24d7815348fe84720f76b566cf531a911";

#[test]
fn rsa_signatures() {
    let e = [1u8, 0, 1];
    let h = hash::Alg::Sha256.hash(&[MSG]);
    let n = hex(RSA_N);
    assert!(rsa::verify_pkcs1(
        &n,
        &e,
        hash::Alg::Sha256,
        &h,
        &hex(RSA_PKCS1_SHA256)
    ));
    assert!(rsa::verify_pss(
        &n,
        &e,
        hash::Alg::Sha256,
        &h,
        &hex(RSA_PSS_SHA256)
    ));
    let mut bad = hex(RSA_PKCS1_SHA256);
    bad[100] ^= 4;
    assert!(!rsa::verify_pkcs1(&n, &e, hash::Alg::Sha256, &h, &bad));
    assert!(!rsa::verify_pkcs1(
        &n,
        &e,
        hash::Alg::Sha256,
        &h,
        &hex(RSA_PSS_SHA256)
    ));
    let h384 = hash::Alg::Sha384.hash(&[MSG]);
    assert!(rsa::verify_pss(
        &hex(RSA3_N),
        &e,
        hash::Alg::Sha384,
        &h384,
        &hex(RSA3_PSS_SHA384)
    ));
    assert!(!rsa::verify_pss(
        &hex(RSA3_N),
        &e,
        hash::Alg::Sha384,
        &h,
        &hex(RSA3_PSS_SHA384)
    ));
}

#[test]
fn ecdsa_signatures() {
    let p256 = ec::Curve::p256().unwrap();
    let p384 = ec::Curve::p384().unwrap();
    let h256 = hash::Alg::Sha256.hash(&[MSG]);
    let h384 = hash::Alg::Sha384.hash(&[MSG]);
    assert!(p256.verify(&hex(P256_KEY), &h256, &hex(P256_R), &hex(P256_S)));
    assert!(!p256.verify(&hex(P256_KEY), &h384, &hex(P256_R), &hex(P256_S)));
    assert!(p256.verify(
        &hex(P256_384_KEY),
        &h384,
        &hex(P256_384_R),
        &hex(P256_384_S)
    ));
    assert!(p384.verify(&hex(P384_KEY), &h384, &hex(P384_R), &hex(P384_S)));
    let mut s = hex(P384_S);
    s[10] ^= 1;
    assert!(!p384.verify(&hex(P384_KEY), &h384, &hex(P384_R), &s));
    let mut key = hex(P256_KEY);
    key[40] ^= 1;
    assert!(!p256.verify(&key, &h256, &hex(P256_R), &hex(P256_S)));
}

// A test chain made with Python `cryptography` (dev only): an RSA root,
// a P-384 intermediate it signed (PKCS #1), a P-256 leaf for
// `vros.test`, `*.vros.test` and 10.0.2.2 the intermediate signed (ECDSA SHA-384),
// and an RSA leaf `pss.vros.test` the root signed with PSS. Valid
// 2025-2035.
const ROOT: &[u8] = include_bytes!("testdata/root.der");
const INTER: &[u8] = include_bytes!("testdata/inter.der");
const LEAF: &[u8] = include_bytes!("testdata/leaf.der");
const PSS: &[u8] = include_bytes!("testdata/pss.der");
/// 2026-12-10.
const NOW: i64 = 1_796_860_800;

#[test]
fn certificates() {
    let leaf = x509::parse(LEAF).unwrap();
    assert_eq!(leaf.dns_names.len(), 2);
    assert!(!leaf.ca);
    assert_eq!(leaf.not_before, 1_735_689_600);
    assert!(matches!(leaf.key, x509::Key::P256(_)));
    assert!(x509::parse(INTER).unwrap().ca);
    assert!(x509::name_matches(b"*.vros.test", "www.vros.test"));
    assert!(!x509::name_matches(b"*.vros.test", "a.b.vros.test"));
    assert!(!x509::name_matches(b"*.test", "vros.test"));
    x509::verify_chain(&[LEAF, INTER], "vros.test", Some(NOW), &[ROOT]).unwrap();
    x509::verify_chain(&[LEAF, INTER], "WWW.vros.test", Some(NOW), &[ROOT]).unwrap();
    x509::verify_chain(&[PSS], "pss.vros.test", Some(NOW), &[ROOT]).unwrap();
    x509::verify_chain(&[LEAF, INTER], "10.0.2.2", Some(NOW), &[ROOT]).unwrap();
    assert!(x509::verify_chain(&[LEAF, INTER], "10.0.2.3", Some(NOW), &[ROOT]).is_err());
    assert!(x509::verify_chain(&[LEAF, INTER], "other.test", Some(NOW), &[ROOT]).is_err());
    assert!(x509::verify_chain(&[LEAF], "vros.test", Some(NOW), &[ROOT]).is_err());
    assert!(x509::verify_chain(&[LEAF, INTER], "vros.test", Some(NOW), &[]).is_err());
    assert!(x509::verify_chain(&[LEAF, INTER], "vros.test", Some(2_100_000_000), &[ROOT]).is_err());
    x509::verify_chain(&[LEAF, INTER], "vros.test", None, &[ROOT]).unwrap();
    let mut bad = LEAF.to_vec();
    let at = bad.len() - 70;
    bad[at] ^= 1;
    assert!(x509::verify_chain(&[&bad, INTER], "vros.test", Some(NOW), &[ROOT]).is_err());
}

/// Every root `web` carries (Mozilla's list, packages/web/roots.bin)
/// reads, has a key this client checks (all but the one P-521 root,
/// e-Szigno TLS Root CA 2023), and (where its own signature uses a hash
/// still accepted) verifies its self-signature.
#[test]
fn web_roots() {
    let mut data: &[u8] = include_bytes!("../../../packages/web/roots.bin");
    let (mut n, mut checked, mut unsupported) = (0, 0, 0);
    while !data.is_empty() {
        let e = der::Der::new(data).read().expect("a root does not read");
        data = &data[e.whole.len()..];
        let c = x509::parse(e.whole).expect("a root is not a certificate");
        if matches!(c.key, x509::Key::Unknown) {
            unsupported += 1;
        } else if c.sig_alg != x509::SigAlg::Unknown {
            assert!(
                x509::verify(&c.key, c.sig_alg, c.tbs, c.signature),
                "root {n}: self-signature does not verify"
            );
            checked += 1;
        }
        n += 1;
    }
    assert!(
        n > 100 && checked > 90 && unsupported <= 1,
        "{n} roots, {checked} checked, {unsupported} unsupported"
    );
}

/// The key of `testdata/leaf.der` (tools/m16/test-tls.key: a test key,
/// in the repository on purpose).
const LEAF_KEY: &str = "c9d81d6bc309828ff2b06b19042e665527b9731f43602334db1d5f9b365bb622";

fn leaf_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    k.copy_from_slice(&hex(LEAF_KEY));
    k
}

#[test]
fn ecdsa_signing_for_the_test_server() {
    let c = ec::Curve::p256().unwrap();
    let h = hash::Alg::Sha256.hash(&[MSG]);
    let mut k = [7u8; 32];
    k[0] = 1;
    let (r, s) = c.sign(&leaf_key(), &h, &k).unwrap();
    let leaf = x509::parse(LEAF).unwrap();
    let x509::Key::P256(point) = leaf.key else {
        panic!("the leaf's key")
    };
    assert!(c.verify(point, &h, &r, &s));
    let other = hash::Alg::Sha256.hash(&[b"another message"]);
    assert!(!c.verify(point, &other, &r, &s));
}

/// The client against the test server: a whole handshake, data both
/// ways, a key update, and the close.
#[test]
fn a_whole_connection_with_the_test_server() {
    let roots: [&[u8]; 1] = [ROOT];
    let mut c = client::Client::new("vros.test", [5u8; 64], Some(NOW), &roots);
    let mut s = server::Server::new(&[LEAF, INTER], leaf_key(), [9u8; 64]);
    let hello = s.hello(&c.take_output()).unwrap();
    let mut flight = s.send_hello(&hello);
    for make in [
        server::Server::extensions,
        server::Server::certificate,
        server::Server::certificate_verify,
        server::Server::finished,
    ] {
        let m = make(&s);
        flight.extend(s.send(&m));
    }
    s.established();
    // In pieces, as a network delivers it.
    for part in flight.chunks(97) {
        c.received(part).unwrap();
    }
    assert!(c.connected());
    c.send(b"GET / HTTP/1.1\r\n\r\n");
    let got = s.open(&c.take_output()).unwrap();
    assert_eq!(
        got.last().unwrap(),
        &(23, b"GET / HTTP/1.1\r\n\r\n".to_vec())
    );
    c.received(&s.data(b"HTTP/1.1 200 OK\r\n\r\nhello"))
        .unwrap();
    assert_eq!(c.take_plain(), b"HTTP/1.1 200 OK\r\n\r\nhello");
    // The server changes its keys and asks the client to; both still read.
    c.received(&s.key_update(true)).unwrap();
    c.received(&s.data(b"after the update")).unwrap();
    assert_eq!(c.take_plain(), b"after the update");
    c.send(b"more");
    let got = s.open(&c.take_output()).unwrap();
    assert_eq!(got.last().unwrap(), &(23, b"more".to_vec()));
    // close_notify.
    c.received(&s.seal(21, &[1, 0])).unwrap();
    assert!(c.closed());
}

/// What the test server makes possible: every changed message is refused
/// with words, at the step it belongs to.
#[test]
fn changed_handshakes_are_refused() {
    let roots: [&[u8]; 1] = [ROOT];
    let run =
        |change: &dyn Fn(usize, &mut Vec<u8>), host: &str| -> Result<(), alloc::string::String> {
            let mut c = client::Client::new(host, [5u8; 64], Some(NOW), &roots);
            let mut s = server::Server::new(&[LEAF, INTER], leaf_key(), [9u8; 64]);
            let hello = s.hello(&c.take_output()).unwrap();
            c.received(&s.send_hello(&hello))?;
            for (i, make) in [
                server::Server::extensions,
                server::Server::certificate,
                server::Server::certificate_verify,
                server::Server::finished,
            ]
            .iter()
            .enumerate()
            {
                let mut m = make(&s);
                change(i, &mut m);
                c.received(&s.send(&m))?;
            }
            Ok(())
        };
    run(&|_, _| {}, "vros.test").unwrap();
    assert!(
        run(&|_, _| {}, "other.test")
            .unwrap_err()
            .contains("not for other.test")
    );
    // A changed certificate byte: the chain no longer verifies.
    assert!(
        run(
            &|i, m| if i == 1 {
                m[100] ^= 1
            },
            "vros.test"
        )
        .is_err()
    );
    // A changed signature.
    let e = run(
        &|i, m| {
            if i == 2 {
                let at = m.len() - 3;
                m[at] ^= 1;
            }
        },
        "vros.test",
    )
    .unwrap_err();
    assert!(e.contains("signature"), "{e}");
    // A changed Finished.
    let e = run(
        &|i, m| {
            if i == 3 {
                m[10] ^= 1
            }
        },
        "vros.test",
    )
    .unwrap_err();
    assert!(e.contains("Finished"), "{e}");
}
