//! The operators (ECMA-262 §13.5 to §13.12, §6.1.6).

use super::convert::{Hint, to_int32, to_uint32};
use super::{Res, Vm};
use crate::atom::a;
use crate::code::Op;
use crate::object::Kind;
use crate::value::{Key, StrId, Value};

/// The longest a string may be (in code units).
const STRING_MAX: u64 = (1 << 30) - 25;
/// Strings joined to no more than this are copied; longer ones are
/// kept as their two pieces until someone reads them.
const SHORT: u32 = 24;

/// `base ** exponent` (§6.1.6.1.3).
pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.abs() == 1.0 && exponent.is_infinite() {
        return f64::NAN;
    }
    base.powf(exponent)
}

impl Vm {
    /// Two strings one after the other.
    pub fn concat(&mut self, x: StrId, y: StrId) -> Res<StrId> {
        let (lx, ly) = (self.heap.str_len(x), self.heap.str_len(y));
        if lx == 0 {
            return Ok(y);
        }
        if ly == 0 {
            return Ok(x);
        }
        if u64::from(lx) + u64::from(ly) > STRING_MAX {
            return self.range_error("invalid string length");
        }
        if lx + ly <= SHORT {
            let mut units = self.units(x).to_vec();
            units.extend_from_slice(&self.units(y));
            return Ok(self.str_from(&units));
        }
        let s = self.heap.alloc_rope(x, y);
        self.fresh.push(Value::Str(s));
        Ok(s)
    }

    /// `x + y`.
    pub(crate) fn add(&mut self, x: Value, y: Value) -> Res {
        if let (Value::Str(sx), Value::Str(sy)) = (x, y) {
            return Ok(Value::Str(self.concat(sx, sy)?));
        }
        let px = self.to_primitive(x, Hint::Default)?;
        let py = self.to_primitive(y, Hint::Default)?;
        if px.as_str().is_some() || py.as_str().is_some() {
            let sx = self.to_str(px)?;
            let sy = self.to_str(py)?;
            return Ok(Value::Str(self.concat(sx, sy)?));
        }
        self.arith(Op::Add, px, py)
    }

    /// The operators that work on numbers (and BigInts).
    pub(crate) fn arith(&mut self, op: Op, x: Value, y: Value) -> Res {
        let nx = self.to_numeric(x)?;
        let ny = self.to_numeric(y)?;
        let (x, y) = match (nx, ny) {
            (Value::Number(x), Value::Number(y)) => (x, y),
            (Value::Big(x), Value::Big(y)) => {
                let (x, y) = (self.heap.bigint(x), self.heap.bigint(y));
                let r = match op {
                    Op::Add => crate::bigint::add(x, y),
                    Op::Sub => crate::bigint::sub(x, y),
                    Op::Mul => crate::bigint::mul(x, y),
                    _ => {
                        return self.type_error(
                            "this BigInt operator is not built yet (it comes with stage J2)",
                        );
                    }
                };
                let id = self.heap.alloc_bigint(r);
                return Ok(self.keep(Value::Big(id)));
            }
            _ => return self.type_error("cannot mix BigInt and other types in an operation"),
        };
        Ok(Value::Number(match op {
            Op::Add => x + y,
            Op::Sub => x - y,
            Op::Mul => x * y,
            Op::Div => x / y,
            Op::Mod => x % y,
            Op::Exp => pow(x, y),
            Op::BitAnd => f64::from(to_int32(x) & to_int32(y)),
            Op::BitOr => f64::from(to_int32(x) | to_int32(y)),
            Op::BitXor => f64::from(to_int32(x) ^ to_int32(y)),
            Op::Shl => f64::from(to_int32(x).wrapping_shl(to_uint32(y) & 31)),
            Op::Shr => f64::from(to_int32(x).wrapping_shr(to_uint32(y) & 31)),
            Op::UShr => f64::from(to_uint32(x).wrapping_shr(to_uint32(y) & 31)),
            _ => f64::NAN,
        }))
    }

    /// `-v`, `~v`, `v + 1`, `v - 1` on what `ToNumeric` gave.
    pub(crate) fn unary(&mut self, op: Op, v: Value) -> Res {
        let n = self.to_numeric(v)?;
        match n {
            Value::Number(n) => Ok(Value::Number(match op {
                Op::Neg => -n,
                Op::BitNot => f64::from(!to_int32(n)),
                Op::Inc => n + 1.0,
                Op::Dec => n - 1.0,
                _ => n,
            })),
            Value::Big(b) => {
                let b = self.heap.bigint(b);
                let one = crate::bigint::from_u64(1);
                let r = match op {
                    Op::Neg => crate::bigint::negate(b),
                    Op::Inc => crate::bigint::add(b, &one),
                    Op::Dec => crate::bigint::sub(b, &one),
                    // ~x is -x - 1.
                    Op::BitNot => crate::bigint::sub(&crate::bigint::negate(b), &one),
                    _ => return Ok(n),
                };
                let id = self.heap.alloc_bigint(r);
                Ok(self.keep(Value::Big(id)))
            }
            _ => Ok(n),
        }
    }

    /// `x < y` and its three relatives.
    pub(crate) fn compare(&mut self, op: Op, x: Value, y: Value) -> Res<bool> {
        Ok(match op {
            Op::Lt => self.less_than(x, y, true)? == Some(true),
            Op::Gt => self.less_than(y, x, false)? == Some(true),
            Op::Le => self.less_than(y, x, false)? == Some(false),
            _ => self.less_than(x, y, true)? == Some(false),
        })
    }

    /// `v instanceof c` (§13.10.2).
    pub fn instance_of(&mut self, v: Value, c: Value) -> Res<bool> {
        let Value::Object(_) = c else {
            return self.type_error("the right side of 'instanceof' is not an object");
        };
        let method = self.get(c, Key::Sym(self.realm.sym_has_instance))?;
        if !method.is_nullish() {
            let r = self.call(method, c, &[v])?;
            return Ok(self.to_boolean(r));
        }
        if !self.is_callable(c) {
            return self.type_error("the right side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(c, v)
    }

    /// §7.3.21.
    pub fn ordinary_has_instance(&mut self, c: Value, v: Value) -> Res<bool> {
        let Value::Object(co) = c else {
            return Ok(false);
        };
        if !self.heap.obj(co).is_callable() {
            return Ok(false);
        }
        if let Kind::Bound(b) = &self.heap.obj(co).kind {
            let target = Value::Object(b.target);
            return self.instance_of(v, target);
        }
        let Value::Object(mut o) = v else {
            return Ok(false);
        };
        let Value::Object(proto) = self.get_from(co, Key::Atom(a::PROTOTYPE), c)? else {
            return self.type_error("the 'prototype' of the right side of 'instanceof' is not an object");
        };
        while let Some(p) = self.heap.obj(o).proto {
            if p == proto {
                return Ok(true);
            }
            o = p;
        }
        Ok(false)
    }

    /// `k in o`.
    pub(crate) fn has_in(&mut self, k: Value, o: Value) -> Res<bool> {
        let Value::Object(o) = o else {
            return self.type_error("the right side of 'in' is not an object");
        };
        let key = self.to_key(k)?;
        Ok(self.has_property(o, key))
    }
}
