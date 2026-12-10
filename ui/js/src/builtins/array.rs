//! `Array`, `Array.prototype` and the array iterator (ECMA-262 §23.1).
//!
//! The methods work on anything with a `length` and numbered
//! properties, as the language asks; an array whose elements are all
//! in its row takes a shorter way where that is easy.

use crate::atom::a;
use crate::function::{Args, NativeFn};
use crate::object::{ArrayData, HIDDEN, Kind, Object, Prop};
use crate::value::{Key, ObjId, Value};
use crate::vm::{Res, Vm};
use alloc::vec;
use alloc::vec::Vec;

/// The largest length an array-like may have.
const MAX_LENGTH: f64 = 9_007_199_254_740_991.0;

impl Vm {
    fn index_key(&mut self, i: f64) -> Key {
        if i < 4_294_967_295.0 {
            return Key::Index(i as u32);
        }
        let text = crate::num::to_string(i);
        self.atoms.key_str(&text)
    }

    /// `o[i]`, kept alive for the native function running.
    pub(crate) fn get_at(&mut self, o: ObjId, i: f64) -> Res {
        if let Kind::Array(arr) = &self.heap.obj(o).kind
            && let Some(v) = arr.elems.get(i as usize)
            && !v.is_empty()
        {
            let v = *v;
            return Ok(self.keep(v));
        }
        let key = self.index_key(i);
        let v = self.get_from(o, key, Value::Object(o))?;
        Ok(self.keep(v))
    }

    pub(crate) fn has_at(&mut self, o: ObjId, i: f64) -> bool {
        let key = self.index_key(i);
        self.has_property(o, key)
    }

    /// `o[i] = v`, a TypeError if it cannot be written.
    pub(crate) fn set_at(&mut self, o: ObjId, i: f64, v: Value) -> Res<()> {
        let key = self.index_key(i);
        self.set(Value::Object(o), key, v, true)
    }

    fn delete_at(&mut self, o: ObjId, i: f64) -> Res<()> {
        let key = self.index_key(i);
        if !self.delete(o, key)? {
            return self.type_error("cannot delete an element");
        }
        Ok(())
    }

    fn set_length(&mut self, o: ObjId, len: f64) -> Res<()> {
        self.set(Value::Object(o), Key::Atom(a::LENGTH), Value::Number(len), true)
    }

    /// Defines `o[i]` as a plain element (`CreateDataPropertyOrThrow`).
    fn create_at(&mut self, o: ObjId, i: f64, v: Value) -> Res<()> {
        let key = self.index_key(i);
        self.define_or_throw(o, key, crate::vm::Desc::data(v, crate::object::PLAIN))
    }

    /// Whether every element of the array is in its row: then the row
    /// is the whole truth about its numbered properties, as long as no
    /// code of the program runs.
    fn dense(&self, o: ObjId) -> bool {
        match &self.heap.obj(o).kind {
            Kind::Array(arr) => {
                arr.elems.len() as u32 == arr.length && arr.elems.iter().all(|v| !v.is_empty())
            }
            _ => false,
        }
    }

    /// `{value, done}` (§7.4.14).
    pub(crate) fn iter_result(&mut self, value: Value, done: bool) -> Value {
        let o = self.object();
        let props = &mut self.heap.obj_mut(o).props;
        props.insert(Key::Atom(a::VALUE), Prop::data(value, crate::object::PLAIN));
        props.insert(
            Key::Atom(a::DONE),
            Prop::data(Value::Bool(done), crate::object::PLAIN),
        );
        Value::Object(o)
    }

    pub(crate) fn is_array(&self, v: Value) -> bool {
        matches!(v, Value::Object(o) if self.heap.obj(o).is_array())
    }
}

fn need_callable(vm: &mut Vm, f: Value, what: &str) -> Res<()> {
    if vm.is_callable(f) {
        return Ok(());
    }
    let shown = vm.display(f);
    vm.type_error(&alloc::format!("{what}: {shown} is not a function"))
}

fn constructor(vm: &mut Vm, args: Args) -> Res {
    let new_target = match args.is_new() {
        true => args.new_target,
        false => Value::Object(args.callee),
    };
    let default = vm.realm.array_proto;
    let proto = vm.prototype_from(new_target, default)?;
    let all = vm.args(&args);
    let data = match all.as_slice() {
        [Value::Number(n)] => {
            let len = *n as u32;
            if f64::from(len) != *n {
                return vm.range_error("invalid array length");
            }
            ArrayData {
                elems: Vec::new(),
                length: len,
                length_writable: true,
            }
        }
        _ => ArrayData {
            length: all.len() as u32,
            elems: all,
            length_writable: true,
        },
    };
    Ok(Value::Object(vm.alloc(Object::new(Some(proto), Kind::Array(data)))))
}

fn is_array(vm: &mut Vm, args: Args) -> Res {
    let v = vm.arg(&args, 0);
    Ok(Value::Bool(vm.is_array(v)))
}

fn of(vm: &mut Vm, args: Args) -> Res {
    let all = vm.args(&args);
    Ok(Value::Object(vm.array(all)))
}

fn from(vm: &mut Vm, args: Args) -> Res {
    let items = vm.arg(&args, 0);
    let map = vm.arg(&args, 1);
    let this = vm.arg(&args, 2);
    if !map.is_undefined() {
        need_callable(vm, map, "Array.from")?;
    }
    let out = vm.array(Vec::new());
    let method = vm.get(items, Key::Sym(vm.realm.sym_iterator))?;
    if !method.is_nullish() {
        let mut i = 0.0;
        vm.iterate(items, |vm, v| {
            let v = match map.is_undefined() {
                true => v,
                false => vm.call(map, this, &[v, Value::Number(i)])?,
            };
            vm.array_push(out, v);
            i += 1.0;
            Ok(true)
        })?;
        return Ok(Value::Object(out));
    }
    let o = vm.to_object(items)?;
    let len = vm.length_of(o)?;
    let mut i = 0.0;
    while i < len {
        let v = vm.get_at(o, i)?;
        let v = match map.is_undefined() {
            true => v,
            false => vm.call(map, this, &[v, Value::Number(i)])?,
        };
        vm.array_push(out, v);
        i += 1.0;
    }
    Ok(Value::Object(out))
}

// ----- Array.prototype -----

fn at(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let i = vm.arg(&args, 0);
    let i = vm.to_integer(i)?;
    let i = if i < 0.0 { len + i } else { i };
    if i < 0.0 || i >= len {
        return Ok(Value::Undefined);
    }
    vm.get_at(o, i)
}

fn is_spreadable(vm: &mut Vm, v: Value) -> Res<bool> {
    let Value::Object(o) = v else {
        return Ok(false);
    };
    let s = vm.get_from(o, Key::Sym(vm.realm.sym_is_concat_spreadable), v)?;
    if !s.is_undefined() {
        return Ok(vm.to_boolean(s));
    }
    Ok(vm.heap.obj(o).is_array())
}

fn concat(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let out = vm.array(Vec::new());
    let mut n = 0.0;
    let mut items = vec![Value::Object(o)];
    items.extend(vm.args(&args));
    for item in items {
        if is_spreadable(vm, item)? {
            let Value::Object(e) = item else {
                continue;
            };
            let len = vm.length_of(e)?;
            if n + len > MAX_LENGTH {
                return vm.type_error("the array would be too long");
            }
            if vm.dense(e) && vm.dense(out) {
                if let Kind::Array(arr) = &vm.heap.obj(e).kind {
                    let elems = arr.elems.clone();
                    for v in elems {
                        vm.array_push(out, v);
                    }
                }
                n += len;
                continue;
            }
            let mut i = 0.0;
            while i < len {
                if vm.has_at(e, i) {
                    let v = vm.get_at(e, i)?;
                    vm.create_at(out, n, v)?;
                }
                n += 1.0;
                i += 1.0;
            }
        } else {
            vm.create_at(out, n, item)?;
            n += 1.0;
        }
    }
    vm.set_length(out, n)?;
    Ok(Value::Object(out))
}

fn copy_within(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let target = vm.arg(&args, 0);
    let mut to = vm.to_relative(target, len, 0.0)?;
    let start = vm.arg(&args, 1);
    let mut from = vm.to_relative(start, len, 0.0)?;
    let end = vm.arg(&args, 2);
    let end = vm.to_relative(end, len, len)?;
    let mut count = (end - from).min(len - to);
    let step = if from < to && to < from + count {
        from += count - 1.0;
        to += count - 1.0;
        -1.0
    } else {
        1.0
    };
    while count > 0.0 {
        if vm.has_at(o, from) {
            let v = vm.get_at(o, from)?;
            vm.set_at(o, to, v)?;
        } else {
            vm.delete_at(o, to)?;
        }
        from += step;
        to += step;
        count -= 1.0;
    }
    Ok(Value::Object(o))
}

/// `every` (magic 0), `some` (1), `forEach` (2), `map` (3), `filter`
/// (4): each calls a function for the elements in turn.
fn each(vm: &mut Vm, args: Args) -> Res {
    let magic = vm.magic(&args);
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let f = vm.arg(&args, 0);
    need_callable(vm, f, "an array method")?;
    let this = vm.arg(&args, 1);
    let out = match magic {
        3 => {
            let out = vm.array(Vec::new());
            if len > 4_294_967_295.0 {
                return vm.range_error("invalid array length");
            }
            vm.set_length(out, len)?;
            Some(out)
        }
        4 => Some(vm.array(Vec::new())),
        _ => None,
    };
    let mut i = 0.0;
    while i < len {
        if vm.has_at(o, i) {
            let v = vm.get_at(o, i)?;
            let r = vm.call(f, this, &[v, Value::Number(i), Value::Object(o)])?;
            match magic {
                0 => {
                    if !vm.to_boolean(r) {
                        return Ok(Value::Bool(false));
                    }
                }
                1 => {
                    if vm.to_boolean(r) {
                        return Ok(Value::Bool(true));
                    }
                }
                3 => {
                    if let Some(out) = out {
                        vm.create_at(out, i, r)?;
                    }
                }
                4 => {
                    if vm.to_boolean(r)
                        && let Some(out) = out
                    {
                        vm.array_push(out, v);
                    }
                }
                _ => {}
            }
        }
        i += 1.0;
    }
    Ok(match magic {
        0 => Value::Bool(true),
        1 => Value::Bool(false),
        2 => Value::Undefined,
        _ => out.map_or(Value::Undefined, Value::Object),
    })
}

/// `find` (magic 0), `findIndex` (1), `findLast` (2), `findLastIndex`
/// (3).
fn find(vm: &mut Vm, args: Args) -> Res {
    let magic = vm.magic(&args);
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let f = vm.arg(&args, 0);
    need_callable(vm, f, "an array method")?;
    let this = vm.arg(&args, 1);
    let backwards = magic >= 2;
    let mut n = 0.0;
    while n < len {
        let i = if backwards { len - 1.0 - n } else { n };
        let v = vm.get_at(o, i)?;
        let r = vm.call(f, this, &[v, Value::Number(i), Value::Object(o)])?;
        if vm.to_boolean(r) {
            return Ok(if magic % 2 == 0 { v } else { Value::Number(i) });
        }
        n += 1.0;
    }
    Ok(if magic % 2 == 0 {
        Value::Undefined
    } else {
        Value::Number(-1.0)
    })
}

fn fill(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let v = vm.arg(&args, 0);
    let start = vm.arg(&args, 1);
    let mut i = vm.to_relative(start, len, 0.0)?;
    let end = vm.arg(&args, 2);
    let end = vm.to_relative(end, len, len)?;
    while i < end {
        vm.set_at(o, i, v)?;
        i += 1.0;
    }
    Ok(Value::Object(o))
}

fn flatten(vm: &mut Vm, out: ObjId, source: ObjId, depth: f64) -> Res<()> {
    if vm.limit.passed() {
        return vm.range_error("too much recursion");
    }
    let len = vm.length_of(source)?;
    let mut i = 0.0;
    while i < len {
        if vm.has_at(source, i) {
            let v = vm.get_at(source, i)?;
            match v {
                Value::Object(inner) if depth > 0.0 && vm.is_array(v) => {
                    flatten(vm, out, inner, depth - 1.0)?;
                }
                _ => vm.array_push(out, v),
            }
        }
        i += 1.0;
    }
    Ok(())
}

fn flat(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let depth = match vm.arg(&args, 0) {
        Value::Undefined => 1.0,
        d => vm.to_integer(d)?,
    };
    let out = vm.array(Vec::new());
    flatten(vm, out, o, depth)?;
    Ok(Value::Object(out))
}

fn flat_map(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let f = vm.arg(&args, 0);
    need_callable(vm, f, "flatMap")?;
    let this = vm.arg(&args, 1);
    let out = vm.array(Vec::new());
    let mut i = 0.0;
    while i < len {
        if vm.has_at(o, i) {
            let v = vm.get_at(o, i)?;
            let r = vm.call(f, this, &[v, Value::Number(i), Value::Object(o)])?;
            match r {
                Value::Object(inner) if vm.is_array(r) => flatten(vm, out, inner, 0.0)?,
                _ => vm.array_push(out, r),
            }
        }
        i += 1.0;
    }
    Ok(Value::Object(out))
}

/// `indexOf` (magic 0), `lastIndexOf` (1), `includes` (2).
fn index_of(vm: &mut Vm, args: Args) -> Res {
    let magic = vm.magic(&args);
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let wanted = vm.arg(&args, 0);
    let missing = if magic == 2 {
        Value::Bool(false)
    } else {
        Value::Number(-1.0)
    };
    if len == 0.0 {
        return Ok(missing);
    }
    if magic == 1 {
        let mut i = match args.len() > 1 {
            true => {
                let n = vm.arg(&args, 1);
                let n = vm.to_integer(n)?;
                if n >= 0.0 { n.min(len - 1.0) } else { len + n }
            }
            false => len - 1.0,
        };
        while i >= 0.0 {
            if vm.has_at(o, i) {
                let v = vm.get_at(o, i)?;
                if vm.strict_equals(v, wanted) {
                    return Ok(Value::Number(i));
                }
            }
            i -= 1.0;
        }
        return Ok(missing);
    }
    let from = vm.arg(&args, 1);
    let mut i = vm.to_relative(from, len, 0.0)?;
    while i < len {
        if magic == 2 {
            let v = vm.get_at(o, i)?;
            if vm.same_value(v, wanted, true) {
                return Ok(Value::Bool(true));
            }
        } else if vm.has_at(o, i) {
            let v = vm.get_at(o, i)?;
            if vm.strict_equals(v, wanted) {
                return Ok(Value::Number(i));
            }
        }
        i += 1.0;
    }
    Ok(missing)
}

fn join(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    // An array inside itself is written as nothing.
    if vm.joining.contains(&o) {
        return Ok(vm.str(""));
    }
    vm.joining.push(o);
    let r = join_inner(vm, o, &args);
    vm.joining.pop();
    r
}

fn join_inner(vm: &mut Vm, o: ObjId, args: &Args) -> Res {
    let len = vm.length_of(o)?;
    let sep = match vm.arg(args, 0) {
        Value::Undefined => vec![b',' as u16],
        s => {
            let s = vm.to_str(s)?;
            vm.units(s).to_vec()
        }
    };
    let mut out: Vec<u16> = Vec::new();
    let mut i = 0.0;
    while i < len {
        if i > 0.0 {
            out.extend_from_slice(&sep);
        }
        let v = vm.get_at(o, i)?;
        if !v.is_nullish() {
            let s = vm.to_str(v)?;
            out.extend_from_slice(&vm.units(s));
        }
        i += 1.0;
    }
    Ok(Value::Str(vm.str_from(&out)))
}

fn pop(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    if vm.dense(o)
        && let Kind::Array(arr) = &mut vm.heap.obj_mut(o).kind
        && arr.length_writable
    {
        return Ok(match arr.elems.pop() {
            Some(v) => {
                arr.length -= 1;
                vm.keep(v)
            }
            None => Value::Undefined,
        });
    }
    let len = vm.length_of(o)?;
    if len == 0.0 {
        vm.set_length(o, 0.0)?;
        return Ok(Value::Undefined);
    }
    let v = vm.get_at(o, len - 1.0)?;
    vm.delete_at(o, len - 1.0)?;
    vm.set_length(o, len - 1.0)?;
    Ok(v)
}

fn push(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let items = vm.args(&args);
    let obj = vm.heap.obj(o);
    if let Kind::Array(arr) = &obj.kind
        && arr.length_writable
        && obj.extensible
        && arr.elems.len() as u32 == arr.length
        && arr.length as usize + items.len() < u32::MAX as usize
    {
        for v in items {
            vm.array_push(o, v);
        }
        return Ok(match &vm.heap.obj(o).kind {
            Kind::Array(arr) => Value::from(arr.length),
            _ => Value::Undefined,
        });
    }
    let mut len = vm.length_of(o)?;
    if len + items.len() as f64 > MAX_LENGTH {
        return vm.type_error("the array would be too long");
    }
    for v in items {
        vm.set_at(o, len, v)?;
        len += 1.0;
    }
    vm.set_length(o, len)?;
    Ok(Value::Number(len))
}

/// `reduce` (magic 0) and `reduceRight` (1).
fn reduce(vm: &mut Vm, args: Args) -> Res {
    let backwards = vm.magic(&args) == 1;
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let f = vm.arg(&args, 0);
    need_callable(vm, f, "reduce")?;
    let mut n = 0.0;
    let mut acc = None;
    if args.len() >= 2 {
        acc = Some(vm.arg(&args, 1));
    }
    while n < len {
        let i = if backwards { len - 1.0 - n } else { n };
        n += 1.0;
        if !vm.has_at(o, i) {
            continue;
        }
        let v = vm.get_at(o, i)?;
        acc = Some(match acc {
            None => v,
            Some(acc) => vm.call(
                f,
                Value::Undefined,
                &[acc, v, Value::Number(i), Value::Object(o)],
            )?,
        });
    }
    match acc {
        Some(v) => Ok(v),
        None => vm.type_error("reduce of an empty array with no first value"),
    }
}

fn reverse(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    if vm.dense(o)
        && let Kind::Array(arr) = &mut vm.heap.obj_mut(o).kind
    {
        arr.elems.reverse();
        return Ok(Value::Object(o));
    }
    let len = vm.length_of(o)?;
    let mut lower = 0.0;
    while lower < (len / 2.0).floor() {
        let upper = len - 1.0 - lower;
        let has_lower = vm.has_at(o, lower);
        let low = match has_lower {
            true => vm.get_at(o, lower)?,
            false => Value::Undefined,
        };
        let has_upper = vm.has_at(o, upper);
        let up = match has_upper {
            true => vm.get_at(o, upper)?,
            false => Value::Undefined,
        };
        match has_upper {
            true => vm.set_at(o, lower, up)?,
            false => vm.delete_at(o, lower)?,
        }
        match has_lower {
            true => vm.set_at(o, upper, low)?,
            false => vm.delete_at(o, upper)?,
        }
        lower += 1.0;
    }
    Ok(Value::Object(o))
}

fn shift(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    if vm.dense(o)
        && let Kind::Array(arr) = &mut vm.heap.obj_mut(o).kind
        && arr.length_writable
    {
        if arr.elems.is_empty() {
            return Ok(Value::Undefined);
        }
        let v = arr.elems.remove(0);
        arr.length -= 1;
        return Ok(vm.keep(v));
    }
    let len = vm.length_of(o)?;
    if len == 0.0 {
        vm.set_length(o, 0.0)?;
        return Ok(Value::Undefined);
    }
    let first = vm.get_at(o, 0.0)?;
    let mut i = 1.0;
    while i < len {
        if vm.has_at(o, i) {
            let v = vm.get_at(o, i)?;
            vm.set_at(o, i - 1.0, v)?;
        } else {
            vm.delete_at(o, i - 1.0)?;
        }
        i += 1.0;
    }
    vm.delete_at(o, len - 1.0)?;
    vm.set_length(o, len - 1.0)?;
    Ok(first)
}

fn slice(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let start = vm.arg(&args, 0);
    let mut i = vm.to_relative(start, len, 0.0)?;
    let end = vm.arg(&args, 1);
    let end = vm.to_relative(end, len, len)?;
    if vm.dense(o)
        && let Kind::Array(arr) = &vm.heap.obj(o).kind
    {
        let (from, to) = (i as usize, (end as usize).min(arr.elems.len()));
        let part = arr.elems.get(from..to.max(from)).unwrap_or(&[]).to_vec();
        return Ok(Value::Object(vm.array(part)));
    }
    let out = vm.array(Vec::new());
    let mut n = 0.0;
    while i < end {
        if vm.has_at(o, i) {
            let v = vm.get_at(o, i)?;
            vm.create_at(out, n, v)?;
        }
        i += 1.0;
        n += 1.0;
    }
    vm.set_length(out, n)?;
    Ok(Value::Object(out))
}

/// Sorts values the way `sort` does (§23.1.3.30.2): `undefined` last,
/// the rest by the function given or as strings. A merge sort, so
/// that a function that contradicts itself cannot break anything.
fn sort_values(vm: &mut Vm, values: Vec<Value>, compare: Value) -> Res<Vec<Value>> {
    let (mut defined, undefined): (Vec<Value>, Vec<Value>) =
        values.into_iter().partition(|v| !v.is_undefined());
    // As strings: each is turned into its string once.
    let mut keys: Vec<alloc::rc::Rc<[u16]>> = Vec::new();
    if compare.is_undefined() {
        for v in &defined {
            let s = vm.to_str(*v)?;
            keys.push(vm.units(s));
        }
    }
    let mut order: Vec<usize> = (0..defined.len()).collect();
    let mut spare = order.clone();
    let n = order.len();
    let mut width = 1;
    while width < n {
        let mut start = 0;
        while start < n {
            let mid = (start + width).min(n);
            let end = (start + 2 * width).min(n);
            let (mut l, mut r, mut k) = (start, mid, start);
            while l < mid && r < end {
                let (x, y) = (order[l], order[r]);
                let after = if compare.is_undefined() {
                    keys[x] > keys[y]
                } else {
                    let c = vm.call(compare, Value::Undefined, &[defined[x], defined[y]])?;
                    vm.to_number(c)? > 0.0
                };
                if after {
                    spare[k] = y;
                    r += 1;
                } else {
                    spare[k] = x;
                    l += 1;
                }
                k += 1;
            }
            while l < mid {
                spare[k] = order[l];
                l += 1;
                k += 1;
            }
            while r < end {
                spare[k] = order[r];
                r += 1;
                k += 1;
            }
            start += 2 * width;
        }
        core::mem::swap(&mut order, &mut spare);
        width *= 2;
    }
    let mut out: Vec<Value> = order.iter().map(|&i| defined[i]).collect();
    defined.clear();
    out.extend(undefined);
    Ok(out)
}

/// `sort` (magic 0) and `toSorted` (1).
fn sort(vm: &mut Vm, args: Args) -> Res {
    let copy = vm.magic(&args) == 1;
    let compare = vm.arg(&args, 0);
    if !compare.is_undefined() {
        need_callable(vm, compare, "sort")?;
    }
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let mut values = Vec::new();
    let mut i = 0.0;
    while i < len {
        if copy || vm.has_at(o, i) {
            values.push(vm.get_at(o, i)?);
        }
        i += 1.0;
    }
    let sorted = sort_values(vm, values, compare)?;
    if copy {
        return Ok(Value::Object(vm.array(sorted)));
    }
    let count = sorted.len() as f64;
    for (i, v) in sorted.into_iter().enumerate() {
        vm.set_at(o, i as f64, v)?;
    }
    // What were holes are holes at the end.
    let mut i = count;
    while i < len {
        if vm.has_at(o, i) {
            vm.delete_at(o, i)?;
        }
        i += 1.0;
    }
    Ok(Value::Object(o))
}

fn splice(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let start = vm.arg(&args, 0);
    let start = vm.to_relative(start, len, 0.0)?;
    let count = match args.len() {
        0 => 0.0,
        1 => len - start,
        _ => {
            let c = vm.arg(&args, 1);
            vm.to_integer(c)?.clamp(0.0, len - start)
        }
    };
    let items = vm.args_from(&args, 2);
    let added = items.len() as f64;
    if len + added - count > MAX_LENGTH {
        return vm.type_error("the array would be too long");
    }
    if vm.dense(o)
        && let Kind::Array(arr) = &mut vm.heap.obj_mut(o).kind
        && arr.length_writable
        && len + added - count < 4_294_967_295.0
    {
        let (from, to) = (start as usize, (start + count) as usize);
        let removed: Vec<Value> = arr.elems.splice(from..to, items).collect();
        arr.length = arr.elems.len() as u32;
        return Ok(Value::Object(vm.array(removed)));
    }
    let removed = vm.array(Vec::new());
    let mut i = 0.0;
    while i < count {
        if vm.has_at(o, start + i) {
            let v = vm.get_at(o, start + i)?;
            vm.create_at(removed, i, v)?;
        }
        i += 1.0;
    }
    vm.set_length(removed, count)?;
    if added < count {
        let mut i = start;
        while i < len - count {
            if vm.has_at(o, i + count) {
                let v = vm.get_at(o, i + count)?;
                vm.set_at(o, i + added, v)?;
            } else {
                vm.delete_at(o, i + added)?;
            }
            i += 1.0;
        }
        let mut i = len;
        while i > len - count + added {
            vm.delete_at(o, i - 1.0)?;
            i -= 1.0;
        }
    } else if added > count {
        let mut i = len - count;
        while i > start {
            if vm.has_at(o, i + count - 1.0) {
                let v = vm.get_at(o, i + count - 1.0)?;
                vm.set_at(o, i + added - 1.0, v)?;
            } else {
                vm.delete_at(o, i + added - 1.0)?;
            }
            i -= 1.0;
        }
    }
    for (i, v) in items.into_iter().enumerate() {
        vm.set_at(o, start + i as f64, v)?;
    }
    vm.set_length(o, len - count + added)?;
    Ok(Value::Object(removed))
}

fn to_string(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let f = vm.get_from(o, Key::Atom(a::JOIN), Value::Object(o))?;
    if vm.is_callable(f) {
        return vm.call(f, Value::Object(o), &[]);
    }
    super::object::to_string(vm, args)
}

fn unshift(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let items = vm.args(&args);
    let added = items.len() as f64;
    if added > 0.0 {
        if len + added > MAX_LENGTH {
            return vm.type_error("the array would be too long");
        }
        if vm.dense(o)
            && let Kind::Array(arr) = &mut vm.heap.obj_mut(o).kind
            && arr.length_writable
            && len + added < 4_294_967_295.0
        {
            arr.elems.splice(0..0, items);
            arr.length = arr.elems.len() as u32;
            return Ok(Value::Number(len + added));
        }
        let mut i = len;
        while i > 0.0 {
            if vm.has_at(o, i - 1.0) {
                let v = vm.get_at(o, i - 1.0)?;
                vm.set_at(o, i + added - 1.0, v)?;
            } else {
                vm.delete_at(o, i + added - 1.0)?;
            }
            i -= 1.0;
        }
        for (i, v) in items.into_iter().enumerate() {
            vm.set_at(o, i as f64, v)?;
        }
    }
    vm.set_length(o, len + added)?;
    Ok(Value::Number(len + added))
}

/// All the values of an array-like, holes as `undefined`.
fn values_of(vm: &mut Vm, o: ObjId) -> Res<Vec<Value>> {
    let len = vm.length_of(o)?;
    if len > 4_294_967_295.0 {
        return vm.range_error("invalid array length");
    }
    let mut out = Vec::with_capacity(len as usize);
    let mut i = 0.0;
    while i < len {
        out.push(vm.get_at(o, i)?);
        i += 1.0;
    }
    Ok(out)
}

fn to_reversed(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let mut values = values_of(vm, o)?;
    values.reverse();
    Ok(Value::Object(vm.array(values)))
}

fn with(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let mut values = values_of(vm, o)?;
    let len = values.len() as f64;
    let i = vm.arg(&args, 0);
    let i = vm.to_integer(i)?;
    let i = if i < 0.0 { len + i } else { i };
    if i < 0.0 || i >= len {
        return vm.range_error("the index is outside the array");
    }
    values[i as usize] = vm.arg(&args, 1);
    Ok(Value::Object(vm.array(values)))
}

fn to_spliced(vm: &mut Vm, args: Args) -> Res {
    let o = vm.this_object(&args)?;
    let len = vm.length_of(o)?;
    let start = vm.arg(&args, 0);
    let start = vm.to_relative(start, len, 0.0)?;
    let count = match args.len() {
        0 => 0.0,
        1 => len - start,
        _ => {
            let c = vm.arg(&args, 1);
            vm.to_integer(c)?.clamp(0.0, len - start)
        }
    };
    let mut values = values_of(vm, o)?;
    let items = vm.args_from(&args, 2);
    let (from, to) = (start as usize, (start + count) as usize);
    values.splice(from..to.min(values.len()), items);
    Ok(Value::Object(vm.array(values)))
}

// ----- Iterators -----

/// `keys` (magic 0), `values` (1), `entries` (2).
fn iterator(vm: &mut Vm, args: Args) -> Res {
    let gives = vm.magic(&args) as u8;
    let o = vm.this_object(&args)?;
    let proto = vm.realm.array_iterator_proto;
    let it = vm.alloc(Object::new(
        Some(proto),
        Kind::Iter {
            over: Value::Object(o),
            next: 0,
            gives,
        },
    ));
    Ok(Value::Object(it))
}

fn iterator_next(vm: &mut Vm, args: Args) -> Res {
    let state = match args.this {
        Value::Object(it) => match &vm.heap.obj(it).kind {
            Kind::Iter { over, next, gives } => Some((it, *over, *next, *gives)),
            _ => None,
        },
        _ => None,
    };
    let Some((it, over, next, gives)) = state else {
        return vm.type_error("this is not an array iterator");
    };
    let Value::Object(o) = over else {
        return Ok(vm.iter_result(Value::Undefined, true));
    };
    let len = vm.length_of(o)?;
    if f64::from(next) >= len {
        if let Kind::Iter { over, .. } = &mut vm.heap.obj_mut(it).kind {
            *over = Value::Undefined;
        }
        return Ok(vm.iter_result(Value::Undefined, true));
    }
    if let Kind::Iter { next, .. } = &mut vm.heap.obj_mut(it).kind {
        *next += 1;
    }
    let i = f64::from(next);
    let value = match gives {
        0 => Value::Number(i),
        1 => vm.get_at(o, i)?,
        _ => {
            let v = vm.get_at(o, i)?;
            Value::Object(vm.array(vec![Value::Number(i), v]))
        }
    };
    Ok(vm.iter_result(value, false))
}

fn same(_: &mut Vm, args: Args) -> Res {
    Ok(args.this)
}

pub fn install(vm: &mut Vm) {
    let proto = vm.realm.array_proto;
    let array = vm.constructor("Array", 1, constructor, proto);
    vm.method(array, "isArray", 1, is_array);
    vm.method(array, "of", 0, of);
    vm.method(array, "from", 1, from);
    vm.method(proto, "at", 1, at);
    vm.method(proto, "concat", 1, concat);
    vm.method(proto, "copyWithin", 2, copy_within);
    vm.method(proto, "fill", 1, fill);
    vm.method(proto, "flat", 0, flat);
    vm.method(proto, "flatMap", 1, flat_map);
    vm.method(proto, "join", 1, join);
    vm.method(proto, "pop", 0, pop);
    vm.method(proto, "push", 1, push);
    vm.method(proto, "reverse", 0, reverse);
    vm.method(proto, "shift", 0, shift);
    vm.method(proto, "slice", 2, slice);
    vm.method(proto, "splice", 2, splice);
    vm.method(proto, "toString", 0, to_string);
    vm.method(proto, "toLocaleString", 0, to_string);
    vm.method(proto, "unshift", 1, unshift);
    vm.method(proto, "toReversed", 0, to_reversed);
    vm.method(proto, "toSpliced", 2, to_spliced);
    vm.method(proto, "with", 2, with);
    let table: [(&str, u32, NativeFn, u32); 19] = [
        ("every", 1, each, 0),
        ("some", 1, each, 1),
        ("forEach", 1, each, 2),
        ("map", 1, each, 3),
        ("filter", 1, each, 4),
        ("find", 1, find, 0),
        ("findIndex", 1, find, 1),
        ("findLast", 1, find, 2),
        ("findLastIndex", 1, find, 3),
        ("indexOf", 1, index_of, 0),
        ("lastIndexOf", 1, index_of, 1),
        ("includes", 1, index_of, 2),
        ("reduce", 1, reduce, 0),
        ("reduceRight", 1, reduce, 1),
        ("sort", 1, sort, 0),
        ("toSorted", 1, sort, 1),
        ("keys", 0, iterator, 0),
        ("values", 0, iterator, 1),
        ("entries", 0, iterator, 2),
    ];
    for (name, length, f, magic) in table {
        let func = vm.native_with(name, length, f, magic, Vec::new(), false);
        vm.hidden(proto, name, Value::Object(func));
        if name == "values" {
            vm.heap.obj_mut(proto).props.set(
                Key::Sym(vm.realm.sym_iterator),
                Prop::data(Value::Object(func), HIDDEN),
            );
            vm.realm.array_values = Some(func);
        }
    }
    // Iterators.
    let iterator_proto = vm.realm.iterator_proto;
    let sym = vm.realm.sym_iterator;
    vm.method_sym(iterator_proto, sym, "[Symbol.iterator]", 0, same);
    let array_iterator = vm.realm.array_iterator_proto;
    let next = vm.method(array_iterator, "next", 0, iterator_next);
    vm.realm.array_iterator_next = Some(next);
    let tag = vm.str("Array Iterator");
    vm.heap.obj_mut(array_iterator).props.set(
        Key::Sym(vm.realm.sym_to_string_tag),
        Prop::data(tag, crate::object::CONFIGURABLE),
    );
}
