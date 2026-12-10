//! `Function` and `Function.prototype` (ECMA-262 §20.2).

use crate::atom::a;
use crate::function::Args;
use crate::object::{Bound, CONFIGURABLE, Kind, Object, Prop};
use crate::value::{Key, Value};
use crate::vm::{Res, Vm};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// `Function(p1, p2, body)`: a function from its text.
fn constructor(vm: &mut Vm, args: Args) -> Res {
    let all = vm.args(&args);
    let mut params = Vec::new();
    let mut body = String::new();
    for (i, v) in all.iter().enumerate() {
        let text = vm.to_text(*v)?;
        match i + 1 == all.len() {
            true => body = text,
            false => params.push(text),
        }
    }
    let params = params.join(",");
    // Each piece must stand on its own: a body may not close the
    // function and go on.
    let whole = alloc::format!("function anonymous({params}\n) {{\n{body}\n}}");
    if let Err(e) = crate::parse::function(&whole, &params, &body) {
        return vm.syntax_error(&e.what);
    }
    let source = alloc::format!("({whole})");
    vm.run_script(&source, "Function")
}

fn call(vm: &mut Vm, args: Args) -> Res {
    let rest = vm.args_from(&args, 1);
    let this = vm.arg(&args, 0);
    vm.call(args.this, this, &rest)
}

fn apply(vm: &mut Vm, args: Args) -> Res {
    let this = vm.arg(&args, 0);
    let list = vm.arg(&args, 1);
    if !vm.is_callable(args.this) {
        return vm.type_error("Function.prototype.apply was called on something that is not a function");
    }
    let list = match list.is_nullish() {
        true => Vec::new(),
        false => vm.list_from(list)?,
    };
    vm.call(args.this, this, &list)
}

fn bind(vm: &mut Vm, args: Args) -> Res {
    let Value::Object(target) = args.this else {
        return vm.type_error("bind needs a function");
    };
    if !vm.is_callable(args.this) {
        return vm.type_error("bind needs a function");
    }
    let this = vm.arg(&args, 0);
    let bound_args = vm.args_from(&args, 1);
    let proto = vm.heap.obj(target).proto;
    // What is left of the target's `length`, and its name.
    let mut length = 0.0;
    if vm.get_own(target, Key::Atom(a::LENGTH)).is_some()
        && let Value::Number(n) = vm.get_from(target, Key::Atom(a::LENGTH), args.this)?
    {
        length = if n.is_infinite() {
            n.max(0.0)
        } else if n.is_nan() {
            0.0
        } else {
            (n.trunc() - bound_args.len() as f64).max(0.0)
        };
    }
    let name = vm.get_from(target, Key::Atom(a::NAME), args.this)?;
    let name = match name {
        Value::Str(s) => vm.text(s),
        _ => String::new(),
    };
    let o = vm.alloc(Object::new(
        proto,
        Kind::Bound(Box::new(Bound {
            target,
            this,
            args: bound_args,
        })),
    ));
    let name = vm.str(&alloc::format!("bound {name}"));
    let props = &mut vm.heap.obj_mut(o).props;
    props.insert(
        Key::Atom(a::LENGTH),
        Prop::data(Value::Number(length), CONFIGURABLE),
    );
    props.insert(Key::Atom(a::NAME), Prop::data(name, CONFIGURABLE));
    Ok(Value::Object(o))
}

/// The function's text as it was written (§20.2.3.5).
fn to_string(vm: &mut Vm, args: Args) -> Res {
    let Value::Object(o) = args.this else {
        return vm.type_error("Function.prototype.toString needs a function");
    };
    let text = match &vm.heap.obj(o).kind {
        Kind::Closure(c) => match &c.proto.func {
            Some(f) => {
                let (from, to) = (f.src.0 as usize, f.src.1 as usize);
                c.proto
                    .unit
                    .source
                    .get(from..to)
                    .map(String::from)
                    .unwrap_or_default()
            }
            None => {
                let name = vm.atom_text(c.proto.name);
                alloc::format!("class {name} {{ }}")
            }
        },
        Kind::Native(_) | Kind::Bound(_) => {
            let name = vm.get_from(o, Key::Atom(a::NAME), args.this)?;
            let name = match name {
                Value::Str(s) => vm.text(s),
                _ => String::new(),
            };
            alloc::format!("function {name}() {{ [native code] }}")
        }
        _ => return vm.type_error("Function.prototype.toString needs a function"),
    };
    Ok(vm.str(&text))
}

fn has_instance(vm: &mut Vm, args: Args) -> Res {
    let v = vm.arg(&args, 0);
    Ok(Value::Bool(vm.ordinary_has_instance(args.this, v)?))
}

pub fn install(vm: &mut Vm) {
    let proto = vm.realm.function_proto;
    let empty = vm.str("");
    let props = &mut vm.heap.obj_mut(proto).props;
    props.set(Key::Atom(a::LENGTH), Prop::data(Value::Number(0.0), CONFIGURABLE));
    props.set(Key::Atom(a::NAME), Prop::data(empty, CONFIGURABLE));
    vm.constructor("Function", 1, constructor, proto);
    vm.method(proto, "call", 1, call);
    vm.method(proto, "apply", 2, apply);
    vm.method(proto, "bind", 1, bind);
    vm.method(proto, "toString", 0, to_string);
    let f = vm.native("[Symbol.hasInstance]", 1, has_instance);
    vm.heap.obj_mut(proto).props.set(
        Key::Sym(vm.realm.sym_has_instance),
        Prop::data(Value::Object(f), 0),
    );
}
