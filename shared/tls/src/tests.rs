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
    for suite in client::Suite::ALL {
        whole_connection(suite);
    }
}

fn whole_connection(suite: client::Suite) {
    let roots: [&[u8]; 1] = [ROOT];
    let mut c = client::Client::new("vros.test", [5u8; 64], Some(NOW), &roots);
    let mut s = server::Server::new(&[LEAF, INTER], leaf_key(), [9u8; 64]).with_suite(suite);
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
    assert_eq!(c.suite(), suite);
    // More than four AES blocks, and not a whole number of them.
    let long: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
    c.received(&s.data(&long)).unwrap();
    assert_eq!(c.take_plain(), long);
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

#[test]
fn sha2_fips_180() {
    let m448: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    let m896: &[u8] = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
    let million = alloc::vec![b'a'; 1_000_000];
    // FIPS 180-4's examples (and the same messages for the other sizes).
    let cases: [(&[u8], &str, &str, &str); 5] = [
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
        ),
        (
            m448,
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b",
            "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c33596fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445",
        ),
        (
            m896,
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            "09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039",
            "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909",
        ),
        (
            &million,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
            "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985",
            "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b",
        ),
    ];
    for (msg, h256, h384, h512) in cases {
        assert_eq!(sha2::sha256(&[msg]).to_vec(), hex(h256));
        assert_eq!(sha2::sha384(&[msg]).to_vec(), hex(h384));
        assert_eq!(sha2::sha512(&[msg]).to_vec(), hex(h512));
    }
    // Every length from 0 to 300 (all the ways the padding falls), each
    // message given in three parts; the hash of all the hashes is the
    // one Python's hashlib gives for the same messages.
    let mut all = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..=300usize {
        let msg: Vec<u8> = (0..n).map(|i| (i * 7 + n) as u8).collect();
        let (a, rest) = msg.split_at(n / 3);
        let (b, c) = rest.split_at(rest.len() / 2);
        assert_eq!(sha2::sha256(&[a, b, c]), sha2::sha256(&[&msg]));
        assert_eq!(sha2::sha512(&[a, b, c]), sha2::sha512(&[&msg]));
        all.0.extend_from_slice(&sha2::sha256(&[a, b, c]));
        all.1.extend_from_slice(&sha2::sha384(&[a, b, c]));
        all.2.extend_from_slice(&sha2::sha512(&[a, b, c]));
    }
    assert_eq!(
        sha2::sha256(&[&all.0]).to_vec(),
        hex("60d63ff40b5558727a9b786ac0be9300f7ca58fd9ddd3b2f3681b369018a87dc")
    );
    assert_eq!(
        sha2::sha384(&[&all.1]).to_vec(),
        hex(
            "022ac2b92dcdb9358b044b9475cd22bacae49d2510f5493370847b4c61050cacc2325d1d80119adbc3ca9eaa7ecd3de7"
        )
    );
    assert_eq!(
        sha2::sha512(&[&all.2]).to_vec(),
        hex(
            "e1f2f7d5d8fc48db06ec2a0eed639593f549caffa40245747258761214a3ec07134903fde52ace6cfae161a82097ba01f33a97d48dd6a80d4521d96d7401357e"
        )
    );
}

#[test]
fn x25519_rfc7748() {
    let arr = |s: &str| -> [u8; 32] { hex(s).try_into().unwrap() };
    // RFC 7748 §5.2, the two single vectors.
    assert_eq!(
        x25519::x25519(
            &arr("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"),
            &arr("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c"),
        ),
        arr("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")
    );
    assert_eq!(
        x25519::x25519(
            &arr("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d"),
            &arr("e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493"),
        ),
        arr("95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957")
    );
    // The same section's loop: k and u start as 9; after one round and
    // after a thousand.
    let mut k = x25519::BASE;
    let mut u = x25519::BASE;
    for i in 1..=1000 {
        let next = x25519::x25519(&k, &u);
        u = k;
        k = next;
        if i == 1 {
            assert_eq!(
                k,
                arr("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")
            );
        }
    }
    assert_eq!(
        k,
        arr("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51")
    );
    // §6.1: two sides come to the same secret.
    let a = arr("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b = arr("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let a_pub = x25519::public(&a);
    let b_pub = x25519::public(&b);
    assert_eq!(
        a_pub,
        arr("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
    assert_eq!(
        b_pub,
        arr("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
    );
    let shared = arr("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
    assert_eq!(x25519::x25519(&a, &b_pub), shared);
    assert_eq!(x25519::x25519(&b, &a_pub), shared);
    // Points of small order give zero (the client refuses that), and a
    // u of p or more counts modulo p.
    assert_eq!(x25519::x25519(&a, &[0u8; 32]), [0u8; 32]);
    let mut one = [0u8; 32];
    one[0] = 1;
    assert_eq!(x25519::x25519(&a, &one), [0u8; 32]);
    let p_plus_9 = arr("f6ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f");
    assert_eq!(x25519::x25519(&a, &p_plus_9), a_pub);
}

#[test]
fn aes_steps_match_the_plain_ones() {
    use aes::plain;
    // 64 bytes that hold every value over four rounds of the test.
    for round in 0..4u32 {
        let mut bytes = [0u8; 64];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i as u32 + 64 * round) as u8 ^ (round as u8).wrapping_mul(0x5b);
        }
        assert_eq!(plain::sliced(&bytes, 0), bytes, "to planes and back");
        let subbed = plain::sliced(&bytes, 1);
        for (i, b) in bytes.iter().enumerate() {
            assert_eq!(subbed[i], plain::sbox(*b), "S-box of {b:#x}");
        }
        let shifted = plain::sliced(&bytes, 2);
        let mixed = plain::sliced(&bytes, 3);
        for (n, block) in bytes.as_chunks::<16>().0.iter().enumerate() {
            assert_eq!(shifted[16 * n..16 * n + 16], plain::shift_rows(block));
            assert_eq!(mixed[16 * n..16 * n + 16], plain::mix_columns(block));
        }
    }
    assert_eq!(plain::sbox(0x00), 0x63);
    assert_eq!(plain::sbox(0x53), 0xed);
    // The product of polynomials, against the plain one.
    let mut x = 0x0123_4567_89ab_cdefu64;
    for _ in 0..200 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let y = x.rotate_left(29) ^ 0xdead_beef_0bad_f00d;
        assert_eq!(plain::clmul_fast(x, y), plain::clmul(x, y));
    }
    assert_eq!(
        plain::clmul_fast(u64::MAX, u64::MAX),
        plain::clmul(u64::MAX, u64::MAX)
    );
}

#[test]
fn aes_fips_197_and_gcm() {
    let block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
    // FIPS 197, appendix C.1 and C.3.
    let key128: Vec<u8> = (0..16).collect();
    let key256: Vec<u8> = (0..32).collect();
    assert_eq!(
        aes::Aes::new(&key128).unwrap().encrypt(&block).to_vec(),
        hex("69c4e0d86a7b0430d8cdb78070b4c55a")
    );
    assert_eq!(
        aes::Aes::new(&key256).unwrap().encrypt(&block).to_vec(),
        hex("8ea2b7ca516745bfeafc49904b496089")
    );
    assert!(aes::Aes::new(&[0u8; 24]).is_none());
    // The GCM specification's test cases 1, 2, 4 and 16.
    let zero = aes::Gcm::new(&[0u8; 16]).unwrap();
    assert_eq!(
        zero.seal(&[0u8; 12], &[], &[]),
        hex("58e2fccefa7e3061367f1d57a4e7455a")
    );
    assert_eq!(
        zero.seal(&[0u8; 12], &[], &[0u8; 16]),
        hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf")
    );
    let iv: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
    let plain = hex(
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
    );
    let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let k = hex("feffe9928665731c6d6a8f9467308308");
    let sealed = aes::Gcm::new(&k).unwrap().seal(&iv, &aad, &plain);
    assert_eq!(
        sealed,
        hex(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47"
        )
    );
    let mut k2 = k.clone();
    k2.extend_from_slice(&k);
    let g2 = aes::Gcm::new(&k2).unwrap();
    let sealed2 = g2.seal(&iv, &aad, &plain);
    assert_eq!(
        sealed2,
        hex(
            "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f66276fc6ece0f4e1768cddf8853bb2d551b"
        )
    );
    assert_eq!(g2.open(&iv, &aad, &sealed2), Some(plain.clone()));
    // One bit changed anywhere: refused.
    for at in [0, 30, sealed2.len() - 1] {
        let mut bad = sealed2.clone();
        bad[at] ^= 1;
        assert_eq!(g2.open(&iv, &aad, &bad), None);
    }
    assert_eq!(g2.open(&iv, &aad[1..], &sealed2), None);
    assert_eq!(g2.open(&iv, &aad, &sealed2[..10]), None);
    // Every length from 0 to 199 with both key sizes; the SHA-256 of
    // all the outputs is the one the Python `cryptography` package
    // gives for the same keys, nonces and texts.
    for (key, want) in [
        (
            &key128,
            "ea7cefea879a304645ebbbc3e9b9952faee5a00907c93bcd43b7c5c98b9ace55",
        ),
        (
            &key256,
            "2b557dd74e8c6bd31d451320728ab8a04899545446021fdef3769a7f0707d3e9",
        ),
    ] {
        let g = aes::Gcm::new(key).unwrap();
        let mut all = Vec::new();
        for n in 0..200usize {
            let pt: Vec<u8> = (0..n).map(|i| (i * 3 + n) as u8).collect();
            let aad: Vec<u8> = (0..n % 23).map(|i| (i * 5 + n) as u8).collect();
            let mut nonce = [0u8; 12];
            for (i, b) in nonce.iter_mut().enumerate() {
                *b = (n + i) as u8;
            }
            let sealed = g.seal(&nonce, &aad, &pt);
            assert_eq!(g.open(&nonce, &aad, &sealed), Some(pt));
            all.extend_from_slice(&sealed);
        }
        assert_eq!(sha2::sha256(&[&all]).to_vec(), hex(want));
    }
}
