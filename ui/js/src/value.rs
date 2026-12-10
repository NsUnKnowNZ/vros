//! Values (ECMA-262 §6.1): what a variable can hold.
//!
//! Everything but numbers, booleans, `undefined` and `null` lives on
//! the heap, and a value holds only its number there. So a [`Value`]
//! is sixteen bytes, copied freely, and owns nothing: what keeps a
//! heap thing alive is being reachable when the collector runs
//! ([`crate::heap`]).

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub(crate) u32);

        impl $name {
            pub fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

id!(
    /// An object on the heap.
    ObjId
);
id!(
    /// A string on the heap.
    StrId
);
id!(
    /// A symbol on the heap.
    SymId
);
id!(
    /// A BigInt on the heap.
    BigId
);
id!(
    /// An environment on the heap: the captured variables of a scope.
    EnvId
);

#[derive(Clone, Copy, Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(StrId),
    Sym(SymId),
    Big(BigId),
    Object(ObjId),
    /// Never seen by a program: a hole in an array, or a variable
    /// whose declaration has not run yet.
    Empty,
}

impl Value {
    pub fn is_undefined(self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn is_null(self) -> bool {
        matches!(self, Value::Null)
    }

    /// `undefined` or `null`.
    pub fn is_nullish(self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_empty(self) -> bool {
        matches!(self, Value::Empty)
    }

    pub fn is_object(self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn as_object(self) -> Option<ObjId> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_number(self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_str(self) -> Option<StrId> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Number(n)
    }
}

impl From<u32> for Value {
    fn from(n: u32) -> Value {
        Value::Number(f64::from(n))
    }
}

impl From<i32> for Value {
    fn from(n: i32) -> Value {
        Value::Number(f64::from(n))
    }
}

impl From<usize> for Value {
    fn from(n: usize) -> Value {
        Value::Number(n as f64)
    }
}

impl From<ObjId> for Value {
    fn from(o: ObjId) -> Value {
        Value::Object(o)
    }
}

impl From<StrId> for Value {
    fn from(s: StrId) -> Value {
        Value::Str(s)
    }
}

impl From<SymId> for Value {
    fn from(s: SymId) -> Value {
        Value::Sym(s)
    }
}

/// An interned property name: two equal names have the same number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom(pub(crate) u32);

/// The key of a property (ECMA-262 §6.1.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    /// An array index: a whole number below 2^32 - 1, which as a key
    /// is the string of its digits.
    Index(u32),
    /// Any other string.
    Atom(Atom),
    Sym(SymId),
}

impl Key {
    pub fn is_symbol(self) -> bool {
        matches!(self, Key::Sym(_))
    }
}

impl From<Atom> for Key {
    fn from(a: Atom) -> Key {
        Key::Atom(a)
    }
}

/// If `units` is the canonical text of an array index (`"0"`, `"17"`,
/// not `"017"` or `"4294967295"`), that index.
pub fn array_index(units: &[u16]) -> Option<u32> {
    if units.is_empty() || units.len() > 10 || (units[0] == b'0' as u16 && units.len() > 1) {
        return None;
    }
    let mut v: u64 = 0;
    for &u in units {
        if !(b'0' as u16..=b'9' as u16).contains(&u) {
            return None;
        }
        v = v * 10 + u64::from(u - b'0' as u16);
    }
    (v < u64::from(u32::MAX)).then_some(v as u32)
}
