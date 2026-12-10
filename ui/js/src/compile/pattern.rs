//! Patterns: taking a value apart into variables (ECMA-262 §8.6.2,
//! §13.15.5, §14.3.3).

use super::{Done, Fc};
use crate::ast::{self, Expr, ExprKind, PatElem, Pattern, VarKind};
use crate::code::Op;
use crate::value::{Atom, Key};

/// What a pattern does with the names in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bind {
    /// Declares them here (`let`, `const`, parameters, `catch`).
    Init,
    /// A `var` declaration: assigns to the variable of the function.
    Var,
    /// Assigns to what is already declared.
    Assign,
}

impl From<VarKind> for Bind {
    fn from(kind: VarKind) -> Bind {
        match kind {
            VarKind::Var => Bind::Var,
            _ => Bind::Init,
        }
    }
}

impl Fc<'_> {
    /// `v -> v'`: the default value in place of `undefined`.
    pub(crate) fn default(&mut self, elem: &PatElem) -> Done {
        if let Some(d) = &elem.default {
            let skip = self.emit(Op::JumpIfDefinedKeep(0));
            match &elem.target {
                Pattern::Name(n, _) => {
                    let hint = self.atom(n);
                    self.expr_named(d, hint)?;
                }
                _ => self.expr(d)?,
            }
            self.patch(skip);
        }
        Ok(())
    }

    /// `v ->`: gives the value on the stack to the pattern.
    pub(crate) fn bind(&mut self, p: &Pattern, how: Bind) -> Done {
        self.guard()?;
        match p {
            Pattern::Name(name, _) => match how {
                Bind::Init => self.init(name),
                Bind::Var => self.store_declared(name, VarKind::Var),
                Bind::Assign => self.store(name),
            },
            Pattern::Target(target) => self.assign_to(target)?,
            Pattern::Object { props, rest } => {
                if props.is_empty() {
                    self.emit(Op::RequireObject);
                }
                // With a rest, the keys taken out by name are kept to
                // be left out of it; computed ones in spare slots.
                let mut taken: Vec<Taken> = Vec::new();
                let mut spare = 0;
                for prop in props {
                    self.emit(Op::Dup);
                    match &prop.key {
                        ast::Key::Name(units) => match self.key(units) {
                            Key::Atom(atom) => {
                                self.emit(Op::GetProp(atom));
                                taken.push(Taken::Key(Key::Atom(atom)));
                            }
                            key => {
                                self.key_const(key);
                                self.emit(Op::GetElem);
                                taken.push(Taken::Key(key));
                            }
                        },
                        ast::Key::Computed(k) => {
                            self.expr(k)?;
                            self.emit(Op::ToKey);
                            if rest.is_some() {
                                let t = self.temp();
                                spare += 1;
                                self.emit(Op::Dup);
                                self.emit(Op::SetLocal(t));
                                taken.push(Taken::Slot(t));
                            }
                            self.emit(Op::GetElem);
                        }
                        ast::Key::Private(_) => {
                            return Err("a private name cannot be a pattern's key".into());
                        }
                    }
                    self.default(&prop.value)?;
                    self.bind(&prop.value.target, how)?;
                }
                if let Some(rest) = rest {
                    self.emit(Op::Dup);
                    for t in &taken {
                        match t {
                            Taken::Key(key) => self.key_const(*key),
                            Taken::Slot(slot) => {
                                self.emit(Op::GetLocal(*slot));
                            }
                        }
                    }
                    self.emit(Op::RestProps(taken.len() as u32));
                    self.bind(rest, how)?;
                }
                self.release(spare);
                self.emit(Op::Pop);
            }
            Pattern::Array { elems, rest } => self.bind_array(elems, rest.as_deref(), how)?,
        }
        Ok(())
    }

    /// `[a, b = 1, ...c]`: walks the value with its iterator. The
    /// iterator is told if not all it has was taken, also where taking
    /// fails; not where the iterator itself fails (§8.6.2).
    fn bind_array(
        &mut self,
        elems: &[Option<PatElem>],
        rest: Option<&Pattern>,
        how: Bind,
    ) -> Done {
        let (iterator, next, done) = (self.temp(), self.temp(), self.temp());
        self.emit(Op::GetIterator);
        self.emit(Op::SetLocal(next));
        self.emit(Op::SetLocal(iterator));
        self.emit(Op::False);
        self.emit(Op::SetLocal(done));
        let handler = self.emit(Op::TryPush(0));
        for elem in elems {
            // The next value, or `undefined` once there are no more.
            self.emit(Op::GetLocal(done));
            let ended = self.emit(Op::JumpIfTrue(0));
            self.step(iterator, next, done);
            let finished = self.emit(Op::JumpIfTrue(0));
            self.emit(Op::False);
            self.emit(Op::SetLocal(done));
            let have = self.emit(Op::Jump(0));
            self.patch(ended);
            self.emit(Op::Undefined);
            self.patch(finished);
            self.patch(have);
            match elem {
                Some(elem) => {
                    self.default(elem)?;
                    self.bind(&elem.target, how)?;
                }
                None => {
                    self.emit(Op::Pop);
                }
            }
        }
        if let Some(rest) = rest {
            self.emit(Op::NewArray(0));
            let top = self.here();
            self.emit(Op::GetLocal(done));
            let ended = self.emit(Op::JumpIfTrue(0));
            self.step(iterator, next, done);
            let finished = self.emit(Op::JumpIfTrue(0));
            self.emit(Op::False);
            self.emit(Op::SetLocal(done));
            self.emit(Op::ArrayPush);
            self.emit(Op::Loop(top));
            self.patch(finished);
            self.emit(Op::Pop);
            self.patch(ended);
            self.bind(rest, how)?;
        }
        self.emit(Op::TryPop);
        self.emit(Op::GetLocal(done));
        let closed = self.emit(Op::JumpIfTrue(0));
        self.emit(Op::GetLocal(iterator));
        self.emit(Op::IterClose);
        self.patch(closed);
        let after = self.emit(Op::Jump(0));
        // Something failed: the exception is on the stack.
        self.patch(handler);
        self.emit(Op::GetLocal(done));
        let closed = self.emit(Op::JumpIfTrue(0));
        self.emit(Op::GetLocal(iterator));
        self.emit(Op::IterCloseQuiet);
        self.patch(closed);
        self.emit(Op::Throw);
        self.patch(after);
        self.release(3);
        Ok(())
    }

    /// `-> value done`: asks the iterator in the slots for its next
    /// value. While it is asked it counts as done, so that it is not
    /// told to close if the asking fails.
    fn step(&mut self, iterator: u32, next: u32, done: u32) {
        self.emit(Op::True);
        self.emit(Op::SetLocal(done));
        self.emit(Op::GetLocal(iterator));
        self.emit(Op::GetLocal(next));
        self.emit(Op::IterNext);
    }

    /// `v ->`: assigns the value on the stack to a property.
    fn assign_to(&mut self, target: &Expr) -> Done {
        match &target.kind {
            ExprKind::Ident(name) => self.store(name),
            ExprKind::Member { object, name, .. } => {
                self.expr(object)?;
                self.emit(Op::Swap);
                match self.key(name) {
                    Key::Atom(atom) => {
                        self.emit(Op::SetProp(atom));
                    }
                    key => {
                        self.key_const(key);
                        self.emit(Op::Swap);
                        self.emit(Op::SetElem);
                    }
                }
                self.emit(Op::Pop);
            }
            ExprKind::Index { object, index, .. } => {
                self.expr(object)?;
                self.expr(index)?;
                // `v o k -> o k v`
                self.emit(Op::Rot3);
                self.emit(Op::Rot3);
                self.emit(Op::SetElem);
                self.emit(Op::Pop);
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.emit(Op::Swap);
                let atom = self.name_atom(name);
                self.emit(Op::SetSuper(atom));
                self.emit(Op::Pop);
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.emit(Op::Rot3);
                self.emit(Op::Rot3);
                self.emit(Op::SetSuperElem);
                self.emit(Op::Pop);
            }
            _ => return Err("this cannot be assigned to".into()),
        }
        Ok(())
    }

    /// The atom of a name written after a dot, which is never an array
    /// index.
    pub(crate) fn name_atom(&mut self, units: &[u16]) -> Atom {
        self.vm.atoms.intern(units)
    }
}

enum Taken {
    Key(Key),
    Slot(u32),
}

use alloc::vec::Vec;
