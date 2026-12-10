//! The heap and its garbage collector.
//!
//! Objects, strings, symbols and environments live in rows
//! ([`Arena`]), each addressed by its place in the row. Nothing on the
//! heap is freed when a value is dropped: every so often the collector
//! starts from the roots (the stack, the global object and what the
//! running native code holds), marks all it can reach, and frees the
//! rest (mark and sweep). No `unsafe`: a stale number can at worst
//! name the wrong object, and in tests every freed place is poisoned
//! so that such a mistake is caught at once.

use crate::object::{Kind, Object, Slot};
use crate::value::{Atom, BigId, EnvId, Key, ObjId, StrId, SymId, Value};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// A string: its code units, or two strings to be joined when the
/// units are first asked for. Joining late makes building a long
/// string piece by piece cost its length once, not once per piece.
#[derive(Debug)]
pub enum StrData {
    Flat(Rc<[u16]>),
    Rope(StrId, StrId, u32),
}

#[derive(Debug)]
pub struct Str {
    pub data: StrData,
    /// The property key this string is, once it was used as one.
    pub key: Option<Key>,
}

#[derive(Debug)]
pub struct Symbol {
    pub description: Option<Rc<[u16]>>,
}

#[derive(Debug, Default)]
pub struct BigInt {
    pub negative: bool,
    /// The magnitude in pieces of 32 bits, lowest first, no zero on
    /// top.
    pub magnitude: Vec<u32>,
}

/// The captured variables of one scope.
#[derive(Debug, Default)]
pub struct Env {
    pub parent: Option<EnvId>,
    pub slots: Vec<Value>,
    /// The variables' names, kept where names are looked up at run
    /// time (around `eval` and `with`).
    pub names: Option<Rc<[Atom]>>,
    /// For a `with`: the object whose properties are looked at first.
    pub with: Option<ObjId>,
    /// Variables that `eval` declared here at run time.
    pub extra: Vec<(Atom, Value)>,
}

struct Arena<T> {
    slots: Vec<Option<T>>,
    marks: Vec<bool>,
    free: Vec<u32>,
    live: usize,
}

impl<T> Arena<T> {
    fn new() -> Arena<T> {
        Arena {
            slots: Vec::new(),
            marks: Vec::new(),
            free: Vec::new(),
            live: 0,
        }
    }

    fn alloc(&mut self, item: T) -> u32 {
        self.live += 1;
        match self.free.pop() {
            Some(i) => {
                self.slots[i as usize] = Some(item);
                i
            }
            None => {
                self.slots.push(Some(item));
                self.marks.push(false);
                (self.slots.len() - 1) as u32
            }
        }
    }

    #[track_caller]
    fn get(&self, i: u32) -> &T {
        match &self.slots[i as usize] {
            Some(item) => item,
            None => panic!("a freed place on the heap was used"),
        }
    }

    #[track_caller]
    fn get_mut(&mut self, i: u32) -> &mut T {
        match &mut self.slots[i as usize] {
            Some(item) => item,
            None => panic!("a freed place on the heap was used"),
        }
    }

    /// Marks; true if it was not marked before.
    fn mark(&mut self, i: u32) -> bool {
        !core::mem::replace(&mut self.marks[i as usize], true)
    }

    /// Frees what is not marked and clears the marks. With `poison`,
    /// freed places are never used again.
    fn sweep(&mut self, poison: bool) {
        for i in 0..self.slots.len() {
            if !self.marks[i] && self.slots[i].is_some() {
                self.slots[i] = None;
                self.live -= 1;
                if !poison {
                    self.free.push(i as u32);
                }
            }
            self.marks[i] = false;
        }
    }
}

enum Gray {
    Obj(ObjId),
    Str(StrId),
    Env(EnvId),
}

/// Collects what a heap thing points at.
#[derive(Default)]
pub struct Tracer {
    edges: Vec<Edge>,
    /// The number of the collection under way.
    pub epoch: u64,
}

enum Edge {
    Value(Value),
    Env(EnvId),
}

impl Tracer {
    pub fn value(&mut self, v: Value) {
        match v {
            Value::Object(_) | Value::Str(_) | Value::Sym(_) | Value::Big(_) => {
                self.edges.push(Edge::Value(v));
            }
            _ => {}
        }
    }

    pub fn object(&mut self, o: ObjId) {
        self.edges.push(Edge::Value(Value::Object(o)));
    }

    pub fn maybe(&mut self, o: Option<ObjId>) {
        if let Some(o) = o {
            self.object(o);
        }
    }

    pub fn key(&mut self, k: Key) {
        if let Key::Sym(s) = k {
            self.edges.push(Edge::Value(Value::Sym(s)));
        }
    }

    pub fn env(&mut self, e: Option<EnvId>) {
        if let Some(e) = e {
            self.edges.push(Edge::Env(e));
        }
    }
}

pub struct Heap {
    objects: Arena<Object>,
    strings: Arena<Str>,
    symbols: Arena<Symbol>,
    bigints: Arena<BigInt>,
    envs: Arena<Env>,
    gray: Vec<Gray>,
    tracer: Tracer,
    /// How much was allocated since the last collection, and how much
    /// may be before the next.
    debt: usize,
    budget: usize,
    /// Collect at every chance and never reuse a freed place: finds
    /// values that were not kept reachable. For tests.
    pub stress: bool,
    pub collections: u64,
}

/// The least that is allocated between two collections.
const BUDGET_MIN: usize = 64 * 1024;

impl Default for Heap {
    fn default() -> Heap {
        Heap::new()
    }
}

impl Heap {
    pub fn new() -> Heap {
        Heap {
            objects: Arena::new(),
            strings: Arena::new(),
            symbols: Arena::new(),
            bigints: Arena::new(),
            envs: Arena::new(),
            gray: Vec::new(),
            tracer: Tracer::default(),
            debt: 0,
            budget: BUDGET_MIN,
            stress: false,
            collections: 0,
        }
    }

    /// Whether enough was allocated that a collection is due.
    pub fn wants_collection(&self) -> bool {
        self.stress || self.debt >= self.budget
    }

    pub fn live_objects(&self) -> usize {
        self.objects.live
    }

    pub fn live_strings(&self) -> usize {
        self.strings.live
    }

    pub fn alloc_object(&mut self, o: Object) -> ObjId {
        self.debt += 4;
        ObjId(self.objects.alloc(o))
    }

    pub fn alloc_str(&mut self, units: Rc<[u16]>) -> StrId {
        self.debt += 1 + units.len() / 32;
        StrId(self.strings.alloc(Str {
            data: StrData::Flat(units),
            key: None,
        }))
    }

    /// The two strings one after the other.
    pub fn alloc_rope(&mut self, left: StrId, right: StrId) -> StrId {
        let len = self.str_len(left) + self.str_len(right);
        self.debt += 1;
        StrId(self.strings.alloc(Str {
            data: StrData::Rope(left, right, len),
            key: None,
        }))
    }

    pub fn alloc_symbol(&mut self, description: Option<Rc<[u16]>>) -> SymId {
        self.debt += 1;
        SymId(self.symbols.alloc(Symbol { description }))
    }

    pub fn alloc_bigint(&mut self, b: BigInt) -> BigId {
        self.debt += 1 + b.magnitude.len() / 8;
        BigId(self.bigints.alloc(b))
    }

    pub fn alloc_env(&mut self, e: Env) -> EnvId {
        self.debt += 1 + e.slots.len() / 4;
        EnvId(self.envs.alloc(e))
    }

    #[track_caller]
    pub fn obj(&self, o: ObjId) -> &Object {
        self.objects.get(o.0)
    }

    #[track_caller]
    pub fn obj_mut(&mut self, o: ObjId) -> &mut Object {
        self.objects.get_mut(o.0)
    }

    #[track_caller]
    pub fn env(&self, e: EnvId) -> &Env {
        self.envs.get(e.0)
    }

    #[track_caller]
    pub fn env_mut(&mut self, e: EnvId) -> &mut Env {
        self.envs.get_mut(e.0)
    }

    #[track_caller]
    pub fn symbol(&self, s: SymId) -> &Symbol {
        self.symbols.get(s.0)
    }

    #[track_caller]
    pub fn bigint(&self, b: BigId) -> &BigInt {
        self.bigints.get(b.0)
    }

    #[track_caller]
    pub fn str_len(&self, s: StrId) -> u32 {
        match &self.strings.get(s.0).data {
            StrData::Flat(u) => u.len() as u32,
            StrData::Rope(_, _, len) => *len,
        }
    }

    pub fn str_key(&self, s: StrId) -> Option<Key> {
        self.strings.get(s.0).key
    }

    pub fn set_str_key(&mut self, s: StrId, key: Key) {
        self.strings.get_mut(s.0).key = Some(key);
    }

    /// The code units of a string, joining its pieces first if it is
    /// still in pieces.
    #[track_caller]
    pub fn units(&mut self, s: StrId) -> Rc<[u16]> {
        let len = match &self.strings.get(s.0).data {
            StrData::Flat(u) => return u.clone(),
            StrData::Rope(_, _, len) => *len as usize,
        };
        // Walk the pieces left to right without recursion: a string
        // built by appending is a rope as deep as it is long.
        let mut out = Vec::with_capacity(len);
        let mut todo = alloc::vec![s];
        while let Some(piece) = todo.pop() {
            match &self.strings.get(piece.0).data {
                StrData::Flat(u) => out.extend_from_slice(u),
                StrData::Rope(l, r, _) => {
                    todo.push(*r);
                    todo.push(*l);
                }
            }
        }
        let units: Rc<[u16]> = Rc::from(out);
        self.strings.get_mut(s.0).data = StrData::Flat(units.clone());
        units
    }

    // ----- Collection -----

    /// Marks a root.
    pub fn mark(&mut self, v: Value) {
        match v {
            Value::Object(o) => {
                if self.objects.mark(o.0) {
                    self.gray.push(Gray::Obj(o));
                }
            }
            Value::Str(s) => {
                if self.strings.mark(s.0) {
                    self.gray.push(Gray::Str(s));
                }
            }
            Value::Sym(s) => {
                self.symbols.mark(s.0);
            }
            Value::Big(b) => {
                self.bigints.mark(b.0);
            }
            _ => {}
        }
    }

    pub fn mark_object(&mut self, o: ObjId) {
        self.mark(Value::Object(o));
    }

    pub fn mark_env(&mut self, e: Option<EnvId>) {
        if let Some(e) = e
            && self.envs.mark(e.0)
        {
            self.gray.push(Gray::Env(e));
        }
    }

    /// Marks the constants of a function's code (and of the functions
    /// written inside it) as roots.
    pub fn mark_proto(&mut self, proto: &crate::code::FnProto) {
        let mut tracer = core::mem::take(&mut self.tracer);
        tracer.epoch = self.collections + 1;
        crate::function::trace_proto(proto, &mut tracer);
        for edge in tracer.edges.drain(..) {
            match edge {
                Edge::Value(v) => self.mark(v),
                Edge::Env(e) => self.mark_env(Some(e)),
            }
        }
        self.tracer = tracer;
    }

    /// After the roots are marked: marks all they reach, frees the
    /// rest.
    pub fn finish_collection(&mut self) {
        while let Some(g) = self.gray.pop() {
            let mut tracer = core::mem::take(&mut self.tracer);
            tracer.epoch = self.collections + 1;
            match g {
                Gray::Obj(o) => trace_object(self.objects.get(o.0), &mut tracer),
                Gray::Str(s) => {
                    if let StrData::Rope(l, r, _) = &self.strings.get(s.0).data {
                        tracer.value(Value::Str(*l));
                        tracer.value(Value::Str(*r));
                    }
                }
                Gray::Env(e) => {
                    let env = self.envs.get(e.0);
                    tracer.env(env.parent);
                    tracer.maybe(env.with);
                    for v in &env.slots {
                        tracer.value(*v);
                    }
                    for (_, v) in &env.extra {
                        tracer.value(*v);
                    }
                }
            }
            for edge in tracer.edges.drain(..) {
                match edge {
                    Edge::Value(v) => self.mark(v),
                    Edge::Env(e) => self.mark_env(Some(e)),
                }
            }
            self.tracer = tracer;
        }
        let poison = self.stress;
        self.objects.sweep(poison);
        self.strings.sweep(poison);
        self.symbols.sweep(poison);
        self.bigints.sweep(poison);
        self.envs.sweep(poison);
        let live = self.objects.live * 4 + self.strings.live + self.envs.live * 2;
        self.budget = BUDGET_MIN.max(live);
        self.debt = 0;
        self.collections += 1;
    }
}

fn trace_object(o: &Object, t: &mut Tracer) {
    t.maybe(o.proto);
    for (k, p) in o.props.iter() {
        t.key(k);
        match p.slot {
            Slot::Data(v) => t.value(v),
            Slot::Accessor(g, s) => {
                t.maybe(g);
                t.maybe(s);
            }
        }
    }
    match &o.kind {
        Kind::Plain | Kind::Error | Kind::Boolean(_) | Kind::Number(_) | Kind::Raw(_) => {}
        Kind::Array(a) => {
            for v in &a.elems {
                t.value(*v);
            }
        }
        Kind::Closure(c) => c.trace(t),
        Kind::Native(n) => n.trace(t),
        Kind::Bound(b) => {
            t.object(b.target);
            t.value(b.this);
            for v in &b.args {
                t.value(*v);
            }
        }
        Kind::Str(s) => t.value(Value::Str(*s)),
        Kind::Symbol(s) => t.value(Value::Sym(*s)),
        Kind::Arguments(m) => {
            if let Some(m) = m {
                t.env(Some(m.env));
            }
        }
        Kind::ForIn(f) => {
            t.maybe(f.object);
            for k in f.keys.iter().chain(f.seen.iter()) {
                t.key(*k);
            }
        }
        Kind::Iter { over, .. } => t.value(*over),
        Kind::Record(values) => {
            for v in values {
                t.value(*v);
            }
        }
    }
}
