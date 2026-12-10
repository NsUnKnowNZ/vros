//! The standard objects (ECMA-262 §19 to §28): what a program finds on
//! the global object before it has run a line.

mod array;
mod error;
mod function;
mod global;
mod object;

use crate::function::Args;
use crate::object::Kind;
use crate::value::{ObjId, Value};
use crate::vm::{Res, Vm};

pub fn install(vm: &mut Vm) {
    object::install(vm);
    function::install(vm);
    error::install(vm);
    array::install(vm);
    global::install(vm);
}

impl Vm {
    /// A value the running native function was made with.
    pub(crate) fn capture(&self, args: &Args, i: usize) -> Value {
        match &self.heap.obj(args.callee).kind {
            Kind::Native(n) => n.captures.get(i).copied().unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        }
    }

    /// The number the running native function was made with.
    pub(crate) fn magic(&self, args: &Args) -> u32 {
        match &self.heap.obj(args.callee).kind {
            Kind::Native(n) => n.magic,
            _ => 0,
        }
    }

    /// `ToObject(this)`.
    pub(crate) fn this_object(&mut self, args: &Args) -> Res<ObjId> {
        self.to_object(args.this)
    }
}
