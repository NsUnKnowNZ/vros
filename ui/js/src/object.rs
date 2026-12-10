//! Objects as the heap holds them (ECMA-262 §6.1.7, §10): a prototype,
//! properties, and what kind of object it is.

use crate::atom::FnvMap;
use crate::function::{Closure, Native};
use crate::value::{EnvId, Key, ObjId, StrId, SymId, Value};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// A property's attributes (ECMA-262 §6.1.7.1).
pub const WRITABLE: u8 = 1;
pub const ENUMERABLE: u8 = 2;
pub const CONFIGURABLE: u8 = 4;
/// Writable, enumerable and configurable: what assignment creates.
pub const PLAIN: u8 = WRITABLE | ENUMERABLE | CONFIGURABLE;
/// Writable and configurable but not enumerable: the methods of the
/// standard objects.
pub const HIDDEN: u8 = WRITABLE | CONFIGURABLE;

#[derive(Clone, Copy, Debug)]
pub enum Slot {
    Data(Value),
    /// A getter and a setter, either of which may be missing.
    Accessor(Option<ObjId>, Option<ObjId>),
}

#[derive(Clone, Copy, Debug)]
pub struct Prop {
    pub slot: Slot,
    pub flags: u8,
}

impl Prop {
    pub fn data(value: Value, flags: u8) -> Prop {
        Prop {
            slot: Slot::Data(value),
            flags,
        }
    }

    pub fn writable(&self) -> bool {
        self.flags & WRITABLE != 0
    }

    pub fn enumerable(&self) -> bool {
        self.flags & ENUMERABLE != 0
    }

    pub fn configurable(&self) -> bool {
        self.flags & CONFIGURABLE != 0
    }
}

/// How many properties an object may have before they are indexed by
/// a hash table: below this, looking along the list is quicker.
const LINEAR: usize = 8;

/// The own properties of an object, in the order they were made.
#[derive(Default, Debug)]
pub struct Props {
    /// `None` keys are properties that were deleted.
    entries: Vec<(Option<Key>, Prop)>,
    index: Option<Box<FnvMap<Key, u32>>>,
    dead: u32,
}

impl Props {
    pub fn new() -> Props {
        Props::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len() - self.dead as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn position(&self, key: Key) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(&key).map(|&i| i as usize),
            None => self.entries.iter().position(|(k, _)| *k == Some(key)),
        }
    }

    pub fn get(&self, key: Key) -> Option<&Prop> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: Key) -> Option<&mut Prop> {
        match self.position(key) {
            Some(i) => Some(&mut self.entries[i].1),
            None => None,
        }
    }

    /// Adds a property that the object does not have yet.
    pub fn insert(&mut self, key: Key, prop: Prop) {
        if let Some(index) = &mut self.index {
            index.insert(key, self.entries.len() as u32);
        } else if self.entries.len() >= LINEAR {
            let mut index = FnvMap::default();
            for (i, (k, _)) in self.entries.iter().enumerate() {
                if let Some(k) = k {
                    index.insert(*k, i as u32);
                }
            }
            index.insert(key, self.entries.len() as u32);
            self.index = Some(Box::new(index));
        }
        self.entries.push((Some(key), prop));
    }

    /// Adds or replaces.
    pub fn set(&mut self, key: Key, prop: Prop) {
        match self.get_mut(key) {
            Some(p) => *p = prop,
            None => self.insert(key, prop),
        }
    }

    pub fn remove(&mut self, key: Key) -> bool {
        let Some(i) = self.position(key) else {
            return false;
        };
        if let Some(index) = &mut self.index {
            index.remove(&key);
        }
        if i + 1 == self.entries.len() {
            self.entries.pop();
        } else {
            self.entries[i].0 = None;
            self.entries[i].1 = Prop::data(Value::Undefined, 0);
            self.dead += 1;
            // Too many holes: close them.
            if self.dead as usize > 16 && self.dead as usize * 2 > self.entries.len() {
                self.entries.retain(|(k, _)| k.is_some());
                self.dead = 0;
                if let Some(index) = &mut self.index {
                    index.clear();
                    for (i, (k, _)) in self.entries.iter().enumerate() {
                        if let Some(k) = k {
                            index.insert(*k, i as u32);
                        }
                    }
                }
            }
        }
        true
    }

    /// Every property in the order it was made.
    pub fn iter(&self) -> impl Iterator<Item = (Key, &Prop)> {
        self.entries.iter().filter_map(|(k, p)| k.map(|k| (k, p)))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Key, &mut Prop)> {
        self.entries
            .iter_mut()
            .filter_map(|(k, p)| k.map(|k| (k, p)))
    }

    /// The keys in the order the language gives them (ECMA-262
    /// §10.1.11): array indices rising, then strings as made, then
    /// symbols as made. Indices held elsewhere (an array's elements)
    /// are the caller's to add first.
    pub fn keys(&self, out: &mut Vec<Key>) {
        let start = out.len();
        for (k, _) in self.iter() {
            if matches!(k, Key::Index(_)) {
                out.push(k);
            }
        }
        out[start..].sort_unstable();
        for (k, _) in self.iter() {
            if matches!(k, Key::Atom(_)) {
                out.push(k);
            }
        }
        for (k, _) in self.iter() {
            if matches!(k, Key::Sym(_)) {
                out.push(k);
            }
        }
    }
}

/// The elements of an array that are kept in a row. An element that
/// is anything but a plain data property (a getter, or not writable)
/// lives in the object's properties instead, and its place here is a
/// hole ([`Value::Empty`]).
#[derive(Debug, Default)]
pub struct ArrayData {
    pub elems: Vec<Value>,
    /// `length`, which may be more than the row holds.
    pub length: u32,
    pub length_writable: bool,
}

/// A function made by `bind`.
#[derive(Debug)]
pub struct Bound {
    pub target: ObjId,
    pub this: Value,
    pub args: Vec<Value>,
}

/// The parameters of a function whose `arguments` object shares them
/// (plain code, plain parameters): where each index lives.
#[derive(Debug)]
pub struct Mapped {
    pub env: EnvId,
    /// For each argument index, its slot in `env`; `None` once the
    /// link is cut.
    pub slots: Vec<Option<u32>>,
}

/// The state of a `for in` loop: the keys still to visit.
#[derive(Debug)]
pub struct ForIn {
    pub object: Option<ObjId>,
    pub keys: Vec<Key>,
    pub next: usize,
    /// Keys already given or shadowed, never to be given again.
    pub seen: alloc::collections::BTreeSet<Key>,
}

#[derive(Debug)]
pub enum Kind {
    Plain,
    Array(ArrayData),
    Closure(Closure),
    Native(Native),
    Bound(Box<Bound>),
    Error,
    Boolean(bool),
    Number(f64),
    Str(StrId),
    Symbol(SymId),
    Arguments(Option<Box<Mapped>>),
    ForIn(Box<ForIn>),
    /// The iterator of an array, string or the like: what it walks,
    /// where it is, and what it gives (0 keys, 1 values, 2 entries).
    Iter {
        over: Value,
        next: u32,
        gives: u8,
    },
    /// A record the engine keeps in a hidden place: any values.
    Record(Vec<Value>),
    /// A template's array of strings, kept per place in the source.
    Raw(Rc<[u16]>),
}

#[derive(Debug)]
pub struct Object {
    pub proto: Option<ObjId>,
    pub extensible: bool,
    pub props: Props,
    pub kind: Kind,
}

impl Object {
    pub fn new(proto: Option<ObjId>, kind: Kind) -> Object {
        Object {
            proto,
            extensible: true,
            props: Props::new(),
            kind,
        }
    }

    pub fn is_callable(&self) -> bool {
        matches!(
            self.kind,
            Kind::Closure(_) | Kind::Native(_) | Kind::Bound(_)
        )
    }

    pub fn is_array(&self) -> bool {
        matches!(self.kind, Kind::Array(_))
    }
}
