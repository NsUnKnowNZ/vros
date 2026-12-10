//! Calling functions (ECMA-262 §10.2.1, §10.2.2, §10.3, §10.4.1).

use super::{Entered, Frame, MAX_FRAMES, Res, Vm};
use crate::atom::a;
use crate::code::Callable;
use crate::function::Args;
use crate::object::{Kind, Object};
use crate::value::{Key, ObjId, Value};
use alloc::vec::Vec;

impl Vm {
    /// The argument numbered `i`, `undefined` if there are fewer.
    pub fn arg(&self, args: &Args, i: usize) -> Value {
        if i < args.count as usize {
            self.stack[args.base as usize + i]
        } else {
            Value::Undefined
        }
    }

    /// All the arguments.
    pub fn args(&self, args: &Args) -> Vec<Value> {
        self.stack[args.base as usize..(args.base + args.count) as usize].to_vec()
    }

    /// The arguments from `from` on.
    pub fn args_from(&self, args: &Args, from: usize) -> Vec<Value> {
        let all = &self.stack[args.base as usize..(args.base + args.count) as usize];
        all.get(from..).unwrap_or(&[]).to_vec()
    }

    /// `f.call(this, ...args)`, from native code.
    pub fn call(&mut self, f: Value, this: Value, args: &[Value]) -> Res {
        if self.limit.passed() {
            return self.range_error("too much recursion");
        }
        let base = self.stack.len();
        self.stack.push(f);
        self.stack.push(this);
        self.stack.extend_from_slice(args);
        let r = match self.enter(base, args.len(), Value::Undefined, true)? {
            Some(v) => v,
            None => self.run()?,
        };
        Ok(self.keep(r))
    }

    /// `new f(...args)`, from native code; `new_target` is `f` itself
    /// unless a subclass is being made.
    pub fn construct(&mut self, f: Value, args: &[Value], new_target: Value) -> Res {
        if self.limit.passed() {
            return self.range_error("too much recursion");
        }
        if !self.is_constructor(f) {
            return self.type_error("not a constructor");
        }
        let base = self.stack.len();
        self.stack.push(f);
        self.stack.push(Value::Empty);
        self.stack.extend_from_slice(args);
        let r = match self.enter(base, args.len(), new_target, true)? {
            Some(v) => v,
            None => self.run()?,
        };
        Ok(self.keep(r))
    }

    /// The object a constructor makes when called with `new_target`:
    /// its prototype is `new_target.prototype`, or `default` if that
    /// is not an object (§10.1.13).
    pub fn create_from(&mut self, new_target: Value, default: ObjId, kind: Kind) -> Res<ObjId> {
        let proto = self.prototype_from(new_target, default)?;
        Ok(self.alloc(Object::new(Some(proto), kind)))
    }

    pub fn prototype_from(&mut self, new_target: Value, default: ObjId) -> Res<ObjId> {
        if let Value::Object(nt) = new_target {
            let p = self.get_from(nt, Key::Atom(a::PROTOTYPE), new_target)?;
            if let Value::Object(p) = p {
                return Ok(p);
            }
        }
        Ok(default)
    }

    /// What a value is called in "x is not a function".
    fn not_callable<T>(&mut self, v: Value, what: &str) -> Res<T> {
        let shown = self.display(v);
        self.type_error(&alloc::format!("{shown} is not {what}"))
    }

    /// Starts the call laid out on the stack from `base`: the function,
    /// `this`, `argc` arguments. A native function has run when this
    /// returns, and its result is handed back with the stack cut back
    /// to `base`. For a function in JavaScript a frame is pushed and
    /// `None` returned: the interpreter goes on from there.
    /// `new_target` is `undefined` for a plain call.
    pub(crate) fn enter(
        &mut self,
        base: usize,
        mut argc: usize,
        new_target: Value,
        stop: bool,
    ) -> Res<Option<Value>> {
        let constructing = !new_target.is_undefined();
        loop {
            let f = self.stack[base];
            let Value::Object(fo) = f else {
                self.stack.truncate(base);
                return self.not_callable(f, "a function");
            };
            match &self.heap.obj(fo).kind {
                Kind::Closure(c) => {
                    let proto = c.proto.clone();
                    let env = c.env;
                    let fields = c.fields;
                    match (proto.callable, constructing) {
                        (Callable::Constructor | Callable::Derived, false) => {
                            self.stack.truncate(base);
                            return self
                                .type_error("a class constructor cannot be called without 'new'");
                        }
                        (Callable::Method, true) => {
                            self.stack.truncate(base);
                            return self.not_callable(f, "a constructor");
                        }
                        _ => {}
                    }
                    if self.frames.len() >= MAX_FRAMES {
                        self.stack.truncate(base);
                        return self.range_error("too much recursion");
                    }
                    if proto.code.get().is_none() {
                        let code = match crate::compile::function(self, &proto) {
                            Ok(code) => code,
                            Err(e) => {
                                self.stack.truncate(base);
                                return self.syntax_error(&e);
                            }
                        };
                        let _ = proto.code.set(code);
                    }
                    let Some(code) = proto.code.get() else {
                        return self.type_error("a function has no code");
                    };
                    let (params, locals) = (code.params as usize, code.locals as usize);
                    // `this`.
                    if constructing {
                        if proto.callable != Callable::Derived {
                            let default = self.realm.object_proto;
                            let this = match self.create_from(new_target, default, Kind::Plain) {
                                Ok(o) => o,
                                Err(e) => {
                                    self.stack.truncate(base);
                                    return Err(e);
                                }
                            };
                            self.stack[base + 1] = Value::Object(this);
                            if let Some(list) = fields
                                && let Err(e) = self.init_fields(list, Value::Object(this))
                            {
                                self.stack.truncate(base);
                                return Err(e);
                            }
                        }
                    } else if !proto.strict && !proto.arrow {
                        let this = self.stack[base + 1];
                        self.stack[base + 1] = match this {
                            Value::Undefined | Value::Null | Value::Empty => {
                                Value::Object(self.realm.global)
                            }
                            Value::Object(_) => this,
                            _ => match self.to_object(this) {
                                Ok(o) => Value::Object(o),
                                Err(e) => {
                                    self.stack.truncate(base);
                                    return Err(e);
                                }
                            },
                        };
                    }
                    // Parameters, then the other variables.
                    let extra = if argc > params {
                        self.stack.drain(base + 2 + params..).collect()
                    } else {
                        Vec::new()
                    };
                    self.stack.resize(base + 2 + locals.max(params), Value::Undefined);
                    self.frames.push(Frame {
                        proto,
                        pc: 0,
                        base: base as u32,
                        env,
                        new_target,
                        extra,
                        argc: argc as u32,
                        entered: if constructing {
                            Entered::Construct
                        } else {
                            Entered::Call
                        },
                        stop,
                        fresh: self.fresh.len() as u32,
                    });
                    return Ok(None);
                }
                Kind::Native(n) => {
                    if constructing && !n.constructor {
                        self.stack.truncate(base);
                        return self.not_callable(f, "a constructor");
                    }
                    let call = n.f;
                    let args = Args {
                        this: if constructing {
                            Value::Undefined
                        } else {
                            self.stack[base + 1]
                        },
                        new_target,
                        callee: fo,
                        base: base as u32 + 2,
                        count: argc as u32,
                    };
                    if self.limit.passed() {
                        self.stack.truncate(base);
                        return self.range_error("too much recursion");
                    }
                    let mark = self.fresh.len();
                    let r = call(self, args);
                    self.fresh.truncate(mark);
                    self.stack.truncate(base);
                    return r.map(Some);
                }
                Kind::Bound(b) => {
                    // The same call, of the function bound, with the
                    // bound `this` and the bound arguments first.
                    let (target, this) = (b.target, b.this);
                    let bound = b.args.clone();
                    self.stack[base] = Value::Object(target);
                    if !constructing {
                        self.stack[base + 1] = this;
                    }
                    argc += bound.len();
                    self.stack.splice(base + 2..base + 2, bound);
                    if constructing && new_target.as_object() == Some(fo) {
                        return self.enter(base, argc, Value::Object(target), stop);
                    }
                }
                _ => {
                    self.stack.truncate(base);
                    return self.not_callable(
                        f,
                        if constructing {
                            "a constructor"
                        } else {
                            "a function"
                        },
                    );
                }
            }
        }
    }
}
