//! Interned property names. A property's name is looked up far more
//! often than it is spelled, so every name is given a number once
//! ([`Atom`]) and compared by that number from then on.

use crate::value::{Atom, Key, array_index};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::hash::{BuildHasherDefault, Hasher};
use std::collections::HashMap;

/// A quick hash for short keys (FNV-1a); the maps it serves are keyed
/// by names of the program itself.
#[derive(Default, Clone, Copy)]
pub struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, v: u32) {
        let h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        self.0 = (h ^ u64::from(v))
            .wrapping_mul(0x0100_0000_01b3)
            .rotate_left(23);
    }

    fn write_u16(&mut self, v: u16) {
        let h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        self.0 = (h ^ u64::from(v)).wrapping_mul(0x0100_0000_01b3);
    }
}

pub type FnvMap<K, V> = HashMap<K, V, BuildHasherDefault<Fnv>>;

macro_rules! atoms {
    ($($name:ident = $text:expr,)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(u32)]
        enum Index { $($name,)* }

        /// The names the engine itself uses, numbered ahead of time.
        #[allow(missing_docs)]
        pub mod a {
            use super::{Atom, Index};
            $(pub const $name: Atom = Atom(Index::$name as u32);)*
        }

        const TEXTS: &[&str] = &[$($text,)*];
    };
}

atoms! {
    EMPTY = "",
    LENGTH = "length",
    PROTOTYPE = "prototype",
    CONSTRUCTOR = "constructor",
    NAME = "name",
    MESSAGE = "message",
    CAUSE = "cause",
    STACK = "stack",
    ERRORS = "errors",
    TO_STRING = "toString",
    VALUE_OF = "valueOf",
    TO_JSON = "toJSON",
    VALUE = "value",
    DONE = "done",
    NEXT = "next",
    RETURN = "return",
    THROW = "throw",
    GET = "get",
    SET = "set",
    WRITABLE = "writable",
    ENUMERABLE = "enumerable",
    CONFIGURABLE = "configurable",
    ARGUMENTS = "arguments",
    CALLER = "caller",
    CALLEE = "callee",
    EVAL = "eval",
    UNDEFINED = "undefined",
    NULL = "null",
    TRUE = "true",
    FALSE = "false",
    OBJECT = "object",
    FUNCTION = "function",
    NUMBER = "number",
    STRING = "string",
    BOOLEAN = "boolean",
    SYMBOL = "symbol",
    BIGINT = "bigint",
    DEFAULT = "default",
    PROTO = "__proto__",
    INDEX = "index",
    INPUT = "input",
    GROUPS = "groups",
    LAST_INDEX = "lastIndex",
    RAW = "raw",
    THEN = "then",
    GLOBAL_THIS = "globalThis",
    INFINITY = "Infinity",
    NAN = "NaN",
    JOIN = "join",
    ANONYMOUS = "anonymous",
    THIS = "this",
    NEW_TARGET = "new.target",
    FN = "%fn",
    STAR_DEFAULT = "*default*",
    SOURCE = "source",
    FLAGS = "flags",
    EXEC = "exec",
    SIZE = "size",
    HAS = "has",
    KEYS = "keys",
    ADD = "add",
    REASON = "reason",
    STATUS = "status",
    RESOLVE = "resolve",
    AT = "at",
}

/// All the names in use.
pub struct Atoms {
    map: FnvMap<Rc<[u16]>, Atom>,
    list: Vec<Rc<[u16]>>,
}

impl Default for Atoms {
    fn default() -> Atoms {
        Atoms::new()
    }
}

impl Atoms {
    pub fn new() -> Atoms {
        let mut atoms = Atoms {
            map: FnvMap::default(),
            list: Vec::new(),
        };
        for t in TEXTS {
            let units: Rc<[u16]> = t.encode_utf16().collect();
            atoms
                .map
                .insert(units.clone(), Atom(atoms.list.len() as u32));
            atoms.list.push(units);
        }
        atoms
    }

    /// The number of a name, which must not be an array index (those
    /// are [`Key::Index`]; use [`Atoms::key`] when unsure).
    pub fn intern(&mut self, units: &[u16]) -> Atom {
        if let Some(&a) = self.map.get(units) {
            return a;
        }
        let units: Rc<[u16]> = Rc::from(units);
        let a = Atom(self.list.len() as u32);
        self.map.insert(units.clone(), a);
        self.list.push(units);
        a
    }

    pub fn intern_rc(&mut self, units: &Rc<[u16]>) -> Atom {
        if let Some(&a) = self.map.get(&**units) {
            return a;
        }
        let a = Atom(self.list.len() as u32);
        self.map.insert(units.clone(), a);
        self.list.push(units.clone());
        a
    }

    pub fn intern_str(&mut self, text: &str) -> Atom {
        let units: Vec<u16> = text.encode_utf16().collect();
        self.intern(&units)
    }

    /// The property key that a string is.
    pub fn key(&mut self, units: &[u16]) -> Key {
        match array_index(units) {
            Some(i) => Key::Index(i),
            None => Key::Atom(self.intern(units)),
        }
    }

    pub fn key_str(&mut self, text: &str) -> Key {
        let units: Vec<u16> = text.encode_utf16().collect();
        self.key(&units)
    }

    /// The name as written.
    pub fn units(&self, a: Atom) -> &Rc<[u16]> {
        &self.list[a.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}
