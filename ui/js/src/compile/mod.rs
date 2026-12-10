//! The compiler: from the syntax tree and its scopes to the
//! instructions of [`crate::code`].
//!
//! One function is compiled at a time, and only when it is first
//! called: most of the functions a page loads never run. Compiling is
//! one walk over the function's tree. Where a variable lives was
//! decided by [`crate::scope`]; here each use becomes an instruction
//! that names the place.
//!
//! Between statements the operand stack is empty: whatever a statement
//! must keep across others (the iterator of a `for of`, the value a
//! `switch` compares) lives in a spare slot of the frame. So leaving
//! any number of statements at once (`break`, `continue`, `return`, an
//! exception) never has operands to clear away.

mod class;
mod expr;
mod pattern;
mod stmt;

use crate::ast::{self, FnKind, Name, Pattern, ScopeId, Units};
use crate::atom::{FnvMap, a};
use crate::code::{Callable, Code, EnvShape, FnProto, Op, Unit};
use crate::parse::{self, ParseError};
use crate::scope::{self, BindKind, Scope, ScopeKind};
use crate::stack::Limit;
use crate::value::{Atom, Key, Value, array_index};
use crate::vm::Vm;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

/// What compiling gives: the thing, or what is wrong with the source.
pub(crate) type Done<T = ()> = Result<T, String>;

/// How much of the machine's stack compiling nested code may use.
const STACK: usize = 512 * 1024;

/// Strings no longer than this are shared with the names of
/// properties: most short strings in a program are used as one.
const SHARED_STRING: usize = 40;

fn explain(source: &str, name: &str, e: &ParseError) -> String {
    let before = &source.as_bytes()[..e.at.min(source.len())];
    let line = before.iter().filter(|&&b| b == b'\n').count() + 1;
    let start = before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let column = String::from_utf8_lossy(&before[start..]).chars().count() + 1;
    format!("{} ({name}:{line}:{column})", e.what)
}

/// Compiles a script: its top level is ready to run, the functions in
/// it wait until they are called.
pub fn script(vm: &mut Vm, source: &str, name: &str) -> Done<Rc<FnProto>> {
    let program = parse::script(source).map_err(|e| explain(source, name, &e))?;
    let scopes = scope::analyse(&program).map_err(|e| explain(source, name, &e))?;
    let unit = Rc::new(Unit {
        name: Rc::from(name),
        source: Rc::from(source),
        scopes,
    });
    let mut fc = Fc::new(vm, unit.clone(), program.scope, program.strict);
    fc.script_body(&program)?;
    let code = fc.finish();
    Ok(Rc::new(FnProto {
        func: None,
        name: a::EMPTY,
        length: 0,
        strict: program.strict,
        callable: Callable::Method,
        arrow: false,
        unit,
        code: OnceCell::from(code),
        marked: Cell::new(0),
    }))
}

/// Compiles a function that is about to be called for the first time.
pub fn function(vm: &mut Vm, proto: &FnProto) -> Done<Code> {
    let Some(f) = &proto.func else {
        // The constructor of a class that wrote none.
        let mut code = Code::default();
        match proto.callable {
            Callable::Derived => {
                code.ops
                    .extend([Op::Rest(0), Op::SuperCallSpread, Op::Return]);
            }
            _ => code.ops.extend([Op::Undefined, Op::Return]),
        }
        return Ok(code);
    };
    if f.is_generator {
        return Err(String::from(
            "generator functions are not built yet (they come with stage J2)",
        ));
    }
    if f.is_async {
        return Err(String::from(
            "async functions are not built yet (they come with stage J2)",
        ));
    }
    let mut fc = Fc::new(vm, proto.unit.clone(), f.scope, f.strict);
    fc.function_body(f)?;
    Ok(fc.finish())
}

/// Where a name is found.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Var {
    Local {
        slot: u32,
        check: bool,
        kind: BindKind,
        id: BindId,
    },
    Env {
        depth: u16,
        slot: u16,
        check: bool,
        kind: BindKind,
        id: BindId,
    },
    Global(Atom),
    /// Looked up by name when the code runs (inside a `with`).
    Dynamic(Atom),
}

/// A variable of the unit being compiled: its scope, whether it is in
/// the scope's environment, and its slot.
pub(crate) type BindId = (ScopeId, bool, u32);

/// Something a jump out of nested statements goes to or must pass.
pub(crate) enum Ctl {
    /// A scope with an environment: left with `PopEnv`.
    Env,
    /// A `try` whose handler is in force: left with `TryPop`.
    Try,
    /// A statement `break` or `continue` can name.
    Target(Target),
    /// A `try` with a `finally`, which every way out goes through.
    Finally(Finally),
}

#[derive(Default)]
pub(crate) struct Target {
    pub labels: Vec<Name>,
    pub is_loop: bool,
    /// A `break` without a label stops here (loops and `switch`).
    pub plain_break: bool,
    pub breaks: Vec<usize>,
    pub continues: Vec<usize>,
    /// For a `for of`: the slot of its iterator, which is told when
    /// the loop is left early; its handler is in force inside.
    pub close: Option<u32>,
}

pub(crate) struct Finally {
    /// The slots that say how the block was left and with what value.
    pub kind: u32,
    pub value: u32,
    /// Jumps to the start of the `finally` block.
    pub jumps: Vec<usize>,
    /// The ways out that pass through, numbered from 2.
    pub exits: Vec<Exit>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Exit {
    Return,
    /// To the [`Ctl::Target`] at this place in the list.
    Break(usize),
    Continue(usize),
}

/// The jumps of one optional chain (`a?.b.c`) that end it early.
#[derive(Default)]
pub(crate) struct Chain {
    /// With nothing left on the stack.
    pub clean: Vec<usize>,
    /// With one value to drop first.
    pub one: Vec<usize>,
}

/// The compiling of one function.
pub(crate) struct Fc<'a> {
    pub vm: &'a mut Vm,
    pub unit: Rc<Unit>,
    pub code: Code,
    pub strict: bool,
    /// The scope of the function itself.
    pub top: ScopeId,
    /// The innermost scope around the place being compiled.
    pub scope: ScopeId,
    /// The frame slot of the function's first variable.
    pub offset: u32,
    /// The next spare slot.
    pub temps: u32,
    pub ctl: Vec<Ctl>,
    /// Variables whose declaration has certainly run where the code
    /// being compiled runs.
    pub initialized: BTreeSet<BindId>,
    /// Parameters may still be dead (a parameter list with defaults is
    /// being worked through).
    pub params_dead: bool,
    pub arrow: bool,
    pub derived: bool,
    pub is_script: bool,
    /// For a script: the slot of the value of its last statement.
    pub completion: Option<u32>,
    pub chains: Vec<Chain>,
    pub labels: Vec<Name>,
    strings: FnvMap<Units, u32>,
    numbers: FnvMap<u64, u32>,
    limit: Limit,
}

pub(crate) fn has_env(s: &Scope) -> bool {
    s.kind != ScopeKind::Script && s.has_env()
}

impl<'a> Fc<'a> {
    fn new(vm: &'a mut Vm, unit: Rc<Unit>, top: ScopeId, strict: bool) -> Fc<'a> {
        Fc {
            vm,
            unit,
            code: Code::default(),
            strict,
            top,
            scope: top,
            offset: 0,
            temps: 0,
            ctl: Vec::new(),
            initialized: BTreeSet::new(),
            params_dead: false,
            arrow: false,
            derived: false,
            is_script: false,
            completion: None,
            chains: Vec::new(),
            labels: Vec::new(),
            strings: FnvMap::default(),
            numbers: FnvMap::default(),
            limit: Limit::new(STACK),
        }
    }

    fn finish(mut self) -> Code {
        self.code.locals = self.code.locals.max(self.temps);
        self.code
    }

    /// Refuses code nested so deeply that compiling it would run off
    /// the stack.
    pub(crate) fn guard(&self) -> Done {
        match self.limit.passed() {
            true => Err(String::from("the code is nested too deeply")),
            false => Ok(()),
        }
    }

    // ----- Instructions -----

    pub(crate) fn emit(&mut self, op: Op) -> usize {
        self.code.ops.push(op);
        self.code.ops.len() - 1
    }

    pub(crate) fn here(&self) -> u32 {
        self.code.ops.len() as u32
    }

    /// Makes the jump at `at` go to the next instruction.
    pub(crate) fn patch(&mut self, at: usize) {
        let to = self.here();
        self.patch_to(at, to);
    }

    pub(crate) fn patch_to(&mut self, at: usize, to: u32) {
        match &mut self.code.ops[at] {
            Op::Jump(t)
            | Op::Loop(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrueKeep(t)
            | Op::JumpIfFalseKeep(t)
            | Op::JumpIfNotNullishKeep(t)
            | Op::JumpIfNullish(t)
            | Op::JumpIfDefinedKeep(t)
            | Op::TryPush(t) => *t = to,
            _ => {}
        }
    }

    pub(crate) fn patch_all(&mut self, jumps: Vec<usize>) {
        for j in jumps {
            self.patch(j);
        }
    }

    /// Notes that the instructions from here on come from `at` in the
    /// source.
    pub(crate) fn mark(&mut self, at: u32) {
        let pc = self.here();
        match self.code.places.last_mut() {
            Some(last) if last.0 == pc => last.1 = at,
            Some(last) if last.1 == at => {}
            _ => self.code.places.push((pc, at)),
        }
    }

    /// A spare slot of the frame, until [`Fc::release`].
    pub(crate) fn temp(&mut self) -> u32 {
        self.temps += 1;
        self.code.locals = self.code.locals.max(self.temps);
        self.temps - 1
    }

    /// Gives back the last `n` spare slots taken.
    pub(crate) fn release(&mut self, n: u32) {
        self.temps -= n;
    }

    // ----- Constants -----

    pub(crate) fn atom(&mut self, name: &str) -> Atom {
        self.vm.atoms.intern_str(name)
    }

    pub(crate) fn key(&mut self, units: &[u16]) -> Key {
        self.vm.atoms.key(units)
    }

    pub(crate) fn number(&mut self, n: f64) {
        if n == f64::from(n as i32) && !(n == 0.0 && n.is_sign_negative()) {
            self.emit(Op::Int(n as i32));
            return;
        }
        let i = match self.numbers.get(&n.to_bits()) {
            Some(i) => *i,
            None => {
                self.code.consts.push(Value::Number(n));
                let i = self.code.consts.len() as u32 - 1;
                self.numbers.insert(n.to_bits(), i);
                i
            }
        };
        self.emit(Op::Const(i));
    }

    pub(crate) fn string_const(&mut self, units: &Units) -> u32 {
        if let Some(i) = self.strings.get(units) {
            return *i;
        }
        let v = if units.len() <= SHARED_STRING && array_index(units).is_none() {
            let atom = self.vm.atoms.intern_rc(units);
            self.vm.atom_value(atom)
        } else {
            Value::Str(self.vm.str_units(units.clone()))
        };
        self.code.consts.push(v);
        let i = self.code.consts.len() as u32 - 1;
        self.strings.insert(units.clone(), i);
        i
    }

    pub(crate) fn string(&mut self, units: &Units) {
        let i = self.string_const(units);
        self.emit(Op::Const(i));
    }

    pub(crate) fn text(&mut self, text: &str) {
        let units: Units = text.encode_utf16().collect();
        self.string(&units);
    }

    /// The value of a property key that is written out.
    pub(crate) fn key_const(&mut self, key: Key) {
        match key {
            Key::Index(i) => self.number(f64::from(i)),
            Key::Atom(atom) => {
                let units = self.vm.atoms.units(atom).clone();
                self.string(&units);
            }
            Key::Sym(_) => {
                self.emit(Op::Undefined);
            }
        }
    }

    /// Code that fails when it runs: for what is not built yet.
    pub(crate) fn unsupported(&mut self, what: &str) {
        let units: Units = what.encode_utf16().collect();
        let i = self.string_const(&units);
        self.emit(Op::Unsupported(i));
        // What follows expects a value.
        self.emit(Op::Undefined);
    }

    // ----- Scopes and names -----

    /// Enters a scope: makes its environment if it has one, and marks
    /// its `let`, `const` and `class` variables as not yet declared.
    /// Says whether an environment was made.
    pub(crate) fn enter_scope(&mut self, id: ScopeId) -> bool {
        let unit = self.unit.clone();
        let s = unit.scopes.get(id);
        let env = has_env(s);
        if env {
            let mut dead = Vec::new();
            let mut names = alloc::vec![a::EMPTY; s.env_slots as usize];
            for b in &s.bindings {
                if !b.captured {
                    continue;
                }
                if b.kind.has_dead_zone() {
                    dead.push(b.slot);
                }
                if s.dynamic && s.kind != ScopeKind::With {
                    names[b.slot as usize] = self.atom(&b.name);
                }
            }
            self.code.shapes.push(EnvShape {
                slots: s.env_slots,
                dead,
                names: (s.dynamic && s.kind != ScopeKind::With).then(|| Rc::from(names)),
                with: s.kind == ScopeKind::With,
            });
            self.emit(Op::PushEnv(self.code.shapes.len() as u32 - 1));
        }
        for b in &s.bindings {
            if !b.captured && b.kind.has_dead_zone() && s.kind != ScopeKind::Script {
                self.emit(Op::Empty);
                self.emit(Op::SetLocal(self.offset + b.slot));
            }
        }
        self.scope = id;
        env
    }

    pub(crate) fn exit_scope(&mut self, id: ScopeId, env: bool) {
        if env {
            self.emit(Op::PopEnv);
        }
        self.scope = self.unit.scopes.get(id).parent.unwrap_or(self.top);
    }

    /// Compiles `body` inside the scope `id`, which jumps out of it
    /// know to leave.
    pub(crate) fn in_scope(&mut self, id: ScopeId, body: impl FnOnce(&mut Self) -> Done) -> Done {
        let env = self.enter_scope(id);
        if env {
            self.ctl.push(Ctl::Env);
        }
        let r = body(self);
        if env {
            self.ctl.pop();
        }
        self.exit_scope(id, env);
        r
    }

    pub(crate) fn resolve(&mut self, name: &str) -> Var {
        self.resolve_in(name, false)
    }

    /// Finds a name from the scope being compiled outwards; with
    /// `vars_only`, only where `var`s live (the function's own
    /// variable of a name that a block declares again).
    pub(crate) fn resolve_in(&mut self, name: &str, vars_only: bool) -> Var {
        let unit = self.unit.clone();
        let mut depth = 0u16;
        let mut id = Some(self.scope);
        let mut same_function = true;
        while let Some(i) = id {
            let s = unit.scopes.get(i);
            if s.kind == ScopeKind::With {
                return Var::Dynamic(self.atom(name));
            }
            if s.kind == ScopeKind::Script {
                break;
            }
            if let Some(b) = s.find(name)
                && (!vars_only || s.holds_vars())
            {
                let bind: BindId = (i, b.captured, b.slot);
                let check = if b.kind.has_dead_zone() {
                    !same_function
                        || s.kind == ScopeKind::Switch
                        || !self.initialized.contains(&bind)
                } else if b.kind == BindKind::Param {
                    same_function
                        && !b.captured
                        && self.params_dead
                        && !self.initialized.contains(&bind)
                } else {
                    // `this` is not there before `super()` returned.
                    b.kind == BindKind::Implicit && name == scope::THIS
                };
                return match b.captured {
                    true => Var::Env {
                        depth,
                        slot: b.slot as u16,
                        check,
                        kind: b.kind,
                        id: bind,
                    },
                    false => Var::Local {
                        slot: self.offset + b.slot,
                        check,
                        kind: b.kind,
                        id: bind,
                    },
                };
            }
            if has_env(s) {
                depth += 1;
            }
            if s.is_function() {
                same_function = false;
            }
            id = s.parent;
        }
        Var::Global(self.atom(name))
    }

    /// `-> v`: reads a variable.
    pub(crate) fn load(&mut self, name: &str) {
        let var = self.resolve(name);
        self.load_var(var, name, false);
    }

    pub(crate) fn load_var(&mut self, var: Var, name: &str, or_undefined: bool) {
        match var {
            Var::Local { slot, check, .. } => {
                self.emit(Op::GetLocal(slot));
                if check {
                    let atom = self.atom(name);
                    self.emit(Op::CheckDead(atom));
                }
            }
            Var::Env {
                depth, slot, check, ..
            } => {
                self.emit(Op::GetEnv { depth, slot });
                if check {
                    let atom = self.atom(name);
                    self.emit(Op::CheckDead(atom));
                }
            }
            Var::Global(atom) => {
                self.emit(match (or_undefined, atom) {
                    (_, a::UNDEFINED) => Op::Undefined,
                    (true, _) => Op::GetGlobalOrUndefined(atom),
                    (false, _) => Op::GetGlobal(atom),
                });
            }
            Var::Dynamic(atom) => {
                self.emit(match or_undefined {
                    true => Op::GetNameOrUndefined(atom),
                    false => Op::GetName(atom),
                });
            }
        }
    }

    /// `v ->`: assigns to a variable (not its declaration).
    pub(crate) fn store(&mut self, name: &str) {
        let var = self.resolve(name);
        self.store_var(var, name);
    }

    pub(crate) fn store_var(&mut self, var: Var, name: &str) {
        let (kind, check) = match var {
            Var::Local { kind, check, .. } | Var::Env { kind, check, .. } => (kind, check),
            Var::Global(atom) => {
                self.emit(Op::SetGlobal(atom));
                return;
            }
            Var::Dynamic(atom) => {
                self.emit(Op::SetName(atom));
                return;
            }
        };
        let atom = self.atom(name);
        if check {
            // Assigning before the declaration ran is an error too.
            self.raw_load(var);
            self.emit(Op::CheckDead(atom));
            self.emit(Op::Pop);
        }
        match kind {
            BindKind::Const => {
                self.emit(Op::ThrowConst(atom));
            }
            // A function expression's own name: assigning does
            // nothing, or is an error in strict code.
            BindKind::FnName => {
                self.emit(match self.strict {
                    true => Op::ThrowConst(atom),
                    false => Op::Pop,
                });
            }
            _ => self.raw_store(var),
        }
    }

    fn raw_load(&mut self, var: Var) {
        match var {
            Var::Local { slot, .. } => self.emit(Op::GetLocal(slot)),
            Var::Env { depth, slot, .. } => self.emit(Op::GetEnv { depth, slot }),
            Var::Global(atom) => self.emit(Op::GetGlobal(atom)),
            Var::Dynamic(atom) => self.emit(Op::GetName(atom)),
        };
    }

    fn raw_store(&mut self, var: Var) {
        match var {
            Var::Local { slot, .. } => self.emit(Op::SetLocal(slot)),
            Var::Env { depth, slot, .. } => self.emit(Op::SetEnv { depth, slot }),
            Var::Global(atom) => self.emit(Op::SetGlobal(atom)),
            Var::Dynamic(atom) => self.emit(Op::SetName(atom)),
        };
    }

    /// `v ->`: gives a variable its first value, where its declaration
    /// stands. From here on it is known to be alive.
    pub(crate) fn init(&mut self, name: &str) {
        let var = self.resolve(name);
        self.init_var(var);
    }

    pub(crate) fn init_var(&mut self, var: Var) {
        match var {
            Var::Local { id, .. } | Var::Env { id, .. } => {
                self.raw_store(var);
                self.initialized.insert(id);
            }
            // The top of a script: `let`, `const` and `class` are kept
            // by name.
            Var::Global(atom) => {
                self.emit(Op::InitGlobal(atom));
            }
            Var::Dynamic(atom) => {
                self.emit(Op::SetName(atom));
            }
        }
    }

    /// `v ->`: the value of a `var` declaration or of a declared
    /// function, which may stand anywhere below the scope that holds
    /// the variable.
    pub(crate) fn store_declared(&mut self, name: &str, kind: ast::VarKind) {
        match kind {
            ast::VarKind::Var => {
                let var = self.resolve(name);
                match var {
                    // A top-level `let` or `const` cannot share a name
                    // with a `var`, so this is the global object's.
                    Var::Global(atom) => {
                        self.emit(Op::SetGlobal(atom));
                    }
                    Var::Dynamic(atom) => {
                        self.emit(Op::SetName(atom));
                    }
                    _ => self.raw_store(var),
                }
            }
            _ => self.init(name),
        }
    }

    /// `-> this`
    pub(crate) fn this(&mut self) {
        if !self.arrow {
            self.emit(Op::This);
            return;
        }
        match self.resolve(scope::THIS) {
            Var::Global(_) | Var::Dynamic(_) => {
                self.emit(Op::Global);
            }
            var => self.load_var(var, scope::THIS, false),
        }
    }

    // ----- Functions -----

    /// Adds a function written here to the code; its number for
    /// [`Op::Closure`].
    pub(crate) fn proto(&mut self, f: &Rc<ast::Function>, hint: Option<Atom>) -> u32 {
        let name = match (&f.name, hint) {
            (Some(n), _) => self.atom(n),
            (None, Some(h)) => h,
            (None, None) => a::EMPTY,
        };
        self.proto_named(f, name)
    }

    /// The same, with the name the function has whatever it calls
    /// itself.
    pub(crate) fn proto_named(&mut self, f: &Rc<ast::Function>, name: Atom) -> u32 {
        let callable = match f.kind {
            FnKind::Normal if !f.is_async && !f.is_generator => Callable::Function,
            FnKind::Constructor => Callable::Constructor,
            FnKind::Derived => Callable::Derived,
            _ => Callable::Method,
        };
        self.code.protos.push(Rc::new(FnProto {
            func: Some(f.clone()),
            name,
            length: f.length,
            strict: f.strict,
            callable,
            arrow: f.kind == FnKind::Arrow,
            unit: self.unit.clone(),
            code: OnceCell::new(),
            marked: Cell::new(0),
        }));
        self.code.protos.len() as u32 - 1
    }

    /// `-> f`
    pub(crate) fn closure(&mut self, f: &Rc<ast::Function>, hint: Option<Atom>) {
        let i = self.proto(f, hint);
        self.emit(Op::Closure(i));
    }

    /// Makes the functions declared directly in `body` before any of
    /// its statements run.
    pub(crate) fn hoist(&mut self, body: &[ast::Stmt]) {
        for s in body {
            let mut s = s;
            while let ast::StmtKind::Labeled(_, inner) = &s.kind {
                s = inner;
            }
            if let ast::StmtKind::Function(f) = &s.kind
                && let Some(name) = &f.name
            {
                self.closure(f, None);
                match self.resolve(name) {
                    Var::Global(atom) if self.is_script && self.scope == self.top => {
                        self.emit(Op::DeclareFunction(atom));
                    }
                    Var::Global(atom) => {
                        self.emit(Op::SetGlobal(atom));
                    }
                    var => self.init_var(var),
                }
            }
        }
    }

    fn script_body(&mut self, program: &ast::Program) -> Done {
        if program.module {
            return Err(String::from("modules are not built yet"));
        }
        self.is_script = true;
        let unit = self.unit.clone();
        let s = unit.scopes.get(program.scope);
        self.temps = s.locals;
        self.completion = Some(self.temp());
        for b in &s.bindings {
            let name = self.atom(&b.name);
            match b.kind {
                BindKind::Let | BindKind::Class => {
                    self.emit(Op::DeclareLexical {
                        name,
                        constant: false,
                    });
                }
                BindKind::Const => {
                    self.emit(Op::DeclareLexical {
                        name,
                        constant: true,
                    });
                }
                _ => {}
            }
        }
        self.hoist(&program.body);
        for b in &s.bindings {
            if b.kind == BindKind::Var {
                let name = self.atom(&b.name);
                self.emit(Op::DeclareVar(name));
            }
        }
        self.stmts(&program.body)?;
        self.emit(Op::GetLocal(self.completion.unwrap_or(0)));
        self.emit(Op::Return);
        Ok(())
    }

    fn function_body(&mut self, f: &ast::Function) -> Done {
        let unit = self.unit.clone();
        let s = unit.scopes.get(f.scope);
        self.arrow = f.kind == FnKind::Arrow;
        self.derived = f.kind == FnKind::Derived;
        let count = f.params.len() as u32;
        self.code.params = count;
        // Where every parameter is a plain name that stays in the
        // frame, the arguments are the variables. Otherwise the
        // variables come after the arguments and are filled from them.
        let overlay = f.simple
            && f.params.iter().enumerate().all(|(i, p)| match &p.target {
                Pattern::Name(n, _) => s.find(n).is_some_and(|b| {
                    !b.captured && b.slot == i as u32 && b.kind == BindKind::Param
                }),
                _ => false,
            });
        self.offset = if overlay { 0 } else { count };
        self.temps = self.offset + s.locals;
        self.code.locals = self.temps;
        self.enter_scope(f.scope);
        self.params_dead = !f.simple;
        if !f.simple {
            for b in &s.bindings {
                if b.kind == BindKind::Param && !b.captured {
                    self.emit(Op::Empty);
                    self.emit(Op::SetLocal(self.offset + b.slot));
                }
            }
        }
        // What is not written as a name, where a function inside this
        // one needs it.
        for b in &s.bindings {
            let op = match (b.kind, &*b.name) {
                (BindKind::Implicit, scope::THIS) => match self.derived {
                    true => Op::Empty,
                    false => Op::This,
                },
                (BindKind::Implicit, scope::NEW_TARGET) => Op::NewTarget,
                (BindKind::Implicit, scope::FUNCTION) | (BindKind::FnName, _) => Op::Callee,
                (BindKind::Implicit | BindKind::Var, scope::ARGUMENTS) if !self.arrow => {
                    Op::Arguments
                }
                _ => continue,
            };
            self.emit(op);
            let var = self.resolve(&b.name);
            self.init_var(var);
        }
        if !overlay {
            for (i, p) in f.params.iter().enumerate() {
                self.emit(Op::GetLocal(i as u32));
                self.default(p)?;
                self.bind(&p.target, pattern::Bind::Init)?;
            }
            if let Some(rest) = &f.rest {
                self.emit(Op::Rest(count));
                self.bind(rest, pattern::Bind::Init)?;
            }
        }
        self.params_dead = false;
        if let Some(body) = f.body_scope {
            // A `var` of the body named like a parameter starts with
            // the parameter's value.
            let bs = unit.scopes.get(body);
            let shared: Vec<&Name> = bs
                .bindings
                .iter()
                .filter(|b| b.kind == BindKind::Var && s.find(&b.name).is_some())
                .map(|b| &b.name)
                .collect();
            for name in &shared {
                self.load(name);
            }
            self.enter_scope(body);
            for name in shared.iter().rev() {
                let to = self.resolve(name);
                self.raw_store(to);
            }
        }
        self.hoist(&f.body);
        self.stmts(&f.body)?;
        self.emit(Op::Undefined);
        self.emit(Op::Return);
        Ok(())
    }
}
