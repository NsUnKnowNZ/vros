//! Numbers as text, the way JavaScript writes them (ECMA-262
//! Number::toString), and the other way round.

use alloc::format;
use alloc::string::String;

/// The shortest digits that read back as `x` (which is finite and
/// above zero), and the power of ten `n` with `x` = 0.digits × 10^n.
pub fn digits(x: f64) -> (String, i32) {
    // Rust writes the shortest digits that round-trip, as `d.ddde±x`.
    let text = format!("{x:e}");
    let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    (digits, exp.parse::<i32>().unwrap_or(0) + 1)
}

/// `String(x)` for a number.
pub fn to_string(x: f64) -> String {
    if x.is_nan() {
        return String::from("NaN");
    }
    if x == 0.0 {
        return String::from("0");
    }
    if x.is_infinite() {
        return String::from(if x > 0.0 { "Infinity" } else { "-Infinity" });
    }
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    let (d, n) = digits(x.abs());
    let k = d.len() as i32;
    if k <= n && n <= 21 {
        out.push_str(&d);
        for _ in 0..n - k {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        out.push_str(&d[..n as usize]);
        out.push('.');
        out.push_str(&d[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..-n {
            out.push('0');
        }
        out.push_str(&d);
    } else {
        out.push_str(&d[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&d[1..]);
        }
        out.push('e');
        out.push(if n > 0 { '+' } else { '-' });
        out.push_str(&format!("{}", (n - 1).abs()));
    }
    out
}

/// Digits in base `radix` as digits in base ten: a BigInt literal's
/// value.
pub fn radix_to_decimal(digits: &str, radix: u32) -> String {
    if radix == 10 {
        let t = digits.trim_start_matches('0');
        return String::from(if t.is_empty() { "0" } else { t });
    }
    // The number in pieces of nine decimal digits, lowest first.
    let mut pieces: alloc::vec::Vec<u32> = alloc::vec![0];
    for c in digits.chars() {
        let mut carry = u64::from(c.to_digit(radix).unwrap_or(0));
        for p in pieces.iter_mut() {
            let v = u64::from(*p) * u64::from(radix) + carry;
            *p = (v % 1_000_000_000) as u32;
            carry = v / 1_000_000_000;
        }
        if carry > 0 {
            pieces.push(carry as u32);
        }
    }
    let mut out = String::new();
    for (i, p) in pieces.iter().rev().enumerate() {
        match i {
            0 => out.push_str(&format!("{p}")),
            _ => out.push_str(&format!("{p:09}")),
        }
    }
    out
}
