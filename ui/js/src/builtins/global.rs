//! The functions and values of the global object itself (ECMA-262
//! §19.1, §19.2), and `print` / `console.log` for a host to read.

use crate::function::Args;
use crate::value::Value;
use crate::vm::{Res, Vm, string_to_number, trim};
use alloc::string::String;
use alloc::vec::Vec;

/// `print(a, b)`: the values as text on one line of the engine's
/// output.
fn print(vm: &mut Vm, args: Args) -> Res {
    let mut line = String::new();
    for (i, v) in vm.args(&args).into_iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        match v {
            // A symbol has no text of its own.
            Value::Sym(_) => line.push_str(&vm.display(v)),
            _ => line.push_str(&vm.to_text(v)?),
        }
    }
    vm.output.push(line);
    Ok(Value::Undefined)
}

/// Without the white space at its start.
fn skip_space(mut units: &[u16]) -> &[u16] {
    while let Some((first, rest)) = units.split_first() {
        if !trim(core::slice::from_ref(first)).is_empty() {
            break;
        }
        units = rest;
    }
    units
}

/// §19.2.5.
pub(crate) fn parse_int(vm: &mut Vm, args: Args) -> Res {
    let text = vm.arg(&args, 0);
    let s = vm.to_str(text)?;
    let radix = vm.arg(&args, 1);
    let mut radix = vm.to_int32(radix)?;
    let units = vm.units(s);
    let mut t = skip_space(&units);
    let mut negative = false;
    if let Some((&sign, rest)) = t.split_first()
        && (sign == b'-' as u16 || sign == b'+' as u16)
    {
        negative = sign == b'-' as u16;
        t = rest;
    }
    let mut strip = true;
    if radix != 0 {
        if !(2..=36).contains(&radix) {
            return Ok(Value::Number(f64::NAN));
        }
        strip = radix == 16;
    } else {
        radix = 10;
    }
    if strip
        && t.len() >= 2
        && t[0] == b'0' as u16
        && (t[1] == b'x' as u16 || t[1] == b'X' as u16)
    {
        t = &t[2..];
        radix = 16;
    }
    let mut digits = Vec::new();
    for &u in t {
        let d = match char::from_u32(u32::from(u)).and_then(|c| c.to_digit(36)) {
            Some(d) if (d as i32) < radix => d,
            _ => break,
        };
        digits.push(d);
    }
    if digits.is_empty() {
        return Ok(Value::Number(f64::NAN));
    }
    let n = if radix == 10 {
        // Read as a decimal number, which rounds correctly.
        let text: String = digits
            .iter()
            .map(|d| char::from_digit(*d, 10).unwrap_or('0'))
            .collect();
        text.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        digits
            .iter()
            .fold(0.0, |acc, d| acc * f64::from(radix) + f64::from(*d))
    };
    Ok(Value::Number(if negative { -n } else { n }))
}

/// §19.2.4.
pub(crate) fn parse_float(vm: &mut Vm, args: Args) -> Res {
    let text = vm.arg(&args, 0);
    let s = vm.to_str(text)?;
    let units = vm.units(s);
    let t = skip_space(&units);
    // The longest start that is a decimal number.
    let text: String = t
        .iter()
        .map(|&u| char::from_u32(u32::from(u)).unwrap_or('\u{fffd}'))
        .collect();
    let bytes = text.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if text[i..].starts_with("Infinity") {
        let n = if bytes[0] == b'-' {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        return Ok(Value::Number(n));
    }
    let digits_from = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let mut any = i > digits_from;
    if i < bytes.len() && bytes[i] == b'.' {
        let dot = i;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == dot + 1 && !any {
            return Ok(Value::Number(f64::NAN));
        }
        any = true;
    }
    if !any {
        return Ok(Value::Number(f64::NAN));
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_from = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_from {
            i = j;
        }
    }
    let units: Vec<u16> = text[..i].encode_utf16().collect();
    Ok(Value::Number(string_to_number(&units)))
}

fn is_nan(vm: &mut Vm, args: Args) -> Res {
    let v = vm.arg(&args, 0);
    let n = vm.to_number(v)?;
    Ok(Value::Bool(n.is_nan()))
}

fn is_finite(vm: &mut Vm, args: Args) -> Res {
    let v = vm.arg(&args, 0);
    let n = vm.to_number(v)?;
    Ok(Value::Bool(n.is_finite()))
}

pub fn install(vm: &mut Vm) {
    let global = vm.realm.global;
    vm.constant(global, "NaN", Value::Number(f64::NAN));
    vm.constant(global, "Infinity", Value::Number(f64::INFINITY));
    vm.constant(global, "undefined", Value::Undefined);
    vm.method(global, "print", 0, print);
    vm.method(global, "parseInt", 2, parse_int);
    vm.method(global, "parseFloat", 1, parse_float);
    vm.method(global, "isNaN", 1, is_nan);
    vm.method(global, "isFinite", 1, is_finite);
    let console = vm.object();
    vm.method(console, "log", 0, print);
    vm.method(console, "info", 0, print);
    vm.method(console, "warn", 0, print);
    vm.method(console, "error", 0, print);
    vm.method(console, "debug", 0, print);
    vm.hidden(global, "console", Value::Object(console));
}
