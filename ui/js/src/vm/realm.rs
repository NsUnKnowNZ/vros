//! The standard objects every program starts with (ECMA-262 §9.3): the
//! ones the engine itself must find quickly are kept here by name, the
//! rest hang off the global object.

use super::Vm;
use crate::atom::{Atoms, a};
use crate::function::{Native, NativeFn};
use crate::heap::Heap;
use crate::object::{HIDDEN, Kind, Object, Prop, Slot};
use crate::value::{Key, ObjId, SymId, Value};
use alloc::rc::Rc;
use alloc::vec::Vec;

macro_rules! realm {
    (objects { $($obj:ident,)* } symbols { $($sym:ident = $text:expr,)* }) => {
        pub struct Realm {
            $(pub $obj: ObjId,)*
            $(pub $sym: SymId,)*
            /// `Array.prototype.values` and the array iterator's `next`
            /// as they were made: while both are still in place, an
            /// array is walked without calling either.
            pub array_values: Option<ObjId>,
            pub array_iterator_next: Option<ObjId>,
        }

        impl Realm {
            /// The objects themselves, with nothing in them yet.
            pub(crate) fn bare(heap: &mut Heap, _atoms: &mut Atoms) -> Realm {
                $(let $obj = heap.alloc_object(Object::new(None, Kind::Plain));)*
                $(let $sym = heap.alloc_symbol(Some($text.encode_utf16().collect::<Rc<[u16]>>()));)*
                Realm { $($obj,)* $($sym,)* array_values: None, array_iterator_next: None }
            }

            pub(crate) fn mark(&self, heap: &mut Heap) {
                $(heap.mark_object(self.$obj);)*
                $(heap.mark(Value::Sym(self.$sym));)*
            }
        }
    };
}

realm! {
    objects {
        global,
        object_proto,
        function_proto,
        array_proto,
        string_proto,
        number_proto,
        boolean_proto,
        symbol_proto,
        bigint_proto,
        error_proto,
        type_error_proto,
        range_error_proto,
        reference_error_proto,
        syntax_error_proto,
        eval_error_proto,
        uri_error_proto,
        iterator_proto,
        array_iterator_proto,
        string_iterator_proto,
    }
    symbols {
        sym_iterator = "Symbol.iterator",
        sym_async_iterator = "Symbol.asyncIterator",
        sym_has_instance = "Symbol.hasInstance",
        sym_to_primitive = "Symbol.toPrimitive",
        sym_to_string_tag = "Symbol.toStringTag",
        sym_unscopables = "Symbol.unscopables",
        sym_species = "Symbol.species",
        sym_is_concat_spreadable = "Symbol.isConcatSpreadable",
        sym_match = "Symbol.match",
        sym_match_all = "Symbol.matchAll",
        sym_replace = "Symbol.replace",
        sym_search = "Symbol.search",
        sym_split = "Symbol.split",
    }
}

impl Vm {
    /// A native function object.
    pub fn native(&mut self, name: &str, length: u32, f: NativeFn) -> ObjId {
        self.native_with(name, length, f, 0, Vec::new(), false)
    }

    pub fn native_with(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        magic: u32,
        captures: Vec<Value>,
        constructor: bool,
    ) -> ObjId {
        let proto = self.realm.function_proto;
        let o = self.alloc(Object::new(
            Some(proto),
            Kind::Native(Native {
                f,
                constructor,
                magic,
                captures,
            }),
        ));
        let name = self.str(name);
        let props = &mut self.heap.obj_mut(o).props;
        // Not writable, not enumerable, configurable (§20.2.4).
        props.insert(
            Key::Atom(a::LENGTH),
            Prop::data(Value::from(length), crate::object::CONFIGURABLE),
        );
        props.insert(
            Key::Atom(a::NAME),
            Prop::data(name, crate::object::CONFIGURABLE),
        );
        o
    }

    /// Gives `on` a method.
    pub fn method(&mut self, on: ObjId, name: &str, length: u32, f: NativeFn) -> ObjId {
        let func = self.native(name, length, f);
        let key = self.atoms.key_str(name);
        self.heap
            .obj_mut(on)
            .props
            .set(key, Prop::data(Value::Object(func), HIDDEN));
        func
    }

    /// Gives `on` a method under a symbol; `name` is what the function
    /// calls itself (`[Symbol.iterator]`).
    pub fn method_sym(&mut self, on: ObjId, sym: SymId, name: &str, length: u32, f: NativeFn) -> ObjId {
        let func = self.native(name, length, f);
        self.heap
            .obj_mut(on)
            .props
            .set(Key::Sym(sym), Prop::data(Value::Object(func), HIDDEN));
        func
    }

    /// Gives `on` a property read through a native getter.
    pub fn getter(&mut self, on: ObjId, name: &str, f: NativeFn) {
        let func = self.native(&alloc::format!("get {name}"), 0, f);
        let key = self.atoms.key_str(name);
        self.heap.obj_mut(on).props.set(
            key,
            Prop {
                slot: Slot::Accessor(Some(func), None),
                flags: crate::object::CONFIGURABLE,
            },
        );
    }

    /// Gives `on` a data property that is not listed.
    pub fn hidden(&mut self, on: ObjId, name: &str, value: Value) {
        let key = self.atoms.key_str(name);
        self.heap
            .obj_mut(on)
            .props
            .set(key, Prop::data(value, HIDDEN));
    }

    /// Gives `on` a property that cannot be changed (`Math.PI`).
    pub fn constant(&mut self, on: ObjId, name: &str, value: Value) {
        let key = self.atoms.key_str(name);
        self.heap.obj_mut(on).props.set(key, Prop::data(value, 0));
    }

    /// A constructor function whose `prototype` is `proto`, known to
    /// the global object under `name`.
    pub fn constructor(&mut self, name: &str, length: u32, f: NativeFn, proto: ObjId) -> ObjId {
        let func = self.native_with(name, length, f, 0, Vec::new(), true);
        self.heap.obj_mut(func).props.set(
            Key::Atom(a::PROTOTYPE),
            Prop::data(Value::Object(proto), 0),
        );
        self.heap.obj_mut(proto).props.set(
            Key::Atom(a::CONSTRUCTOR),
            Prop::data(Value::Object(func), HIDDEN),
        );
        let global = self.realm.global;
        self.hidden(global, name, Value::Object(func));
        func
    }
}

/// Fills the bare objects in.
pub(crate) fn fill(vm: &mut Vm) {
    let r = &vm.realm;
    let object_proto = r.object_proto;
    let function_proto = r.function_proto;
    let error_proto = r.error_proto;
    let iterator_proto = r.iterator_proto;
    for (o, proto) in [
        (r.global, object_proto),
        (r.function_proto, object_proto),
        (r.array_proto, object_proto),
        (r.string_proto, object_proto),
        (r.number_proto, object_proto),
        (r.boolean_proto, object_proto),
        (r.symbol_proto, object_proto),
        (r.bigint_proto, object_proto),
        (r.error_proto, object_proto),
        (r.type_error_proto, error_proto),
        (r.range_error_proto, error_proto),
        (r.reference_error_proto, error_proto),
        (r.syntax_error_proto, error_proto),
        (r.eval_error_proto, error_proto),
        (r.uri_error_proto, error_proto),
        (r.iterator_proto, object_proto),
        (r.array_iterator_proto, iterator_proto),
        (r.string_iterator_proto, iterator_proto),
    ] {
        vm.heap.obj_mut(o).proto = Some(proto);
    }
    // `Function.prototype` is itself a function that does nothing, and
    // `Array.prototype` an array (§20.2.3, §23.1.3).
    fn nothing(_: &mut Vm, _: crate::function::Args) -> super::Res {
        Ok(Value::Undefined)
    }
    vm.heap.obj_mut(function_proto).kind = Kind::Native(Native {
        f: nothing,
        constructor: false,
        magic: 0,
        captures: Vec::new(),
    });
    let array_proto = vm.realm.array_proto;
    vm.heap.obj_mut(array_proto).kind = Kind::Array(crate::object::ArrayData {
        elems: Vec::new(),
        length: 0,
        length_writable: true,
    });
    let global = vm.realm.global;
    vm.hidden(global, "globalThis", Value::Object(global));
    crate::builtins::install(vm);
}
