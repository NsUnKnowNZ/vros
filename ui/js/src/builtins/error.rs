//! `Error` and its kinds (ECMA-262 §20.5).

use crate::atom::a;
use crate::function::Args;
use crate::object::{HIDDEN, Kind, Prop};
use crate::value::{Key, ObjId, Value};
use crate::vm::{Res, Vm};
use alloc::vec;

/// `new Error(message, {cause})` for every kind: the kind's prototype
/// is what the function was made with.
fn construct(vm: &mut Vm, args: Args) -> Res {
    let Some(default) = vm.capture(&args, 0).as_object() else {
        return Ok(Value::Undefined);
    };
    let new_target = match args.is_new() {
        true => args.new_target,
        false => Value::Object(args.callee),
    };
    let o = vm.create_from(new_target, default, Kind::Error)?;
    let message = vm.arg(&args, 0);
    if !message.is_undefined() {
        let text = vm.to_string_value(message)?;
        vm.heap
            .obj_mut(o)
            .props
            .set(Key::Atom(a::MESSAGE), Prop::data(text, HIDDEN));
    }
    if let Value::Object(options) = vm.arg(&args, 1)
        && vm.has_property(options, Key::Atom(a::CAUSE))
    {
        let cause = vm.get_from(options, Key::Atom(a::CAUSE), Value::Object(options))?;
        vm.heap
            .obj_mut(o)
            .props
            .set(Key::Atom(a::CAUSE), Prop::data(cause, HIDDEN));
    }
    Ok(Value::Object(o))
}

/// `Error.prototype.toString` (§20.5.3.4).
fn to_string(vm: &mut Vm, args: Args) -> Res {
    let Value::Object(o) = args.this else {
        return vm.type_error("Error.prototype.toString needs an object");
    };
    let name = vm.get_from(o, Key::Atom(a::NAME), args.this)?;
    let name = match name {
        Value::Undefined => "Error".into(),
        v => vm.to_text(v)?,
    };
    let message = vm.get_from(o, Key::Atom(a::MESSAGE), args.this)?;
    let message = match message {
        Value::Undefined => alloc::string::String::new(),
        v => vm.to_text(v)?,
    };
    let text = match (name.is_empty(), message.is_empty()) {
        (true, _) => message,
        (_, true) => name,
        _ => alloc::format!("{name}: {message}"),
    };
    Ok(vm.str(&text))
}

fn kind(vm: &mut Vm, name: &str, proto: ObjId, parent: Option<ObjId>) -> ObjId {
    let f = vm.native_with(name, 1, construct, 0, vec![Value::Object(proto)], true);
    vm.heap
        .obj_mut(f)
        .props
        .set(Key::Atom(a::PROTOTYPE), Prop::data(Value::Object(proto), 0));
    vm.hidden(proto, "constructor", Value::Object(f));
    let text = vm.str(name);
    vm.hidden(proto, "name", text);
    let empty = vm.str("");
    vm.hidden(proto, "message", empty);
    if let Some(parent) = parent {
        vm.heap.obj_mut(f).proto = Some(parent);
    }
    let global = vm.realm.global;
    vm.hidden(global, name, Value::Object(f));
    f
}

pub fn install(vm: &mut Vm) {
    let r = &vm.realm;
    let kinds = [
        ("TypeError", r.type_error_proto),
        ("RangeError", r.range_error_proto),
        ("ReferenceError", r.reference_error_proto),
        ("SyntaxError", r.syntax_error_proto),
        ("EvalError", r.eval_error_proto),
        ("URIError", r.uri_error_proto),
    ];
    let error_proto = r.error_proto;
    let error = kind(vm, "Error", error_proto, None);
    vm.method(error_proto, "toString", 0, to_string);
    for (name, proto) in kinds {
        kind(vm, name, proto, Some(error));
    }
}
