//! The engine: a heap, a stack, the standard objects, and the
//! interpreter that runs code on them.

use crate::atom::Atoms;
use crate::heap::Heap;
use crate::value::Value;
use alloc::vec::Vec;

pub struct Vm {
    pub heap: Heap,
    pub atoms: Atoms,
    /// Every running function's frame, one after another.
    pub(crate) stack: Vec<Value>,
}
