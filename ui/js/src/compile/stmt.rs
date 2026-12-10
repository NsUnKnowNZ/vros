//! Statements (ECMA-262 §14).

use super::pattern::Bind;
use super::{Ctl, Done, Exit, Fc, Finally, Target, Var};
use crate::ast::{
    Block, Catch, Declarator, Expr, ForHead, ForInit, Pattern, Stmt, StmtKind, VarKind,
};
use crate::code::Op;
use crate::scope::ScopeKind;
use alloc::string::String;
use alloc::vec::Vec;

impl Fc<'_> {
    pub(crate) fn stmts(&mut self, body: &[Stmt]) -> Done {
        for s in body {
            self.stmt(s)?;
        }
        Ok(())
    }

    pub(crate) fn block(&mut self, b: &Block) -> Done {
        self.in_scope(b.scope, |fc| {
            fc.hoist(&b.body);
            fc.stmts(&b.body)
        })
    }

    fn declarators(&mut self, kind: VarKind, decls: &[Declarator]) -> Done {
        for d in decls {
            match (&d.init, &d.target) {
                (Some(init), Pattern::Name(name, _)) => {
                    let hint = self.atom(name);
                    self.expr_named(init, hint)?;
                }
                (Some(init), _) => self.expr(init)?,
                (None, _) if kind == VarKind::Var => continue,
                (None, _) => {
                    self.emit(Op::Undefined);
                }
            }
            self.bind(&d.target, kind.into())?;
        }
        Ok(())
    }

    pub(crate) fn stmt(&mut self, s: &Stmt) -> Done {
        self.guard()?;
        self.mark(s.at);
        match &s.kind {
            StmtKind::Empty => {}
            StmtKind::Debugger => {
                self.emit(Op::Debugger);
            }
            StmtKind::Expr(e) => match self.completion {
                Some(slot) => {
                    self.expr(e)?;
                    self.emit(Op::SetLocal(slot));
                }
                None => self.discard(e)?,
            },
            StmtKind::Var(kind, decls) => self.declarators(*kind, decls)?,
            StmtKind::Function(f) => {
                // Made when its block was entered. In plain code its
                // value also goes to the function's own variable of
                // the name when the declaration is reached.
                let unit = self.unit.clone();
                if unit.scopes.also_var.contains(&f.id)
                    && let Some(name) = &f.name
                {
                    self.load(name);
                    match self.resolve_in(name, true) {
                        Var::Global(atom) => {
                            self.emit(Op::SetGlobal(atom));
                        }
                        Var::Dynamic(atom) => {
                            self.emit(Op::SetName(atom));
                        }
                        Var::Local { slot, .. } => {
                            self.emit(Op::SetLocal(slot));
                        }
                        Var::Env { depth, slot, .. } => {
                            self.emit(Op::SetEnv { depth, slot });
                        }
                    }
                }
            }
            StmtKind::Class(c) => {
                self.class(c, None)?;
                match &c.name {
                    Some(name) => self.init(name),
                    None => {
                        self.emit(Op::Pop);
                    }
                }
            }
            StmtKind::Block(b) => self.block(b)?,
            StmtKind::If(..) => {
                // A chain of `else if` in a loop.
                let mut ends = Vec::new();
                let mut next = Some(s);
                while let Some(st) = next {
                    match &st.kind {
                        StmtKind::If(test, then, other) => {
                            self.expr(test)?;
                            let no = self.emit(Op::JumpIfFalse(0));
                            self.stmt(then)?;
                            match other {
                                Some(o) => {
                                    ends.push(self.emit(Op::Jump(0)));
                                    self.patch(no);
                                    next = Some(o);
                                }
                                None => {
                                    self.patch(no);
                                    next = None;
                                }
                            }
                        }
                        _ => {
                            self.stmt(st)?;
                            next = None;
                        }
                    }
                }
                self.patch_all(ends);
            }
            StmtKind::For {
                scope,
                init,
                test,
                update,
                body,
            } => {
                let labels = core::mem::take(&mut self.labels);
                let unit = self.unit.clone();
                // Each turn has its own copy of the head's variables,
                // where functions made in the loop keep them.
                let fresh = super::has_env(unit.scopes.get(*scope));
                self.in_scope(*scope, |fc| {
                    match init {
                        Some(ForInit::Var(kind, decls)) => fc.declarators(*kind, decls)?,
                        Some(ForInit::Expr(e)) => fc.discard(e)?,
                        None => {}
                    }
                    if fresh {
                        fc.emit(Op::CopyEnv);
                    }
                    let top = fc.here();
                    let exit = match test {
                        Some(test) => {
                            fc.expr(test)?;
                            Some(fc.emit(Op::JumpIfFalse(0)))
                        }
                        None => None,
                    };
                    let target = fc.loop_body(labels, None, body)?;
                    fc.patch_all(target.continues);
                    if fresh {
                        fc.emit(Op::CopyEnv);
                    }
                    if let Some(update) = update {
                        fc.discard(update)?;
                    }
                    fc.emit(Op::Loop(top));
                    if let Some(exit) = exit {
                        fc.patch(exit);
                    }
                    fc.patch_all(target.breaks);
                    Ok(())
                })?;
            }
            StmtKind::ForIn {
                scope,
                head,
                object,
                body,
            } => self.for_each(*scope, head, object, body, false)?,
            StmtKind::ForOf {
                scope,
                head,
                iterable,
                body,
                each_awaited,
            } => {
                if *each_awaited {
                    return Err(String::from(
                        "async functions are not built yet (they come with stage J2)",
                    ));
                }
                self.for_each(*scope, head, iterable, body, true)?;
            }
            StmtKind::While(test, body) => {
                let labels = core::mem::take(&mut self.labels);
                let top = self.here();
                self.expr(test)?;
                let exit = self.emit(Op::JumpIfFalse(0));
                let target = self.loop_body(labels, None, body)?;
                self.patch_all(target.continues);
                self.emit(Op::Loop(top));
                self.patch(exit);
                self.patch_all(target.breaks);
            }
            StmtKind::DoWhile(body, test) => {
                let labels = core::mem::take(&mut self.labels);
                let top = self.here();
                let target = self.loop_body(labels, None, body)?;
                self.patch_all(target.continues);
                self.expr(test)?;
                let exit = self.emit(Op::JumpIfFalse(0));
                self.emit(Op::Loop(top));
                self.patch(exit);
                self.patch_all(target.breaks);
            }
            StmtKind::Return(value) => {
                match value {
                    Some(e) => self.expr(e)?,
                    None => {
                        self.emit(Op::Undefined);
                    }
                }
                self.leave(Exit::Return);
            }
            StmtKind::Break(label) => {
                let found = self.ctl.iter().rposition(|c| match (c, label) {
                    (Ctl::Target(t), Some(l)) => t.labels.contains(l),
                    (Ctl::Target(t), None) => t.plain_break,
                    _ => false,
                });
                match found {
                    Some(i) => self.leave(Exit::Break(i)),
                    None => return Err(String::from("a break with nothing to leave")),
                }
            }
            StmtKind::Continue(label) => {
                let found = self.ctl.iter().rposition(|c| match (c, label) {
                    (Ctl::Target(t), Some(l)) => t.is_loop && t.labels.contains(l),
                    (Ctl::Target(t), None) => t.is_loop,
                    _ => false,
                });
                match found {
                    Some(i) => self.leave(Exit::Continue(i)),
                    None => return Err(String::from("a continue outside a loop")),
                }
            }
            StmtKind::Throw(e) => {
                self.expr(e)?;
                self.mark(s.at);
                self.emit(Op::Throw);
            }
            StmtKind::Try {
                block,
                catch,
                finally,
            } => match finally {
                None => self.try_catch(block, catch.as_ref())?,
                Some(finally) => {
                    // The slots say how the block was left: 0 by its
                    // end, 1 by an exception (kept in `value`), from 2
                    // on by a `return` (its value in `value`), `break`
                    // or `continue` that goes on after the `finally`.
                    let (kind, value) = (self.temp(), self.temp());
                    let handler = self.emit(Op::TryPush(0));
                    self.ctl.push(Ctl::Finally(Finally {
                        kind,
                        value,
                        jumps: Vec::new(),
                        exits: Vec::new(),
                    }));
                    let r = match catch {
                        Some(_) => self.try_catch(block, catch.as_ref()),
                        None => self.block(block),
                    };
                    let fin = match self.ctl.pop() {
                        Some(Ctl::Finally(f)) => f,
                        _ => return Err(String::from("the compiler lost track of a try")),
                    };
                    r?;
                    self.emit(Op::TryPop);
                    self.emit(Op::Int(0));
                    self.emit(Op::SetLocal(kind));
                    let normal = self.emit(Op::Jump(0));
                    self.patch(handler);
                    self.emit(Op::SetLocal(value));
                    self.emit(Op::Int(1));
                    self.emit(Op::SetLocal(kind));
                    self.patch(normal);
                    self.patch_all(fin.jumps);
                    self.block(finally)?;
                    self.emit(Op::GetLocal(kind));
                    self.emit(Op::Int(1));
                    self.emit(Op::StrictEq);
                    let skip = self.emit(Op::JumpIfFalse(0));
                    self.emit(Op::GetLocal(value));
                    self.emit(Op::Throw);
                    self.patch(skip);
                    for (i, exit) in fin.exits.iter().enumerate() {
                        self.emit(Op::GetLocal(kind));
                        self.emit(Op::Int(i as i32 + 2));
                        self.emit(Op::StrictEq);
                        let skip = self.emit(Op::JumpIfFalse(0));
                        if *exit == Exit::Return {
                            self.emit(Op::GetLocal(value));
                        }
                        self.leave(*exit);
                        self.patch(skip);
                    }
                    self.release(2);
                }
            },
            StmtKind::Switch {
                scope,
                subject,
                cases,
            } => {
                let labels = core::mem::take(&mut self.labels);
                self.expr(subject)?;
                let slot = self.temp();
                self.emit(Op::SetLocal(slot));
                self.in_scope(*scope, |fc| {
                    for case in cases {
                        fc.hoist(&case.body);
                    }
                    let mut jumps = Vec::new();
                    for case in cases {
                        jumps.push(match &case.test {
                            Some(test) => {
                                fc.emit(Op::GetLocal(slot));
                                fc.expr(test)?;
                                fc.emit(Op::StrictEq);
                                Some(fc.emit(Op::JumpIfTrue(0)))
                            }
                            None => None,
                        });
                    }
                    let otherwise = fc.emit(Op::Jump(0));
                    let mut default_seen = false;
                    fc.ctl.push(Ctl::Target(Target {
                        labels,
                        plain_break: true,
                        ..Target::default()
                    }));
                    let mut r = Ok(());
                    for (case, jump) in cases.iter().zip(jumps) {
                        match jump {
                            Some(j) => fc.patch(j),
                            None => {
                                fc.patch(otherwise);
                                default_seen = true;
                            }
                        }
                        r = fc.stmts(&case.body);
                        if r.is_err() {
                            break;
                        }
                    }
                    let target = match fc.ctl.pop() {
                        Some(Ctl::Target(t)) => t,
                        _ => Target::default(),
                    };
                    r?;
                    if !default_seen {
                        fc.patch(otherwise);
                    }
                    fc.patch_all(target.breaks);
                    Ok(())
                })?;
                self.release(1);
            }
            StmtKind::Labeled(name, body) => {
                self.labels.push(name.clone());
                let takes_labels = matches!(
                    body.kind,
                    StmtKind::For { .. }
                        | StmtKind::ForIn { .. }
                        | StmtKind::ForOf { .. }
                        | StmtKind::While(..)
                        | StmtKind::DoWhile(..)
                        | StmtKind::Labeled(..)
                        | StmtKind::Switch { .. }
                );
                if takes_labels {
                    self.stmt(body)?;
                } else {
                    let labels = core::mem::take(&mut self.labels);
                    self.ctl.push(Ctl::Target(Target {
                        labels,
                        ..Target::default()
                    }));
                    let r = self.stmt(body);
                    let target = match self.ctl.pop() {
                        Some(Ctl::Target(t)) => t,
                        _ => Target::default(),
                    };
                    r?;
                    self.patch_all(target.breaks);
                }
            }
            StmtKind::With {
                object,
                scope,
                body,
            } => {
                self.expr(object)?;
                self.in_scope(*scope, |fc| fc.stmt(body))?;
            }
            StmtKind::Import(_) | StmtKind::Export(_) => {
                return Err(String::from("modules are not built yet"));
            }
        }
        Ok(())
    }

    /// Compiles a loop's body as something `break` and `continue` can
    /// name, and hands back the jumps they made.
    fn loop_body(&mut self, labels: Vec<crate::ast::Name>, close: Option<u32>, body: &Stmt) -> Done<Target> {
        self.ctl.push(Ctl::Target(Target {
            labels,
            is_loop: true,
            plain_break: true,
            close,
            ..Target::default()
        }));
        let r = self.stmt(body);
        let target = match self.ctl.pop() {
            Some(Ctl::Target(t)) => t,
            _ => Target::default(),
        };
        r?;
        Ok(target)
    }

    /// `for (head in object)` and `for (head of iterable)`.
    fn for_each(
        &mut self,
        scope: crate::ast::ScopeId,
        head: &ForHead,
        subject: &Expr,
        body: &Stmt,
        of: bool,
    ) -> Done {
        let labels = core::mem::take(&mut self.labels);
        let unit = self.unit.clone();
        let fresh = super::has_env(unit.scopes.get(scope));
        let (iterator, next) = (self.temp(), self.temp());
        self.in_scope(scope, |fc| {
            // `for (var x = 1 in o)`, which old code may still hold.
            if let ForHead::Var {
                kind: VarKind::Var,
                target,
                init: Some(init),
            } = head
            {
                fc.expr(init)?;
                fc.bind(target, Bind::Var)?;
            }
            fc.expr(subject)?;
            if of {
                fc.emit(Op::GetIterator);
                fc.emit(Op::SetLocal(next));
                fc.emit(Op::SetLocal(iterator));
            } else {
                fc.emit(Op::ForInStart);
                fc.emit(Op::SetLocal(iterator));
            }
            let top = fc.here();
            fc.emit(Op::GetLocal(iterator));
            if of {
                fc.emit(Op::GetLocal(next));
                fc.emit(Op::IterNext);
            } else {
                fc.emit(Op::ForInNext);
            }
            let done = fc.emit(Op::JumpIfTrue(0));
            if fresh {
                fc.emit(Op::CopyEnv);
            }
            // From here to the end of the turn, whatever fails tells
            // the iterator that the loop is over. The value of the
            // turn is on the stack below the exception then.
            let handler = of.then(|| fc.emit(Op::TryPush(0)));
            match head {
                ForHead::Var { kind, target, .. } => fc.bind(target, (*kind).into())?,
                ForHead::Target(p) => fc.bind(p, Bind::Assign)?,
            }
            let target = fc.loop_body(labels, of.then_some(iterator), body)?;
            fc.patch_all(target.continues);
            if of {
                fc.emit(Op::TryPop);
            }
            fc.emit(Op::Loop(top));
            if let Some(handler) = handler {
                fc.patch(handler);
                fc.emit(Op::Swap);
                fc.emit(Op::Pop);
                fc.emit(Op::GetLocal(iterator));
                fc.emit(Op::IterCloseQuiet);
                fc.emit(Op::Throw);
            }
            fc.patch(done);
            fc.emit(Op::Pop);
            fc.patch_all(target.breaks);
            Ok(())
        })?;
        self.release(2);
        Ok(())
    }

    /// `try { block } catch (param) { body }`
    fn try_catch(&mut self, block: &Block, catch: Option<&Catch>) -> Done {
        let handler = self.emit(Op::TryPush(0));
        self.ctl.push(Ctl::Try);
        let r = self.block(block);
        self.ctl.pop();
        r?;
        self.emit(Op::TryPop);
        let end = self.emit(Op::Jump(0));
        // The exception is on the stack.
        self.patch(handler);
        match catch {
            Some(c) => {
                debug_assert!(self.unit.scopes.get(c.scope).kind == ScopeKind::Catch);
                self.in_scope(c.scope, |fc| {
                    match &c.param {
                        Some(p) => fc.bind(p, Bind::Init)?,
                        None => {
                            fc.emit(Op::Pop);
                        }
                    }
                    fc.block(&c.body)
                })?;
            }
            None => {
                self.emit(Op::Throw);
            }
        }
        self.patch(end);
        Ok(())
    }

    /// Leaves nested statements: undoes what each one set up on the
    /// way out, and jumps. For a `return` the value is on the stack.
    /// A `finally` on the way takes over: its block runs first and
    /// then goes on with the same exit.
    pub(crate) fn leave(&mut self, exit: Exit) {
        let lowest = match exit {
            Exit::Return => 0,
            Exit::Break(i) | Exit::Continue(i) => i + 1,
        };
        // A `return` that passes nothing which must run is just a
        // return: the frame and its handlers go with it.
        let plain = exit == Exit::Return
            && !self.ctl.iter().any(|c| match c {
                Ctl::Finally(_) => true,
                Ctl::Target(t) => t.close.is_some(),
                _ => false,
            });
        let mut i = self.ctl.len();
        while i > lowest {
            i -= 1;
            match &mut self.ctl[i] {
                Ctl::Env => {
                    if !plain {
                        self.emit(Op::PopEnv);
                    }
                }
                Ctl::Try => {
                    if !plain {
                        self.emit(Op::TryPop);
                    }
                }
                Ctl::Target(t) => {
                    if let Some(slot) = t.close {
                        self.emit(Op::TryPop);
                        self.emit(Op::GetLocal(slot));
                        self.emit(Op::IterClose);
                    }
                }
                Ctl::Finally(f) => {
                    let (kind, value) = (f.kind, f.value);
                    let n = match f.exits.iter().position(|e| *e == exit) {
                        Some(n) => n,
                        None => {
                            f.exits.push(exit);
                            f.exits.len() - 1
                        }
                    };
                    self.emit(Op::TryPop);
                    if exit == Exit::Return {
                        self.emit(Op::SetLocal(value));
                    }
                    self.emit(Op::Int(n as i32 + 2));
                    self.emit(Op::SetLocal(kind));
                    let j = self.emit(Op::Jump(0));
                    if let Ctl::Finally(f) = &mut self.ctl[i] {
                        f.jumps.push(j);
                    }
                    return;
                }
            }
        }
        match exit {
            Exit::Return => {
                self.emit(Op::Return);
            }
            Exit::Break(i) => {
                let close = match &self.ctl[i] {
                    Ctl::Target(t) => t.close,
                    _ => None,
                };
                if let Some(slot) = close {
                    self.emit(Op::TryPop);
                    self.emit(Op::GetLocal(slot));
                    self.emit(Op::IterClose);
                }
                let j = self.emit(Op::Jump(0));
                if let Ctl::Target(t) = &mut self.ctl[i] {
                    t.breaks.push(j);
                }
            }
            Exit::Continue(i) => {
                let j = self.emit(Op::Jump(0));
                if let Ctl::Target(t) = &mut self.ctl[i] {
                    t.continues.push(j);
                }
            }
        }
    }
}
