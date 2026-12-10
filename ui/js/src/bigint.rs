//! Whole numbers of any size (ECMA-262 §6.1.6.2): the arithmetic on
//! [`BigInt`]'s sign and magnitude. Stage J1 has reading, writing,
//! comparing, adding, subtracting and multiplying; division, powers
//! and the bit operators come with stage J2.

use crate::heap::BigInt;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

fn trimmed(mut magnitude: Vec<u32>) -> Vec<u32> {
    while magnitude.last() == Some(&0) {
        magnitude.pop();
    }
    magnitude
}

fn make(negative: bool, magnitude: Vec<u32>) -> BigInt {
    let magnitude = trimmed(magnitude);
    BigInt {
        negative: negative && !magnitude.is_empty(),
        magnitude,
    }
}

pub fn from_u64(v: u64) -> BigInt {
    make(false, alloc::vec![v as u32, (v >> 32) as u32])
}

/// `magnitude * by + add`, in place.
fn mul_small(magnitude: &mut Vec<u32>, by: u32, add: u32) {
    let mut carry = u64::from(add);
    for piece in magnitude.iter_mut() {
        let v = u64::from(*piece) * u64::from(by) + carry;
        *piece = v as u32;
        carry = v >> 32;
    }
    if carry != 0 {
        magnitude.push(carry as u32);
    }
}

/// Divides in place; the remainder.
fn div_small(magnitude: &mut Vec<u32>, by: u32) -> u32 {
    let mut rem = 0u64;
    for piece in magnitude.iter_mut().rev() {
        let v = rem << 32 | u64::from(*piece);
        *piece = (v / u64::from(by)) as u32;
        rem = v % u64::from(by);
    }
    while magnitude.last() == Some(&0) {
        magnitude.pop();
    }
    rem as u32
}

/// The digits of a literal in a radix (no sign, no prefix, no `n`).
pub fn from_digits(digits: &[u16], radix: u32) -> Option<BigInt> {
    if digits.is_empty() {
        return None;
    }
    let mut magnitude = Vec::new();
    for &u in digits {
        let d = char::from_u32(u32::from(u))?.to_digit(radix)?;
        mul_small(&mut magnitude, radix, d);
    }
    Some(make(false, magnitude))
}

/// The BigInt a string spells (`StringToBigInt`, §7.1.14): white space
/// around, a sign before decimal digits, or `0x`, `0o`, `0b` digits.
/// The empty string is zero.
pub fn parse(units: &[u16]) -> Option<BigInt> {
    let t = crate::vm::trim(units);
    if t.is_empty() {
        return Some(BigInt::default());
    }
    if t.len() > 2 && t[0] == u16::from(b'0') {
        let radix = match u8::try_from(t[1]).ok()? {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            return from_digits(&t[2..], radix);
        }
    }
    let (negative, digits) = match t[0] {
        0x2D => (true, &t[1..]),
        0x2B => (false, &t[1..]),
        _ => (false, t),
    };
    let n = from_digits(digits, 10)?;
    Some(make(negative, n.magnitude))
}

pub fn to_string(b: &BigInt, radix: u32) -> String {
    if b.magnitude.is_empty() {
        return "0".into();
    }
    let mut magnitude = b.magnitude.clone();
    let mut digits = Vec::new();
    while !magnitude.is_empty() {
        let d = div_small(&mut magnitude, radix);
        digits.push(char::from_digit(d, radix).unwrap_or('0'));
    }
    if b.negative {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

fn compare_magnitude(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

pub fn compare(a: &BigInt, b: &BigInt) -> Ordering {
    match (a.negative, b.negative) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => compare_magnitude(&a.magnitude, &b.magnitude),
        (true, true) => compare_magnitude(&b.magnitude, &a.magnitude),
    }
}

pub fn equal(a: &BigInt, b: &BigInt) -> bool {
    a.negative == b.negative && a.magnitude == b.magnitude
}

/// The nearest number (`Number(bigint)`).
pub fn to_f64(b: &BigInt) -> f64 {
    // Through the decimal text: correctly rounded, and BigInts turned
    // into numbers are rarely long.
    to_string(b, 10).parse().unwrap_or(f64::NAN)
}

/// How a BigInt stands to a number; `None` against NaN.
pub fn compare_number(b: &BigInt, n: f64) -> Option<Ordering> {
    if n.is_nan() {
        return None;
    }
    if n == f64::INFINITY {
        return Some(Ordering::Less);
    }
    if n == f64::NEG_INFINITY {
        return Some(Ordering::Greater);
    }
    // Against the whole part first; the fraction decides a tie.
    let whole = n.trunc();
    let w = from_f64(whole)?;
    Some(compare(b, &w).then_with(|| {
        if n > whole {
            Ordering::Less
        } else if n < whole {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }))
}

/// The BigInt of a whole number (`BigInt(number)`); `None` if it has
/// a fraction or is not finite.
pub fn from_f64(n: f64) -> Option<BigInt> {
    if !n.is_finite() || n.trunc() != n {
        return None;
    }
    let bits = n.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7FF) as i32;
    if exponent == 0 {
        return Some(BigInt::default());
    }
    let mantissa = (bits & ((1 << 52) - 1)) | 1 << 52;
    let shift = exponent - 1075;
    let magnitude = if shift <= 0 {
        let v = mantissa >> (-shift).min(63);
        alloc::vec![v as u32, (v >> 32) as u32]
    } else {
        let mut m = alloc::vec![0u32; (shift / 32) as usize];
        let v = u128::from(mantissa) << (shift % 32);
        m.extend([v as u32, (v >> 32) as u32, (v >> 64) as u32]);
        m
    };
    Some(make(n < 0.0, magnitude))
}

fn add_magnitude(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (i, &piece) in long.iter().enumerate() {
        let v = u64::from(piece) + u64::from(short.get(i).copied().unwrap_or(0)) + carry;
        out.push(v as u32);
        carry = v >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}

/// `a - b` where `a` is not the smaller.
fn sub_magnitude(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, &piece) in a.iter().enumerate() {
        let v = i64::from(piece) - i64::from(b.get(i).copied().unwrap_or(0)) - borrow;
        out.push(v as u32);
        borrow = i64::from(v < 0);
    }
    out
}

pub fn negate(a: &BigInt) -> BigInt {
    make(!a.negative, a.magnitude.clone())
}

pub fn add(a: &BigInt, b: &BigInt) -> BigInt {
    if a.negative == b.negative {
        return make(a.negative, add_magnitude(&a.magnitude, &b.magnitude));
    }
    match compare_magnitude(&a.magnitude, &b.magnitude) {
        Ordering::Equal => BigInt::default(),
        Ordering::Greater => make(a.negative, sub_magnitude(&a.magnitude, &b.magnitude)),
        Ordering::Less => make(b.negative, sub_magnitude(&b.magnitude, &a.magnitude)),
    }
}

pub fn sub(a: &BigInt, b: &BigInt) -> BigInt {
    add(a, &negate(b))
}

pub fn mul(a: &BigInt, b: &BigInt) -> BigInt {
    let mut out = alloc::vec![0u32; a.magnitude.len() + b.magnitude.len()];
    for (i, &x) in a.magnitude.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.magnitude.iter().enumerate() {
            let v = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = v as u32;
            carry = v >> 32;
        }
        out[i + b.magnitude.len()] = carry as u32;
    }
    make(a.negative != b.negative, out)
}
