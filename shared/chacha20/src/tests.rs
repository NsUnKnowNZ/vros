//! Checks against RFC 8439's test vectors (§2.3.2 block function, §2.4.2
//! encryption) and a longer vector produced with OpenSSL 3.0's `chacha20`
//! cipher (`openssl enc -chacha20`), which takes the 32-bit block counter
//! (little-endian) followed by the 96-bit nonce as its IV.

extern crate std;

use super::{Rng, apply_keystream, block};
use std::vec::Vec;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn rfc_key() -> [u8; 32] {
    core::array::from_fn(|i| i as u8)
}

#[test]
fn rfc8439_block_function() {
    let nonce = [0, 0, 0, 0x09, 0, 0, 0, 0x4a, 0, 0, 0, 0];
    let expected = hex(concat!(
        "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e",
        "d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
    ));
    assert_eq!(block(&rfc_key(), 1, &nonce).to_vec(), expected);
}

#[test]
fn rfc8439_encryption() {
    let nonce = [0, 0, 0, 0, 0, 0, 0, 0x4a, 0, 0, 0, 0];
    let mut data = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
    apply_keystream(&rfc_key(), 1, &nonce, &mut data);
    let expected = hex(concat!(
        "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0b",
        "f91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d8",
        "07ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736",
        "5af90bbf74a35be6b40b8eedf2785e42874d"
    ));
    assert_eq!(data, expected);
}

#[test]
fn openssl_multi_block() {
    let key: [u8; 32] = hex("c0ffee00112233445566778899aabbccddeeff0102030405060708090a0b0c0d")
        .try_into()
        .unwrap();
    let nonce: [u8; 12] = hex("a1b2c3d4e5f6071829303132").try_into().unwrap();
    let mut data = [0u8; 300];
    apply_keystream(&key, 7, &nonce, &mut data);
    let expected = hex(concat!(
        "c9302c2b01c3b5f5a64f1e80181c500f03850d9ea6b04f15314a0821a8fa4c41",
        "11d40d0221a95a5e113b97844c177565d366640dd35bfbbcdc9bc5e21bddf7f3",
        "8e577fb12f5d9335dca43e016556628cb5b5c14424a9635b609ee17286298a0a",
        "ce01ec2c8cbc6d730f8385eb85d22385c54cfecc9ca60ddf2feda16cd11a4ddf",
        "3af69a1bdbe3f8e00b7c1b8e6ba514567ad6c490d865458235f561f43c497c1c",
        "d45fc6f3a8381b5766271b633fddf377895b9a555ff6e5eaacfb895ffd45e7dc",
        "04a789b63d0b786a298ad0d42758663cfb3df4b628b3197a6e0d161b7f5b0f3c",
        "6dcaf5f4d0a6c78e53bf91df1473cf73c8e6fa85c07c5a5520ced2d3fba5930b",
        "9f09c64902e872578bbd07028a3fd5c3567026313e9eeddc6f9fd3bd63f3d2f6",
        "79245977c7ea6507f1d03e28"
    ));
    assert_eq!(data.to_vec(), expected);
}

#[test]
fn generator_erases_its_key() {
    let seed = [7u8; 32];
    let mut rng = Rng::new(seed);
    let mut a = [0u8; 100];
    rng.fill(&mut a);
    // The output is ChaCha20 under the seed: block 0's second half, then
    // blocks 1 and 2...
    let zero = [0u8; 12];
    let b0 = block(&seed, 0, &zero);
    assert_eq!(a[..32], b0[32..]);
    assert_eq!(a[32..96], block(&seed, 1, &zero));
    assert_eq!(a[96..], block(&seed, 2, &zero)[..4]);
    // ...and the key is now block 0's first half.
    let next: [u8; 32] = b0[..32].try_into().unwrap();
    let mut b = [0u8; 16];
    rng.fill(&mut b);
    assert_eq!(b, block(&next, 0, &zero)[32..48]);
    assert_ne!(a[..16], b);
}

#[test]
fn reseed_changes_the_stream() {
    let mut a = Rng::new([1; 32]);
    let mut b = Rng::new([1; 32]);
    b.reseed(&[0; 32]);
    let (mut x, mut y) = ([0u8; 32], [0u8; 32]);
    a.fill(&mut x);
    b.fill(&mut y);
    assert_ne!(x, y);
}
