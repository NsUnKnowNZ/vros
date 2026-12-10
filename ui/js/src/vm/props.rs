//! Reading, writing, defining and deleting properties (ECMA-262 §10.1
//! for plain objects, §10.4.2 for arrays, §10.4.3 for strings).

use super::{Res, Vm};
use crate::atom::a;
use crate::code::Callable;
use crate::object::{
    ArrayData, CONFIGURABLE, ENUMERABLE, HIDDEN, Kind, Object, PLAIN, Prop, Slot, WRITABLE,
};
use crate::value::{Key, ObjId, StrId, Value};
use alloc::vec::Vec;

/// A property as `Object.defineProperty` is given it: any part may be
/// left out (§6.2.6).
#[derive(Clone, Copy, Default, Debug)]
pub struct Desc {
    pub value: Option<Value>,
    pub get: Option<Option<ObjId>>,
    pub set: Option<Option<ObjId>>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl Desc {
    /// A data property with every attribute said.
    pub fn data(value: Value, flags: u8) -> Desc {
        Desc {
            value: Some(value),
            writable: Some(flags & WRITABLE != 0),
            enumerable: Some(flags & ENUMERABLE != 0),
            configurable: Some(flags & CONFIGURABLE != 0),
            ..Desc::default()
        }
    }

    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
}

/// How far past the end of an array's row an element may be set and
/// still be kept in the row (the gap becomes holes).
const GAP: usize = 1024;

impl Vm {
    /// One code unit of a string as a string.
    pub(crate) fn char_at(&mut self, s: StrId, i: u32) -> Value {
        let units = self.units(s);
        Value::Str(self.str_from(&units[i as usize..=i as usize]))
    }

    /// Gives a function written in JavaScript the properties every
    /// function has (`length`, `name`, and `prototype` if it can be
    /// used with `new`). Put off until something looks, since most
    /// functions are only ever called.
    pub(crate) fn ensure_fn_props(&mut self, o: ObjId) {
        let Kind::Closure(c) = &mut self.heap.obj_mut(o).kind else {
            return;
        };
        if !c.bare {
            return;
        }
        c.bare = false;
        let proto = c.proto.clone();
        let name = self.atom_value(proto.name);
        let props = &mut self.heap.obj_mut(o).props;
        props.insert(
            Key::Atom(a::LENGTH),
            Prop::data(Value::from(proto.length), CONFIGURABLE),
        );
        props.insert(Key::Atom(a::NAME), Prop::data(name, CONFIGURABLE));
        if proto.callable == Callable::Function && !proto.arrow {
            let p = self.object();
            self.heap
                .obj_mut(p)
                .props
                .insert(Key::Atom(a::CONSTRUCTOR), Prop::data(Value::Object(o), HIDDEN));
            self.heap
                .obj_mut(o)
                .props
                .insert(Key::Atom(a::PROTOTYPE), Prop::data(Value::Object(p), WRITABLE));
        }
    }

    /// The object's own property, if it has it (§10.1.5). Runs none of
    /// the program's code.
    pub fn get_own(&mut self, o: ObjId, key: Key) -> Option<Prop> {
        let obj = self.heap.obj(o);
        match (&obj.kind, key) {
            (Kind::Array(arr), Key::Index(i)) => {
                if let Some(v) = arr.elems.get(i as usize)
                    && !v.is_empty()
                {
                    return Some(Prop::data(*v, PLAIN));
                }
            }
            (Kind::Array(arr), Key::Atom(a::LENGTH)) => {
                return Some(Prop::data(
                    Value::from(arr.length),
                    if arr.length_writable { WRITABLE } else { 0 },
                ));
            }
            (Kind::Str(s), Key::Index(i)) => {
                let s = *s;
                if i < self.heap.str_len(s) {
                    let c = self.char_at(s, i);
                    return Some(Prop::data(c, ENUMERABLE));
                }
            }
            (Kind::Str(s), Key::Atom(a::LENGTH)) => {
                return Some(Prop::data(Value::from(self.heap.str_len(*s)), 0));
            }
            (Kind::Closure(c), Key::Atom(a::LENGTH | a::NAME | a::PROTOTYPE)) if c.bare => {
                self.ensure_fn_props(o);
            }
            _ => {}
        }
        self.heap.obj(o).props.get(key).copied()
    }

    /// `v[key]` for any value (§7.3.3).
    pub fn get(&mut self, v: Value, key: Key) -> Res {
        let proto = match v {
            Value::Object(o) => return self.get_from(o, key, v),
            Value::Str(s) => {
                match key {
                    Key::Index(i) if i < self.heap.str_len(s) => return Ok(self.char_at(s, i)),
                    Key::Atom(a::LENGTH) => return Ok(Value::from(self.heap.str_len(s))),
                    _ => {}
                }
                self.realm.string_proto
            }
            Value::Number(_) => self.realm.number_proto,
            Value::Bool(_) => self.realm.boolean_proto,
            Value::Sym(_) => self.realm.symbol_proto,
            Value::Big(_) => self.realm.bigint_proto,
            Value::Undefined | Value::Null | Value::Empty => {
                let what = if v.is_null() { "null" } else { "undefined" };
                let key = self.key_text(key);
                return self.type_error(&alloc::format!(
                    "cannot read properties of {what} (reading '{key}')"
                ));
            }
        };
        self.get_from(proto, key, v)
    }

    /// `o[key]`, looked up from `o` along its prototypes; a getter is
    /// called with `receiver` as `this` (§10.1.8).
    pub fn get_from(&mut self, mut o: ObjId, key: Key, receiver: Value) -> Res {
        loop {
            if let Some(p) = self.get_own(o, key) {
                return match p.slot {
                    Slot::Data(v) => Ok(v),
                    Slot::Accessor(Some(g), _) => self.call(Value::Object(g), receiver, &[]),
                    Slot::Accessor(None, _) => Ok(Value::Undefined),
                };
            }
            match self.heap.obj(o).proto {
                Some(p) => o = p,
                None => return Ok(Value::Undefined),
            }
        }
    }

    /// `o.name` for an object, by the name's text.
    pub fn get_str(&mut self, o: ObjId, name: &str) -> Res {
        let key = self.atoms.key_str(name);
        self.get_from(o, key, Value::Object(o))
    }

    pub fn has_property(&mut self, mut o: ObjId, key: Key) -> bool {
        loop {
            if self.get_own(o, key).is_some() {
                return true;
            }
            match self.heap.obj(o).proto {
                Some(p) => o = p,
                None => return false,
            }
        }
    }

    /// `target[key] = value` for any value. In strict code a write
    /// that cannot be done is a TypeError; elsewhere it is ignored.
    pub fn set(&mut self, target: Value, key: Key, value: Value, strict: bool) -> Res<()> {
        let o = match target {
            Value::Object(o) => o,
            Value::Str(_) => self.realm.string_proto,
            Value::Number(_) => self.realm.number_proto,
            Value::Bool(_) => self.realm.boolean_proto,
            Value::Sym(_) => self.realm.symbol_proto,
            Value::Big(_) => self.realm.bigint_proto,
            Value::Undefined | Value::Null | Value::Empty => {
                let what = if target.is_null() { "null" } else { "undefined" };
                let key = self.key_text(key);
                return self.type_error(&alloc::format!(
                    "cannot set properties of {what} (setting '{key}')"
                ));
            }
        };
        if !self.set_on(o, key, value, target)? && strict {
            let key = self.key_text(key);
            return self.type_error(&alloc::format!("cannot assign to property '{key}'"));
        }
        Ok(())
    }

    /// §10.1.9: whether the write was done.
    pub fn set_on(&mut self, o: ObjId, key: Key, value: Value, receiver: Value) -> Res<bool> {
        let mut holder = o;
        loop {
            match self.get_own(holder, key) {
                Some(p) => match p.slot {
                    Slot::Data(_) => {
                        if !p.writable() {
                            return Ok(false);
                        }
                        if receiver.as_object() == Some(holder) {
                            return self.put_own(holder, key, value);
                        }
                        break;
                    }
                    Slot::Accessor(_, Some(s)) => {
                        self.call(Value::Object(s), receiver, &[value])?;
                        return Ok(true);
                    }
                    Slot::Accessor(_, None) => return Ok(false),
                },
                None => match self.heap.obj(holder).proto {
                    Some(p) => holder = p,
                    None => break,
                },
            }
        }
        let Value::Object(r) = receiver else {
            return Ok(false);
        };
        match self.get_own(r, key) {
            Some(existing) => match existing.slot {
                Slot::Data(_) if existing.writable() => self.put_own(r, key, value),
                _ => Ok(false),
            },
            None => self.create_data(r, key, value),
        }
    }

    /// Gives an own data property that exists and may be written its
    /// new value.
    fn put_own(&mut self, o: ObjId, key: Key, value: Value) -> Res<bool> {
        if let Kind::Array(arr) = &mut self.heap.obj_mut(o).kind {
            match key {
                Key::Index(i) => {
                    if let Some(slot) = arr.elems.get_mut(i as usize)
                        && !slot.is_empty()
                    {
                        *slot = value;
                        return Ok(true);
                    }
                }
                Key::Atom(a::LENGTH) => {
                    let len = self.array_length_of(value)?;
                    return Ok(self.array_set_length(o, len, None));
                }
                _ => {}
            }
        }
        if let Some(p) = self.heap.obj_mut(o).props.get_mut(key) {
            p.slot = Slot::Data(value);
        }
        Ok(true)
    }

    /// The length a value is, when it is given to an array as its
    /// `length` (§10.4.2.4): a RangeError unless a whole number below
    /// 2^32.
    pub(crate) fn array_length_of(&mut self, value: Value) -> Res<u32> {
        let n = self.to_number(value)?;
        let len = super::convert::to_uint32(n);
        if f64::from(len) != n {
            return self.range_error("invalid array length");
        }
        Ok(len)
    }

    /// Sets an array's `length`, dropping the elements beyond it; false
    /// if it could not (all of it, or as far as wanted).
    pub(crate) fn array_set_length(&mut self, o: ObjId, len: u32, writable: Option<bool>) -> bool {
        let obj = self.heap.obj_mut(o);
        let Kind::Array(arr) = &mut obj.kind else {
            return false;
        };
        if len != arr.length && !arr.length_writable {
            return false;
        }
        let mut ok = true;
        let mut len = len;
        if len < arr.length {
            if (len as usize) < arr.elems.len() {
                arr.elems.truncate(len as usize);
            }
            // Elements kept as properties: from the top down, stopping
            // at one that may not be deleted.
            let mut beyond: Vec<u32> = obj
                .props
                .iter()
                .filter_map(|(k, _)| match k {
                    Key::Index(i) if i >= len => Some(i),
                    _ => None,
                })
                .collect();
            beyond.sort_unstable_by(|x, y| y.cmp(x));
            for i in beyond {
                let key = Key::Index(i);
                if obj.props.get(key).is_some_and(|p| !p.configurable()) {
                    len = i + 1;
                    ok = false;
                    break;
                }
                obj.props.remove(key);
            }
        }
        if let Kind::Array(arr) = &mut obj.kind {
            arr.length = len;
            if writable == Some(false) {
                arr.length_writable = false;
            }
        }
        ok
    }

    /// Puts a property the object does not have yet in its place.
    fn store_new(&mut self, o: ObjId, key: Key, prop: Prop) {
        self.ensure_fn_props(o);
        let obj = self.heap.obj_mut(o);
        if let (Kind::Array(arr), Key::Index(i)) = (&mut obj.kind, key) {
            let i = i as usize;
            if i as u32 >= arr.length {
                arr.length = i as u32 + 1;
            }
            if let (Slot::Data(v), PLAIN) = (prop.slot, prop.flags)
                && i <= arr.elems.len() + GAP
            {
                if i >= arr.elems.len() {
                    arr.elems.resize(i + 1, Value::Empty);
                }
                arr.elems[i] = v;
                return;
            }
        }
        obj.props.insert(key, prop);
    }

    /// `CreateDataProperty` (§7.3.5) for a property the object does
    /// not have: false if the object takes no new properties.
    pub(crate) fn create_data(&mut self, o: ObjId, key: Key, value: Value) -> Res<bool> {
        let obj = self.heap.obj(o);
        if !obj.extensible {
            return Ok(false);
        }
        if let (Kind::Array(arr), Key::Index(i)) = (&obj.kind, key)
            && i >= arr.length
            && !arr.length_writable
        {
            return Ok(false);
        }
        self.store_new(o, key, Prop::data(value, PLAIN));
        Ok(true)
    }

    /// Defines or replaces an own data property that can be written,
    /// listed and changed, as an object or array literal does. For
    /// objects the engine has just made.
    pub fn put(&mut self, o: ObjId, key: Key, value: Value) {
        let _ = self.define_own(o, key, Desc::data(value, PLAIN));
    }

    pub fn put_str(&mut self, o: ObjId, name: &str, value: Value) {
        let key = self.atoms.key_str(name);
        self.put(o, key, value);
    }

    /// §10.1.6.3: defines or changes an own property; false if the
    /// property that is there does not allow the change.
    pub fn define_own(&mut self, o: ObjId, key: Key, d: Desc) -> Res<bool> {
        if key == Key::Atom(a::LENGTH) && self.heap.obj(o).is_array() {
            return self.array_define_length(o, d);
        }
        let Some(cur) = self.get_own(o, key) else {
            let obj = self.heap.obj(o);
            if !obj.extensible {
                return Ok(false);
            }
            if let (Kind::Array(arr), Key::Index(i)) = (&obj.kind, key)
                && i >= arr.length
                && !arr.length_writable
            {
                return Ok(false);
            }
            let mut flags = 0;
            if d.enumerable == Some(true) {
                flags |= ENUMERABLE;
            }
            if d.configurable == Some(true) {
                flags |= CONFIGURABLE;
            }
            let prop = if d.is_accessor() {
                Prop {
                    slot: Slot::Accessor(d.get.flatten(), d.set.flatten()),
                    flags,
                }
            } else {
                if d.writable == Some(true) {
                    flags |= WRITABLE;
                }
                Prop::data(d.value.unwrap_or(Value::Undefined), flags)
            };
            self.store_new(o, key, prop);
            return Ok(true);
        };
        let cur_accessor = matches!(cur.slot, Slot::Accessor(..));
        if !cur.configurable() {
            if d.configurable == Some(true) {
                return Ok(false);
            }
            if d.enumerable.is_some_and(|e| e != cur.enumerable()) {
                return Ok(false);
            }
            if d.is_accessor() || d.is_data() {
                if d.is_accessor() != cur_accessor {
                    return Ok(false);
                }
                match cur.slot {
                    Slot::Accessor(g, s) => {
                        if d.get.is_some_and(|x| x != g) || d.set.is_some_and(|x| x != s) {
                            return Ok(false);
                        }
                    }
                    Slot::Data(v) => {
                        if !cur.writable() {
                            if d.writable == Some(true) {
                                return Ok(false);
                            }
                            if let Some(new) = d.value
                                && !self.same_value(new, v, false)
                            {
                                return Ok(false);
                            }
                        }
                    }
                }
            }
        }
        let mut flags = cur.flags;
        let mut set = |bit: u8, to: Option<bool>| match to {
            Some(true) => flags |= bit,
            Some(false) => flags &= !bit,
            None => {}
        };
        set(ENUMERABLE, d.enumerable);
        set(CONFIGURABLE, d.configurable);
        let slot = if d.is_accessor() {
            flags &= !WRITABLE;
            let (g, s) = match cur.slot {
                Slot::Accessor(g, s) => (g, s),
                Slot::Data(_) => (None, None),
            };
            Slot::Accessor(d.get.unwrap_or(g), d.set.unwrap_or(s))
        } else if d.is_data() {
            if cur_accessor {
                flags &= !WRITABLE;
            }
            match d.writable {
                Some(true) => flags |= WRITABLE,
                Some(false) => flags &= !WRITABLE,
                None => {}
            }
            let old = match cur.slot {
                Slot::Data(v) => v,
                Slot::Accessor(..) => Value::Undefined,
            };
            Slot::Data(d.value.unwrap_or(old))
        } else {
            cur.slot
        };
        let prop = Prop { slot, flags };
        let obj = self.heap.obj_mut(o);
        if let (Kind::Array(arr), Key::Index(i)) = (&mut obj.kind, key) {
            let i = i as usize;
            let in_row = arr.elems.get(i).is_some_and(|v| !v.is_empty());
            match (prop.slot, prop.flags) {
                (Slot::Data(v), PLAIN) if in_row => {
                    arr.elems[i] = v;
                    return Ok(true);
                }
                _ if in_row => {
                    // No longer a plain element: it moves out of the
                    // row.
                    arr.elems[i] = Value::Empty;
                    obj.props.insert(key, prop);
                    return Ok(true);
                }
                _ => {}
            }
        }
        obj.props.set(key, prop);
        Ok(true)
    }

    fn array_define_length(&mut self, o: ObjId, d: Desc) -> Res<bool> {
        if d.is_accessor() || d.configurable == Some(true) || d.enumerable == Some(true) {
            return Ok(false);
        }
        let Kind::Array(ArrayData {
            length,
            length_writable,
            ..
        }) = self.heap.obj(o).kind
        else {
            return Ok(false);
        };
        let len = match d.value {
            Some(v) => {
                // Converted twice, as the specification says (§10.4.2.4).
                let len = self.to_uint32(v)?;
                let n = self.to_number(v)?;
                if f64::from(len) != n {
                    return self.range_error("invalid array length");
                }
                len
            }
            None => length,
        };
        if !length_writable && d.writable == Some(true) {
            return Ok(false);
        }
        Ok(self.array_set_length(o, len, d.writable))
    }

    /// §10.1.10: false if the property is there to stay.
    pub fn delete(&mut self, o: ObjId, key: Key) -> Res<bool> {
        self.ensure_fn_props(o);
        let Some(p) = self.get_own(o, key) else {
            return Ok(true);
        };
        if !p.configurable() {
            return Ok(false);
        }
        let obj = self.heap.obj_mut(o);
        if let (Kind::Array(arr), Key::Index(i)) = (&mut obj.kind, key)
            && let Some(slot) = arr.elems.get_mut(i as usize)
            && !slot.is_empty()
        {
            *slot = Value::Empty;
            return Ok(true);
        }
        obj.props.remove(key);
        Ok(true)
    }

    /// The object's own keys in the order the language gives them
    /// (§10.1.11): indices rising, then names, then symbols.
    pub fn own_keys(&mut self, o: ObjId) -> Vec<Key> {
        self.ensure_fn_props(o);
        let obj = self.heap.obj(o);
        let mut keys = Vec::new();
        let mut special = false;
        match &obj.kind {
            Kind::Array(arr) => {
                special = true;
                keys.extend(
                    arr.elems
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| !v.is_empty())
                        .map(|(i, _)| Key::Index(i as u32)),
                );
            }
            Kind::Str(s) => {
                special = true;
                keys.extend((0..self.heap.str_len(*s)).map(Key::Index));
            }
            _ => {}
        }
        let row = keys.len();
        obj.props.keys(&mut keys);
        if special {
            // The row's indices and the properties' indices together,
            // then `length` before the other names.
            let names = keys[row..]
                .iter()
                .position(|k| !matches!(k, Key::Index(_)))
                .map_or(keys.len(), |i| row + i);
            if names > row && row > 0 {
                keys[..names].sort_unstable();
            }
            keys.insert(names, Key::Atom(a::LENGTH));
        }
        keys
    }

    // ----- Arrays -----

    /// A new array of these values.
    pub fn array(&mut self, elems: Vec<Value>) -> ObjId {
        let proto = self.realm.array_proto;
        let length = elems.len() as u32;
        self.alloc(Object::new(
            Some(proto),
            Kind::Array(ArrayData {
                elems,
                length,
                length_writable: true,
            }),
        ))
    }

    /// Appends to an array the engine itself is building.
    pub(crate) fn array_push(&mut self, o: ObjId, v: Value) {
        if let Kind::Array(arr) = &mut self.heap.obj_mut(o).kind {
            if arr.elems.len() as u32 == arr.length {
                arr.elems.push(v);
                arr.length += 1;
                return;
            }
            let i = arr.length;
            self.store_new(o, Key::Index(i), Prop::data(v, PLAIN));
        }
    }

    /// `ToLength(o.length)`.
    pub fn length_of(&mut self, o: ObjId) -> Res<f64> {
        if let Kind::Array(arr) = &self.heap.obj(o).kind {
            return Ok(f64::from(arr.length));
        }
        let len = self.get_from(o, Key::Atom(a::LENGTH), Value::Object(o))?;
        self.to_length(len)
    }

    /// The values of an array-like object, as a Rust vector
    /// (`CreateListFromArrayLike`, §7.3.19).
    pub fn list_from(&mut self, v: Value) -> Res<Vec<Value>> {
        let Value::Object(o) = v else {
            return self.type_error("not an object where a list of values was expected");
        };
        if let Kind::Array(arr) = &self.heap.obj(o).kind
            && arr.elems.len() as u32 == arr.length
            && arr.elems.iter().all(|v| !v.is_empty())
        {
            return Ok(arr.elems.clone());
        }
        let len = self.length_of(o)?;
        let mut out = Vec::new();
        let mut i = 0.0;
        while i < len {
            let key = self.to_key(Value::Number(i))?;
            let v = self.get_from(o, key, v)?;
            out.push(self.keep(v));
            i += 1.0;
        }
        Ok(out)
    }
}
