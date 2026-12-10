//! `Object` and `Object.prototype` (ECMA-262 §20.1).

use crate::atom::a;
use crate::function::Args;
use crate::object::{CONFIGURABLE, ENUMERABLE, Kind, PLAIN, Prop, Slot, WRITABLE};
use crate::value::{Key, ObjId, Value};
use crate::vm::{Desc, Res, Vm};
use alloc::vec::Vec;

impl Vm {
    /// `ToPropertyDescriptor` (§6.2.6.5).
    pub(crate) fn to_desc(&mut self, v: Value) -> Res<Desc> {
        let Value::Object(o) = v else {
            return self.type_error("a property description must be an object");
        };
        let mut d = Desc::default();
        if self.has_property(o, Key::Atom(a::ENUMERABLE)) {
            let x = self.get_from(o, Key::Atom(a::ENUMERABLE), v)?;
            d.enumerable = Some(self.to_boolean(x));
        }
        if self.has_property(o, Key::Atom(a::CONFIGURABLE)) {
            let x = self.get_from(o, Key::Atom(a::CONFIGURABLE), v)?;
            d.configurable = Some(self.to_boolean(x));
        }
        if self.has_property(o, Key::Atom(a::VALUE)) {
            d.value = Some(self.get_from(o, Key::Atom(a::VALUE), v)?);
        }
        if self.has_property(o, Key::Atom(a::WRITABLE)) {
            let x = self.get_from(o, Key::Atom(a::WRITABLE), v)?;
            d.writable = Some(self.to_boolean(x));
        }
        for (name, is_get) in [(a::GET, true), (a::SET, false)] {
            if self.has_property(o, Key::Atom(name)) {
                let f = self.get_from(o, Key::Atom(name), v)?;
                if !f.is_undefined() && !self.is_callable(f) {
                    return self.type_error("a getter or setter must be a function");
                }
                match is_get {
                    true => d.get = Some(f.as_object()),
                    false => d.set = Some(f.as_object()),
                }
            }
        }
        if d.is_accessor() && d.is_data() {
            return self
                .type_error("a property cannot have both a value and a getter or setter");
        }
        Ok(d)
    }

    /// `FromPropertyDescriptor` (§6.2.6.4).
    pub(crate) fn from_prop(&mut self, p: Prop) -> ObjId {
        let o = self.object();
        match p.slot {
            Slot::Data(v) => {
                self.put(o, Key::Atom(a::VALUE), v);
                self.put(o, Key::Atom(a::WRITABLE), Value::Bool(p.writable()));
            }
            Slot::Accessor(g, s) => {
                let g = g.map_or(Value::Undefined, Value::Object);
                let s = s.map_or(Value::Undefined, Value::Object);
                self.put(o, Key::Atom(a::GET), g);
                self.put(o, Key::Atom(a::SET), s);
            }
        }
        self.put(o, Key::Atom(a::ENUMERABLE), Value::Bool(p.enumerable()));
        self.put(o, Key::Atom(a::CONFIGURABLE), Value::Bool(p.configurable()));
        o
    }

    /// `DefinePropertyOrThrow` (§7.3.8).
    pub(crate) fn define_or_throw(&mut self, o: ObjId, key: Key, d: Desc) -> Res<()> {
        if !self.define_own(o, key, d)? {
            let key = self.key_text(key);
            return self.type_error(&alloc::format!("cannot define the property '{key}'"));
        }
        Ok(())
    }

    /// Gives an object another prototype (§10.1.2); false if it may
    /// not have it.
    pub(crate) fn set_prototype(&mut self, o: ObjId, proto: Option<ObjId>) -> bool {
        if self.heap.obj(o).proto == proto {
            return true;
        }
        if !self.heap.obj(o).extensible {
            return false;
        }
        let mut p = proto;
        while let Some(x) = p {
            if x == o {
                return false;
            }
            p = self.heap.obj(x).proto;
        }
        self.heap.obj_mut(o).proto = proto;
        true
    }

    /// The own property keys that are strings and can be listed, with
    /// their values if wanted (§7.3.24).
    pub(crate) fn own_enumerable(&mut self, o: ObjId) -> Res<Vec<(Key, Value)>> {
        let mut out = Vec::new();
        for key in self.own_keys(o) {
            if key.is_symbol() {
                continue;
            }
            if let Some(p) = self.get_own(o, key)
                && p.enumerable()
            {
                let v = self.get_from(o, key, Value::Object(o))?;
                out.push((key, self.keep(v)));
            }
        }
        Ok(out)
    }

    /// Stops an object taking new properties, and its own from being
    /// reconfigured; with `freeze`, from being written too (§7.3.16).
    pub(crate) fn harden(&mut self, o: ObjId, freeze: bool) {
        self.ensure_fn_props(o);
        let obj = self.heap.obj_mut(o);
        obj.extensible = false;
        if let Kind::Array(arr) = &mut obj.kind {
            if freeze {
                arr.length_writable = false;
            }
            // The elements leave the row: there they could be changed.
            let flags = if freeze { ENUMERABLE } else { ENUMERABLE | WRITABLE };
            let elems = core::mem::take(&mut arr.elems);
            for (i, v) in elems.into_iter().enumerate() {
                if !v.is_empty() {
                    obj.props.set(Key::Index(i as u32), Prop::data(v, flags));
                }
            }
        }
        for (_, p) in obj.props.iter_mut() {
            p.flags &= !CONFIGURABLE;
            if freeze && matches!(p.slot, Slot::Data(_)) {
                p.flags &= !WRITABLE;
            }
        }
    }

    pub(crate) fn is_hardened(&mut self, o: ObjId, frozen: bool) -> bool {
        self.ensure_fn_props(o);
        let obj = self.heap.obj(o);
        if obj.extensible {
            return false;
        }
        if let Kind::Array(arr) = &obj.kind {
            if arr.elems.iter().any(|v| !v.is_empty()) {
                return false;
            }
            if frozen && arr.length_writable {
                return false;
            }
        }
        if let Kind::Str(s) = &obj.kind
            && self.heap.str_len(*s) > 0
        {
            // Its characters cannot be changed anyway.
        }
        obj.props.iter().all(|(_, p)| {
            !p.configurable() && !(frozen && matches!(p.slot, Slot::Data(_)) && p.writable())
        })
    }
}

fn constructor(vm: &mut Vm, args: Args) -> Res {
    if args.is_new() && args.new_target.as_object() != Some(args.callee) {
        let default = vm.realm.object_proto;
        return Ok(Value::Object(vm.create_from(args.new_target, default, Kind::Plain)?));
    }
    let v = vm.arg(&args, 0);
    if v.is_nullish() {
        return Ok(Value::Object(vm.object()));
    }
    Ok(Value::Object(vm.to_object(v)?))
}

fn need_object(vm: &mut Vm, v: Value, what: &str) -> Res<ObjId> {
    match v {
        Value::Object(o) => Ok(o),
        _ => vm.type_error(&alloc::format!("{what} needs an object")),
    }
}

fn create(vm: &mut Vm, args: Args) -> Res {
    let proto = match vm.arg(&args, 0) {
        Value::Object(p) => Some(p),
        Value::Null => None,
        _ => return vm.type_error("Object.create needs an object or null as the prototype"),
    };
    let o = vm.object_with(proto);
    let props = vm.arg(&args, 1);
    if !props.is_undefined() {
        define_all(vm, o, props)?;
    }
    Ok(Value::Object(o))
}

fn define_all(vm: &mut Vm, o: ObjId, props: Value) -> Res<()> {
    let props = vm.to_object(props)?;
    let mut list = Vec::new();
    for key in vm.own_keys(props) {
        if let Some(p) = vm.get_own(props, key)
            && p.enumerable()
        {
            let d = vm.get_from(props, key, Value::Object(props))?;
            list.push((key, vm.to_desc(d)?));
        }
    }
    for (key, d) in list {
        vm.define_or_throw(o, key, d)?;
    }
    Ok(())
}

fn define_property(vm: &mut Vm, args: Args) -> Res {
    let target = vm.arg(&args, 0);
    let o = need_object(vm, target, "Object.defineProperty")?;
    let key = vm.arg(&args, 1);
    let key = vm.to_key(key)?;
    let d = vm.arg(&args, 2);
    let d = vm.to_desc(d)?;
    vm.define_or_throw(o, key, d)?;
    Ok(target)
}

fn define_properties(vm: &mut Vm, args: Args) -> Res {
    let target = vm.arg(&args, 0);
    let o = need_object(vm, target, "Object.defineProperties")?;
    let props = vm.arg(&args, 1);
    define_all(vm, o, props)?;
    Ok(target)
}

fn get_own_property_descriptor(vm: &mut Vm, args: Args) -> Res {
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    let key = vm.arg(&args, 1);
    let key = vm.to_key(key)?;
    Ok(match vm.get_own(o, key) {
        Some(p) => Value::Object(vm.from_prop(p)),
        None => Value::Undefined,
    })
}

fn get_own_property_descriptors(vm: &mut Vm, args: Args) -> Res {
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    let out = vm.object();
    for key in vm.own_keys(o) {
        if let Some(p) = vm.get_own(o, key) {
            let d = vm.from_prop(p);
            vm.put(out, key, Value::Object(d));
        }
    }
    Ok(Value::Object(out))
}

/// `getOwnPropertyNames` (magic 0) and `getOwnPropertySymbols` (1).
fn own_names(vm: &mut Vm, args: Args) -> Res {
    let symbols = vm.magic(&args) == 1;
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    let mut out = Vec::new();
    for key in vm.own_keys(o) {
        if key.is_symbol() == symbols {
            out.push(vm.key_value(key));
        }
    }
    Ok(Value::Object(vm.array(out)))
}

/// `keys` (magic 0), `values` (1) and `entries` (2).
fn keys(vm: &mut Vm, args: Args) -> Res {
    let what = vm.magic(&args);
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    let mut out = Vec::new();
    // The plain case without running anything: nothing but data.
    for (key, v) in vm.own_enumerable(o)? {
        out.push(match what {
            0 => vm.key_value(key),
            1 => v,
            _ => {
                let k = vm.key_value(key);
                Value::Object(vm.array(alloc::vec![k, v]))
            }
        });
    }
    Ok(Value::Object(vm.array(out)))
}

fn get_prototype_of(vm: &mut Vm, args: Args) -> Res {
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    Ok(vm.heap.obj(o).proto.map_or(Value::Null, Value::Object))
}

fn set_prototype_of(vm: &mut Vm, args: Args) -> Res {
    let target = vm.arg(&args, 0);
    if target.is_nullish() {
        return vm.type_error("Object.setPrototypeOf needs an object");
    }
    let proto = match vm.arg(&args, 1) {
        Value::Object(p) => Some(p),
        Value::Null => None,
        _ => return vm.type_error("a prototype must be an object or null"),
    };
    if let Value::Object(o) = target
        && !vm.set_prototype(o, proto)
    {
        return vm.type_error("the prototype of this object cannot be changed");
    }
    Ok(target)
}

fn assign(vm: &mut Vm, args: Args) -> Res {
    let target = vm.arg(&args, 0);
    let to = vm.to_object(target)?;
    for source in vm.args_from(&args, 1) {
        if source.is_nullish() {
            continue;
        }
        let from = vm.to_object(source)?;
        for key in vm.own_keys(from) {
            if let Some(p) = vm.get_own(from, key)
                && p.enumerable()
            {
                let v = vm.get_from(from, key, Value::Object(from))?;
                vm.set(Value::Object(to), key, v, true)?;
            }
        }
    }
    Ok(Value::Object(to))
}

/// `freeze` (magic 0), `seal` (1), `preventExtensions` (2).
fn harden(vm: &mut Vm, args: Args) -> Res {
    let v = vm.arg(&args, 0);
    if let Value::Object(o) = v {
        match vm.magic(&args) {
            0 => vm.harden(o, true),
            1 => vm.harden(o, false),
            _ => vm.heap.obj_mut(o).extensible = false,
        }
    }
    Ok(v)
}

/// `isFrozen` (magic 0), `isSealed` (1), `isExtensible` (2).
fn is_hardened(vm: &mut Vm, args: Args) -> Res {
    let magic = vm.magic(&args);
    let Value::Object(o) = vm.arg(&args, 0) else {
        return Ok(Value::Bool(magic != 2));
    };
    Ok(Value::Bool(match magic {
        0 => vm.is_hardened(o, true),
        1 => vm.is_hardened(o, false),
        _ => vm.heap.obj(o).extensible,
    }))
}

fn is(vm: &mut Vm, args: Args) -> Res {
    let (x, y) = (vm.arg(&args, 0), vm.arg(&args, 1));
    Ok(Value::Bool(vm.same_value(x, y, false)))
}

fn from_entries(vm: &mut Vm, args: Args) -> Res {
    let iterable = vm.arg(&args, 0);
    if iterable.is_nullish() {
        return vm.type_error("Object.fromEntries needs something to walk");
    }
    let o = vm.object();
    vm.iterate(iterable, |vm, entry| {
        if !entry.is_object() {
            return vm.type_error("an entry is not an object");
        }
        let k = vm.get(entry, Key::Index(0))?;
        let v = vm.get(entry, Key::Index(1))?;
        let key = vm.to_key(k)?;
        vm.put(o, key, v);
        Ok(true)
    })?;
    Ok(Value::Object(o))
}

fn has_own(vm: &mut Vm, args: Args) -> Res {
    let o = vm.arg(&args, 0);
    let o = vm.to_object(o)?;
    let key = vm.arg(&args, 1);
    let key = vm.to_key(key)?;
    Ok(Value::Bool(vm.get_own(o, key).is_some()))
}

// ----- Object.prototype -----

fn has_own_property(vm: &mut Vm, args: Args) -> Res {
    let key = vm.arg(&args, 0);
    let key = vm.to_key(key)?;
    let o = vm.this_object(&args)?;
    Ok(Value::Bool(vm.get_own(o, key).is_some()))
}

fn is_prototype_of(vm: &mut Vm, args: Args) -> Res {
    let Value::Object(v) = vm.arg(&args, 0) else {
        return Ok(Value::Bool(false));
    };
    let o = vm.this_object(&args)?;
    let mut p = vm.heap.obj(v).proto;
    while let Some(x) = p {
        if x == o {
            return Ok(Value::Bool(true));
        }
        p = vm.heap.obj(x).proto;
    }
    Ok(Value::Bool(false))
}

fn property_is_enumerable(vm: &mut Vm, args: Args) -> Res {
    let key = vm.arg(&args, 0);
    let key = vm.to_key(key)?;
    let o = vm.this_object(&args)?;
    Ok(Value::Bool(vm.get_own(o, key).is_some_and(|p| p.enumerable())))
}

/// `Object.prototype.toString` (§20.1.3.6).
pub(crate) fn to_string(vm: &mut Vm, args: Args) -> Res {
    let tag = match args.this {
        Value::Undefined | Value::Empty => return Ok(vm.str("[object Undefined]")),
        Value::Null => return Ok(vm.str("[object Null]")),
        _ => {
            let o = vm.this_object(&args)?;
            let builtin = match &vm.heap.obj(o).kind {
                Kind::Array(_) => "Array",
                Kind::Arguments(_) => "Arguments",
                Kind::Closure(_) | Kind::Native(_) | Kind::Bound(_) => "Function",
                Kind::Error => "Error",
                Kind::Boolean(_) => "Boolean",
                Kind::Number(_) => "Number",
                Kind::Str(_) => "String",
                _ => "Object",
            };
            let tag = vm.get_from(o, Key::Sym(vm.realm.sym_to_string_tag), args.this)?;
            match tag {
                Value::Str(s) => vm.text(s),
                _ => builtin.into(),
            }
        }
    };
    Ok(vm.str(&alloc::format!("[object {tag}]")))
}

fn to_locale_string(vm: &mut Vm, args: Args) -> Res {
    let f = vm.get(args.this, Key::Atom(a::TO_STRING))?;
    vm.call(f, args.this, &[])
}

fn value_of(vm: &mut Vm, args: Args) -> Res {
    Ok(Value::Object(vm.this_object(&args)?))
}

fn proto_get(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    Ok(vm.heap.obj(o).proto.map_or(Value::Null, Value::Object))
}

fn proto_set(vm: &mut Vm, args: Args) -> Res {
    if args.this.is_nullish() {
        return vm.type_error("cannot set the prototype of undefined or null");
    }
    let proto = match vm.arg(&args, 0) {
        Value::Object(p) => Some(p),
        Value::Null => None,
        _ => return Ok(Value::Undefined),
    };
    if let Value::Object(o) = args.this
        && !vm.set_prototype(o, proto)
    {
        return vm.type_error("the prototype of this object cannot be changed");
    }
    Ok(Value::Undefined)
}

pub fn install(vm: &mut Vm) {
    let proto = vm.realm.object_proto;
    let object = vm.constructor("Object", 1, constructor, proto);
    vm.method(object, "create", 2, create);
    vm.method(object, "defineProperty", 3, define_property);
    vm.method(object, "defineProperties", 2, define_properties);
    vm.method(object, "getOwnPropertyDescriptor", 2, get_own_property_descriptor);
    vm.method(object, "getOwnPropertyDescriptors", 1, get_own_property_descriptors);
    vm.method(object, "getPrototypeOf", 1, get_prototype_of);
    vm.method(object, "setPrototypeOf", 2, set_prototype_of);
    vm.method(object, "assign", 2, assign);
    vm.method(object, "is", 2, is);
    vm.method(object, "fromEntries", 1, from_entries);
    vm.method(object, "hasOwn", 2, has_own);
    for (name, f, magic) in [
        ("getOwnPropertyNames", own_names as crate::function::NativeFn, 0),
        ("getOwnPropertySymbols", own_names, 1),
        ("keys", keys, 0),
        ("values", keys, 1),
        ("entries", keys, 2),
        ("freeze", harden, 0),
        ("seal", harden, 1),
        ("preventExtensions", harden, 2),
        ("isFrozen", is_hardened, 0),
        ("isSealed", is_hardened, 1),
        ("isExtensible", is_hardened, 2),
    ] {
        let func = vm.native_with(name, 1, f, magic, Vec::new(), false);
        vm.hidden(object, name, Value::Object(func));
    }
    vm.method(proto, "hasOwnProperty", 1, has_own_property);
    vm.method(proto, "isPrototypeOf", 1, is_prototype_of);
    vm.method(proto, "propertyIsEnumerable", 1, property_is_enumerable);
    vm.method(proto, "toString", 0, to_string);
    vm.method(proto, "toLocaleString", 0, to_locale_string);
    vm.method(proto, "valueOf", 0, value_of);
    let get = vm.native("get __proto__", 0, proto_get);
    let set = vm.native("set __proto__", 1, proto_set);
    vm.heap.obj_mut(proto).props.set(
        Key::Atom(a::PROTO),
        Prop {
            slot: Slot::Accessor(Some(get), Some(set)),
            flags: CONFIGURABLE,
        },
    );
    let _ = PLAIN;
}
