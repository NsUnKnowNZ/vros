//! Functions as objects hold them: one written in JavaScript (a
//! [`Closure`]) or one of the engine's own (a [`Native`]).

use crate::code::FnProto;
use crate::heap::Tracer;
use crate::value::{EnvId, ObjId, Value};
use crate::vm::Vm;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// A function written in JavaScript: its code and the variables around
/// it that it uses.
#[derive(Debug)]
pub struct Closure {
    pub proto: Rc<FnProto>,
    /// The environment it was made in.
    pub env: Option<EnvId>,
    /// For a method: the object it was written in, whose prototype
    /// `super` starts from.
    pub home: Option<ObjId>,
    /// For a class constructor: the function that gives a new object
    /// its fields.
    pub fields: Option<ObjId>,
    /// Its `length`, `name` and `prototype` properties are not made
    /// yet: most functions are never asked for them.
    pub bare: bool,
}

impl Closure {
    pub fn trace(&self, t: &mut Tracer) {
        t.env(self.env);
        t.maybe(self.home);
        t.maybe(self.fields);
        trace_proto(&self.proto, t);
    }
}

/// The strings among the constants of a function's code, and of the
/// functions written inside it: they live as long as any function made
/// of the code does. Walked once per collection however many functions
/// share the code.
pub fn trace_proto(proto: &FnProto, t: &mut Tracer) {
    if proto.marked.replace(t.epoch) == t.epoch {
        return;
    }
    if let Some(code) = proto.code.get() {
        for v in &code.consts {
            t.value(*v);
        }
        for inner in &code.protos {
            trace_proto(inner, t);
        }
    }
}

/// What a call hands a native function: `this`, what `new` was applied
/// to (if it was a `new`), and where its arguments are on the stack.
#[derive(Clone, Copy, Debug)]
pub struct Args {
    pub this: Value,
    /// `undefined` for a plain call.
    pub new_target: Value,
    /// The function being called.
    pub callee: ObjId,
    pub(crate) base: u32,
    pub(crate) count: u32,
}

impl Args {
    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_new(&self) -> bool {
        !self.new_target.is_undefined()
    }
}

/// A native function's body. An `Err` is the value thrown.
pub type NativeFn = fn(&mut Vm, Args) -> Result<Value, Value>;

/// One of the engine's own functions.
pub struct Native {
    pub f: NativeFn,
    /// May be used with `new`.
    pub constructor: bool,
    /// A number the body may tell cases apart by, where one body
    /// serves several functions.
    pub magic: u32,
    /// Values the function keeps (the promise a resolver settles, and
    /// the like).
    pub captures: Vec<Value>,
}

impl core::fmt::Debug for Native {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Native(magic {})", self.magic)
    }
}

impl Native {
    pub fn trace(&self, t: &mut Tracer) {
        for v in &self.captures {
            t.value(*v);
        }
    }
}
