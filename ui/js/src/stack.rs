//! How much of the thread's stack is in use, so that code nested too
//! deeply is refused instead of running off the stack's end. The parser
//! and the interpreter both call themselves once per level of nesting.

/// About where the stack is now: the address of a local variable.
#[inline(never)]
pub fn now() -> usize {
    let marker = 0u8;
    core::hint::black_box(core::ptr::from_ref(&marker) as usize)
}

/// A place on the stack and how far from it use may go.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    base: usize,
    budget: usize,
}

impl Limit {
    /// From here, `budget` bytes may be used.
    pub fn new(budget: usize) -> Limit {
        Limit {
            base: now(),
            budget,
        }
    }

    /// Whether more than the budget is in use.
    pub fn passed(&self) -> bool {
        now().abs_diff(self.base) > self.budget
    }
}
