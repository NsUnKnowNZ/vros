//! The engine: a heap, a stack, the standard objects, and the
//! interpreter that runs code on them.
//!
//! # Keeping values alive
//!
//! The collector runs only where the interpreter says it may (a jump
//! backwards, a call). What it must not free at such a moment is on the
//! stack, in an environment or object reachable from there, or on the
//! list `fresh`: every value made on the heap is put on that list, and
//! so is every value a call into JavaScript hands back to native code.
//! A native function's part of the list is dropped when it returns
//! (its result is on the stack by then). So native code may hold the
//! values it made or was handed in plain Rust variables, across calls
//! back into JavaScript too. What it must not do is take a value *out*
//! of an object and keep only the Rust copy across such a call: that
//! copy it roots itself, with [`Vm::keep`].

mod call;
mod convert;
mod interp;
mod ops;
mod props;
mod realm;

pub use convert::{Hint, string_to_number, to_int32, to_uint32, trim};
pub use props::Desc;
pub use realm::Realm;

use crate::atom::{Atoms, FnvMap, a};
use crate::code::FnProto;
use crate::heap::{Env, Heap};
use crate::object::{Kind, Object};
use crate::stack::Limit;
use crate::value::{Atom, EnvId, Key, ObjId, StrId, SymId, Value};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

/// What an operation gives: its value, or the value it threw.
pub type Res<T = Value> = Result<T, Value>;

/// How a frame was entered, which says what leaving it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entered {
    Call,
    /// By `new`: a result that is not an object is replaced by `this`.
    Construct,
}

pub(crate) struct Frame {
    pub proto: Rc<FnProto>,
    pub pc: u32,
    /// Where on the stack the function itself is; `this` follows, then
    /// the parameters and the other variables.
    pub base: u32,
    pub env: Option<EnvId>,
    pub new_target: Value,
    /// The arguments beyond the parameters.
    pub extra: Vec<Value>,
    /// How many arguments were given.
    pub argc: u32,
    pub entered: Entered,
    /// Native code made this call: when the frame is left, the
    /// interpreter hands back to it.
    pub stop: bool,
    /// `fresh` as long as it was when the frame was entered.
    pub fresh: u32,
}

/// Where an exception goes.
pub(crate) struct Handler {
    /// The number of the frame that catches.
    pub frame: u32,
    pub pc: u32,
    /// The stack and the environment as they were at the `try`.
    pub stack: u32,
    pub env: Option<EnvId>,
}

/// A top-level `let`, `const` or `class`: these are shared by all
/// scripts but are not properties of the global object.
pub(crate) struct Lexical {
    pub value: Value,
    pub constant: bool,
}

/// The most frames of JavaScript functions inside one another.
pub(crate) const MAX_FRAMES: usize = 10_000;
/// How much of the machine's stack native code may use.
const NATIVE_STACK: usize = 768 * 1024;

pub struct Vm {
    pub heap: Heap,
    pub atoms: Atoms,
    pub realm: Realm,
    /// Every running function's frame, one after another.
    pub(crate) stack: Vec<Value>,
    pub(crate) frames: Vec<Frame>,
    pub(crate) handlers: Vec<Handler>,
    /// Values native code holds (see the module's notes).
    pub(crate) fresh: Vec<Value>,
    pub(crate) lexicals: FnvMap<Atom, Lexical>,
    /// The heap string of each atom that was needed as a value.
    atom_strings: Vec<Option<StrId>>,
    /// The array of strings each tagged template gives its function:
    /// by the code it is in and its number there.
    pub(crate) templates: FnvMap<(usize, u32), ObjId>,
    pub(crate) limit: Limit,
    /// The arrays being joined into strings right now: one found
    /// inside itself is written as nothing.
    pub(crate) joining: Vec<ObjId>,
    /// What `print` and `console.log` wrote, for tests and for a host
    /// that wants it.
    pub output: Vec<String>,
}

impl Default for Vm {
    fn default() -> Vm {
        Vm::new()
    }
}

impl Vm {
    pub fn new() -> Vm {
        let mut heap = Heap::new();
        let mut atoms = Atoms::new();
        let realm = Realm::bare(&mut heap, &mut atoms);
        let mut vm = Vm {
            heap,
            atoms,
            realm,
            stack: Vec::with_capacity(1024),
            frames: Vec::new(),
            handlers: Vec::new(),
            fresh: Vec::new(),
            lexicals: FnvMap::default(),
            atom_strings: Vec::new(),
            templates: FnvMap::default(),
            limit: Limit::new(NATIVE_STACK),
            joining: Vec::new(),
            output: Vec::new(),
        };
        realm::fill(&mut vm);
        vm.fresh.clear();
        vm
    }

    // ----- Running programs -----

    /// Runs a script. Gives the value of the last expression statement
    /// it ran, or what it threw. Either stays alive until the next
    /// call into the engine.
    pub fn eval(&mut self, source: &str) -> Res {
        self.run_script(source, "script")
    }

    /// The same; `name` is what messages call the source.
    pub fn run_script(&mut self, source: &str, name: &str) -> Res {
        let outermost = self.frames.is_empty();
        if outermost {
            self.limit = Limit::new(NATIVE_STACK);
            self.fresh.clear();
        }
        let proto = match crate::compile::script(self, source, name) {
            Ok(p) => p,
            Err(e) => return self.syntax_error(&e),
        };
        let locals = proto.code.get().map_or(0, |c| c.locals as usize);
        let base = self.stack.len();
        self.stack.push(Value::Undefined);
        self.stack.push(Value::Object(self.realm.global));
        self.stack.resize(base + 2 + locals, Value::Undefined);
        self.frames.push(Frame {
            proto,
            pc: 0,
            base: base as u32,
            env: None,
            new_target: Value::Undefined,
            extra: Vec::new(),
            argc: 0,
            entered: Entered::Call,
            stop: true,
            fresh: self.fresh.len() as u32,
        });
        match self.run() {
            Ok(v) => Ok(self.keep(v)),
            Err(e) => Err(self.keep(e)),
        }
    }

    /// Runs a script and gives its value, or what it threw, as text.
    pub fn eval_text(&mut self, source: &str) -> Result<String, String> {
        match self.eval(source) {
            Ok(v) => match self.to_text(v) {
                Ok(text) => Ok(text),
                Err(e) => Err(self.describe(e)),
            },
            Err(e) => Err(self.describe(e)),
        }
    }

    // ----- Making things on the heap -----

    /// Roots a value for as long as the native function running (or,
    /// outside any, the engine's caller) goes on.
    pub fn keep(&mut self, v: Value) -> Value {
        if matches!(
            v,
            Value::Object(_) | Value::Str(_) | Value::Sym(_) | Value::Big(_)
        ) {
            self.fresh.push(v);
        }
        v
    }

    pub fn alloc(&mut self, o: Object) -> ObjId {
        let id = self.heap.alloc_object(o);
        self.fresh.push(Value::Object(id));
        id
    }

    /// A plain object whose prototype is `Object.prototype`.
    pub fn object(&mut self) -> ObjId {
        let proto = self.realm.object_proto;
        self.alloc(Object::new(Some(proto), Kind::Plain))
    }

    pub fn object_with(&mut self, proto: Option<ObjId>) -> ObjId {
        self.alloc(Object::new(proto, Kind::Plain))
    }

    pub fn str_units(&mut self, units: Rc<[u16]>) -> StrId {
        let id = self.heap.alloc_str(units);
        self.fresh.push(Value::Str(id));
        id
    }

    pub fn str_from(&mut self, units: &[u16]) -> StrId {
        self.str_units(Rc::from(units))
    }

    /// A string value from Rust text.
    pub fn str(&mut self, text: &str) -> Value {
        let units: Vec<u16> = text.encode_utf16().collect();
        Value::Str(self.str_units(Rc::from(units)))
    }

    pub fn symbol(&mut self, description: Option<Rc<[u16]>>) -> SymId {
        let id = self.heap.alloc_symbol(description);
        self.fresh.push(Value::Sym(id));
        id
    }

    pub(crate) fn alloc_env(&mut self, env: Env) -> EnvId {
        self.heap.alloc_env(env)
    }

    /// The code units of a string.
    pub fn units(&mut self, s: StrId) -> Rc<[u16]> {
        self.heap.units(s)
    }

    /// A string as Rust text (lone surrogates become U+FFFD).
    pub fn text(&mut self, s: StrId) -> String {
        String::from_utf16_lossy(&self.heap.units(s))
    }

    /// The string that an atom spells, as a value. Made once.
    pub fn atom_value(&mut self, atom: Atom) -> Value {
        let i = atom.0 as usize;
        if self.atom_strings.len() <= i {
            self.atom_strings.resize(i + 1, None);
        }
        if let Some(s) = self.atom_strings[i] {
            return Value::Str(s);
        }
        let units = self.atoms.units(atom).clone();
        let s = self.heap.alloc_str(units);
        self.heap.set_str_key(s, Key::Atom(atom));
        self.atom_strings[i] = Some(s);
        Value::Str(s)
    }

    /// A property key as the value a program sees (`for in`,
    /// `Object.keys`).
    pub fn key_value(&mut self, key: Key) -> Value {
        match key {
            Key::Index(i) => {
                let text = alloc::format!("{i}");
                self.str(&text)
            }
            Key::Atom(atom) => self.atom_value(atom),
            Key::Sym(s) => Value::Sym(s),
        }
    }

    /// A key as text, for messages.
    pub fn key_text(&mut self, key: Key) -> String {
        match key {
            Key::Index(i) => alloc::format!("{i}"),
            Key::Atom(atom) => String::from_utf16_lossy(self.atoms.units(atom)),
            Key::Sym(s) => {
                let d = self.heap.symbol(s).description.clone();
                alloc::format!(
                    "Symbol({})",
                    d.map(|d| String::from_utf16_lossy(&d)).unwrap_or_default()
                )
            }
        }
    }

    pub fn atom_text(&self, atom: Atom) -> String {
        String::from_utf16_lossy(self.atoms.units(atom))
    }

    // ----- Errors -----

    /// A new error object of the kind whose prototype is given.
    pub fn error(&mut self, proto: ObjId, message: &str) -> Value {
        let o = self.alloc(Object::new(Some(proto), Kind::Error));
        let m = self.str(message);
        self.heap.obj_mut(o).props.set(
            Key::Atom(a::MESSAGE),
            crate::object::Prop::data(m, crate::object::HIDDEN),
        );
        Value::Object(o)
    }

    pub fn type_error<T>(&mut self, message: &str) -> Res<T> {
        let proto = self.realm.type_error_proto;
        Err(self.error(proto, message))
    }

    pub fn range_error<T>(&mut self, message: &str) -> Res<T> {
        let proto = self.realm.range_error_proto;
        Err(self.error(proto, message))
    }

    pub fn reference_error<T>(&mut self, message: &str) -> Res<T> {
        let proto = self.realm.reference_error_proto;
        Err(self.error(proto, message))
    }

    pub fn syntax_error<T>(&mut self, message: &str) -> Res<T> {
        let proto = self.realm.syntax_error_proto;
        Err(self.error(proto, message))
    }

    /// What a thrown value says, for a host or a test to show:
    /// `TypeError: x is not a function`.
    pub fn describe(&mut self, thrown: Value) -> String {
        if let Value::Object(o) = thrown {
            let name = self.get(thrown, Key::Atom(a::NAME));
            let message = self.get(thrown, Key::Atom(a::MESSAGE));
            if let (Ok(name), Ok(message)) = (name, message)
                && self.heap.obj(o).kind.is_error()
            {
                let name = self.display(name);
                let message = self.display(message);
                return if message.is_empty() {
                    name
                } else {
                    alloc::format!("{name}: {message}")
                };
            }
        }
        self.display(thrown)
    }

    /// A value as text for a person: like `String(v)`, but never runs
    /// the program's code and never fails.
    pub fn display(&mut self, v: Value) -> String {
        match v {
            Value::Undefined | Value::Empty => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(b) => alloc::format!("{b}"),
            Value::Number(n) => crate::num::to_string(n),
            Value::Str(s) => self.text(s),
            Value::Sym(s) => self.key_text(Key::Sym(s)),
            Value::Big(_) => "[bigint]".into(),
            Value::Object(o) => {
                let obj = self.heap.obj(o);
                if obj.is_callable() {
                    "[function]".into()
                } else if obj.is_array() {
                    "[array]".into()
                } else {
                    "[object]".into()
                }
            }
        }
    }

    // ----- Collecting garbage -----

    /// Collects now if enough was allocated since the last time. Only
    /// the interpreter calls this, where every live value is rooted.
    pub(crate) fn safepoint(&mut self) {
        if self.heap.wants_collection() {
            self.collect();
        }
    }

    pub fn collect(&mut self) {
        for i in 0..self.stack.len() {
            let v = self.stack[i];
            self.heap.mark(v);
        }
        for i in 0..self.fresh.len() {
            let v = self.fresh[i];
            self.heap.mark(v);
        }
        for f in &self.frames {
            self.heap.mark_env(f.env);
            self.heap.mark(f.new_target);
            for v in &f.extra {
                self.heap.mark(*v);
            }
            // The running code's constants: the function object on the
            // stack keeps them too, but the top of a script has none.
            self.heap.mark_proto(&f.proto);
        }
        for h in &self.handlers {
            self.heap.mark_env(h.env);
        }
        for l in self.lexicals.values() {
            self.heap.mark(l.value);
        }
        for s in self.atom_strings.iter().flatten() {
            self.heap.mark(Value::Str(*s));
        }
        for o in self.templates.values() {
            self.heap.mark_object(*o);
        }
        self.realm.mark(&mut self.heap);
        self.heap.finish_collection();
    }

    /// The well-known symbol `Symbol.iterator`, and the like.
    pub fn sym_key(&self, s: SymId) -> Key {
        Key::Sym(s)
    }
}

impl Kind {
    pub fn is_error(&self) -> bool {
        matches!(self, Kind::Error)
    }
}

