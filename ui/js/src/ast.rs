//! The syntax tree the parser builds and the compiler reads.
//!
//! Every construct that opens a scope carries a [`ScopeId`], a number
//! the parser hands out; [`crate::scope`] fills a table by those numbers
//! with what each scope declares, so the tree itself never changes
//! after it is parsed.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// A name of a variable, as written (escapes undone).
pub type Name = Rc<str>;
/// A string's value: UTF-16 code units, which need not be well formed.
pub type Units = Rc<[u16]>;

/// The number of a scope within its program.
pub type ScopeId = u32;

/// A script, a module or the text given to `eval` or `Function`.
#[derive(Debug)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub strict: bool,
    pub module: bool,
    /// The scope of the top level.
    pub scope: ScopeId,
    /// How many scopes the parser numbered.
    pub scopes: u32,
    /// How many functions (and classes' hidden functions) it numbered.
    pub functions: u32,
}

#[derive(Debug)]
pub struct Stmt {
    /// Where it starts in the source, in bytes.
    pub at: u32,
    pub kind: StmtKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Debug)]
pub struct Declarator {
    pub target: Pattern,
    pub init: Option<Expr>,
}

#[derive(Debug)]
pub struct Block {
    pub scope: ScopeId,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub enum ForInit {
    Var(VarKind, Vec<Declarator>),
    Expr(Expr),
}

/// What a `for in` or `for of` gives each value to.
#[derive(Debug)]
pub enum ForHead {
    /// A declaration; `init` only for the old `for (var a = 1 in o)`.
    Var {
        kind: VarKind,
        target: Pattern,
        init: Option<Expr>,
    },
    /// Something assignable.
    Target(Pattern),
}

#[derive(Debug)]
pub struct Catch {
    /// Holds the parameter's names.
    pub scope: ScopeId,
    pub param: Option<Pattern>,
    pub body: Block,
}

#[derive(Debug)]
pub struct Case {
    /// `None` for `default`.
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub enum StmtKind {
    Empty,
    Debugger,
    Expr(Expr),
    Var(VarKind, Vec<Declarator>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Block(Block),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    For {
        /// Holds the `let` and `const` of the head.
        scope: ScopeId,
        init: Option<ForInit>,
        test: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
    },
    ForIn {
        scope: ScopeId,
        head: ForHead,
        object: Expr,
        body: Box<Stmt>,
    },
    ForOf {
        scope: ScopeId,
        head: ForHead,
        iterable: Expr,
        body: Box<Stmt>,
        /// `for await`.
        each_awaited: bool,
    },
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    Return(Option<Expr>),
    Break(Option<Name>),
    Continue(Option<Name>),
    Throw(Expr),
    Try {
        block: Block,
        catch: Option<Catch>,
        finally: Option<Block>,
    },
    Switch {
        /// The scope of all the cases together.
        scope: ScopeId,
        subject: Expr,
        cases: Vec<Case>,
    },
    Labeled(Name, Box<Stmt>),
    With {
        object: Expr,
        /// A scope that declares nothing: it marks where names start
        /// to be looked up in the object first.
        scope: ScopeId,
        body: Box<Stmt>,
    },
    Import(Import),
    Export(Export),
}

/// `import ... from "module"`.
#[derive(Debug)]
pub struct Import {
    pub from: Units,
    /// `import x from`: the local name for the default export.
    pub default: Option<Name>,
    /// `import * as ns from`.
    pub namespace: Option<Name>,
    /// `import {a as b}`: the exported name, the local name.
    pub names: Vec<(Units, Name)>,
    pub attributes: Vec<(Units, Units)>,
}

#[derive(Debug)]
pub enum Export {
    /// `export var/let/const/function/class`.
    Decl(Box<Stmt>),
    /// `export default` followed by a function or class declaration
    /// (which may have no name) or an expression.
    Default(Box<Stmt>),
    /// `export {a as b}`: the local name, the exported name. With
    /// `from`, the first is the other module's export.
    Names {
        names: Vec<(Units, Units)>,
        from: Option<Units>,
        attributes: Vec<(Units, Units)>,
    },
    /// `export * from` and `export * as ns from`.
    All {
        name: Option<Units>,
        from: Units,
        attributes: Vec<(Units, Units)>,
    },
}

#[derive(Debug)]
pub struct Expr {
    pub at: u32,
    /// Written in parentheses.
    pub paren: bool,
    pub kind: ExprKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unary {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Gt,
    Le,
    Ge,
    In,
    Instanceof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logical {
    And,
    Or,
    Nullish,
}

/// An element of an array literal or an argument of a call.
#[derive(Debug)]
pub enum Element {
    /// `[a, , b]`: nothing between two commas.
    Hole,
    Expr(Expr),
    Spread(Expr),
}

/// The name of a property in an object literal, a class or a pattern.
#[derive(Debug)]
pub enum Key {
    /// A name, a string or a number written out (a number as the
    /// string it turns into).
    Name(Units),
    Computed(Box<Expr>),
    /// `#name`, in classes.
    Private(Name),
}

#[derive(Debug)]
pub enum Prop {
    Value {
        key: Key,
        value: Expr,
        /// `{a}`.
        shorthand: bool,
    },
    Method(Key, Rc<Function>),
    Getter(Key, Rc<Function>),
    Setter(Key, Rc<Function>),
    Spread(Expr),
    /// `{a = 1}`: only allowed where the literal turns out to be a
    /// pattern. The parser never leaves one in a finished tree.
    CoverInit(Name, Expr),
}

#[derive(Debug)]
pub enum ExprKind {
    This,
    Ident(Name),
    Null,
    Bool(bool),
    Number(f64),
    /// Digits in base ten.
    BigInt(Name),
    Str(Units),
    Regex {
        body: Name,
        flags: Name,
    },
    /// `quasis` has one more entry than `exprs`.
    Template {
        quasis: Vec<Units>,
        exprs: Vec<Expr>,
    },
    Tagged {
        tag: Box<Expr>,
        /// `None` where the piece has an escape that is not valid.
        cooked: Vec<Option<Units>>,
        raw: Vec<Units>,
        exprs: Vec<Expr>,
    },
    Array(Vec<Element>),
    Object(Vec<Prop>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Unary(Unary, Box<Expr>),
    Update {
        /// `++`, else `--`.
        inc: bool,
        prefix: bool,
        target: Box<Expr>,
    },
    Binary(Binary, Box<Expr>, Box<Expr>),
    Logical(Logical, Box<Expr>, Box<Expr>),
    /// `target = value`.
    Assign(Box<Pattern>, Box<Expr>),
    /// `target += value` and the like; the target is a name or a
    /// property.
    AssignOp(Binary, Box<Expr>, Box<Expr>),
    /// `target &&= value` and the like.
    AssignLogical(Logical, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Seq(Vec<Expr>),
    Member {
        object: Box<Expr>,
        name: Units,
        /// `?.`
        optional: bool,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
        optional: bool,
    },
    Private {
        object: Box<Expr>,
        name: Name,
        optional: bool,
    },
    /// `#name in object`.
    PrivateIn(Name, Box<Expr>),
    SuperMember(Units),
    SuperIndex(Box<Expr>),
    Call {
        callee: Box<Expr>,
        args: Vec<Element>,
        optional: bool,
    },
    SuperCall(Vec<Element>),
    New(Box<Expr>, Vec<Element>),
    /// The whole of a chain with `?.` in it: where one of its links
    /// finds nothing, this is undefined.
    Chain(Box<Expr>),
    Yield {
        value: Option<Box<Expr>>,
        /// `yield*`.
        delegate: bool,
    },
    Await(Box<Expr>),
    NewTarget,
    ImportMeta,
    /// `import(module, options)`.
    ImportCall(Box<Expr>, Option<Box<Expr>>),
}

/// Something that takes a value apart into names: a declaration's left
/// side, a parameter, or the left side of an assignment.
#[derive(Debug)]
pub enum Pattern {
    /// A name: declared by it, or (in an assignment) assigned to.
    Name(Name, u32),
    /// In assignments only: a property to assign to.
    Target(Box<Expr>),
    Object {
        props: Vec<PatProp>,
        rest: Option<Box<Pattern>>,
    },
    Array {
        /// `None` skips a value.
        elems: Vec<Option<PatElem>>,
        rest: Option<Box<Pattern>>,
    },
}

#[derive(Debug)]
pub struct PatElem {
    pub target: Pattern,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub struct PatProp {
    pub key: Key,
    pub value: PatElem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnKind {
    /// `function`, as a declaration or an expression.
    Normal,
    Arrow,
    /// A method of an object literal or a class, getters and setters
    /// too.
    Method,
    /// A class's `constructor`.
    Constructor,
    /// The constructor of a class that `extends`.
    Derived,
    /// The value of a class field, run with the new object as `this`.
    Field,
    /// A `static { }` block of a class.
    StaticBlock,
}

#[derive(Debug)]
pub struct Function {
    /// Its number within the program.
    pub id: u32,
    /// The name it is declared under, or that a function expression
    /// gives itself.
    pub name: Option<Name>,
    pub kind: FnKind,
    pub is_async: bool,
    pub is_generator: bool,
    pub strict: bool,
    pub params: Vec<PatElem>,
    pub rest: Option<Pattern>,
    /// All parameters are plain names: no defaults, patterns or rest.
    pub simple: bool,
    /// How many parameters come before the first with a default or
    /// the rest: the function's `length`.
    pub length: u32,
    pub body: Vec<Stmt>,
    /// An arrow function whose body is one expression (the body is
    /// then one `return`).
    pub expr_body: bool,
    /// The scope of the parameters; of the body too, unless
    /// `body_scope` says otherwise.
    pub scope: ScopeId,
    /// When a parameter has a default or a computed key, the body's
    /// `var`s live apart from the parameters, in this scope.
    pub body_scope: Option<ScopeId>,
    /// Its text in the source, for `toString`.
    pub src: (u32, u32),
}

#[derive(Debug)]
pub enum MemberKind {
    Method(Rc<Function>),
    Getter(Rc<Function>),
    Setter(Rc<Function>),
    /// A field; its value as a function of kind [`FnKind::Field`].
    Field(Option<Rc<Function>>),
    /// `accessor name = value`.
    Accessor(Option<Rc<Function>>),
    StaticBlock(Rc<Function>),
}

#[derive(Debug)]
pub struct Member {
    pub key: Key,
    pub is_static: bool,
    pub kind: MemberKind,
}

#[derive(Debug)]
pub struct Class {
    pub name: Option<Name>,
    /// Holds the class's own name, as its members see it, and its
    /// private names.
    pub scope: ScopeId,
    pub heritage: Option<Box<Expr>>,
    pub constructor: Option<Rc<Function>>,
    pub members: Vec<Member>,
    pub src: (u32, u32),
}

impl Expr {
    pub fn new(at: u32, kind: ExprKind) -> Expr {
        Expr {
            at,
            paren: false,
            kind,
        }
    }

    /// A function or class with no name of its own, which takes the
    /// name of what it is assigned to.
    pub fn is_anonymous_function(&self) -> bool {
        match &self.kind {
            ExprKind::Function(f) => f.name.is_none(),
            ExprKind::Class(c) => c.name.is_none(),
            _ => false,
        }
    }
}

impl Pattern {
    /// The names a pattern declares, in order.
    pub fn names<'a>(&'a self, out: &mut Vec<&'a Name>) {
        match self {
            Pattern::Name(n, _) => out.push(n),
            Pattern::Target(_) => {}
            Pattern::Object { props, rest } => {
                for p in props {
                    p.value.target.names(out);
                }
                if let Some(r) = rest {
                    r.names(out);
                }
            }
            Pattern::Array { elems, rest } => {
                for e in elems.iter().flatten() {
                    e.target.names(out);
                }
                if let Some(r) = rest {
                    r.names(out);
                }
            }
        }
    }
}
