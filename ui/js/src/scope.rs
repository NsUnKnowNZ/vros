//! What every scope of a program declares, and where each variable
//! lives (ECMA-262 §8.2 and §8.3, and the declaration checks of §14
//! to §16).
//!
//! A variable that only its own function uses lives in a numbered slot
//! of that function's frame. One that an inner function uses (a
//! *captured* variable) must outlive the frame, so it lives in an
//! environment on the heap, which the inner function keeps. Which is
//! which is decided here, before any code is made, by walking the tree
//! twice: once to note every declaration, once to see where every name
//! that is used was declared.
//!
//! `with` and a direct call of `eval` make names impossible to place
//! ahead of time. Every scope around one of them is marked *dynamic*:
//! all its variables live in environments that keep their names, and
//! the names looked up through them are found at run time.

use crate::ast::*;
use crate::parse::ParseError;
use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// The top of a script.
    Script,
    /// The top of a module.
    Module,
    /// The top of the text given to `eval`.
    Eval,
    /// A function's parameters (and its body's top, unless that has a
    /// scope of its own).
    Function,
    /// The top of a function's body where it is apart from the
    /// parameters.
    Body,
    Block,
    /// The head of a `for`.
    For,
    Catch,
    Switch,
    With,
    Class,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindKind {
    Var,
    /// A declared function: like `var` at the top of a function, like
    /// `let` in a block.
    Function,
    Param,
    Let,
    Const,
    Class,
    /// The parameter of a `catch`.
    Catch,
    /// The name a function expression has inside itself.
    FnName,
    Import,
    /// `this`, `new.target`, `arguments` and the running function,
    /// kept as variables where an inner function needs them.
    Implicit,
    /// A private name of a class (`#name`).
    Private,
}

impl BindKind {
    /// Not usable before its declaration ran.
    pub fn has_dead_zone(self) -> bool {
        matches!(self, BindKind::Let | BindKind::Const | BindKind::Class)
    }
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub name: Name,
    pub kind: BindKind,
    /// Lives in the scope's environment (else in a slot of the frame).
    pub captured: bool,
    /// Its place in the environment, or its slot in the frame.
    pub slot: u32,
}

#[derive(Debug)]
pub struct Scope {
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub bindings: Vec<Binding>,
    index: BTreeMap<Name, u32>,
    /// For a function's scope: an arrow function, which has no `this`
    /// or `arguments` of its own.
    pub arrow: bool,
    /// How many of its variables live in its environment; zero means
    /// it has none at run time (unless `dynamic`).
    pub env_slots: u32,
    /// A `with` or a direct `eval` is inside: everything is captured
    /// and the environment keeps the names.
    pub dynamic: bool,
    /// A direct `eval` in plain code is inside this function, and may
    /// declare more variables in it at run time.
    pub eval_vars: bool,
    /// For the scope of a function or a program: how many frame slots
    /// all the scopes of the function use together.
    pub locals: u32,
    /// The names of `var`s declared in or below this scope.
    vars_through: BTreeSet<Name>,
    /// For a `catch`: the parameter is one plain name.
    simple_catch: bool,
    /// For a block: it is the body of the `catch` that is its parent.
    catch_body: bool,
    strict: bool,
}

impl Scope {
    pub fn find(&self, name: &str) -> Option<&Binding> {
        self.index.get(name).map(|&i| &self.bindings[i as usize])
    }

    fn find_mut(&mut self, name: &str) -> Option<&mut Binding> {
        match self.index.get(name) {
            Some(&i) => Some(&mut self.bindings[i as usize]),
            None => None,
        }
    }

    fn add(&mut self, name: &Name, kind: BindKind) -> &mut Binding {
        self.index.insert(name.clone(), self.bindings.len() as u32);
        self.bindings.push(Binding {
            name: name.clone(),
            kind,
            captured: false,
            slot: 0,
        });
        let last = self.bindings.len() - 1;
        &mut self.bindings[last]
    }

    /// Has an environment at run time.
    pub fn has_env(&self) -> bool {
        self.env_slots > 0 || self.dynamic || self.kind == ScopeKind::With
    }

    /// Where `var` declarations end up.
    pub fn holds_vars(&self) -> bool {
        matches!(
            self.kind,
            ScopeKind::Script
                | ScopeKind::Module
                | ScopeKind::Eval
                | ScopeKind::Function
                | ScopeKind::Body
        )
    }

    /// The scope of a function or of a program's top.
    pub fn is_function(&self) -> bool {
        matches!(
            self.kind,
            ScopeKind::Script | ScopeKind::Module | ScopeKind::Eval | ScopeKind::Function
        )
    }
}

/// The scopes of one program, by their numbers.
#[derive(Debug)]
pub struct Scopes {
    pub list: Vec<Scope>,
    /// Functions declared in blocks of plain code whose value is also
    /// given to a `var` of the function around, as the web expects
    /// (ECMA-262 Annex B.3.3): by their numbers.
    pub also_var: BTreeSet<u32>,
}

impl Scopes {
    pub fn get(&self, id: ScopeId) -> &Scope {
        &self.list[id as usize]
    }

    /// The scope of the function (or program) that `id` is part of.
    pub fn function_of(&self, mut id: ScopeId) -> ScopeId {
        loop {
            let s = self.get(id);
            match s.parent {
                Some(p) if !s.is_function() => id = p,
                _ => return id,
            }
        }
    }
}

/// The names that stand for what is not written as a name.
pub const THIS: &str = "this";
pub const NEW_TARGET: &str = "new.target";
pub const FUNCTION: &str = "%fn";
pub const ARGUMENTS: &str = "arguments";
/// The value of an `export default` that has no name.
pub const DEFAULT: &str = "*default*";

type Checked<T> = Result<T, ParseError>;

/// What `eval` code needs to know about where it was called from.
#[derive(Debug, Clone, Copy, Default)]
pub struct EvalIn {
    pub strict: bool,
}

/// Works out the scopes of a parsed program.
pub fn analyse(program: &Program) -> Checked<Scopes> {
    let mut list = Vec::new();
    list.resize_with(program.scopes as usize, || Scope {
        kind: ScopeKind::Block,
        parent: None,
        bindings: Vec::new(),
        index: BTreeMap::new(),
        arrow: false,
        env_slots: 0,
        dynamic: false,
        eval_vars: false,
        locals: 0,
        vars_through: BTreeSet::new(),
        simple_catch: false,
        catch_body: false,
        strict: false,
    });
    let mut w = Walk {
        scopes: Scopes {
            list,
            also_var: BTreeSet::new(),
        },
        stack: Vec::new(),
        resolving: false,
        strict: program.strict,
        block_functions: Vec::new(),
        exports: Vec::new(),
        exported: BTreeSet::new(),
        names: Names {
            this: Rc::from(THIS),
            new_target: Rc::from(NEW_TARGET),
            function: Rc::from(FUNCTION),
            arguments: Rc::from(ARGUMENTS),
            default: Rc::from(DEFAULT),
        },
    };
    let kind = match program.module {
        true => ScopeKind::Module,
        false => ScopeKind::Script,
    };
    for resolving in [false, true] {
        w.resolving = resolving;
        w.strict = program.strict;
        w.enter(program.scope, kind);
        w.stmts(&program.body, true)?;
        w.leave();
        if !resolving {
            w.hoist_block_functions();
        }
    }
    // What a module exports by name must be declared in it.
    let top = program.scope;
    for (name, at) in core::mem::take(&mut w.exports) {
        if w.scopes.get(top).find(&name).is_none() {
            return fail(at, "an export of something the module does not declare");
        }
    }
    w.place();
    Ok(w.scopes)
}

fn fail<T>(at: u32, what: &str) -> Checked<T> {
    Err(ParseError {
        at: at as usize,
        what: String::from(what),
    })
}

struct Names {
    this: Name,
    new_target: Name,
    function: Name,
    arguments: Name,
    default: Name,
}

struct Walk {
    scopes: Scopes,
    /// The scopes around the place being looked at, innermost last.
    stack: Vec<ScopeId>,
    /// The second walk: names are looked up. In the first they are
    /// declared.
    resolving: bool,
    strict: bool,
    /// Functions declared in blocks of plain code: name, number, the
    /// block's scope.
    block_functions: Vec<(Name, u32, ScopeId)>,
    /// Local names a module exports, to be checked at the end.
    exports: Vec<(Name, u32)>,
    exported: BTreeSet<Units>,
    names: Names,
}

impl Walk {
    fn enter(&mut self, id: ScopeId, kind: ScopeKind) {
        if !self.resolving {
            let parent = self.stack.last().copied();
            let s = &mut self.scopes.list[id as usize];
            s.kind = kind;
            s.parent = parent;
            s.strict = self.strict;
        }
        self.stack.push(id);
    }

    fn leave(&mut self) {
        self.stack.pop();
    }

    fn top(&self) -> ScopeId {
        self.stack.last().copied().unwrap_or(0)
    }

    fn scope(&mut self, id: ScopeId) -> &mut Scope {
        &mut self.scopes.list[id as usize]
    }

    // ----- Declaring (first walk) -----

    /// Declares a `let`, `const`, `class`, or a function in a block.
    fn declare_lexical(&mut self, name: &Name, kind: BindKind, at: u32) -> Checked<()> {
        if self.resolving {
            return Ok(());
        }
        let id = self.top();
        let strict = self.strict;
        let s = self.scope(id);
        let twice = || fail(at, &format!("{name} is declared twice"));
        if let Some(b) = s.find(name) {
            // Two functions of one name in a block of plain code are
            // allowed, as are two `var`-like names at a function's top.
            let both_functions = b.kind == BindKind::Function && kind == BindKind::Function;
            if !(both_functions && !strict) || s.kind == ScopeKind::Module {
                return twice();
            }
            return Ok(());
        }
        if s.vars_through.contains(name) {
            return twice();
        }
        // A function's body cannot declare its parameters again, nor a
        // `catch` block its parameter.
        if let (true, Some(p)) = (s.kind == ScopeKind::Body || s.catch_body, s.parent)
            && self
                .scope(p)
                .find(name)
                .is_some_and(|b| matches!(b.kind, BindKind::Param | BindKind::Catch))
        {
            return twice();
        }
        self.scope(id).add(name, kind);
        Ok(())
    }

    /// Declares a `var`, or a function at the top of a function.
    fn declare_var(&mut self, name: &Name, kind: BindKind, at: u32) -> Checked<()> {
        if self.resolving {
            return Ok(());
        }
        for i in (0..self.stack.len()).rev() {
            let id = self.stack[i];
            let s = self.scope(id);
            if let Some(b) = s.find(name) {
                let clash = match b.kind {
                    BindKind::Let | BindKind::Const | BindKind::Class | BindKind::Import => true,
                    // A function in a block is like `let` there.
                    BindKind::Function => !s.holds_vars() || s.kind == ScopeKind::Module,
                    BindKind::Catch => !s.simple_catch,
                    _ => false,
                };
                if clash {
                    return fail(at, &format!("{name} is declared twice"));
                }
            }
            s.vars_through.insert(name.clone());
            if s.holds_vars() {
                match s.find_mut(name) {
                    // A declared function wins over a plain `var`, and
                    // a parameter keeps being one.
                    Some(b) => {
                        if kind == BindKind::Function && b.kind == BindKind::Var {
                            b.kind = BindKind::Function;
                        }
                    }
                    None => {
                        s.add(name, kind);
                    }
                }
                return Ok(());
            }
        }
        Ok(())
    }

    fn declare_pattern(&mut self, p: &Pattern, kind: VarKind) -> Checked<()> {
        if self.resolving {
            return Ok(());
        }
        let mut names = Vec::new();
        collect(p, &mut names);
        for (name, at) in names {
            match kind {
                VarKind::Var => self.declare_var(&name, BindKind::Var, at)?,
                VarKind::Let => self.declare_lexical(&name, BindKind::Let, at)?,
                VarKind::Const => self.declare_lexical(&name, BindKind::Const, at)?,
            }
        }
        Ok(())
    }

    /// After the first walk: gives each function declared in a block
    /// of plain code a `var` in the function around, unless a `let`
    /// (or the like) of that name stands between.
    fn hoist_block_functions(&mut self) {
        for (name, id, block) in core::mem::take(&mut self.block_functions) {
            let mut at = self.scopes.get(block).parent;
            let mut free = true;
            let mut target = None;
            while let Some(s) = at {
                let scope = self.scopes.get(s);
                if scope.holds_vars() {
                    // A parameter of that name keeps its place.
                    free &= !scope
                        .find(&name)
                        .is_some_and(|b| b.kind.has_dead_zone() || b.kind == BindKind::Param);
                    if scope.kind == ScopeKind::Body
                        && let Some(p) = scope.parent
                    {
                        free &= !self
                            .scopes
                            .get(p)
                            .find(&name)
                            .is_some_and(|b| b.kind == BindKind::Param);
                    }
                    target = Some(s);
                    break;
                }
                if let Some(b) = scope.find(&name) {
                    let blocks = match b.kind {
                        BindKind::Catch => !scope.simple_catch,
                        _ => true,
                    };
                    if blocks {
                        free = false;
                        break;
                    }
                }
                at = scope.parent;
            }
            if let (true, Some(t)) = (free, target) {
                let scope = self.scope(t);
                if scope.find(&name).is_none() {
                    scope.add(&name, BindKind::Var);
                }
                self.scopes.also_var.insert(id);
            }
        }
    }

    // ----- Resolving (second walk) -----

    /// A name is used here: finds who declares it, and notes if that
    /// is another function.
    fn reference(&mut self, name: &Name) {
        if !self.resolving {
            return;
        }
        let mut crossed = false;
        for i in (0..self.stack.len()).rev() {
            let id = self.stack[i];
            let s = self.scope(id);
            if let Some(b) = s.find_mut(name) {
                b.captured |= crossed;
                return;
            }
            if s.kind == ScopeKind::Function {
                if !s.arrow && **name == *ARGUMENTS {
                    let b = s.add(name, BindKind::Implicit);
                    b.captured = crossed;
                    return;
                }
                crossed = true;
            }
        }
    }

    /// `this`, `new.target` or the running function is used here. If
    /// an arrow function stands between here and the function it
    /// belongs to, that function keeps it as a variable.
    fn implicit(&mut self, which: fn(&Names) -> &Name) {
        if !self.resolving {
            return;
        }
        let name = which(&self.names).clone();
        let mut crossed = false;
        for i in (0..self.stack.len()).rev() {
            let id = self.stack[i];
            let s = self.scope(id);
            if s.is_function() {
                if s.kind == ScopeKind::Function && s.arrow {
                    crossed = true;
                    continue;
                }
                // At the top of a program these are known without a
                // variable: the global object, or nothing.
                if s.kind != ScopeKind::Function {
                    return;
                }
                if crossed || s.dynamic {
                    match s.find_mut(&name) {
                        Some(b) => b.captured = true,
                        None => s.add(&name, BindKind::Implicit).captured = true,
                    }
                }
                return;
            }
        }
    }

    /// A direct `eval` or a `with` stands here: the scopes around can
    /// no longer place their names ahead of time.
    fn make_dynamic(&mut self, is_eval: bool) {
        if self.resolving {
            return;
        }
        let strict = self.strict;
        let mut vars_done = strict || !is_eval;
        let mut function_done = !is_eval;
        for i in (0..self.stack.len()).rev() {
            let id = self.stack[i];
            let names = [
                self.names.this.clone(),
                self.names.new_target.clone(),
                self.names.function.clone(),
                self.names.arguments.clone(),
            ];
            let s = self.scope(id);
            s.dynamic = true;
            if !vars_done && s.holds_vars() {
                s.eval_vars = true;
                vars_done = true;
            }
            // The code given to `eval` may use `this` and the like of
            // the function around.
            if !function_done && s.kind == ScopeKind::Function && !s.arrow {
                for n in &names {
                    if s.find(n).is_none() {
                        s.add(n, BindKind::Implicit);
                    }
                }
                function_done = true;
            }
            if s.is_function() && s.kind != ScopeKind::Function {
                function_done = true;
            }
        }
    }

    // ----- The walk -----

    fn stmts(&mut self, body: &[Stmt], top: bool) -> Checked<()> {
        for s in body {
            self.stmt(s, top)?;
        }
        Ok(())
    }

    fn block(&mut self, b: &Block, catch_body: bool) -> Checked<()> {
        self.enter(b.scope, ScopeKind::Block);
        if catch_body && !self.resolving {
            self.scope(b.scope).catch_body = true;
        }
        self.stmts(&b.body, false)?;
        self.leave();
        Ok(())
    }

    /// `top`: directly in a function's body or a program, where a
    /// declared function is like a `var`.
    fn stmt(&mut self, s: &Stmt, top: bool) -> Checked<()> {
        match &s.kind {
            StmtKind::Empty | StmtKind::Debugger | StmtKind::Break(_) | StmtKind::Continue(_) => {}
            StmtKind::Expr(e) | StmtKind::Throw(e) => self.expr(e)?,
            StmtKind::Return(e) => {
                if let Some(e) = e {
                    self.expr(e)?;
                }
            }
            StmtKind::Var(kind, decls) => self.declarators(*kind, decls)?,
            StmtKind::Function(f) => {
                if let Some(name) = &f.name {
                    let in_module = self.scopes.get(self.top()).kind == ScopeKind::Module;
                    if top && !in_module {
                        self.declare_var(name, BindKind::Function, s.at)?;
                    } else {
                        self.declare_lexical(name, BindKind::Function, s.at)?;
                        if !self.resolving && !self.strict && !top {
                            let plain = !f.is_async && !f.is_generator;
                            if plain {
                                self.block_functions.push((name.clone(), f.id, self.top()));
                            }
                        }
                    }
                }
                self.function(f, false)?;
            }
            StmtKind::Class(c) => {
                if let Some(name) = &c.name {
                    self.declare_lexical(name, BindKind::Class, s.at)?;
                }
                self.class(c)?;
            }
            StmtKind::Block(b) => self.block(b, false)?,
            StmtKind::If(test, then, other) => {
                self.expr(test)?;
                self.stmt(then, false)?;
                // A chain of `else if` is walked in a loop.
                let mut next = other.as_deref();
                while let Some(o) = next {
                    match &o.kind {
                        StmtKind::If(test, then, other) => {
                            self.expr(test)?;
                            self.stmt(then, false)?;
                            next = other.as_deref();
                        }
                        _ => {
                            self.stmt(o, false)?;
                            next = None;
                        }
                    }
                }
            }
            StmtKind::For {
                scope,
                init,
                test,
                update,
                body,
            } => {
                self.enter(*scope, ScopeKind::For);
                match init {
                    Some(ForInit::Var(kind, decls)) => self.declarators(*kind, decls)?,
                    Some(ForInit::Expr(e)) => self.expr(e)?,
                    None => {}
                }
                if let Some(e) = test {
                    self.expr(e)?;
                }
                if let Some(e) = update {
                    self.expr(e)?;
                }
                self.stmt(body, false)?;
                self.leave();
            }
            StmtKind::ForIn {
                scope,
                head,
                object: subject,
                body,
            }
            | StmtKind::ForOf {
                scope,
                head,
                iterable: subject,
                body,
                ..
            } => {
                self.enter(*scope, ScopeKind::For);
                match head {
                    ForHead::Var { kind, target, init } => {
                        self.declare_pattern(target, *kind)?;
                        self.pattern(target, false)?;
                        if let Some(e) = init {
                            self.expr(e)?;
                        }
                    }
                    ForHead::Target(p) => self.pattern(p, true)?,
                }
                self.expr(subject)?;
                self.stmt(body, false)?;
                self.leave();
            }
            StmtKind::While(test, body) | StmtKind::DoWhile(body, test) => {
                self.expr(test)?;
                self.stmt(body, false)?;
            }
            StmtKind::Try {
                block,
                catch,
                finally,
            } => {
                self.block(block, false)?;
                if let Some(c) = catch {
                    self.enter(c.scope, ScopeKind::Catch);
                    if let Some(p) = &c.param {
                        if !self.resolving {
                            let simple = matches!(p, Pattern::Name(..));
                            self.scope(c.scope).simple_catch = simple;
                            let mut names = Vec::new();
                            collect(p, &mut names);
                            for (i, (name, at)) in names.iter().enumerate() {
                                if names[..i].iter().any(|(n, _)| n == name) {
                                    return fail(*at, &format!("{name} is declared twice"));
                                }
                                self.scope(c.scope).add(name, BindKind::Catch);
                            }
                        }
                        self.pattern(p, false)?;
                    }
                    self.block(&c.body, true)?;
                    self.leave();
                }
                if let Some(f) = finally {
                    self.block(f, false)?;
                }
            }
            StmtKind::Switch {
                scope,
                subject,
                cases,
            } => {
                self.expr(subject)?;
                self.enter(*scope, ScopeKind::Switch);
                for c in cases {
                    if let Some(t) = &c.test {
                        self.expr(t)?;
                    }
                    self.stmts(&c.body, false)?;
                }
                self.leave();
            }
            StmtKind::Labeled(_, body) => {
                // A function under a label is declared where the label
                // stands.
                self.stmt(body, top && matches!(body.kind, StmtKind::Function(_)))?;
            }
            StmtKind::With {
                object,
                scope,
                body,
            } => {
                self.expr(object)?;
                self.make_dynamic(false);
                self.enter(*scope, ScopeKind::With);
                self.stmt(body, false)?;
                self.leave();
            }
            StmtKind::Import(import) => {
                let all = import
                    .default
                    .iter()
                    .chain(import.namespace.iter())
                    .chain(import.names.iter().map(|(_, local)| local));
                for name in all {
                    self.declare_lexical(name, BindKind::Import, s.at)?;
                }
            }
            StmtKind::Export(export) => self.export(export, s.at)?,
        }
        Ok(())
    }

    fn export(&mut self, export: &Export, at: u32) -> Checked<()> {
        let note = |w: &mut Walk, name: &Units| -> Checked<()> {
            if !w.resolving && !w.exported.insert(name.clone()) {
                return fail(at, "a name exported twice");
            }
            Ok(())
        };
        match export {
            Export::Decl(s) => {
                if !self.resolving {
                    let mut names = Vec::new();
                    match &s.kind {
                        StmtKind::Var(_, decls) => {
                            for d in decls {
                                collect(&d.target, &mut names);
                            }
                        }
                        StmtKind::Function(f) => {
                            names.extend(f.name.iter().map(|n| (n.clone(), at)))
                        }
                        StmtKind::Class(c) => names.extend(c.name.iter().map(|n| (n.clone(), at))),
                        _ => {}
                    }
                    for (n, _) in names {
                        note(self, &n.encode_utf16().collect())?;
                    }
                }
                self.stmt(s, true)?;
            }
            Export::Default(s) => {
                note(self, &"default".encode_utf16().collect())?;
                let named = match &s.kind {
                    StmtKind::Function(f) => f.name.is_some(),
                    StmtKind::Class(c) => c.name.is_some(),
                    _ => false,
                };
                if !named {
                    let name = self.names.default.clone();
                    self.declare_lexical(&name, BindKind::Let, at)?;
                }
                self.stmt(s, true)?;
            }
            Export::Names { names, from, .. } => {
                for (local, exported) in names {
                    note(self, exported)?;
                    if from.is_none() && !self.resolving {
                        let text: String = char::decode_utf16(local.iter().copied())
                            .map(|c| c.unwrap_or('\u{fffd}'))
                            .collect();
                        self.exports.push((Rc::from(text.as_str()), at));
                    }
                }
            }
            Export::All { name, .. } => {
                if let Some(n) = name {
                    note(self, n)?;
                }
            }
        }
        Ok(())
    }

    fn declarators(&mut self, kind: VarKind, decls: &[Declarator]) -> Checked<()> {
        for d in decls {
            self.declare_pattern(&d.target, kind)?;
            self.pattern(&d.target, false)?;
            if let Some(e) = &d.init {
                self.expr(e)?;
            }
        }
        Ok(())
    }

    /// The expressions inside a pattern; with `assigns`, its names are
    /// uses of variables declared elsewhere.
    fn pattern(&mut self, p: &Pattern, assigns: bool) -> Checked<()> {
        match p {
            Pattern::Name(n, _) => {
                if assigns {
                    self.reference(n);
                }
            }
            Pattern::Target(e) => self.expr(e)?,
            Pattern::Object { props, rest } => {
                for p in props {
                    if let Key::Computed(k) = &p.key {
                        self.expr(k)?;
                    }
                    self.pattern(&p.value.target, assigns)?;
                    if let Some(d) = &p.value.default {
                        self.expr(d)?;
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r, assigns)?;
                }
            }
            Pattern::Array { elems, rest } => {
                for e in elems.iter().flatten() {
                    self.pattern(&e.target, assigns)?;
                    if let Some(d) = &e.default {
                        self.expr(d)?;
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r, assigns)?;
                }
            }
        }
        Ok(())
    }

    fn function(&mut self, f: &Function, is_expression: bool) -> Checked<()> {
        let outer_strict = self.strict;
        self.strict = f.strict;
        self.enter(f.scope, ScopeKind::Function);
        if !self.resolving {
            let s = self.scope(f.scope);
            s.arrow = f.kind == FnKind::Arrow;
            let mut names = Vec::new();
            for p in &f.params {
                collect(&p.target, &mut names);
            }
            if let Some(r) = &f.rest {
                collect(r, &mut names);
            }
            for (n, _) in names {
                if s.find(&n).is_none() {
                    s.add(&n, BindKind::Param);
                }
            }
        }
        for p in &f.params {
            self.pattern(&p.target, false)?;
            if let Some(d) = &p.default {
                self.expr(d)?;
            }
        }
        if let Some(r) = &f.rest {
            self.pattern(r, false)?;
        }
        if let Some(b) = f.body_scope {
            self.enter(b, ScopeKind::Body);
        }
        self.stmts(&f.body, true)?;
        if f.body_scope.is_some() {
            self.leave();
        }
        // A function expression's own name is the last one looked at.
        if !self.resolving
            && is_expression
            && let Some(name) = &f.name
        {
            let taken = f
                .body_scope
                .is_some_and(|b| self.scopes.get(b).find(name).is_some());
            let s = self.scope(f.scope);
            if s.find(name).is_none() && !taken {
                s.add(name, BindKind::FnName);
            }
        }
        self.leave();
        self.strict = outer_strict;
        Ok(())
    }

    fn class(&mut self, c: &Class) -> Checked<()> {
        let outer_strict = self.strict;
        self.strict = true;
        self.enter(c.scope, ScopeKind::Class);
        if !self.resolving {
            let s = self.scope(c.scope);
            if let Some(name) = &c.name {
                s.add(name, BindKind::Const);
            }
            for m in &c.members {
                if let Key::Private(n) = &m.key {
                    let name: Name = Rc::from(format!("#{n}").as_str());
                    if s.find(&name).is_none() {
                        s.add(&name, BindKind::Private);
                    }
                }
            }
        }
        if let Some(h) = &c.heritage {
            self.expr(h)?;
        }
        if let Some(f) = &c.constructor {
            self.function(f, false)?;
        }
        for m in &c.members {
            if let Key::Computed(k) = &m.key {
                self.expr(k)?;
            }
            match &m.kind {
                MemberKind::Method(f)
                | MemberKind::Getter(f)
                | MemberKind::Setter(f)
                | MemberKind::StaticBlock(f) => self.function(f, false)?,
                MemberKind::Field(f) | MemberKind::Accessor(f) => {
                    if let Some(f) = f {
                        self.function(f, false)?;
                    }
                }
            }
        }
        self.leave();
        self.strict = outer_strict;
        Ok(())
    }

    fn private(&mut self, name: &Name) {
        if self.resolving {
            let name: Name = Rc::from(format!("#{name}").as_str());
            self.reference(&name);
        }
    }

    fn elements(&mut self, list: &[Element]) -> Checked<()> {
        for e in list {
            match e {
                Element::Hole => {}
                Element::Expr(e) | Element::Spread(e) => self.expr(e)?,
            }
        }
        Ok(())
    }

    fn key(&mut self, key: &Key) -> Checked<()> {
        match key {
            Key::Computed(k) => self.expr(k),
            _ => Ok(()),
        }
    }

    fn expr(&mut self, e: &Expr) -> Checked<()> {
        // Chains like `a + b + c` and `a.b.c` lean to the left: their
        // spine is walked in a loop, so that only real nesting uses
        // the stack.
        let mut e = e;
        loop {
            match &e.kind {
                ExprKind::Binary(_, left, right) | ExprKind::Logical(_, left, right) => {
                    self.expr(right)?;
                    e = left;
                }
                ExprKind::Member { object, .. } => e = object,
                ExprKind::Index { object, index, .. } => {
                    self.expr(index)?;
                    e = object;
                }
                ExprKind::Private { object, name, .. } => {
                    self.private(name);
                    e = object;
                }
                ExprKind::Call {
                    callee,
                    args,
                    optional,
                } => {
                    let direct_eval = !*optional
                        && !callee.paren
                        && matches!(&callee.kind, ExprKind::Ident(n) if &**n == "eval");
                    if direct_eval {
                        self.make_dynamic(true);
                    }
                    self.elements(args)?;
                    e = callee;
                }
                ExprKind::Chain(inner) | ExprKind::Unary(_, inner) | ExprKind::Await(inner) => {
                    e = inner;
                }
                ExprKind::Cond(test, then, other) => {
                    self.expr(test)?;
                    self.expr(then)?;
                    e = other;
                }
                _ => break,
            }
        }
        match &e.kind {
            ExprKind::Ident(n) => self.reference(n),
            ExprKind::This => self.implicit(|n| &n.this),
            ExprKind::NewTarget => self.implicit(|n| &n.new_target),
            ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::Str(_)
            | ExprKind::Regex { .. }
            | ExprKind::ImportMeta => {}
            ExprKind::Template { exprs, .. } => {
                for x in exprs {
                    self.expr(x)?;
                }
            }
            ExprKind::Tagged { tag, exprs, .. } => {
                self.expr(tag)?;
                for x in exprs {
                    self.expr(x)?;
                }
            }
            ExprKind::Array(elems) => self.elements(elems)?,
            ExprKind::Object(props) => {
                for p in props {
                    match p {
                        Prop::Value { key, value, .. } => {
                            self.key(key)?;
                            self.expr(value)?;
                        }
                        Prop::Method(key, f) | Prop::Getter(key, f) | Prop::Setter(key, f) => {
                            self.key(key)?;
                            self.function(f, false)?;
                        }
                        Prop::Spread(x) | Prop::CoverInit(_, x) => self.expr(x)?,
                    }
                }
            }
            ExprKind::Function(f) => self.function(f, f.kind == FnKind::Normal)?,
            ExprKind::Class(c) => self.class(c)?,
            ExprKind::Update { target, .. } => self.expr(target)?,
            ExprKind::Assign(target, value) => {
                self.pattern(target, true)?;
                self.expr(value)?;
            }
            ExprKind::AssignOp(_, target, value) | ExprKind::AssignLogical(_, target, value) => {
                self.expr(target)?;
                self.expr(value)?;
            }
            ExprKind::Seq(list) => {
                for x in list {
                    self.expr(x)?;
                }
            }
            ExprKind::PrivateIn(name, object) => {
                self.private(name);
                self.expr(object)?;
            }
            ExprKind::SuperMember(_) => {
                self.implicit(|n| &n.function);
                self.implicit(|n| &n.this);
            }
            ExprKind::SuperIndex(index) => {
                self.implicit(|n| &n.function);
                self.implicit(|n| &n.this);
                self.expr(index)?;
            }
            ExprKind::SuperCall(args) => {
                self.implicit(|n| &n.function);
                self.implicit(|n| &n.new_target);
                self.implicit(|n| &n.this);
                self.elements(args)?;
            }
            ExprKind::New(callee, args) => {
                self.expr(callee)?;
                self.elements(args)?;
            }
            ExprKind::Yield { value, .. } => {
                if let Some(v) = value {
                    self.expr(v)?;
                }
            }
            ExprKind::ImportCall(what, options) => {
                self.expr(what)?;
                if let Some(o) = options {
                    self.expr(o)?;
                }
            }
            // The spine was walked above.
            ExprKind::Binary(..)
            | ExprKind::Logical(..)
            | ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::Private { .. }
            | ExprKind::Call { .. }
            | ExprKind::Chain(_)
            | ExprKind::Unary(..)
            | ExprKind::Await(_)
            | ExprKind::Cond(..) => {}
        }
        Ok(())
    }

    // ----- Placing -----

    /// Gives every variable its place: a slot of its scope's
    /// environment if it is captured, else a slot of its function's
    /// frame.
    fn place(&mut self) {
        for id in 0..self.scopes.list.len() {
            let owner = self.scopes.function_of(id as ScopeId) as usize;
            let mut next_local = self.scopes.list[owner].locals;
            let s = &mut self.scopes.list[id];
            // A script's top declares on the global object and in the
            // realm's shared scope, by name; a module's top is all in
            // its environment, where other modules reach it.
            let by_name = s.kind == ScopeKind::Script;
            let all = s.dynamic || s.kind == ScopeKind::Module;
            let mut env = 0;
            for b in s.bindings.iter_mut() {
                if by_name {
                    continue;
                }
                b.captured |= all;
                if b.captured {
                    b.slot = env;
                    env += 1;
                } else {
                    b.slot = next_local;
                    next_local += 1;
                }
            }
            s.env_slots = env;
            self.scopes.list[owner].locals = next_local;
        }
    }
}

/// The names a pattern declares, with where each stands.
fn collect(p: &Pattern, out: &mut Vec<(Name, u32)>) {
    match p {
        Pattern::Name(n, at) => out.push((n.clone(), *at)),
        Pattern::Target(_) => {}
        Pattern::Object { props, rest } => {
            for p in props {
                collect(&p.value.target, out);
            }
            if let Some(r) = rest {
                collect(r, out);
            }
        }
        Pattern::Array { elems, rest } => {
            for e in elems.iter().flatten() {
                collect(&e.target, out);
            }
            if let Some(r) = rest {
                collect(r, out);
            }
        }
    }
}
