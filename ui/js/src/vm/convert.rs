//! Turning one kind of value into another (ECMA-262 §7.1), and
//! comparing them (§7.2).

use super::{Res, Vm};
use crate::atom::a;
use crate::object::{Kind, Object};
use crate::value::{Key, ObjId, StrId, Value, array_index};
use alloc::string::String;
use alloc::vec::Vec;

/// What `ToPrimitive` is asked to prefer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hint {
    Default,
    Number,
    String,
}

fn is_space(u: u16) -> bool {
    matches!(
        u,
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

/// The units without the white space at either end.
pub fn trim(units: &[u16]) -> &[u16] {
    let start = units.iter().position(|&u| !is_space(u)).unwrap_or(units.len());
    let end = units.iter().rposition(|&u| !is_space(u)).map_or(start, |i| i + 1);
    &units[start..end]
}

/// The number a string spells (§7.1.4.1): NaN if it spells none.
pub fn string_to_number(units: &[u16]) -> f64 {
    let t = trim(units);
    if t.is_empty() {
        return 0.0;
    }
    let ascii: Option<Vec<u8>> = t
        .iter()
        .map(|&u| u8::try_from(u).ok().filter(u8::is_ascii))
        .collect();
    let Some(s) = ascii else {
        return f64::NAN;
    };
    if s.len() > 2 && s[0] == b'0' {
        let radix = match s[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            let mut v = 0f64;
            for &c in &s[2..] {
                match (c as char).to_digit(radix) {
                    Some(d) => v = v * f64::from(radix) + f64::from(d),
                    None => return f64::NAN,
                }
            }
            return v;
        }
    }
    let (sign, body) = match s[0] {
        b'+' => (1.0, &s[1..]),
        b'-' => (-1.0, &s[1..]),
        _ => (1.0, &s[..]),
    };
    if body == b"Infinity" {
        return sign * f64::INFINITY;
    }
    // A decimal literal: digits, at most one point, an exponent. Rust
    // reads the same and also words like "inf" and "nan", which are
    // not numbers here.
    let mut digits = false;
    let mut i = 0;
    while i < body.len() && body[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < body.len() && body[i] == b'.' {
        i += 1;
        while i < body.len() && body[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return f64::NAN;
    }
    if i < body.len() && (body[i] == b'e' || body[i] == b'E') {
        i += 1;
        if i < body.len() && (body[i] == b'+' || body[i] == b'-') {
            i += 1;
        }
        let from = i;
        while i < body.len() && body[i].is_ascii_digit() {
            i += 1;
        }
        if i == from {
            return f64::NAN;
        }
    }
    if i != body.len() {
        return f64::NAN;
    }
    let text = core::str::from_utf8(body).unwrap_or("");
    // "5." and ".5" are numbers here; Rust reads both.
    sign * text.parse::<f64>().unwrap_or(f64::NAN)
}

/// §7.1.6 and §7.1.7 on a number.
pub fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
}

pub fn to_uint32(n: f64) -> u32 {
    if n.is_finite() {
        if n.abs() < 4_294_967_296.0 {
            return n as i64 as u32;
        }
        let m = n.trunc() % 4_294_967_296.0;
        return m as i64 as u32;
    }
    0
}

impl Vm {
    pub fn to_boolean(&self, v: Value) -> bool {
        match v {
            Value::Undefined | Value::Null | Value::Empty => false,
            Value::Bool(b) => b,
            Value::Number(n) => !(n == 0.0 || n.is_nan()),
            Value::Str(s) => self.heap.str_len(s) != 0,
            Value::Sym(_) | Value::Object(_) => true,
            Value::Big(b) => !self.heap.bigint(b).magnitude.is_empty(),
        }
    }

    /// §7.1.1.
    pub fn to_primitive(&mut self, v: Value, hint: Hint) -> Res {
        let Value::Object(o) = v else {
            return Ok(v);
        };
        let exotic = self.get(v, Key::Sym(self.realm.sym_to_primitive))?;
        if !exotic.is_nullish() {
            let word = match hint {
                Hint::Default => a::DEFAULT,
                Hint::Number => a::NUMBER,
                Hint::String => a::STRING,
            };
            let word = self.atom_value(word);
            let r = self.call(exotic, v, &[word])?;
            if r.is_object() {
                return self.type_error("Symbol.toPrimitive gave an object");
            }
            return Ok(r);
        }
        let order = if hint == Hint::String {
            [a::TO_STRING, a::VALUE_OF]
        } else {
            [a::VALUE_OF, a::TO_STRING]
        };
        for name in order {
            let method = self.get_from(o, Key::Atom(name), v)?;
            if self.is_callable(method) {
                let r = self.call(method, v, &[])?;
                if !r.is_object() {
                    return Ok(r);
                }
            }
        }
        self.type_error("cannot convert an object to a primitive value")
    }

    /// §7.1.4.
    pub fn to_number(&mut self, v: Value) -> Res<f64> {
        match v {
            Value::Number(n) => Ok(n),
            Value::Undefined | Value::Empty => Ok(f64::NAN),
            Value::Null => Ok(0.0),
            Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
            Value::Str(s) => {
                let units = self.units(s);
                Ok(string_to_number(&units))
            }
            Value::Sym(_) => self.type_error("cannot convert a Symbol to a number"),
            Value::Big(_) => self.type_error("cannot convert a BigInt to a number"),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                self.to_number(p)
            }
        }
    }

    /// §7.1.3: a number or a BigInt.
    pub fn to_numeric(&mut self, v: Value) -> Res {
        match v {
            Value::Number(_) | Value::Big(_) => Ok(v),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                self.to_numeric(p)
            }
            _ => Ok(Value::Number(self.to_number(v)?)),
        }
    }

    /// §7.1.5: a whole number, or an infinity.
    pub fn to_integer(&mut self, v: Value) -> Res<f64> {
        let n = self.to_number(v)?;
        Ok(if n.is_nan() { 0.0 } else { n.trunc() + 0.0 })
    }

    pub fn to_int32(&mut self, v: Value) -> Res<i32> {
        Ok(to_int32(self.to_number(v)?))
    }

    pub fn to_uint32(&mut self, v: Value) -> Res<u32> {
        Ok(to_uint32(self.to_number(v)?))
    }

    /// §7.1.20: a length, 0 to 2^53 - 1.
    pub fn to_length(&mut self, v: Value) -> Res<f64> {
        let n = self.to_integer(v)?;
        Ok(n.clamp(0.0, 9_007_199_254_740_991.0))
    }

    /// A place counted from the start, or from the end if negative,
    /// kept within `len` (what `slice`, `at` and their like take).
    pub fn to_relative(&mut self, v: Value, len: f64, default: f64) -> Res<f64> {
        if v.is_undefined() {
            return Ok(default);
        }
        let n = self.to_integer(v)?;
        Ok(if n < 0.0 { (len + n).max(0.0) } else { n.min(len) })
    }

    /// §7.1.17.
    pub fn to_str(&mut self, v: Value) -> Res<StrId> {
        match v {
            Value::Str(s) => Ok(s),
            Value::Undefined | Value::Empty => Ok(self.atom_str(a::UNDEFINED)),
            Value::Null => Ok(self.atom_str(a::NULL)),
            Value::Bool(true) => Ok(self.atom_str(a::TRUE)),
            Value::Bool(false) => Ok(self.atom_str(a::FALSE)),
            Value::Number(n) => {
                let text = crate::num::to_string(n);
                Ok(self.str(&text).as_str().unwrap_or(StrId(0)))
            }
            Value::Sym(_) => self.type_error("cannot convert a Symbol to a string"),
            Value::Big(b) => {
                let text = crate::bigint::to_string(self.heap.bigint(b), 10);
                Ok(self.str(&text).as_str().unwrap_or(StrId(0)))
            }
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                self.to_str(p)
            }
        }
    }

    pub fn atom_str(&mut self, atom: crate::value::Atom) -> StrId {
        match self.atom_value(atom) {
            Value::Str(s) => s,
            _ => StrId(0),
        }
    }

    /// `ToString` as a value.
    pub fn to_string_value(&mut self, v: Value) -> Res {
        Ok(Value::Str(self.to_str(v)?))
    }

    /// `ToString`, as Rust text.
    pub fn to_text(&mut self, v: Value) -> Res<String> {
        let s = self.to_str(v)?;
        Ok(self.text(s))
    }

    /// §7.1.19: the property key a value is.
    pub fn to_key(&mut self, v: Value) -> Res<Key> {
        match v {
            Value::Number(n) => {
                let i = n as u32;
                if f64::from(i) == n && i != u32::MAX && !(n == 0.0 && n.is_sign_negative()) {
                    return Ok(Key::Index(i));
                }
                if n == 0.0 {
                    return Ok(Key::Index(0));
                }
                let text = crate::num::to_string(n);
                Ok(self.atoms.key_str(&text))
            }
            Value::Str(s) => Ok(self.str_key(s)),
            Value::Sym(s) => Ok(Key::Sym(s)),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                self.to_key(p)
            }
            _ => {
                let s = self.to_str(v)?;
                Ok(self.str_key(s))
            }
        }
    }

    /// The key a string is; remembered in the string.
    pub fn str_key(&mut self, s: StrId) -> Key {
        if let Some(k) = self.heap.str_key(s) {
            return k;
        }
        let units = self.units(s);
        let key = match array_index(&units) {
            Some(i) => Key::Index(i),
            None => Key::Atom(self.atoms.intern_rc(&units)),
        };
        self.heap.set_str_key(s, key);
        key
    }

    /// §7.1.18.
    pub fn to_object(&mut self, v: Value) -> Res<ObjId> {
        let (proto, kind) = match v {
            Value::Object(o) => return Ok(o),
            Value::Undefined | Value::Null | Value::Empty => {
                return self.type_error("cannot convert undefined or null to an object");
            }
            Value::Bool(b) => (self.realm.boolean_proto, Kind::Boolean(b)),
            Value::Number(n) => (self.realm.number_proto, Kind::Number(n)),
            Value::Str(s) => (self.realm.string_proto, Kind::Str(s)),
            Value::Sym(s) => (self.realm.symbol_proto, Kind::Symbol(s)),
            Value::Big(_) => (self.realm.bigint_proto, Kind::Plain),
        };
        Ok(self.alloc(Object::new(Some(proto), kind)))
    }

    pub fn is_callable(&self, v: Value) -> bool {
        match v {
            Value::Object(o) => self.heap.obj(o).is_callable(),
            _ => false,
        }
    }

    pub fn is_constructor(&self, v: Value) -> bool {
        let Value::Object(o) = v else {
            return false;
        };
        match &self.heap.obj(o).kind {
            Kind::Closure(c) => matches!(
                c.proto.callable,
                crate::code::Callable::Function
                    | crate::code::Callable::Constructor
                    | crate::code::Callable::Derived
            ),
            Kind::Native(n) => n.constructor,
            Kind::Bound(b) => self.is_constructor(Value::Object(b.target)),
            _ => false,
        }
    }

    /// `typeof v`.
    pub fn type_of(&self, v: Value) -> crate::value::Atom {
        match v {
            Value::Undefined | Value::Empty => a::UNDEFINED,
            Value::Null => a::OBJECT,
            Value::Bool(_) => a::BOOLEAN,
            Value::Number(_) => a::NUMBER,
            Value::Str(_) => a::STRING,
            Value::Sym(_) => a::SYMBOL,
            Value::Big(_) => a::BIGINT,
            Value::Object(o) => {
                if self.heap.obj(o).is_callable() {
                    a::FUNCTION
                } else {
                    a::OBJECT
                }
            }
        }
    }

    // ----- Comparing -----

    fn str_eq(&mut self, x: StrId, y: StrId) -> bool {
        if x == y {
            return true;
        }
        if self.heap.str_len(x) != self.heap.str_len(y) {
            return false;
        }
        let (x, y) = (self.units(x), self.units(y));
        x == y
    }

    /// `x === y` (§7.2.16).
    pub fn strict_equals(&mut self, x: Value, y: Value) -> bool {
        match (x, y) {
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => self.str_eq(a, b),
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            (Value::Sym(a), Value::Sym(b)) => a == b,
            (Value::Big(a), Value::Big(b)) => {
                crate::bigint::equal(self.heap.bigint(a), self.heap.bigint(b))
            }
            _ => false,
        }
    }

    /// `Object.is` (§7.2.11); with `zero`, +0 and -0 are the same
    /// (§7.2.12).
    pub fn same_value(&mut self, x: Value, y: Value, zero: bool) -> bool {
        match (x, y) {
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else if a == 0.0 && b == 0.0 && !zero {
                    a.is_sign_negative() == b.is_sign_negative()
                } else {
                    a == b
                }
            }
            _ => self.strict_equals(x, y),
        }
    }

    /// `x == y` (§7.2.15).
    pub fn loose_equals(&mut self, x: Value, y: Value) -> Res<bool> {
        Ok(match (x, y) {
            (Value::Number(_), Value::Number(_))
            | (Value::Str(_), Value::Str(_))
            | (Value::Bool(_), Value::Bool(_))
            | (Value::Object(_), Value::Object(_))
            | (Value::Sym(_), Value::Sym(_))
            | (Value::Big(_), Value::Big(_)) => self.strict_equals(x, y),
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Number(a), Value::Str(s)) | (Value::Str(s), Value::Number(a)) => {
                let units = self.units(s);
                a == string_to_number(&units)
            }
            (Value::Big(b), Value::Str(s)) | (Value::Str(s), Value::Big(b)) => {
                let units = self.units(s);
                match crate::bigint::parse(&units) {
                    Some(n) => crate::bigint::equal(self.heap.bigint(b), &n),
                    None => false,
                }
            }
            (Value::Bool(b), other) => {
                return self.loose_equals(Value::Number(if b { 1.0 } else { 0.0 }), other);
            }
            (other, Value::Bool(b)) => {
                return self.loose_equals(other, Value::Number(if b { 1.0 } else { 0.0 }));
            }
            (Value::Object(_), other) => {
                let p = self.to_primitive(x, Hint::Default)?;
                return self.loose_equals(p, other);
            }
            (other, Value::Object(_)) => {
                let p = self.to_primitive(y, Hint::Default)?;
                return self.loose_equals(other, p);
            }
            (Value::Big(b), Value::Number(n)) | (Value::Number(n), Value::Big(b)) => {
                crate::bigint::compare_number(self.heap.bigint(b), n)
                    == Some(core::cmp::Ordering::Equal)
            }
            _ => false,
        })
    }

    /// `x < y` (§7.2.14) with the operands worked out left to right:
    /// `None` if either is NaN.
    pub fn less_than(&mut self, x: Value, y: Value, left_first: bool) -> Res<Option<bool>> {
        if let (Value::Number(a), Value::Number(b)) = (x, y) {
            return Ok(a.partial_cmp(&b).map(|o| o.is_lt()));
        }
        let (px, py) = if left_first {
            let px = self.to_primitive(x, Hint::Number)?;
            (px, self.to_primitive(y, Hint::Number)?)
        } else {
            let py = self.to_primitive(y, Hint::Number)?;
            (self.to_primitive(x, Hint::Number)?, py)
        };
        if let (Value::Str(a), Value::Str(b)) = (px, py) {
            let (a, b) = (self.units(a), self.units(b));
            return Ok(Some(a < b));
        }
        use core::cmp::Ordering;
        match (px, py) {
            (Value::Big(a), Value::Str(s)) => {
                let units = self.units(s);
                let Some(n) = crate::bigint::parse(&units) else {
                    return Ok(None);
                };
                return Ok(Some(
                    crate::bigint::compare(self.heap.bigint(a), &n) == Ordering::Less,
                ));
            }
            (Value::Str(s), Value::Big(b)) => {
                let units = self.units(s);
                let Some(n) = crate::bigint::parse(&units) else {
                    return Ok(None);
                };
                return Ok(Some(
                    crate::bigint::compare(&n, self.heap.bigint(b)) == Ordering::Less,
                ));
            }
            _ => {}
        }
        let nx = self.to_numeric(px)?;
        let ny = self.to_numeric(py)?;
        Ok(match (nx, ny) {
            (Value::Number(a), Value::Number(b)) => a.partial_cmp(&b).map(|o| o.is_lt()),
            (Value::Big(a), Value::Big(b)) => Some(
                crate::bigint::compare(self.heap.bigint(a), self.heap.bigint(b)) == Ordering::Less,
            ),
            (Value::Big(a), Value::Number(n)) => {
                crate::bigint::compare_number(self.heap.bigint(a), n).map(|o| o == Ordering::Less)
            }
            (Value::Number(n), Value::Big(b)) => crate::bigint::compare_number(self.heap.bigint(b), n)
                .map(|o| o == Ordering::Greater),
            _ => None,
        })
    }
}
