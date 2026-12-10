//! What the compiler makes of a function and the interpreter runs: a
//! row of small instructions for a stack machine.
//!
//! A running function has a *frame* on the engine's one stack of
//! values: the function itself, `this`, its parameters, its other
//! frame variables and temporaries, and above them the operands of the
//! expression being worked out. An instruction takes its operands from
//! the top of the stack and leaves its result there; the comments
//! below show the top of the stack before and after, rightmost on top.
//!
//! Every instruction fits in eight bytes. Names are [`Atom`] numbers,
//! jump targets are places in the same row.

use crate::ast;
use crate::value::{Atom, Value};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    // ----- Values -----
    /// `-> undefined`
    Undefined,
    /// `-> null`
    Null,
    /// `-> true`
    True,
    /// `-> false`
    False,
    /// `-> (nothing a program can see)`: a hole, a variable not yet
    /// declared.
    Empty,
    /// `-> n`
    Int(i32),
    /// `-> consts[i]`: a number or a string.
    Const(u32),
    /// `-> this`, or a ReferenceError in a derived constructor before
    /// `super()` returned.
    This,
    /// `-> new.target`
    NewTarget,
    /// `-> the running function`
    Callee,
    /// `-> the global object`
    Global,

    // ----- The stack -----
    /// `a ->`
    Pop,
    /// `a -> a a`
    Dup,
    /// `a b -> a b a b`
    Dup2,
    /// `a b -> b a`
    Swap,
    /// `a b c -> c a b`
    Rot3,
    /// `a b c d -> d a b c`
    Rot4,

    // ----- Variables in the frame -----
    /// `-> v`
    GetLocal(u32),
    /// `v ->`
    SetLocal(u32),
    /// `v -> v`: a ReferenceError naming the variable if `v` is
    /// [`Value::Empty`] (its `let`, `const` or `class` has not run).
    CheckDead(Atom),
    /// A TypeError: assignment to the constant named.
    ThrowConst(Atom),

    // ----- Variables in environments -----
    /// `-> v`: slot `slot` of the environment `depth` steps out.
    GetEnv {
        depth: u16,
        slot: u16,
    },
    /// `v ->`
    SetEnv {
        depth: u16,
        slot: u16,
    },
    /// Enters a scope that has an environment: `shapes[i]` says how
    /// many variables and which start dead.
    PushEnv(u32),
    /// Leaves it.
    PopEnv,
    /// Replaces the innermost environment by a copy of itself: each
    /// turn of a `for (let ...)` loop has its own variables.
    CopyEnv,

    // ----- Names found at run time -----
    /// `-> v`: a global variable (a top-level `let`, `const` or
    /// `class` of any script, else a property of the global object);
    /// a ReferenceError if there is none.
    GetGlobal(Atom),
    /// `-> v`: the same, but `undefined` if there is none (`typeof
    /// name`).
    GetGlobalOrUndefined(Atom),
    /// `v ->`: assigns; in strict code a ReferenceError if there is
    /// none, else the global object gets a new property.
    SetGlobal(Atom),
    /// `v ->`: gives a top-level `let`, `const` or `class` its first
    /// value.
    InitGlobal(Atom),
    /// Declares a top-level `var` (a property of the global object,
    /// `undefined` unless it exists).
    DeclareVar(Atom),
    /// `f ->`: declares a top-level function.
    DeclareFunction(Atom),
    /// Declares a top-level `let` or `class` (`flag` 0) or `const`
    /// (`flag` 1), dead until initialised. A SyntaxError if the name
    /// is taken.
    DeclareLexical {
        name: Atom,
        constant: bool,
    },
    /// `-> v`: a name looked up through the environments' names
    /// (inside `with`, around `eval`), then as a global.
    GetName(Atom),
    /// `-> v`, or `undefined` if there is none.
    GetNameOrUndefined(Atom),
    /// `-> this-for-a-call v`: for `name(...)` inside `with`.
    GetNameForCall(Atom),
    /// `v ->`
    SetName(Atom),
    /// `-> bool`
    DeleteName(Atom),

    // ----- Properties -----
    /// `o -> o.name`
    GetProp(Atom),
    /// `o v -> v`: `o.name = v`
    SetProp(Atom),
    /// `o k -> o[k]`
    GetElem,
    /// `o k v -> v`: `o[k] = v`
    SetElem,
    /// `o -> bool`
    DeleteProp(Atom),
    /// `o k -> bool`
    DeleteElem,
    /// `this -> super.name` (looked up from the home object's
    /// prototype).
    GetSuper(Atom),
    /// `this k -> super[k]`
    GetSuperElem,
    /// `this v -> v`
    SetSuper(Atom),
    /// `this k v -> v`
    SetSuperElem,
    /// `o -> o.#name`; `name` is the private name's variable, on top:
    /// `o key -> v`.
    GetPrivate,
    /// `o key v -> v`
    SetPrivate,
    /// `o key -> bool`: `#name in o`
    HasPrivate,
    /// `k o -> bool`: `k in o`
    In,
    /// `v c -> bool`: `v instanceof c`
    InstanceOf,
    /// `k -> k'`: if `k` is an object, the property key that it is (a
    /// string or a symbol), worked out once where the key is used
    /// twice.
    ToKey,
    /// `v -> v`: a TypeError if `v` is `undefined` or `null` (taking
    /// apart with a pattern that names nothing).
    RequireObject,
    /// A SyntaxError whose message is `consts[i]`: something of the
    /// language that is not built yet.
    Unsupported(u32),

    // ----- Making objects -----
    /// `-> {}`
    NewObject,
    /// `-> []`, with room for so many elements.
    NewArray(u32),
    /// `o v -> o`: an own data property, as in `{name: v}`.
    DefineField(Atom),
    /// `o k v -> o`: `{[k]: v}`
    DefineElem,
    /// `o f -> o`: a method, whose home object `o` becomes; `flags`
    /// are [`def`] bits.
    DefineMethod {
        name: Atom,
        flags: u8,
    },
    /// `o k f -> o`
    DefineMethodElem(u8),
    /// `o v -> o`: `{__proto__: v}`
    SetProto,
    /// `o src -> o`: `{...src}`
    CopyProps,
    /// `src k1 .. kn -> rest`: the properties of `src` but those
    /// keys (`{a, b, ...rest} = src`).
    RestProps(u32),
    /// `a v -> a`: appends.
    ArrayPush,
    /// `a -> a`: appends a hole.
    ArrayHole,
    /// `a iterable -> a`: appends everything it gives.
    ArraySpread,
    /// `-> array`: the strings of the tagged template `templates[i]`,
    /// the same array each time.
    Template(u32),
    /// `-> f`: a function from `protos[i]` in the current environment.
    Closure(u32),
    /// `heritage ctor -> proto ctor`: makes a class of the constructor
    /// (`heritage` is [`Value::Empty`] without `extends`).
    Class,
    /// `o f -> o f`: `f` gets `o` as its home object (for `super`).
    SetHome,
    /// `ctor list -> ctor`: the fields each new object of the class
    /// gets: an array of keys and functions in turn, each function
    /// giving the value of the field before it.
    SetFields,
    /// `k f -> k f`: names a function that has no name of its own
    /// after the key `k`.
    SetFnName,
    /// `-> arguments`
    Arguments,
    /// `-> array`: the arguments from this index on.
    Rest(u32),

    // ----- Operators -----
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    /// `v -> -v`
    Neg,
    /// `v -> +v`
    Plus,
    /// `v -> !v`
    Not,
    /// `v -> ~v`
    BitNot,
    /// `v -> typeof v`
    Typeof,
    /// `v -> n`: a number or a BigInt, for `++` and `--`.
    ToNumeric,
    /// `n -> n + 1`
    Inc,
    /// `n -> n - 1`
    Dec,
    /// `v -> string`: for a template's `${}`.
    ToString,

    // ----- Going elsewhere -----
    Jump(u32),
    /// A jump backwards: also where the engine may stop to collect
    /// garbage or to give up a script that runs too long.
    Loop(u32),
    /// `v ->`: jumps if `v` is true as a condition.
    JumpIfTrue(u32),
    /// `v ->`
    JumpIfFalse(u32),
    /// `v -> v` and jumps, or `v ->` and goes on (`||`).
    JumpIfTrueKeep(u32),
    /// `v -> v` and jumps, or `v ->` and goes on (`&&`).
    JumpIfFalseKeep(u32),
    /// `v -> v` and jumps if `v` is neither `undefined` nor `null`,
    /// or `v ->` and goes on (`??`).
    JumpIfNotNullishKeep(u32),
    /// `v ->` and jumps if `v` is `undefined` or `null`, else `v -> v`
    /// (`?.`).
    JumpIfNullish(u32),
    /// `v -> v` and jumps if `v` is not `undefined`, or `v ->` and
    /// goes on (a default value).
    JumpIfDefinedKeep(u32),

    // ----- Calls -----
    /// `f this a1 .. an -> result`
    Call(u32),
    /// `f this array -> result`: the arguments are the array's
    /// elements.
    CallSpread,
    /// `f empty a1 .. an -> object` (the empty place is where `this`
    /// will be).
    New(u32),
    /// `f empty array -> object`
    NewSpread,
    /// `a1 .. an -> this`: `super(...)`.
    SuperCall(u32),
    /// `array -> this`
    SuperCallSpread,
    /// `v ->`: returns `v`.
    Return,
    /// `v ->`: throws `v`.
    Throw,
    /// From here an exception goes to the instruction named, with the
    /// stack as it is now and the exception on top.
    TryPush(u32),
    /// No longer.
    TryPop,

    // ----- Walking -----
    /// `iterable -> iterator next`
    GetIterator,
    /// `iterator next -> value done`
    IterNext,
    /// `iterator ->`: tells an iterator that was not walked to its
    /// end that it is not needed (`return()`).
    IterClose,
    /// `iterator ->`: the same on the way out with an exception:
    /// whatever `return()` does is ignored.
    IterCloseQuiet,
    /// `o -> walk`: the state of a `for in`.
    ForInStart,
    /// `walk -> key false`, or `walk -> undefined true` at the end.
    ForInNext,

    /// `debugger;`
    Debugger,
}

/// Bits for [`Op::DefineMethod`].
pub mod def {
    /// The property can be listed (object literals; not classes).
    pub const ENUMERABLE: u8 = 1;
    /// A getter.
    pub const GETTER: u8 = 2;
    /// A setter.
    pub const SETTER: u8 = 4;
}

/// What [`Op::PushEnv`] makes.
#[derive(Debug)]
pub struct EnvShape {
    pub slots: u32,
    /// The slots that start dead (`let`, `const`, `class`); the others
    /// start `undefined`.
    pub dead: Vec<u32>,
    /// The variables' names, where they are looked up at run time.
    pub names: Option<Rc<[Atom]>>,
    /// `o ->`: the environment of a `with`, whose object is on the
    /// stack.
    pub with: bool,
}

/// A function's instructions and all they name.
#[derive(Debug, Default)]
pub struct Code {
    pub ops: Vec<Op>,
    /// Numbers and strings. The strings are on the heap, kept alive
    /// by every function made of this code.
    pub consts: Vec<Value>,
    /// The functions written inside this one.
    pub protos: Vec<Rc<FnProto>>,
    pub shapes: Vec<EnvShape>,
    /// For each tagged template: its strings as written and as meant
    /// (`None` where an escape was wrong).
    pub templates: Vec<Template>,
    /// How many slots the frame has after `this`: parameters, then
    /// variables and temporaries.
    pub locals: u32,
    /// How many of them are parameters, filled from the arguments.
    pub params: u32,
    /// Where instructions came from: (first instruction, place in the
    /// source), rising.
    pub places: Vec<(u32, u32)>,
}

#[derive(Debug)]
pub struct Template {
    pub raw: Vec<ast::Units>,
    pub cooked: Vec<Option<ast::Units>>,
}

impl Code {
    /// The place in the source of instruction `pc`.
    pub fn place(&self, pc: usize) -> u32 {
        let i = self
            .places
            .partition_point(|&(first, _)| first as usize <= pc);
        i.checked_sub(1).map_or(0, |i| self.places[i].1)
    }
}

/// What kind of function a prototype makes, as far as calling it
/// differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callable {
    /// May be called and constructed.
    Function,
    /// May only be called (arrows, methods, getters).
    Method,
    /// A class constructor: may only be constructed.
    Constructor,
    /// The constructor of a class with `extends`: `this` comes from
    /// `super()`.
    Derived,
}

/// A function as written: what every function object made from the
/// same place in the source shares. Its code is made the first time
/// it is called.
#[derive(Debug)]
pub struct FnProto {
    /// `None` for the top of a script.
    pub func: Option<Rc<ast::Function>>,
    pub name: Atom,
    pub length: u32,
    pub strict: bool,
    pub callable: Callable,
    /// Takes `this` from around it (an arrow).
    pub arrow: bool,
    /// The source it is part of, and the scopes of that source.
    pub unit: Rc<Unit>,
    pub code: OnceCell<Code>,
    /// The collection that last walked its constants.
    pub marked: Cell<u64>,
}

/// One source text and what was learned of it before any code.
#[derive(Debug)]
pub struct Unit {
    /// A name for messages: an address, or `eval`.
    pub name: Rc<str>,
    pub source: Rc<str>,
    pub scopes: crate::scope::Scopes,
}

impl Unit {
    /// The line and column (both from 1) of a place in the source.
    pub fn line_column(&self, at: u32) -> (u32, u32) {
        let before = &self.source.as_bytes()[..(at as usize).min(self.source.len())];
        let line = before.iter().filter(|&&b| b == b'\n').count() as u32 + 1;
        let start = before
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let column = String::from_utf8_lossy(&before[start..]).chars().count() as u32 + 1;
        (line, column)
    }
}
