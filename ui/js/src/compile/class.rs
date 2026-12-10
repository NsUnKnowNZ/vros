//! Classes (ECMA-262 §15.7).

use super::{Done, Fc};
use crate::ast::{self, Class, MemberKind};
use crate::atom::a;
use crate::code::{Callable, FnProto, Op, def};
use crate::value::{Atom, Key};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

/// A static field or block, run once the class is made.
enum Static {
    Field(Option<StaticKey>, Option<Rc<ast::Function>>),
    Block(Rc<ast::Function>),
}

enum StaticKey {
    Key(Key),
    /// A computed key, worked out where it was written and kept in a
    /// spare slot.
    Slot(u32),
}

const PRIVATE: &str = "private names of classes are not built yet (they come with stage J2)";

impl Fc<'_> {
    /// `-> the class's constructor`
    pub(crate) fn class(&mut self, c: &Rc<Class>, hint: Option<Atom>) -> Done {
        self.guard()?;
        let name = match (&c.name, hint) {
            (Some(n), _) => self.atom(n),
            (None, Some(h)) => h,
            (None, None) => a::EMPTY,
        };
        let env = self.enter_scope(c.scope);
        match &c.heritage {
            Some(h) => self.expr(h)?,
            None => {
                self.emit(Op::Empty);
            }
        }
        let proto = match &c.constructor {
            Some(f) => self.proto_named(f, name),
            None => {
                self.code.protos.push(Rc::new(FnProto {
                    func: None,
                    name,
                    length: 0,
                    strict: true,
                    callable: match c.heritage.is_some() {
                        true => Callable::Derived,
                        false => Callable::Constructor,
                    },
                    arrow: false,
                    unit: self.unit.clone(),
                    code: OnceCell::new(),
                    marked: Cell::new(0),
                }));
                self.code.protos.len() as u32 - 1
            }
        };
        self.emit(Op::Closure(proto));
        // `prototype constructor` from here on, either one on top.
        self.emit(Op::Class);
        let mut ctor_top = true;
        let mut fields: Option<u32> = None;
        let mut statics = Vec::new();
        let mut spare = 0;
        for m in &c.members {
            match &m.kind {
                MemberKind::Method(f) | MemberKind::Getter(f) | MemberKind::Setter(f) => {
                    self.class_side(&mut ctor_top, m.is_static);
                    let (flags, prefix) = match &m.kind {
                        MemberKind::Getter(_) => (def::GETTER, "get "),
                        MemberKind::Setter(_) => (def::SETTER, "set "),
                        _ => (0, ""),
                    };
                    self.method(&m.key, f, flags, prefix)?;
                }
                MemberKind::Field(f) | MemberKind::Accessor(f) => {
                    if matches!(m.kind, MemberKind::Accessor(_)) {
                        self.unsupported("'accessor' fields are not built yet");
                        self.emit(Op::Pop);
                        continue;
                    }
                    if m.is_static {
                        let key = match &m.key {
                            ast::Key::Name(units) => Some(StaticKey::Key(self.key(units))),
                            ast::Key::Computed(k) => {
                                self.expr(k)?;
                                self.emit(Op::ToKey);
                                let slot = self.temp();
                                spare += 1;
                                self.emit(Op::SetLocal(slot));
                                Some(StaticKey::Slot(slot))
                            }
                            ast::Key::Private(_) => None,
                        };
                        statics.push(Static::Field(key, f.clone()));
                        continue;
                    }
                    if matches!(m.key, ast::Key::Private(_)) {
                        self.unsupported(PRIVATE);
                        self.emit(Op::Pop);
                        continue;
                    }
                    let list = match fields {
                        Some(slot) => slot,
                        None => {
                            let slot = self.temp();
                            spare += 1;
                            self.emit(Op::NewArray(0));
                            self.emit(Op::SetLocal(slot));
                            fields = Some(slot);
                            slot
                        }
                    };
                    // The value's function, whose `super` starts from
                    // the prototype; then the key; then both into the
                    // list.
                    match f {
                        Some(f) => {
                            self.class_side(&mut ctor_top, false);
                            self.closure(f, None);
                            self.emit(Op::SetHome);
                        }
                        None => {
                            self.emit(Op::Undefined);
                        }
                    }
                    self.emit(Op::GetLocal(list));
                    match &m.key {
                        ast::Key::Name(units) => {
                            let key = self.key(units);
                            self.key_const(key);
                        }
                        ast::Key::Computed(k) => {
                            self.expr(k)?;
                            self.emit(Op::ToKey);
                        }
                        ast::Key::Private(_) => {}
                    }
                    self.emit(Op::ArrayPush);
                    self.emit(Op::Swap);
                    self.emit(Op::ArrayPush);
                    self.emit(Op::Pop);
                }
                MemberKind::StaticBlock(f) => statics.push(Static::Block(f.clone())),
            }
        }
        self.class_side(&mut ctor_top, true);
        if let Some(list) = fields {
            self.emit(Op::GetLocal(list));
            self.emit(Op::SetFields);
        }
        // The class's name as its own members see it.
        if let Some(n) = &c.name {
            self.emit(Op::Dup);
            self.init(n);
        }
        for s in statics {
            match s {
                Static::Field(key, f) => {
                    match f {
                        Some(f) => self.call_on_class(&f),
                        None => {
                            self.emit(Op::Undefined);
                        }
                    }
                    match key {
                        Some(StaticKey::Key(Key::Atom(atom))) => {
                            self.emit(Op::DefineField(atom));
                        }
                        Some(StaticKey::Key(key)) => {
                            self.key_const(key);
                            self.emit(Op::Swap);
                            self.emit(Op::DefineElem);
                        }
                        Some(StaticKey::Slot(slot)) => {
                            self.emit(Op::GetLocal(slot));
                            self.emit(Op::Swap);
                            self.emit(Op::DefineElem);
                        }
                        None => {
                            self.emit(Op::Pop);
                            self.unsupported(PRIVATE);
                            self.emit(Op::Pop);
                        }
                    }
                }
                Static::Block(f) => {
                    self.call_on_class(&f);
                    self.emit(Op::Pop);
                }
            }
        }
        self.emit(Op::Swap);
        self.emit(Op::Pop);
        self.release(spare);
        self.exit_scope(c.scope, env);
        Ok(())
    }

    /// Brings the constructor (for static members) or the prototype
    /// to the top of the stack.
    fn class_side(&mut self, ctor_top: &mut bool, want_ctor: bool) {
        if *ctor_top != want_ctor {
            self.emit(Op::Swap);
            *ctor_top = want_ctor;
        }
    }

    /// `ctor -> ctor v`: calls a function written in the class with
    /// the class as `this`.
    fn call_on_class(&mut self, f: &Rc<ast::Function>) {
        self.emit(Op::Dup);
        self.closure(f, None);
        self.emit(Op::SetHome);
        self.emit(Op::Swap);
        self.emit(Op::Call(0));
    }
}
