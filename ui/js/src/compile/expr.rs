//! Expressions (ECMA-262 §13). Each leaves one value on the stack.

use super::pattern::Bind;
use super::{Chain, Done, Fc, Var};
use crate::ast::{self, Binary, Element, Expr, ExprKind, Logical, Pattern, Prop, Unary};
use crate::code::{Op, def};
use crate::scope;
use crate::value::{Atom, Key, Value};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

fn binary_op(op: Binary) -> Op {
    match op {
        Binary::Add => Op::Add,
        Binary::Sub => Op::Sub,
        Binary::Mul => Op::Mul,
        Binary::Div => Op::Div,
        Binary::Rem => Op::Mod,
        Binary::Exp => Op::Exp,
        Binary::Shl => Op::Shl,
        Binary::Shr => Op::Shr,
        Binary::UShr => Op::UShr,
        Binary::BitAnd => Op::BitAnd,
        Binary::BitOr => Op::BitOr,
        Binary::BitXor => Op::BitXor,
        Binary::Eq => Op::Eq,
        Binary::Ne => Op::Ne,
        Binary::StrictEq => Op::StrictEq,
        Binary::StrictNe => Op::StrictNe,
        Binary::Lt => Op::Lt,
        Binary::Gt => Op::Gt,
        Binary::Le => Op::Le,
        Binary::Ge => Op::Ge,
        Binary::In => Op::In,
        Binary::Instanceof => Op::InstanceOf,
    }
}

fn logical_jump(op: Logical) -> Op {
    match op {
        Logical::And => Op::JumpIfFalseKeep(0),
        Logical::Or => Op::JumpIfTrueKeep(0),
        Logical::Nullish => Op::JumpIfNotNullishKeep(0),
    }
}

/// What is not built in this stage, said where the code would run.
const PRIVATE: &str = "private names of classes are not built yet (they come with stage J2)";

impl Fc<'_> {
    /// `-> v`
    pub(crate) fn expr(&mut self, e: &Expr) -> Done {
        self.guard()?;
        match &e.kind {
            ExprKind::This => self.this(),
            ExprKind::Ident(name) => self.load(name),
            ExprKind::Null => {
                self.emit(Op::Null);
            }
            ExprKind::Bool(b) => {
                self.emit(if *b { Op::True } else { Op::False });
            }
            ExprKind::Number(n) => self.number(*n),
            ExprKind::BigInt(digits) => {
                let units: Vec<u16> = digits.encode_utf16().collect();
                let big = crate::bigint::parse(&units).unwrap_or_default();
                let id = self.vm.heap.alloc_bigint(big);
                let v = self.vm.keep(Value::Big(id));
                self.code.consts.push(v);
                self.emit(Op::Const(self.code.consts.len() as u32 - 1));
            }
            ExprKind::Str(units) => self.string(units),
            ExprKind::Regex { .. } => self.unsupported(
                "regular expressions are not built yet (they come with stage J2)",
            ),
            ExprKind::Template { quasis, exprs } => {
                let mut have = false;
                for (i, q) in quasis.iter().enumerate() {
                    if !q.is_empty() {
                        self.string(q);
                        if have {
                            self.emit(Op::Add);
                        }
                        have = true;
                    }
                    if let Some(x) = exprs.get(i) {
                        self.expr(x)?;
                        self.emit(Op::ToString);
                        if have {
                            self.emit(Op::Add);
                        }
                        have = true;
                    }
                }
                if !have {
                    self.text("");
                }
            }
            ExprKind::Tagged {
                tag,
                cooked,
                raw,
                exprs,
            } => {
                self.callee(tag, false)?;
                self.code.templates.push(crate::code::Template {
                    raw: raw.clone(),
                    cooked: cooked.clone(),
                });
                self.emit(Op::Template(self.code.templates.len() as u32 - 1));
                for x in exprs {
                    self.expr(x)?;
                }
                self.mark(e.at);
                self.emit(Op::Call(exprs.len() as u32 + 1));
            }
            ExprKind::Array(elems) => self.array_of(elems)?,
            ExprKind::Object(props) => self.object(props)?,
            ExprKind::Function(f) => self.closure(f, None),
            ExprKind::Class(c) => self.class(c, None)?,
            ExprKind::Unary(op, operand) => self.unary(*op, operand)?,
            ExprKind::Update {
                inc,
                prefix,
                target,
            } => self.update(*inc, *prefix, target, true)?,
            ExprKind::Binary(..) => {
                // `a + b + c + ...` leans left as deep as it is long:
                // walked in a loop.
                let mut spine = Vec::new();
                let mut left = e;
                while let ExprKind::Binary(op, l, r) = &left.kind {
                    spine.push((*op, &**r));
                    left = l;
                }
                self.expr(left)?;
                for (op, r) in spine.into_iter().rev() {
                    self.expr(r)?;
                    self.emit(binary_op(op));
                }
            }
            ExprKind::Logical(..) => {
                let mut spine = Vec::new();
                let mut left = e;
                while let ExprKind::Logical(op, l, r) = &left.kind {
                    spine.push((*op, &**r));
                    left = l;
                }
                self.expr(left)?;
                for (op, r) in spine.into_iter().rev() {
                    let skip = self.emit(logical_jump(op));
                    self.expr(r)?;
                    self.patch(skip);
                }
            }
            ExprKind::Assign(target, value) => match &**target {
                Pattern::Name(name, _) => {
                    let hint = self.atom(name);
                    self.expr_named(value, hint)?;
                    self.emit(Op::Dup);
                    self.store(name);
                }
                Pattern::Target(t) => self.assign_member(t, value)?,
                pattern => {
                    self.expr(value)?;
                    self.emit(Op::Dup);
                    self.bind(pattern, Bind::Assign)?;
                }
            },
            ExprKind::AssignOp(op, target, value) => {
                self.assign_op(binary_op(*op), target, value, true)?;
            }
            ExprKind::AssignLogical(op, target, value) => {
                self.assign_logical(*op, target, value)?;
            }
            ExprKind::Cond(test, then, other) => {
                self.expr(test)?;
                let no = self.emit(Op::JumpIfFalse(0));
                self.expr(then)?;
                let end = self.emit(Op::Jump(0));
                self.patch(no);
                self.expr(other)?;
                self.patch(end);
            }
            ExprKind::Seq(list) => {
                for (i, x) in list.iter().enumerate() {
                    match i + 1 == list.len() {
                        true => self.expr(x)?,
                        false => self.discard(x)?,
                    }
                }
                if list.is_empty() {
                    self.emit(Op::Undefined);
                }
            }
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                self.expr(object)?;
                if *optional {
                    self.chain_jump(false);
                }
                let atom = self.name_atom(name);
                self.emit(Op::GetProp(atom));
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                self.expr(object)?;
                if *optional {
                    self.chain_jump(false);
                }
                self.index(index)?;
            }
            ExprKind::Private { .. } | ExprKind::PrivateIn(..) => self.unsupported(PRIVATE),
            ExprKind::SuperMember(name) => {
                self.this();
                let atom = self.name_atom(name);
                self.emit(Op::GetSuper(atom));
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.emit(Op::GetSuperElem);
            }
            ExprKind::Call {
                callee,
                args,
                optional,
            } => {
                self.callee(callee, *optional)?;
                let count = self.args(args)?;
                self.mark(e.at);
                self.emit(match count {
                    Some(n) => Op::Call(n),
                    None => Op::CallSpread,
                });
            }
            ExprKind::SuperCall(args) => {
                if self.arrow {
                    self.unsupported(
                        "super() inside an arrow function is not built yet (it comes with stage J2)",
                    );
                    return Ok(());
                }
                let count = self.args(args)?;
                self.mark(e.at);
                self.emit(match count {
                    Some(n) => Op::SuperCall(n),
                    None => Op::SuperCallSpread,
                });
                // Where a function inside this one looks for `this`.
                let unit = self.unit.clone();
                if unit.scopes.get(self.top).find(scope::THIS).is_some() {
                    self.emit(Op::Dup);
                    let var = self.resolve(scope::THIS);
                    self.init_var(var);
                }
            }
            ExprKind::New(callee, args) => {
                self.expr(callee)?;
                self.emit(Op::Empty);
                let count = self.args(args)?;
                self.mark(e.at);
                self.emit(match count {
                    Some(n) => Op::New(n),
                    None => Op::NewSpread,
                });
            }
            ExprKind::Chain(inner) => self.chain(Op::Undefined, |fc| fc.expr(inner))?,
            ExprKind::Yield { .. } => {
                return Err(String::from(
                    "generator functions are not built yet (they come with stage J2)",
                ));
            }
            ExprKind::Await(_) => {
                return Err(String::from(
                    "async functions are not built yet (they come with stage J2)",
                ));
            }
            ExprKind::NewTarget => {
                if !self.arrow {
                    self.emit(Op::NewTarget);
                } else {
                    match self.resolve(scope::NEW_TARGET) {
                        Var::Global(_) | Var::Dynamic(_) => {
                            self.emit(Op::Undefined);
                        }
                        var => self.load_var(var, scope::NEW_TARGET, false),
                    }
                }
            }
            ExprKind::ImportMeta | ExprKind::ImportCall(..) => {
                self.unsupported("modules are not built yet");
            }
        }
        Ok(())
    }

    /// `-> v`, where a function or class without a name takes the name
    /// of what it is given to.
    pub(crate) fn expr_named(&mut self, e: &Expr, hint: Atom) -> Done {
        match &e.kind {
            ExprKind::Function(f) if f.name.is_none() => {
                self.closure(f, Some(hint));
                Ok(())
            }
            ExprKind::Class(c) if c.name.is_none() => self.class(c, Some(hint)),
            _ => self.expr(e),
        }
    }

    /// Runs an expression whose value nobody wants.
    pub(crate) fn discard(&mut self, e: &Expr) -> Done {
        match &e.kind {
            ExprKind::Update { inc, target, .. } => self.update(*inc, true, target, false),
            ExprKind::Assign(target, value) if matches!(&**target, Pattern::Name(..)) => {
                let Pattern::Name(name, _) = &**target else {
                    return Ok(());
                };
                let hint = self.atom(name);
                self.expr_named(value, hint)?;
                self.store(name);
                Ok(())
            }
            ExprKind::AssignOp(op, target, value) => {
                self.assign_op(binary_op(*op), target, value, false)
            }
            _ => {
                self.expr(e)?;
                self.emit(Op::Pop);
                Ok(())
            }
        }
    }

    /// `o -> o[index]`
    fn index(&mut self, index: &Expr) -> Done {
        if let ExprKind::Str(units) = &index.kind
            && let Key::Atom(atom) = self.key(units)
        {
            self.emit(Op::GetProp(atom));
            return Ok(());
        }
        self.expr(index)?;
        self.emit(Op::GetElem);
        Ok(())
    }

    // ----- Optional chains -----

    /// Ends the chain around here if the value on top is `undefined`
    /// or `null`; `one` says that a value below it must go too.
    fn chain_jump(&mut self, one: bool) {
        let j = self.emit(Op::JumpIfNullish(0));
        match self.chains.last_mut() {
            Some(c) if one => c.one.push(j),
            Some(c) => c.clean.push(j),
            None => {
                self.code.ops.pop();
            }
        }
    }

    /// Compiles a chain; where it ends early its value is `short`.
    fn chain(&mut self, short: Op, body: impl FnOnce(&mut Self) -> Done) -> Done {
        self.chains.push(Chain::default());
        let r = body(self);
        let chain = self.chains.pop().unwrap_or_default();
        r?;
        if chain.clean.is_empty() && chain.one.is_empty() {
            return Ok(());
        }
        let done = self.emit(Op::Jump(0));
        if !chain.one.is_empty() {
            self.patch_all(chain.one);
            self.emit(Op::Pop);
        }
        self.patch_all(chain.clean);
        self.emit(short);
        self.patch(done);
        Ok(())
    }

    // ----- Calls -----

    /// `-> f this`: what is called and what `this` is in it.
    fn callee(&mut self, callee: &Expr, optional: bool) -> Done {
        match &callee.kind {
            ExprKind::Member {
                object,
                name,
                optional: link,
            } => {
                self.expr(object)?;
                if *link {
                    self.chain_jump(false);
                }
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetProp(atom));
            }
            ExprKind::Index {
                object,
                index,
                optional: link,
            } => {
                self.expr(object)?;
                if *link {
                    self.chain_jump(false);
                }
                self.emit(Op::Dup);
                self.index(index)?;
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetSuper(atom));
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.emit(Op::Dup);
                self.expr(index)?;
                self.emit(Op::GetSuperElem);
            }
            ExprKind::Private { .. } => {
                self.unsupported(PRIVATE);
                self.emit(Op::Undefined);
                return Ok(());
            }
            ExprKind::Ident(name) => {
                match self.resolve(name) {
                    // Inside a `with`: a function found on the object
                    // is called on it.
                    Var::Dynamic(atom) => {
                        self.emit(Op::GetNameForCall(atom));
                        if optional {
                            self.emit(Op::Swap);
                            self.chain_jump(true);
                            self.emit(Op::Swap);
                        }
                    }
                    var => {
                        self.load_var(var, name, false);
                        if optional {
                            self.chain_jump(false);
                        }
                        self.emit(Op::Undefined);
                    }
                }
                return Ok(());
            }
            _ => {
                self.expr(callee)?;
                if optional {
                    self.chain_jump(false);
                }
                self.emit(Op::Undefined);
                return Ok(());
            }
        }
        // `this f` now.
        if optional {
            self.chain_jump(true);
        }
        self.emit(Op::Swap);
        Ok(())
    }

    /// The arguments of a call: each on the stack and their number, or
    /// (with a `...spread` among them) one array and `None`.
    fn args(&mut self, args: &[Element]) -> Done<Option<u32>> {
        if args.iter().any(|a| matches!(a, Element::Spread(_))) {
            self.array_of(args)?;
            return Ok(None);
        }
        for arg in args {
            match arg {
                Element::Expr(e) => self.expr(e)?,
                _ => {
                    self.emit(Op::Undefined);
                }
            }
        }
        Ok(Some(args.len() as u32))
    }

    /// `-> array`
    fn array_of(&mut self, elems: &[Element]) -> Done {
        self.emit(Op::NewArray(elems.len() as u32));
        for elem in elems {
            match elem {
                Element::Hole => {
                    self.emit(Op::ArrayHole);
                }
                Element::Expr(e) => {
                    self.expr(e)?;
                    self.emit(Op::ArrayPush);
                }
                Element::Spread(e) => {
                    self.expr(e)?;
                    self.emit(Op::ArraySpread);
                }
            }
        }
        Ok(())
    }

    // ----- Object literals -----

    fn object(&mut self, props: &[Prop]) -> Done {
        self.emit(Op::NewObject);
        for prop in props {
            match prop {
                Prop::Value { key, value, .. } => match key {
                    ast::Key::Name(units) => match self.key(units) {
                        Key::Atom(atom) => {
                            let proto = atom == crate::atom::a::PROTO
                                && !matches!(prop, Prop::Value { shorthand: true, .. });
                            if proto {
                                self.expr(value)?;
                                self.emit(Op::SetProto);
                            } else {
                                self.expr_named(value, atom)?;
                                self.emit(Op::DefineField(atom));
                            }
                        }
                        key => {
                            self.key_const(key);
                            self.expr(value)?;
                            self.emit(Op::DefineElem);
                        }
                    },
                    ast::Key::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::ToKey);
                        self.expr(value)?;
                        if value.is_anonymous_function() {
                            self.emit(Op::SetFnName);
                        }
                        self.emit(Op::DefineElem);
                    }
                    ast::Key::Private(_) => return Err(String::from(PRIVATE)),
                },
                Prop::Method(key, f) | Prop::Getter(key, f) | Prop::Setter(key, f) => {
                    let (flags, prefix) = match prop {
                        Prop::Getter(..) => (def::ENUMERABLE | def::GETTER, "get "),
                        Prop::Setter(..) => (def::ENUMERABLE | def::SETTER, "set "),
                        _ => (def::ENUMERABLE, ""),
                    };
                    self.method(key, f, flags, prefix)?;
                }
                Prop::Spread(e) => {
                    self.expr(e)?;
                    self.emit(Op::CopyProps);
                }
                Prop::CoverInit(..) => {
                    return Err(String::from("a default value is only allowed in a pattern"));
                }
            }
        }
        Ok(())
    }

    /// `o -> o`: defines a method, getter or setter on the object on
    /// the stack.
    pub(crate) fn method(
        &mut self,
        key: &ast::Key,
        f: &alloc::rc::Rc<ast::Function>,
        flags: u8,
        prefix: &str,
    ) -> Done {
        match key {
            ast::Key::Name(units) => match self.key(units) {
                Key::Atom(atom) => {
                    let hint = match prefix.is_empty() {
                        true => atom,
                        false => {
                            let name = String::from_utf16_lossy(units);
                            self.atom(&format!("{prefix}{name}"))
                        }
                    };
                    self.closure(f, Some(hint));
                    self.emit(Op::DefineMethod { name: atom, flags });
                }
                key => {
                    self.key_const(key);
                    self.closure(f, None);
                    self.emit(Op::DefineMethodElem(flags));
                }
            },
            ast::Key::Computed(k) => {
                self.expr(k)?;
                self.closure(f, None);
                self.emit(Op::DefineMethodElem(flags));
            }
            ast::Key::Private(_) => {
                self.unsupported(PRIVATE);
                self.emit(Op::Pop);
            }
        }
        Ok(())
    }

    // ----- Operators -----

    fn unary(&mut self, op: Unary, operand: &Expr) -> Done {
        match op {
            Unary::Typeof => {
                match &operand.kind {
                    // A name that does not exist has the type
                    // "undefined".
                    ExprKind::Ident(name) => {
                        let var = self.resolve(name);
                        self.load_var(var, name, true);
                    }
                    _ => self.expr(operand)?,
                }
                self.emit(Op::Typeof);
            }
            Unary::Void => {
                self.discard(operand)?;
                self.emit(Op::Undefined);
            }
            Unary::Delete => match &operand.kind {
                ExprKind::Chain(inner) => {
                    self.chain(Op::True, |fc| fc.delete(inner))?;
                }
                _ => self.delete(operand)?,
            },
            Unary::Neg | Unary::Plus | Unary::Not | Unary::BitNot => {
                self.expr(operand)?;
                self.emit(match op {
                    Unary::Neg => Op::Neg,
                    Unary::Plus => Op::Plus,
                    Unary::Not => Op::Not,
                    _ => Op::BitNot,
                });
            }
        }
        Ok(())
    }

    fn delete(&mut self, operand: &Expr) -> Done {
        match &operand.kind {
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                self.expr(object)?;
                if *optional {
                    self.chain_jump(false);
                }
                let atom = self.name_atom(name);
                self.emit(Op::DeleteProp(atom));
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                self.expr(object)?;
                if *optional {
                    self.chain_jump(false);
                }
                self.expr(index)?;
                self.emit(Op::DeleteElem);
            }
            ExprKind::Ident(name) => match self.resolve(name) {
                Var::Local { .. } | Var::Env { .. } => {
                    self.emit(Op::False);
                }
                Var::Global(atom) | Var::Dynamic(atom) => {
                    self.emit(Op::DeleteName(atom));
                }
            },
            ExprKind::SuperMember(_) | ExprKind::SuperIndex(_) => {
                let atom = self.atom("ReferenceError");
                self.emit(Op::GetGlobal(atom));
                self.emit(Op::Empty);
                self.text("a property of 'super' cannot be deleted");
                self.emit(Op::New(1));
                self.emit(Op::Throw);
                self.emit(Op::True);
            }
            _ => {
                self.discard(operand)?;
                self.emit(Op::True);
            }
        }
        Ok(())
    }

    /// `++` and `--`. With `wanted` the expression's value is left on
    /// the stack, else nothing is.
    fn update(&mut self, inc: bool, prefix: bool, target: &Expr, wanted: bool) -> Done {
        let step = if inc { Op::Inc } else { Op::Dec };
        // The value before, as a number, is the result of `x++`.
        let old = wanted && !prefix;
        match &target.kind {
            ExprKind::Ident(name) => {
                let var = self.resolve(name);
                self.load_var(var, name, false);
                if old {
                    self.emit(Op::ToNumeric);
                    self.emit(Op::Dup);
                }
                self.emit(step);
                if wanted && prefix {
                    self.emit(Op::Dup);
                }
                self.store_var(var, name);
            }
            ExprKind::Member { object, name, .. } => {
                self.expr(object)?;
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetProp(atom));
                if old {
                    self.emit(Op::ToNumeric);
                    self.emit(Op::Dup);
                    self.emit(Op::Rot3);
                }
                self.emit(step);
                self.emit(Op::SetProp(atom));
                if old || !wanted {
                    self.emit(Op::Pop);
                }
            }
            ExprKind::Index { object, index, .. } => {
                self.expr(object)?;
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetElem);
                if old {
                    self.emit(Op::ToNumeric);
                    self.emit(Op::Dup);
                    self.emit(Op::Rot4);
                }
                self.emit(step);
                self.emit(Op::SetElem);
                if old || !wanted {
                    self.emit(Op::Pop);
                }
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetSuper(atom));
                if old {
                    self.emit(Op::ToNumeric);
                    self.emit(Op::Dup);
                    self.emit(Op::Rot3);
                }
                self.emit(step);
                self.emit(Op::SetSuper(atom));
                if old || !wanted {
                    self.emit(Op::Pop);
                }
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetSuperElem);
                if old {
                    self.emit(Op::ToNumeric);
                    self.emit(Op::Dup);
                    self.emit(Op::Rot4);
                }
                self.emit(step);
                self.emit(Op::SetSuperElem);
                if old || !wanted {
                    self.emit(Op::Pop);
                }
            }
            ExprKind::Private { .. } => {
                self.unsupported(PRIVATE);
                if !wanted {
                    self.emit(Op::Pop);
                }
            }
            _ => return Err(String::from("this cannot be assigned to")),
        }
        Ok(())
    }

    /// `target = value` where the target is a property; `-> value`.
    fn assign_member(&mut self, target: &Expr, value: &Expr) -> Done {
        match &target.kind {
            ExprKind::Ident(name) => {
                let hint = self.atom(name);
                self.expr_named(value, hint)?;
                self.emit(Op::Dup);
                self.store(name);
            }
            ExprKind::Member { object, name, .. } => {
                self.expr(object)?;
                self.expr(value)?;
                let atom = self.name_atom(name);
                self.emit(Op::SetProp(atom));
            }
            ExprKind::Index { object, index, .. } => {
                self.expr(object)?;
                if let ExprKind::Str(units) = &index.kind
                    && let Key::Atom(atom) = self.key(units)
                {
                    self.expr(value)?;
                    self.emit(Op::SetProp(atom));
                    return Ok(());
                }
                self.expr(index)?;
                self.expr(value)?;
                self.emit(Op::SetElem);
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.expr(value)?;
                let atom = self.name_atom(name);
                self.emit(Op::SetSuper(atom));
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.expr(value)?;
                self.emit(Op::SetSuperElem);
            }
            ExprKind::Private { .. } => self.unsupported(PRIVATE),
            _ => return Err(String::from("this cannot be assigned to")),
        }
        Ok(())
    }

    /// `target op= value`; the result is left on the stack if
    /// `wanted`.
    fn assign_op(&mut self, op: Op, target: &Expr, value: &Expr, wanted: bool) -> Done {
        match &target.kind {
            ExprKind::Ident(name) => {
                let var = self.resolve(name);
                self.load_var(var, name, false);
                self.expr(value)?;
                self.emit(op);
                if wanted {
                    self.emit(Op::Dup);
                }
                self.store_var(var, name);
                return Ok(());
            }
            ExprKind::Member { object, name, .. } => {
                self.expr(object)?;
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetProp(atom));
                self.expr(value)?;
                self.emit(op);
                self.emit(Op::SetProp(atom));
            }
            ExprKind::Index { object, index, .. } => {
                self.expr(object)?;
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetElem);
                self.expr(value)?;
                self.emit(op);
                self.emit(Op::SetElem);
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetSuper(atom));
                self.expr(value)?;
                self.emit(op);
                self.emit(Op::SetSuper(atom));
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetSuperElem);
                self.expr(value)?;
                self.emit(op);
                self.emit(Op::SetSuperElem);
            }
            ExprKind::Private { .. } => self.unsupported(PRIVATE),
            _ => return Err(String::from("this cannot be assigned to")),
        }
        if !wanted {
            self.emit(Op::Pop);
        }
        Ok(())
    }

    /// `target &&= value` and the like: the value is only worked out,
    /// and assigned, where the operator does not already have its
    /// answer.
    fn assign_logical(&mut self, op: Logical, target: &Expr, value: &Expr) -> Done {
        let jump = logical_jump(op);
        match &target.kind {
            ExprKind::Ident(name) => {
                let var = self.resolve(name);
                self.load_var(var, name, false);
                let skip = self.emit(jump);
                let hint = self.atom(name);
                self.expr_named(value, hint)?;
                self.emit(Op::Dup);
                self.store_var(var, name);
                self.patch(skip);
            }
            ExprKind::Member { object, name, .. } => {
                self.expr(object)?;
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetProp(atom));
                let skip = self.emit(jump);
                self.expr(value)?;
                self.emit(Op::SetProp(atom));
                let end = self.emit(Op::Jump(0));
                self.patch(skip);
                self.emit(Op::Swap);
                self.emit(Op::Pop);
                self.patch(end);
            }
            ExprKind::Index { object, index, .. } => {
                self.expr(object)?;
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetElem);
                let skip = self.emit(jump);
                self.expr(value)?;
                self.emit(Op::SetElem);
                let end = self.emit(Op::Jump(0));
                self.patch(skip);
                self.emit(Op::Rot3);
                self.emit(Op::Pop);
                self.emit(Op::Pop);
                self.patch(end);
            }
            ExprKind::SuperMember(name) => {
                self.this();
                self.emit(Op::Dup);
                let atom = self.name_atom(name);
                self.emit(Op::GetSuper(atom));
                let skip = self.emit(jump);
                self.expr(value)?;
                self.emit(Op::SetSuper(atom));
                let end = self.emit(Op::Jump(0));
                self.patch(skip);
                self.emit(Op::Swap);
                self.emit(Op::Pop);
                self.patch(end);
            }
            ExprKind::SuperIndex(index) => {
                self.this();
                self.expr(index)?;
                self.emit(Op::ToKey);
                self.emit(Op::Dup2);
                self.emit(Op::GetSuperElem);
                let skip = self.emit(jump);
                self.expr(value)?;
                self.emit(Op::SetSuperElem);
                let end = self.emit(Op::Jump(0));
                self.patch(skip);
                self.emit(Op::Rot3);
                self.emit(Op::Pop);
                self.emit(Op::Pop);
                self.patch(end);
            }
            ExprKind::Private { .. } => self.unsupported(PRIVATE),
            _ => return Err(String::from("this cannot be assigned to")),
        }
        Ok(())
    }
}
