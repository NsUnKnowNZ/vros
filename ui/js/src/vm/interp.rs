//! The interpreter: runs the instructions of [`crate::code`].

use super::{Entered, Handler, Lexical, Res, Vm};
use crate::atom::a;
use crate::code::{Callable, Op, def};
use crate::function::Closure;
use crate::heap::Env;
use crate::object::{
    CONFIGURABLE, ENUMERABLE, ForIn, HIDDEN, Kind, Object, PLAIN, Prop, Slot, WRITABLE,
};
use crate::value::{Atom, EnvId, Key, ObjId, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// Where a name looked up at run time was found.
enum Found {
    Env(EnvId, u32),
    /// A variable `eval` declared.
    Extra(EnvId, usize),
    /// A property of the object of a `with`.
    With(ObjId),
    Global,
}

impl Vm {
    fn env_at(&self, mut env: Option<EnvId>, depth: u16) -> EnvId {
        for _ in 0..depth {
            env = env.and_then(|e| self.heap.env(e).parent);
        }
        env.unwrap_or(EnvId(0))
    }

    fn find_name(&mut self, mut env: Option<EnvId>, name: Atom) -> Res<Found> {
        while let Some(e) = env {
            let scope = self.heap.env(e);
            if let Some(o) = scope.with {
                if self.has_property(o, Key::Atom(name)) {
                    // Names the object asks to be left out of `with`.
                    let un = self.get_from(
                        o,
                        Key::Sym(self.realm.sym_unscopables),
                        Value::Object(o),
                    )?;
                    let hidden = match un {
                        Value::Object(u) => {
                            let v = self.get_from(u, Key::Atom(name), un)?;
                            self.to_boolean(v)
                        }
                        _ => false,
                    };
                    if !hidden {
                        return Ok(Found::With(o));
                    }
                }
            } else {
                if let Some(names) = &scope.names
                    && let Some(i) = names.iter().position(|n| *n == name)
                {
                    return Ok(Found::Env(e, i as u32));
                }
                if let Some(i) = scope.extra.iter().position(|(n, _)| *n == name) {
                    return Ok(Found::Extra(e, i));
                }
            }
            env = self.heap.env(e).parent;
        }
        Ok(Found::Global)
    }

    fn not_defined<T>(&mut self, name: Atom) -> Res<T> {
        let name = self.atom_text(name);
        self.reference_error(&alloc::format!("{name} is not defined"))
    }

    fn dead<T>(&mut self, name: Atom) -> Res<T> {
        let name = self.atom_text(name);
        self.reference_error(&alloc::format!(
            "cannot use '{name}' before its declaration has run"
        ))
    }

    /// A global variable; `None` if there is none of the name.
    fn global(&mut self, name: Atom) -> Res<Option<Value>> {
        if let Some(l) = self.lexicals.get(&name) {
            let v = l.value;
            if v.is_empty() {
                return self.dead(name);
            }
            return Ok(Some(v));
        }
        let g = self.realm.global;
        let key = Key::Atom(name);
        // Most globals are the global object's own plain properties.
        if let Some(p) = self.heap.obj(g).props.get(key)
            && let Slot::Data(v) = p.slot
        {
            return Ok(Some(v));
        }
        if !self.has_property(g, key) {
            return Ok(None);
        }
        self.get_from(g, key, Value::Object(g)).map(Some)
    }

    fn set_global(&mut self, name: Atom, v: Value, strict: bool) -> Res<()> {
        if let Some(l) = self.lexicals.get_mut(&name) {
            if l.value.is_empty() {
                return self.dead(name);
            }
            if l.constant {
                let name = self.atom_text(name);
                return self.type_error(&alloc::format!("assignment to the constant '{name}'"));
            }
            l.value = v;
            return Ok(());
        }
        let g = self.realm.global;
        let key = Key::Atom(name);
        if strict && !self.has_property(g, key) {
            return self.not_defined(name);
        }
        self.set(Value::Object(g), key, v, strict)
    }

    fn make_arguments(&mut self, fi: usize) -> ObjId {
        let f = &self.frames[fi];
        let base = f.base as usize;
        let params = f.proto.code.get().map_or(0, |c| c.params as usize);
        let given = (f.argc as usize).min(params);
        let mut values: Vec<Value> = self.stack[base + 2..base + 2 + given].to_vec();
        values.extend_from_slice(&f.extra);
        let strict = f.proto.strict;
        let callee = self.stack[base];
        let proto = self.realm.object_proto;
        let o = self.alloc(Object::new(Some(proto), Kind::Arguments(None)));
        let count = values.len();
        let values_fn = self.get_from(
            self.realm.array_proto,
            Key::Sym(self.realm.sym_iterator),
            Value::Undefined,
        );
        let props = &mut self.heap.obj_mut(o).props;
        for (i, v) in values.into_iter().enumerate() {
            props.insert(Key::Index(i as u32), Prop::data(v, PLAIN));
        }
        props.insert(Key::Atom(a::LENGTH), Prop::data(Value::from(count), HIDDEN));
        if let Ok(values_fn) = values_fn {
            props.insert(
                Key::Sym(self.realm.sym_iterator),
                Prop::data(values_fn, HIDDEN),
            );
        }
        if !strict {
            props.insert(Key::Atom(a::CALLEE), Prop::data(callee, HIDDEN));
        }
        o
    }

    /// Names a function after the key it is stored under, if it has no
    /// name of its own (§10.2.9).
    pub(crate) fn name_function(&mut self, f: Value, key: Key, prefix: &str) {
        let Value::Object(fo) = f else {
            return;
        };
        let anonymous = match &self.heap.obj(fo).kind {
            Kind::Closure(c) => c.proto.name == a::EMPTY,
            _ => false,
        };
        if !anonymous {
            return;
        }
        self.ensure_fn_props(fo);
        if let Some(p) = self.heap.obj(fo).props.get(Key::Atom(a::NAME))
            && let Slot::Data(Value::Str(s)) = p.slot
            && self.heap.str_len(s) != 0
        {
            return;
        }
        let mut text = alloc::string::String::from(prefix);
        match key {
            Key::Sym(s) => {
                if let Some(d) = self.heap.symbol(s).description.clone() {
                    text.push('[');
                    text.push_str(&alloc::string::String::from_utf16_lossy(&d));
                    text.push(']');
                }
            }
            _ => text.push_str(&self.key_text(key)),
        }
        let name = self.str(&text);
        if let Some(p) = self.heap.obj_mut(fo).props.get_mut(Key::Atom(a::NAME)) {
            p.slot = Slot::Data(name);
        }
    }

    fn define_method(&mut self, o: ObjId, key: Key, f: Value, flags: u8) -> Res<()> {
        let enumerable = Some(flags & def::ENUMERABLE != 0);
        let func = f.as_object();
        if let Some(func) = func
            && let Kind::Closure(c) = &mut self.heap.obj_mut(func).kind
        {
            c.home = Some(o);
        }
        let d = if flags & def::GETTER != 0 {
            self.name_function(f, key, "get ");
            super::Desc {
                get: Some(func),
                enumerable,
                configurable: Some(true),
                ..super::Desc::default()
            }
        } else if flags & def::SETTER != 0 {
            self.name_function(f, key, "set ");
            super::Desc {
                set: Some(func),
                enumerable,
                configurable: Some(true),
                ..super::Desc::default()
            }
        } else {
            self.name_function(f, key, "");
            super::Desc {
                value: Some(f),
                writable: Some(true),
                enumerable,
                configurable: Some(true),
                ..super::Desc::default()
            }
        };
        if !self.define_own(o, key, d)? {
            let key = self.key_text(key);
            return self.type_error(&alloc::format!("cannot define the property '{key}'"));
        }
        Ok(())
    }

    /// `heritage ctor -> proto ctor` (§15.7.14, the part about the two
    /// objects).
    fn make_class(&mut self, heritage: Value, ctor: Value) -> Res<ObjId> {
        let Value::Object(c) = ctor else {
            return self.type_error("a class needs a constructor");
        };
        let (proto_parent, ctor_parent) = match heritage {
            Value::Empty => (Some(self.realm.object_proto), self.realm.function_proto),
            Value::Null => (None, self.realm.function_proto),
            Value::Object(h) if self.is_constructor(heritage) => {
                let p = self.get_from(h, Key::Atom(a::PROTOTYPE), heritage)?;
                let p = match p {
                    Value::Object(p) => Some(p),
                    Value::Null => None,
                    _ => {
                        return self.type_error(
                            "the 'prototype' of the class extended is neither an object nor null",
                        );
                    }
                };
                (p, h)
            }
            _ => return self.type_error("a class extends something that is not a constructor"),
        };
        let proto = self.object_with(proto_parent);
        self.heap.obj_mut(c).proto = Some(ctor_parent);
        self.ensure_fn_props(c);
        if let Kind::Closure(closure) = &mut self.heap.obj_mut(c).kind {
            closure.home = Some(proto);
        }
        self.heap
            .obj_mut(c)
            .props
            .set(Key::Atom(a::PROTOTYPE), Prop::data(Value::Object(proto), 0));
        self.heap
            .obj_mut(proto)
            .props
            .set(Key::Atom(a::CONSTRUCTOR), Prop::data(ctor, HIDDEN));
        Ok(proto)
    }

    /// The object `super.x` starts looking in: the prototype of the
    /// running method's home object.
    fn super_base(&mut self, callee: Value) -> Res<Option<ObjId>> {
        let home = match callee {
            Value::Object(f) => match &self.heap.obj(f).kind {
                Kind::Closure(c) => c.home,
                _ => None,
            },
            _ => None,
        };
        match home {
            Some(h) => Ok(self.heap.obj(h).proto),
            None => self.syntax_error("'super' used outside a method"),
        }
    }

    fn for_in_next(&mut self, walk: ObjId) -> Option<Key> {
        loop {
            let Kind::ForIn(state) = &mut self.heap.obj_mut(walk).kind else {
                return None;
            };
            let object = state.object?;
            if state.next < state.keys.len() {
                let key = state.keys[state.next];
                state.next += 1;
                if state.seen.contains(&key) {
                    continue;
                }
                // Deleted since the walk began: not visited.
                let Some(p) = self.get_own(object, key) else {
                    continue;
                };
                if let Kind::ForIn(state) = &mut self.heap.obj_mut(walk).kind {
                    state.seen.insert(key);
                }
                if p.enumerable() {
                    return Some(key);
                }
                continue;
            }
            let next = self.heap.obj(object).proto;
            let keys = match next {
                Some(p) => {
                    let mut keys = self.own_keys(p);
                    keys.retain(|k| !k.is_symbol());
                    keys
                }
                None => Vec::new(),
            };
            if let Kind::ForIn(state) = &mut self.heap.obj_mut(walk).kind {
                state.object = next;
                state.keys = keys;
                state.next = 0;
            }
        }
    }

    /// Takes an exception to where it is caught, if that is within the
    /// frames from `entry` up; otherwise leaves those frames.
    fn unwind(&mut self, entry: usize, thrown: Value) -> Res<()> {
        match self.handlers.last() {
            Some(h) if h.frame as usize >= entry => {
                let h = self.handlers.pop().unwrap_or(Handler {
                    frame: 0,
                    pc: 0,
                    stack: 0,
                    env: None,
                });
                self.frames.truncate(h.frame as usize + 1);
                self.stack.truncate(h.stack as usize);
                self.stack.push(thrown);
                if let Some(f) = self.frames.last_mut() {
                    f.env = h.env;
                    f.pc = h.pc;
                }
                Ok(())
            }
            _ => {
                let base = self.frames[entry].base as usize;
                let fresh = self.frames[entry].fresh as usize;
                self.frames.truncate(entry);
                self.stack.truncate(base);
                self.fresh.truncate(fresh);
                self.fresh.push(thrown);
                Err(thrown)
            }
        }
    }

    /// Runs the frame on top (and the frames it calls) until it
    /// returns or an exception leaves it.
    pub(crate) fn run(&mut self) -> Res {
        let entry = self.frames.len() - 1;
        'frame: loop {
            let fi = self.frames.len() - 1;
            let proto = self.frames[fi].proto.clone();
            let Some(code) = proto.code.get() else {
                return self.type_error("a function has no code");
            };
            let base = self.frames[fi].base as usize;
            let mut pc = self.frames[fi].pc as usize;
            let strict = proto.strict;

            macro_rules! tri {
                ($e:expr) => {
                    match $e {
                        Ok(v) => v,
                        Err(e) => {
                            self.frames[fi].pc = pc as u32;
                            match self.unwind(entry, e) {
                                Ok(()) => continue 'frame,
                                Err(e) => return Err(e),
                            }
                        }
                    }
                };
            }
            macro_rules! pop {
                () => {
                    self.stack.pop().unwrap_or(Value::Undefined)
                };
            }
            macro_rules! top {
                () => {
                    self.stack.last().copied().unwrap_or(Value::Undefined)
                };
            }
            macro_rules! push {
                ($v:expr) => {{
                    let v = $v;
                    self.stack.push(v);
                }};
            }
            macro_rules! binary {
                ($op:expr, |$x:ident, $y:ident| $fast:expr) => {{
                    let y = pop!();
                    let x = pop!();
                    let r = match (x, y) {
                        (Value::Number($x), Value::Number($y)) => $fast,
                        _ => tri!(self.arith($op, x, y)),
                    };
                    push!(r);
                }};
            }

            loop {
                let op = code.ops[pc];
                pc += 1;
                match op {
                    Op::Undefined => push!(Value::Undefined),
                    Op::Null => push!(Value::Null),
                    Op::True => push!(Value::Bool(true)),
                    Op::False => push!(Value::Bool(false)),
                    Op::Empty => push!(Value::Empty),
                    Op::Int(n) => push!(Value::Number(f64::from(n))),
                    Op::Const(i) => push!(code.consts[i as usize]),
                    Op::This => {
                        let this = self.stack[base + 1];
                        if this.is_empty() {
                            tri!(self.reference_error::<()>(
                                "'this' cannot be used before super() has returned"
                            ));
                        }
                        push!(this);
                    }
                    Op::NewTarget => push!(self.frames[fi].new_target),
                    Op::Callee => push!(self.stack[base]),
                    Op::Global => push!(Value::Object(self.realm.global)),

                    Op::Pop => {
                        self.stack.pop();
                    }
                    Op::Dup => push!(top!()),
                    Op::Dup2 => {
                        let n = self.stack.len();
                        let (x, y) = (self.stack[n - 2], self.stack[n - 1]);
                        self.stack.push(x);
                        self.stack.push(y);
                    }
                    Op::Swap => {
                        let n = self.stack.len();
                        self.stack.swap(n - 1, n - 2);
                    }
                    Op::Rot3 => {
                        let n = self.stack.len();
                        self.stack[n - 3..].rotate_right(1);
                    }
                    Op::Rot4 => {
                        let n = self.stack.len();
                        self.stack[n - 4..].rotate_right(1);
                    }

                    Op::GetLocal(i) => push!(self.stack[base + 2 + i as usize]),
                    Op::SetLocal(i) => {
                        let v = pop!();
                        self.stack[base + 2 + i as usize] = v;
                    }
                    Op::CheckDead(name) => {
                        if top!().is_empty() {
                            tri!(self.dead::<()>(name));
                        }
                    }
                    Op::ThrowConst(name) => {
                        let name = self.atom_text(name);
                        tri!(self.type_error::<()>(&alloc::format!(
                            "assignment to the constant '{name}'"
                        )));
                    }

                    Op::GetEnv { depth, slot } => {
                        let e = self.env_at(self.frames[fi].env, depth);
                        push!(self.heap.env(e).slots[slot as usize]);
                    }
                    Op::SetEnv { depth, slot } => {
                        let v = pop!();
                        let e = self.env_at(self.frames[fi].env, depth);
                        self.heap.env_mut(e).slots[slot as usize] = v;
                    }
                    Op::PushEnv(i) => {
                        let shape = &code.shapes[i as usize];
                        let mut slots = alloc::vec![Value::Undefined; shape.slots as usize];
                        for d in &shape.dead {
                            slots[*d as usize] = Value::Empty;
                        }
                        let with = if shape.with {
                            let v = pop!();
                            Some(tri!(self.to_object(v)))
                        } else {
                            None
                        };
                        let env = self.alloc_env(Env {
                            parent: self.frames[fi].env,
                            slots,
                            names: shape.names.clone(),
                            with,
                            extra: Vec::new(),
                        });
                        self.frames[fi].env = Some(env);
                    }
                    Op::PopEnv => {
                        let e = self.frames[fi].env;
                        self.frames[fi].env = e.and_then(|e| self.heap.env(e).parent);
                    }
                    Op::CopyEnv => {
                        if let Some(e) = self.frames[fi].env {
                            let old = self.heap.env(e);
                            let copy = Env {
                                parent: old.parent,
                                slots: old.slots.clone(),
                                names: old.names.clone(),
                                with: old.with,
                                extra: old.extra.clone(),
                            };
                            let env = self.alloc_env(copy);
                            self.frames[fi].env = Some(env);
                        }
                    }

                    Op::GetGlobal(name) => match tri!(self.global(name)) {
                        Some(v) => push!(v),
                        None => tri!(self.not_defined(name)),
                    },
                    Op::GetGlobalOrUndefined(name) => {
                        let v = tri!(self.global(name));
                        push!(v.unwrap_or(Value::Undefined));
                    }
                    Op::SetGlobal(name) => {
                        let v = pop!();
                        tri!(self.set_global(name, v, strict));
                    }
                    Op::InitGlobal(name) => {
                        let v = pop!();
                        if let Some(l) = self.lexicals.get_mut(&name) {
                            l.value = v;
                        }
                    }
                    Op::DeclareVar(name) => {
                        let g = self.realm.global;
                        if self.get_own(g, Key::Atom(name)).is_none() {
                            let d = super::Desc::data(Value::Undefined, WRITABLE | ENUMERABLE);
                            tri!(self.define_own(g, Key::Atom(name), d));
                        }
                    }
                    Op::DeclareFunction(name) => {
                        let f = pop!();
                        let g = self.realm.global;
                        let key = Key::Atom(name);
                        let d = match self.get_own(g, key) {
                            Some(p) if !p.configurable() => super::Desc {
                                value: Some(f),
                                ..super::Desc::default()
                            },
                            _ => super::Desc::data(f, WRITABLE | ENUMERABLE),
                        };
                        if !tri!(self.define_own(g, key, d)) {
                            let name = self.atom_text(name);
                            tri!(self.type_error::<()>(&alloc::format!(
                                "cannot declare the global function '{name}'"
                            )));
                        }
                    }
                    Op::DeclareLexical { name, constant } => {
                        if self.lexicals.contains_key(&name) {
                            let name = self.atom_text(name);
                            tri!(self.syntax_error::<()>(&alloc::format!(
                                "'{name}' has already been declared"
                            )));
                        }
                        self.lexicals.insert(
                            name,
                            Lexical {
                                value: Value::Empty,
                                constant,
                            },
                        );
                    }
                    Op::GetName(name) | Op::GetNameOrUndefined(name) | Op::GetNameForCall(name) => {
                        let found = tri!(self.find_name(self.frames[fi].env, name));
                        let mut this = Value::Undefined;
                        let v = match found {
                            Found::Env(e, i) => {
                                let v = self.heap.env(e).slots[i as usize];
                                if v.is_empty() {
                                    tri!(self.dead::<()>(name));
                                }
                                v
                            }
                            Found::Extra(e, i) => self.heap.env(e).extra[i].1,
                            Found::With(o) => {
                                this = Value::Object(o);
                                tri!(self.get_from(o, Key::Atom(name), this))
                            }
                            Found::Global => match tri!(self.global(name)) {
                                Some(v) => v,
                                None if matches!(op, Op::GetNameOrUndefined(_)) => Value::Undefined,
                                None => tri!(self.not_defined(name)),
                            },
                        };
                        if matches!(op, Op::GetNameForCall(_)) {
                            // `f this` is how a call wants them.
                            push!(v);
                            push!(this);
                        } else {
                            push!(v);
                        }
                    }
                    Op::SetName(name) => {
                        let v = pop!();
                        match tri!(self.find_name(self.frames[fi].env, name)) {
                            Found::Env(e, i) => {
                                if self.heap.env(e).slots[i as usize].is_empty() {
                                    tri!(self.dead::<()>(name));
                                }
                                self.heap.env_mut(e).slots[i as usize] = v;
                            }
                            Found::Extra(e, i) => self.heap.env_mut(e).extra[i].1 = v,
                            Found::With(o) => {
                                tri!(self.set(Value::Object(o), Key::Atom(name), v, strict));
                            }
                            Found::Global => tri!(self.set_global(name, v, strict)),
                        }
                    }
                    Op::DeleteName(name) => {
                        let r = match tri!(self.find_name(self.frames[fi].env, name)) {
                            Found::Env(..) => false,
                            Found::Extra(e, i) => {
                                self.heap.env_mut(e).extra.remove(i);
                                true
                            }
                            Found::With(o) => tri!(self.delete(o, Key::Atom(name))),
                            Found::Global => {
                                if self.lexicals.contains_key(&name) {
                                    false
                                } else {
                                    let g = self.realm.global;
                                    tri!(self.delete(g, Key::Atom(name)))
                                }
                            }
                        };
                        push!(Value::Bool(r));
                    }

                    Op::GetProp(name) => {
                        let o = pop!();
                        // An own plain property of a plain object, the
                        // usual case, without the general walk.
                        if let Value::Object(id) = o
                            && let Some(p) = self.heap.obj(id).props.get(Key::Atom(name))
                            && let Slot::Data(v) = p.slot
                        {
                            push!(v);
                            continue;
                        }
                        let v = tri!(self.get(o, Key::Atom(name)));
                        push!(v);
                    }
                    Op::SetProp(name) => {
                        let v = pop!();
                        let o = pop!();
                        tri!(self.set(o, Key::Atom(name), v, strict));
                        push!(v);
                    }
                    Op::GetElem => {
                        let k = pop!();
                        let o = pop!();
                        if let (Value::Object(id), Value::Number(n)) = (o, k)
                            && let Kind::Array(arr) = &self.heap.obj(id).kind
                            && n >= 0.0
                            && let Some(v) = arr.elems.get(n as usize)
                            && n as usize as f64 == n
                            && !v.is_empty()
                        {
                            push!(*v);
                            continue;
                        }
                        if o.is_nullish() {
                            // The object is looked at before the key is
                            // turned into one (§13.3.3).
                            tri!(self.get(o, Key::Atom(a::EMPTY)));
                        }
                        let key = tri!(self.to_key(k));
                        let v = tri!(self.get(o, key));
                        push!(v);
                    }
                    Op::SetElem => {
                        let v = pop!();
                        let k = pop!();
                        let o = pop!();
                        if let (Value::Object(id), Value::Number(n)) = (o, k)
                            && let Kind::Array(arr) = &mut self.heap.obj_mut(id).kind
                            && n >= 0.0
                            && let Some(slot) = arr.elems.get_mut(n as usize)
                            && n as usize as f64 == n
                            && !slot.is_empty()
                        {
                            *slot = v;
                            push!(v);
                            continue;
                        }
                        if o.is_nullish() {
                            tri!(self.set(o, Key::Atom(a::EMPTY), v, strict));
                        }
                        let key = tri!(self.to_key(k));
                        tri!(self.set(o, key, v, strict));
                        push!(v);
                    }
                    Op::DeleteProp(_) | Op::DeleteElem => {
                        let key = match op {
                            Op::DeleteProp(name) => Key::Atom(name),
                            _ => {
                                let k = pop!();
                                if top!().is_nullish() {
                                    tri!(self.to_object(top!()));
                                }
                                tri!(self.to_key(k))
                            }
                        };
                        let o = pop!();
                        let o = tri!(self.to_object(o));
                        let done = tri!(self.delete(o, key));
                        if !done && strict {
                            let key = self.key_text(key);
                            tri!(self.type_error::<()>(&alloc::format!(
                                "cannot delete the property '{key}'"
                            )));
                        }
                        push!(Value::Bool(done));
                    }
                    Op::GetSuper(_) | Op::GetSuperElem => {
                        let key = match op {
                            Op::GetSuper(name) => Key::Atom(name),
                            _ => {
                                let k = pop!();
                                tri!(self.to_key(k))
                            }
                        };
                        let this = pop!();
                        let v = match tri!(self.super_base(self.stack[base])) {
                            Some(b) => tri!(self.get_from(b, key, this)),
                            None => Value::Undefined,
                        };
                        push!(v);
                    }
                    Op::SetSuper(_) | Op::SetSuperElem => {
                        let v = pop!();
                        let key = match op {
                            Op::SetSuper(name) => Key::Atom(name),
                            _ => {
                                let k = pop!();
                                tri!(self.to_key(k))
                            }
                        };
                        let this = pop!();
                        let done = match tri!(self.super_base(self.stack[base])) {
                            Some(b) => tri!(self.set_on(b, key, v, this)),
                            None => tri!(self.set(this, key, v, strict).map(|()| true)),
                        };
                        if !done && strict {
                            let key = self.key_text(key);
                            tri!(self.type_error::<()>(&alloc::format!(
                                "cannot assign to property '{key}'"
                            )));
                        }
                        push!(v);
                    }
                    Op::GetPrivate | Op::SetPrivate | Op::HasPrivate => {
                        tri!(self.syntax_error::<()>(
                            "private names of classes are not built yet (they come with stage J2)"
                        ));
                    }
                    Op::In => {
                        let o = pop!();
                        let k = pop!();
                        let r = tri!(self.has_in(k, o));
                        push!(Value::Bool(r));
                    }
                    Op::InstanceOf => {
                        let c = pop!();
                        let v = pop!();
                        let r = tri!(self.instance_of(v, c));
                        push!(Value::Bool(r));
                    }
                    Op::ToKey => {
                        // Only an object's key can differ from one
                        // time to the next.
                        if top!().is_object() {
                            let k = pop!();
                            let key = tri!(self.to_key(k));
                            push!(self.key_value(key));
                        }
                    }
                    Op::RequireObject => {
                        if top!().is_nullish() {
                            let shown = self.display(top!());
                            tri!(self.type_error::<()>(&alloc::format!(
                                "{shown} cannot be taken apart"
                            )));
                        }
                    }
                    Op::Unsupported(i) => {
                        let message = self.display(code.consts[i as usize]);
                        tri!(self.syntax_error::<()>(&message));
                    }

                    Op::NewObject => {
                        let o = self.object();
                        push!(Value::Object(o));
                    }
                    Op::NewArray(room) => {
                        let o = self.array(Vec::with_capacity(room as usize));
                        push!(Value::Object(o));
                    }
                    Op::DefineField(name) => {
                        let v = pop!();
                        if let Value::Object(o) = top!() {
                            let props = &mut self.heap.obj_mut(o).props;
                            match props.get_mut(Key::Atom(name)) {
                                None => props.insert(Key::Atom(name), Prop::data(v, PLAIN)),
                                Some(_) => self.put(o, Key::Atom(name), v),
                            }
                        }
                    }
                    Op::DefineElem => {
                        let v = pop!();
                        let k = pop!();
                        let key = tri!(self.to_key(k));
                        if let Value::Object(o) = top!() {
                            self.put(o, key, v);
                        }
                    }
                    Op::DefineMethod { name, flags } => {
                        let f = pop!();
                        if let Value::Object(o) = top!() {
                            tri!(self.define_method(o, Key::Atom(name), f, flags));
                        }
                    }
                    Op::DefineMethodElem(flags) => {
                        let f = pop!();
                        let k = pop!();
                        let key = tri!(self.to_key(k));
                        if let Value::Object(o) = top!() {
                            tri!(self.define_method(o, key, f, flags));
                        }
                    }
                    Op::SetProto => {
                        let v = pop!();
                        if let Value::Object(o) = top!() {
                            match v {
                                Value::Object(p) => self.heap.obj_mut(o).proto = Some(p),
                                Value::Null => self.heap.obj_mut(o).proto = None,
                                _ => {}
                            }
                        }
                    }
                    Op::CopyProps => {
                        let src = pop!();
                        if let (Value::Object(o), false) = (top!(), src.is_nullish()) {
                            let from = tri!(self.to_object(src));
                            tri!(self.copy_props(o, from, &[]));
                        }
                    }
                    Op::RestProps(n) => {
                        let at = self.stack.len() - n as usize;
                        let mut skip = Vec::with_capacity(n as usize);
                        for i in 0..n as usize {
                            let k = self.stack[at + i];
                            skip.push(tri!(self.to_key(k)));
                        }
                        self.stack.truncate(at);
                        let src = pop!();
                        let from = tri!(self.to_object(src));
                        let o = self.object();
                        tri!(self.copy_props(o, from, &skip));
                        push!(Value::Object(o));
                    }
                    Op::ArrayPush => {
                        let v = pop!();
                        if let Value::Object(o) = top!() {
                            self.array_push(o, v);
                        }
                    }
                    Op::ArrayHole => {
                        if let Value::Object(o) = top!()
                            && let Kind::Array(arr) = &mut self.heap.obj_mut(o).kind
                        {
                            arr.length += 1;
                        }
                    }
                    Op::ArraySpread => {
                        let iterable = pop!();
                        let Value::Object(o) = top!() else {
                            continue;
                        };
                        tri!(self.iterate(iterable, |vm, v| {
                            vm.array_push(o, v);
                            Ok(true)
                        }));
                    }
                    Op::Template(i) => {
                        let id = (alloc::rc::Rc::as_ptr(&proto) as usize, i);
                        let o = match self.templates.get(&id) {
                            Some(o) => *o,
                            None => {
                                let t = &code.templates[i as usize];
                                let o = self.make_template(t);
                                self.templates.insert(id, o);
                                o
                            }
                        };
                        push!(Value::Object(o));
                    }
                    Op::Closure(i) => {
                        let inner = code.protos[i as usize].clone();
                        // An arrow's `super` is that of the method
                        // around it.
                        let home = if inner.arrow {
                            match self.stack[base] {
                                Value::Object(f) => match &self.heap.obj(f).kind {
                                    Kind::Closure(c) => c.home,
                                    _ => None,
                                },
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let fp = self.realm.function_proto;
                        let o = self.alloc(Object::new(
                            Some(fp),
                            Kind::Closure(Closure {
                                proto: inner,
                                env: self.frames[fi].env,
                                home,
                                fields: None,
                                bare: true,
                            }),
                        ));
                        push!(Value::Object(o));
                    }
                    Op::Class => {
                        let ctor = pop!();
                        let heritage = pop!();
                        let class_proto = tri!(self.make_class(heritage, ctor));
                        push!(Value::Object(class_proto));
                        push!(ctor);
                    }
                    Op::SetHome => {
                        let n = self.stack.len();
                        if let (Value::Object(o), Value::Object(f)) =
                            (self.stack[n - 2], self.stack[n - 1])
                            && let Kind::Closure(c) = &mut self.heap.obj_mut(f).kind
                        {
                            c.home = Some(o);
                        }
                    }
                    Op::SetFields => {
                        let init = pop!();
                        if let Value::Object(f) = top!()
                            && let Kind::Closure(c) = &mut self.heap.obj_mut(f).kind
                        {
                            c.fields = init.as_object();
                        }
                    }
                    Op::SetFnName => {
                        let n = self.stack.len();
                        let (k, f) = (self.stack[n - 2], self.stack[n - 1]);
                        let key = tri!(self.to_key(k));
                        self.name_function(f, key, "");
                    }
                    Op::Arguments => {
                        let o = self.make_arguments(fi);
                        push!(Value::Object(o));
                    }
                    Op::Rest(from) => {
                        let f = &self.frames[fi];
                        let params = code.params as usize;
                        let given = (f.argc as usize).min(params);
                        let mut values: Vec<Value> =
                            self.stack[base + 2..base + 2 + given].to_vec();
                        values.extend_from_slice(&f.extra);
                        let rest = values.split_off((from as usize).min(values.len()));
                        let o = self.array(rest);
                        push!(Value::Object(o));
                    }

                    Op::Add => {
                        let y = pop!();
                        let x = pop!();
                        let r = match (x, y) {
                            (Value::Number(x), Value::Number(y)) => Value::Number(x + y),
                            _ => tri!(self.add(x, y)),
                        };
                        push!(r);
                    }
                    Op::Sub => binary!(op, |x, y| Value::Number(x - y)),
                    Op::Mul => binary!(op, |x, y| Value::Number(x * y)),
                    Op::Div => binary!(op, |x, y| Value::Number(x / y)),
                    Op::Mod => binary!(op, |x, y| Value::Number(x % y)),
                    Op::Exp => binary!(op, |x, y| Value::Number(super::ops::pow(x, y))),
                    Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                        let y = pop!();
                        let x = pop!();
                        let r = tri!(self.arith(op, x, y));
                        push!(r);
                    }
                    Op::Eq | Op::Ne => {
                        let y = pop!();
                        let x = pop!();
                        let r = tri!(self.loose_equals(x, y));
                        push!(Value::Bool(r == (op == Op::Eq)));
                    }
                    Op::StrictEq | Op::StrictNe => {
                        let y = pop!();
                        let x = pop!();
                        let r = self.strict_equals(x, y);
                        push!(Value::Bool(r == (op == Op::StrictEq)));
                    }
                    Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                        let y = pop!();
                        let x = pop!();
                        let r = match (x, y) {
                            (Value::Number(x), Value::Number(y)) => match op {
                                Op::Lt => x < y,
                                Op::Le => x <= y,
                                Op::Gt => x > y,
                                _ => x >= y,
                            },
                            _ => tri!(self.compare(op, x, y)),
                        };
                        push!(Value::Bool(r));
                    }
                    Op::Neg | Op::BitNot | Op::Inc | Op::Dec => {
                        let v = pop!();
                        let r = match (v, op) {
                            (Value::Number(n), Op::Neg) => Value::Number(-n),
                            (Value::Number(n), Op::Inc) => Value::Number(n + 1.0),
                            (Value::Number(n), Op::Dec) => Value::Number(n - 1.0),
                            _ => tri!(self.unary(op, v)),
                        };
                        push!(r);
                    }
                    Op::Plus => {
                        let v = pop!();
                        let n = tri!(self.to_number(v));
                        push!(Value::Number(n));
                    }
                    Op::Not => {
                        let v = pop!();
                        push!(Value::Bool(!self.to_boolean(v)));
                    }
                    Op::Typeof => {
                        let v = pop!();
                        let name = self.type_of(v);
                        push!(self.atom_value(name));
                    }
                    Op::ToNumeric => {
                        let v = pop!();
                        let n = tri!(self.to_numeric(v));
                        push!(n);
                    }
                    Op::ToString => {
                        let v = pop!();
                        let s = tri!(self.to_string_value(v));
                        push!(s);
                    }

                    Op::Jump(to) => pc = to as usize,
                    Op::Loop(to) => {
                        pc = to as usize;
                        self.fresh.truncate(self.frames[fi].fresh as usize);
                        self.safepoint();
                    }
                    Op::JumpIfTrue(to) => {
                        let v = pop!();
                        if self.to_boolean(v) {
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfFalse(to) => {
                        let v = pop!();
                        if !self.to_boolean(v) {
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfTrueKeep(to) => {
                        if self.to_boolean(top!()) {
                            pc = to as usize;
                        } else {
                            self.stack.pop();
                        }
                    }
                    Op::JumpIfFalseKeep(to) => {
                        if self.to_boolean(top!()) {
                            self.stack.pop();
                        } else {
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfNotNullishKeep(to) => {
                        if top!().is_nullish() {
                            self.stack.pop();
                        } else {
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfNullish(to) => {
                        if top!().is_nullish() {
                            self.stack.pop();
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfDefinedKeep(to) => {
                        if top!().is_undefined() {
                            self.stack.pop();
                        } else {
                            pc = to as usize;
                        }
                    }

                    Op::Call(_) | Op::CallSpread | Op::New(_) | Op::NewSpread => {
                        let spread = matches!(op, Op::CallSpread | Op::NewSpread);
                        let argc = match op {
                            Op::Call(n) | Op::New(n) => n as usize,
                            _ => {
                                // The array of arguments is the engine's
                                // own: its row is the list.
                                let list = pop!();
                                let values = tri!(self.list_from(list));
                                let n = values.len();
                                self.stack.extend(values);
                                n
                            }
                        };
                        let _ = spread;
                        let at = self.stack.len() - argc - 2;
                        let new_target = if matches!(op, Op::New(_) | Op::NewSpread) {
                            let f = self.stack[at];
                            if !self.is_constructor(f) {
                                let shown = self.display(f);
                                self.stack.truncate(at);
                                tri!(self.type_error::<()>(&alloc::format!(
                                    "{shown} is not a constructor"
                                )));
                            }
                            f
                        } else {
                            Value::Undefined
                        };
                        self.frames[fi].pc = pc as u32;
                        self.fresh.truncate(self.frames[fi].fresh as usize);
                        self.safepoint();
                        match tri!(self.enter(at, argc, new_target, false)) {
                            Some(v) => push!(v),
                            None => continue 'frame,
                        }
                    }
                    Op::SuperCall(_) | Op::SuperCallSpread => {
                        let args = match op {
                            Op::SuperCall(n) => {
                                let at = self.stack.len() - n as usize;
                                self.stack.split_off(at)
                            }
                            _ => {
                                let list = pop!();
                                tri!(self.list_from(list))
                            }
                        };
                        let callee = self.stack[base];
                        let parent = match callee {
                            Value::Object(f) => self.heap.obj(f).proto,
                            _ => None,
                        };
                        let parent = parent.map_or(Value::Undefined, Value::Object);
                        if !self.is_constructor(parent) {
                            tri!(self.type_error::<()>(
                                "the class extended is not a constructor"
                            ));
                        }
                        let new_target = self.frames[fi].new_target;
                        self.frames[fi].pc = pc as u32;
                        let this = tri!(self.construct(parent, &args, new_target));
                        if !self.stack[base + 1].is_empty() {
                            tri!(self.reference_error::<()>("super() was already called"));
                        }
                        self.stack[base + 1] = this;
                        let fields = match callee {
                            Value::Object(f) => match &self.heap.obj(f).kind {
                                Kind::Closure(c) => c.fields,
                                _ => None,
                            },
                            _ => None,
                        };
                        if let Some(list) = fields {
                            tri!(self.init_fields(list, this));
                        }
                        push!(this);
                    }
                    Op::Return => {
                        let v = pop!();
                        let (entered, stop, fresh) = {
                            let f = &self.frames[fi];
                            (f.entered, f.stop, f.fresh as usize)
                        };
                        let result = if entered == Entered::Construct && !v.is_object() {
                            let this = self.stack[base + 1];
                            if proto.callable == Callable::Derived && !v.is_undefined() {
                                tri!(self.type_error(
                                    "a derived constructor may only return an object or undefined"
                                ))
                            } else if this.is_empty() {
                                tri!(self.reference_error(
                                    "a derived constructor must call super() before it returns"
                                ))
                            } else {
                                this
                            }
                        } else {
                            v
                        };
                        self.frames.pop();
                        while self.handlers.last().is_some_and(|h| h.frame as usize >= fi) {
                            self.handlers.pop();
                        }
                        self.stack.truncate(base);
                        self.fresh.truncate(fresh);
                        if stop {
                            return Ok(result);
                        }
                        self.stack.push(result);
                        continue 'frame;
                    }
                    Op::Throw => {
                        let v = pop!();
                        tri!(Err::<(), Value>(v));
                    }
                    Op::TryPush(to) => {
                        self.handlers.push(Handler {
                            frame: fi as u32,
                            pc: to,
                            stack: self.stack.len() as u32,
                            env: self.frames[fi].env,
                        });
                    }
                    Op::TryPop => {
                        self.handlers.pop();
                    }

                    Op::GetIterator => {
                        let iterable = pop!();
                        let (iterator, next) = tri!(self.get_iterator(iterable));
                        push!(iterator);
                        push!(next);
                    }
                    Op::IterNext => {
                        let next = pop!();
                        let iterator = pop!();
                        let step = tri!(self.iter_step(iterator, next));
                        push!(step.unwrap_or(Value::Undefined));
                        push!(Value::Bool(step.is_none()));
                    }
                    Op::IterClose => {
                        let iterator = pop!();
                        tri!(self.iter_close(iterator));
                    }
                    Op::IterCloseQuiet => {
                        let iterator = pop!();
                        let _ = self.iter_close(iterator);
                    }
                    Op::ForInStart => {
                        let v = pop!();
                        let (object, keys) = if v.is_nullish() {
                            (None, Vec::new())
                        } else {
                            let o = tri!(self.to_object(v));
                            let mut keys = self.own_keys(o);
                            keys.retain(|k| !k.is_symbol());
                            (Some(o), keys)
                        };
                        let walk = self.alloc(Object::new(
                            None,
                            Kind::ForIn(Box::new(ForIn {
                                object,
                                keys,
                                next: 0,
                                seen: alloc::collections::BTreeSet::new(),
                            })),
                        ));
                        push!(Value::Object(walk));
                    }
                    Op::ForInNext => {
                        let walk = pop!();
                        let key = walk.as_object().and_then(|w| self.for_in_next(w));
                        match key {
                            Some(k) => {
                                push!(self.key_value(k));
                                push!(Value::Bool(false));
                            }
                            None => {
                                push!(Value::Undefined);
                                push!(Value::Bool(true));
                            }
                        }
                    }
                    Op::Debugger => {}
                }
            }
        }
    }

    /// Gives a new object the fields of its class: `list` holds keys
    /// and functions in turn (§7.3.34).
    pub(crate) fn init_fields(&mut self, list: ObjId, this: Value) -> Res<()> {
        let pairs = match &self.heap.obj(list).kind {
            Kind::Array(arr) => arr.elems.clone(),
            _ => return Ok(()),
        };
        let Value::Object(o) = this else {
            return Ok(());
        };
        for pair in pairs.chunks_exact(2) {
            let key = self.to_key(pair[0])?;
            let value = match pair[1] {
                Value::Undefined => Value::Undefined,
                f => self.call(f, this, &[])?,
            };
            if !self.define_own(o, key, super::Desc::data(value, PLAIN))? {
                let key = self.key_text(key);
                return self.type_error(&alloc::format!("cannot define the field '{key}'"));
            }
        }
        Ok(())
    }

    /// `CopyDataProperties` (§7.3.26): the listed own properties of
    /// `from` but those in `skip`.
    pub(crate) fn copy_props(&mut self, to: ObjId, from: ObjId, skip: &[Key]) -> Res<()> {
        for key in self.own_keys(from) {
            if skip.contains(&key) {
                continue;
            }
            if let Some(p) = self.get_own(from, key)
                && p.enumerable()
            {
                let v = self.get_from(from, key, Value::Object(from))?;
                self.put(to, key, v);
            }
        }
        Ok(())
    }

    /// The array a tagged template's function is given (§13.2.8.4).
    fn make_template(&mut self, t: &crate::code::Template) -> ObjId {
        let mut cooked = Vec::new();
        let mut raw = Vec::new();
        for (c, r) in t.cooked.iter().zip(&t.raw) {
            cooked.push(match c {
                Some(units) => Value::Str(self.str_units(units.clone())),
                None => Value::Undefined,
            });
            raw.push(Value::Str(self.str_units(r.clone())));
        }
        let raw = self.array(raw);
        self.freeze_array(raw);
        let o = self.array(cooked);
        self.heap
            .obj_mut(o)
            .props
            .set(Key::Atom(a::RAW), Prop::data(Value::Object(raw), 0));
        self.freeze_array(o);
        o
    }

    /// Makes an array the engine built unchangeable.
    fn freeze_array(&mut self, o: ObjId) {
        let obj = self.heap.obj_mut(o);
        obj.extensible = false;
        if let Kind::Array(arr) = &mut obj.kind {
            arr.length_writable = false;
            let elems = core::mem::take(&mut arr.elems);
            for (i, v) in elems.into_iter().enumerate() {
                obj.props
                    .insert(Key::Index(i as u32), Prop::data(v, ENUMERABLE));
            }
        }
        for (_, p) in obj.props.iter_mut() {
            p.flags &= !(WRITABLE | CONFIGURABLE);
        }
    }

    // ----- Iterators (§7.4) -----

    /// `iterable[Symbol.iterator]()` and its `next`.
    pub fn get_iterator(&mut self, iterable: Value) -> Res<(Value, Value)> {
        let method = self.get(iterable, Key::Sym(self.realm.sym_iterator))?;
        if !self.is_callable(method) {
            let shown = self.display(iterable);
            return self.type_error(&alloc::format!("{shown} is not iterable"));
        }
        let iterator = self.call(method, iterable, &[])?;
        if !iterator.is_object() {
            return self.type_error("an iterator is not an object");
        }
        let next = self.get(iterator, Key::Atom(a::NEXT))?;
        Ok((iterator, next))
    }

    /// The next value, or `None` at the end.
    pub fn iter_step(&mut self, iterator: Value, next: Value) -> Res<Option<Value>> {
        let r = self.call(next, iterator, &[])?;
        if !r.is_object() {
            return self.type_error("an iterator's next() gave something that is not an object");
        }
        let done = self.get(r, Key::Atom(a::DONE))?;
        if self.to_boolean(done) {
            return Ok(None);
        }
        let v = self.get(r, Key::Atom(a::VALUE))?;
        Ok(Some(self.keep(v)))
    }

    /// Tells an iterator it is no longer needed.
    pub fn iter_close(&mut self, iterator: Value) -> Res<()> {
        let ret = self.get(iterator, Key::Atom(a::RETURN))?;
        if ret.is_nullish() {
            return Ok(());
        }
        let r = self.call(ret, iterator, &[])?;
        if !r.is_object() {
            return self.type_error("an iterator's return() gave something that is not an object");
        }
        Ok(())
    }

    /// Hands each value of an iterable to `each`, which says whether to
    /// go on; the iterator is closed if it stops early or fails.
    pub fn iterate(
        &mut self,
        iterable: Value,
        mut each: impl FnMut(&mut Vm, Value) -> Res<bool>,
    ) -> Res<()> {
        // An array with the standard iterator is walked directly.
        if let Value::Object(o) = iterable
            && self.plain_array_walk(o)
        {
            let mut i = 0;
            loop {
                let v = match &self.heap.obj(o).kind {
                    Kind::Array(arr) if i < arr.length as usize => {
                        arr.elems.get(i).copied().unwrap_or(Value::Empty)
                    }
                    _ => return Ok(()),
                };
                let v = if v.is_empty() {
                    self.get_from(o, Key::Index(i as u32), iterable)?
                } else {
                    v
                };
                if !each(self, v)? {
                    return Ok(());
                }
                i += 1;
            }
        }
        let (iterator, next) = self.get_iterator(iterable)?;
        loop {
            let Some(v) = self.iter_step(iterator, next)? else {
                return Ok(());
            };
            match each(self, v) {
                Ok(true) => {}
                Ok(false) => return self.iter_close(iterator),
                Err(e) => {
                    let _ = self.iter_close(iterator);
                    return Err(e);
                }
            }
        }
    }

    /// Whether walking this object with `for of` is sure to be the
    /// plain walk over an array's elements: it is an array, and nobody
    /// replaced `Array.prototype[Symbol.iterator]` or the array
    /// iterator's `next`.
    fn plain_array_walk(&mut self, o: ObjId) -> bool {
        let obj = self.heap.obj(o);
        if !obj.is_array() || obj.proto != Some(self.realm.array_proto) {
            return false;
        }
        let sym = Key::Sym(self.realm.sym_iterator);
        if obj.props.get(sym).is_some() {
            return false;
        }
        let ap = self.heap.obj(self.realm.array_proto);
        let Some(Prop {
            slot: Slot::Data(Value::Object(values)),
            ..
        }) = ap.props.get(sym).copied()
        else {
            return false;
        };
        let ip = self.heap.obj(self.realm.array_iterator_proto);
        let Some(Prop {
            slot: Slot::Data(Value::Object(next)),
            ..
        }) = ip.props.get(Key::Atom(a::NEXT)).copied()
        else {
            return false;
        };
        Some(values) == self.realm.array_values && Some(next) == self.realm.array_iterator_next
    }
}
