//! Programs run by the engine, and what they give.

use crate::vm::Vm;
use std::format;
use std::string::String;
use std::vec::Vec;

/// Runs each program in a fresh engine and compares what it gives (as
/// `String(value)`, or `!` and the error) with what is expected.
#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (source, expected) in cases {
        let mut vm = Vm::new();
        let got = match vm.eval_text(source) {
            Ok(text) => text,
            Err(e) => format!("!{e}"),
        };
        if got != *expected {
            wrong.push(format!("{source}\n    gave   {got}\n    wanted {expected}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The lines a program printed.
fn printed(source: &str) -> String {
    let mut vm = Vm::new();
    if let Err(e) = vm.eval_text(source) {
        vm.output.push(format!("!{e}"));
    }
    vm.output.join("\n")
}

#[test]
fn values_and_operators() {
    check(&[
        ("1 + 2", "3"),
        ("1 + 2 * 3 - 4 / 2", "5"),
        ("'a' + 'b' + 1", "ab1"),
        ("1 + '2'", "12"),
        ("'3' * '4'", "12"),
        ("7 % 3", "1"),
        ("2 ** 10", "1024"),
        ("-(-3)", "3"),
        ("+'12'", "12"),
        ("!0", "true"),
        ("~5", "-6"),
        ("5 & 3", "1"),
        ("5 | 3", "7"),
        ("5 ^ 3", "6"),
        ("1 << 4", "16"),
        ("-16 >> 2", "-4"),
        ("-16 >>> 28", "15"),
        ("1 < 2", "true"),
        ("'a' < 'b'", "true"),
        ("2 >= 2", "true"),
        ("1 == '1'", "true"),
        ("1 === '1'", "false"),
        ("null == undefined", "true"),
        ("null === undefined", "false"),
        ("NaN == NaN", "false"),
        ("typeof 1", "number"),
        ("typeof 'a'", "string"),
        ("typeof undefined", "undefined"),
        ("typeof null", "object"),
        ("typeof {}", "object"),
        ("typeof function(){}", "function"),
        ("typeof nothing", "undefined"),
        ("void 0", "undefined"),
        ("1, 2, 3", "3"),
        ("true ? 1 : 2", "1"),
        ("false || 'x'", "x"),
        ("0 && 'x'", "0"),
        ("null ?? 'd'", "d"),
        ("0 ?? 'd'", "0"),
        ("0.1 + 0.2", "0.30000000000000004"),
        ("1 / 0", "Infinity"),
        ("-1 / 0", "-Infinity"),
        ("0 / 0", "NaN"),
        ("1e21", "1e+21"),
        ("123456789012345680000", "123456789012345680000"),
        ("`a${1 + 1}b${'c'}`", "a2bc"),
        ("``", ""),
        ("`${1}`", "1"),
    ]);
}

#[test]
fn variables_and_scopes() {
    check(&[
        ("var a = 1; a", "1"),
        ("let a = 1; a = a + 1; a", "2"),
        ("const a = 1; a", "1"),
        ("const a = 1; a = 2", "!TypeError: assignment to the constant 'a'"),
        ("a; let a = 1", "!ReferenceError: cannot use 'a' before its declaration has run"),
        ("{ a; let a = 1 }", "!ReferenceError: cannot use 'a' before its declaration has run"),
        ("nothing", "!ReferenceError: nothing is not defined"),
        ("var a = 1; { let a = 2; } a", "1"),
        ("let a = 1; { let a = 2; a = 3; } a", "1"),
        ("var a = 1; var a = 2; a", "2"),
        ("x = 5; x", "5"),
        ("'use strict'; x = 5", "!ReferenceError: x is not defined"),
        ("var x; x", "undefined"),
        ("let x; x", "undefined"),
        ("var i = 0; i++; i++; i", "2"),
        ("var i = 5; i++", "5"),
        ("var i = 5; ++i", "6"),
        ("var i = 5; i--", "5"),
        ("var i = 5; i += 2; i *= 3; i", "21"),
        ("var s = 'a'; s += 'b'; s", "ab"),
        ("var a = null; a ??= 3; a", "3"),
        ("var a = 1; a ||= 3; a", "1"),
        ("var a = 1; a &&= 3; a", "3"),
        ("let [a, b] = [1, 2]; a + b", "3"),
        ("let {a, b: c} = {a: 1, b: 2}; a + c", "3"),
        ("let {a = 5} = {}; a", "5"),
        ("let [a, , b = 3, ...c] = [1, 2, undefined, 4, 5]; a + b + c.length", "6"),
        ("let {a, ...r} = {a: 1, b: 2, c: 3}; Object.keys(r).join()", "b,c"),
        ("var a, b; [a, b] = [1, 2]; [a, b] = [b, a]; a * 10 + b", "21"),
        ("var o = {}; ({x: o.y} = {x: 4}); o.y", "4"),
        ("let {length} = 'abc'; length", "3"),
        ("let {} = null", "!TypeError: null cannot be taken apart"),
    ]);
}

#[test]
fn functions_and_closures() {
    check(&[
        ("function f(a, b) { return a + b } f(1, 2)", "3"),
        ("f(2); function f(a) { return a * 2 }", "4"),
        ("var f = function(a) { return a * 2 }; f(4)", "8"),
        ("var f = a => a * 2; f(4)", "8"),
        ("var f = (a, b) => { return a + b }; f(4, 5)", "9"),
        ("function f() {} f()", "undefined"),
        ("function f(a, b) { return b } f(1)", "undefined"),
        ("function f(a = 3) { return a } f()", "3"),
        ("function f(a, b = a + 1) { return b } f(1)", "2"),
        ("function f(...r) { return r.length } f(1, 2, 3)", "3"),
        ("function f(a, ...r) { return r.join('-') } f(1, 2, 3)", "2-3"),
        ("function f({a, b}, [c]) { return a + b + c } f({a: 1, b: 2}, [3])", "6"),
        ("function f() { return arguments.length } f(1, 2, 3)", "3"),
        ("function f(a) { return arguments[1] } f(1, 2, 3)", "2"),
        ("function mk() { var n = 0; return function() { return ++n } } var c = mk(); c(); c()", "2"),
        ("function mk(n) { return () => n * 2 } mk(21)()", "42"),
        ("var fs = []; for (let i = 0; i < 3; i++) fs.push(() => i); fs.map(f => f()).join()", "0,1,2"),
        ("var fs = []; for (var i = 0; i < 3; i++) fs.push(() => i); fs.map(f => f()).join()", "3,3,3"),
        ("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2) } fib(20)", "6765"),
        ("var o = {f() { return this.x }, x: 7}; o.f()", "7"),
        ("var o = {x: 7, f() { return (() => this.x)() }}; o.f()", "7"),
        ("function f() { return this } f() === globalThis", "true"),
        ("function f() { 'use strict'; return this } f()", "undefined"),
        ("function f() { return typeof this } f.call(5)", "object"),
        ("function f(a, b) { return this.x + a + b } f.call({x: 1}, 2, 3)", "6"),
        ("function f(a, b) { return this.x + a + b } f.apply({x: 1}, [2, 3])", "6"),
        ("function f(a, b) { return this.x + a + b } f.bind({x: 1}, 2)(3)", "6"),
        ("(function() { return 5 })()", "5"),
        ("var f = function g() { return typeof g }; f()", "function"),
        ("function f() {} f.name", "f"),
        ("var f = function() {}; f.name", "f"),
        ("var f = () => {}; f.name", "f"),
        ("(function(a, b) {}).length", "2"),
        ("function f() { return new.target === f } new f() instanceof f", "true"),
        ("function P(x) { this.x = x } P.prototype.get = function() { return this.x }; new P(3).get()", "3"),
        ("function f() { f() } f()", "!RangeError: too much recursion"),
        ("null()", "!TypeError: null is not a function"),
        ("var o = {}; o.f()", "!TypeError: undefined is not a function"),
        ("undefined.x", "!TypeError: cannot read properties of undefined (reading 'x')"),
    ]);
}

#[test]
fn control_flow() {
    check(&[
        ("var s = 0; for (var i = 0; i < 5; i++) s += i; s", "10"),
        ("var s = 0, i = 0; while (i < 5) { s += i; i++ } s", "10"),
        ("var s = 0, i = 0; do { s += i; i++ } while (i < 5); s", "10"),
        ("var s = 0; for (var i = 0; i < 10; i++) { if (i == 3) continue; if (i == 6) break; s += i } s", "12"),
        ("var s = ''; for (var k in {a: 1, b: 2}) s += k; s", "ab"),
        ("var s = 0; for (var v of [1, 2, 3]) s += v; s", "6"),
        ("var s = ''; for (const c of 'abc') s = c + s; s", "cba"),
        ("var s = 0; for (const [a, b] of [[1, 2], [3, 4]]) s += a * b; s", "14"),
        ("var s = ''; a: for (var i = 0; i < 3; i++) { for (var j = 0; j < 3; j++) { if (j == 1) continue a; if (i == 2) break a; s += i + '' + j + ' ' } } s", "00 10 "),
        ("var x = 2, r; switch (x) { case 1: r = 'a'; break; case 2: r = 'b'; case 3: r += 'c'; break; default: r = 'd' } r", "bc"),
        ("var r; switch (9) { case 1: r = 'a'; break; default: r = 'd' } r", "d"),
        ("var r; if (0) r = 1; else if (1) r = 2; else r = 3; r", "2"),
        ("try { throw 1 } catch (e) { e + 1 }", "2"),
        ("var r = ''; try { r += 'a'; throw 0 } catch { r += 'b' } finally { r += 'c' } r", "abc"),
        ("function f() { try { return 1 } finally { 2 } } f()", "1"),
        ("function f() { try { return 1 } finally { return 2 } } f()", "2"),
        ("function f() { for (;;) { try { break } finally { return 3 } } } f()", "3"),
        ("var r = ''; for (var i = 0; i < 3; i++) { try { if (i == 1) continue; r += i } finally { r += 'f' } } r", "0ff2f"),
        ("function f() { try { throw new Error('x') } catch (e) { return e.message } } f()", "x"),
        ("try { null.x } catch (e) { e instanceof TypeError }", "true"),
        ("try { throw new RangeError('r') } catch (e) { String(e) }", "RangeError: r"),
        ("var r = 0; try { try { throw 1 } finally { r = 5 } } catch (e) { r += e } r", "6"),
        ("l: { break l; } 5", "5"),
        ("throw 5", "!5"),
        ("throw new Error('boom')", "!Error: boom"),
    ]);
}

#[test]
fn objects_and_arrays() {
    check(&[
        ("var o = {a: 1, 'b': 2, 3: 4, [1 + 1]: 5}; o.a + o.b + o[3] + o[2]", "12"),
        ("var a = 1, o = {a}; o.a", "1"),
        ("var o = {a: {b: {c: 5}}}; o.a.b.c", "5"),
        ("var o = {}; o.x = 1; o['y'] = 2; o.x + o.y", "3"),
        ("var o = {x: 1}; delete o.x; 'x' in o", "false"),
        ("'x' in {x: 1}", "true"),
        ("var o = {get x() { return 5 }, set x(v) { this.y = v }}; o.x = 3; o.x + o.y", "8"),
        ("var o = {a: 1, ...{b: 2, c: 3}}; Object.keys(o).join()", "a,b,c"),
        ("var o = {__proto__: {x: 9}}; o.x", "9"),
        ("var o = null; o?.x", "undefined"),
        ("var o = {f() { return 1 }}; o.f?.()", "1"),
        ("var o = {}; o.f?.()", "undefined"),
        ("var o = null; o?.a.b.c", "undefined"),
        ("[1, 2, 3].length", "3"),
        ("var a = [1, 2]; a[5] = 1; a.length", "6"),
        ("var a = [1, , 3]; 1 in a", "false"),
        ("[1, 2, 3].map(x => x * 2).join()", "2,4,6"),
        ("[1, 2, 3, 4].filter(x => x % 2).join()", "1,3"),
        ("[1, 2, 3].reduce((a, b) => a + b)", "6"),
        ("[3, 1, 2].sort().join()", "1,2,3"),
        ("[3, 1, 10].sort((a, b) => a - b).join()", "1,3,10"),
        ("[1, [2, [3]]].flat(Infinity).join()", "1,2,3"),
        ("[...[1, 2], ...'ab'].join()", "1,2,a,b"),
        ("Math.max ? 1 : 0", "!ReferenceError: Math is not defined"),
        ("var a = [1, 2, 3]; a.push(4); a.pop() + a.shift() + a.length", "7"),
        ("[1, 2, 3].indexOf(2)", "1"),
        ("[1, 2, 3].includes(4)", "false"),
        ("[1, 2, 3].slice(1).join()", "2,3"),
        ("var a = [1, 2, 3, 4]; a.splice(1, 2, 'x').join() + a.join()", "2,31,x,4"),
        ("Array.isArray([])", "true"),
        ("Array.from({length: 2, 0: 'a', 1: 'b'}).join()", "a,b"),
        ("Array.from('ab', c => c + c).join()", "aa,bb"),
        ("String([1, [2, 3]])", "1,2,3"),
        ("String({})", "[object Object]"),
        ("Object.keys({b: 1, a: 2, 1: 3}).join()", "1,b,a"),
        ("Object.entries({a: 1}).join()", "a,1"),
        ("var o = Object.freeze({a: 1}); o.a = 2; o.a", "1"),
        ("'use strict'; var o = Object.freeze({a: 1}); o.a = 2", "!TypeError: cannot assign to property 'a'"),
        ("Object.getOwnPropertyDescriptor({a: 1}, 'a').writable", "true"),
        ("var o = {}; Object.defineProperty(o, 'x', {get() { return 4 }}); o.x", "4"),
        ("var o = Object.create({a: 1}); o.a + ' ' + o.hasOwnProperty('a')", "1 false"),
        ("Object.getPrototypeOf([]) === Array.prototype", "true"),
        ("var [a, b] = new Set", "!ReferenceError: Set is not defined"),
    ]);
}

#[test]
fn classes() {
    check(&[
        ("class A { constructor(x) { this.x = x } get() { return this.x } } new A(3).get()", "3"),
        ("class A { static s() { return 1 } } A.s()", "1"),
        ("class A { get v() { return 2 } } new A().v", "2"),
        ("class A { f() { return 'a' } } class B extends A { f() { return super.f() + 'b' } } new B().f()", "ab"),
        ("class A { constructor(x) { this.x = x } } class B extends A { constructor() { super(5); this.y = 1 } } var b = new B; b.x + b.y", "6"),
        ("class A { constructor(x) { this.x = x } } class B extends A {} new B(7).x", "7"),
        ("class A { x = 1; y = this.x + 1 } new A().y", "2"),
        ("class A { static n = 3; static m = A.n + 1 } A.m", "4"),
        ("class A { static { A.z = 9 } } A.z", "9"),
        ("class A {} typeof A", "function"),
        ("class A {} A()", "!TypeError: a class constructor cannot be called without 'new'"),
        ("class A {} new A() instanceof A", "true"),
        ("class A {} class B extends A {} new B() instanceof A", "true"),
        ("class A { constructor() { this.n = new.target.name } } class B extends A {} new B().n", "B"),
        ("class B extends Object { constructor() { this.x = 1 } } new B", "!ReferenceError: 'this' cannot be used before super() has returned"),
        ("var A = class {}; A.name", "A"),
        ("class A { ['a' + 'b']() { return 1 } } new A().ab()", "1"),
        ("class A { f() { return () => this } } var a = new A; a.f()() === a", "true"),
        ("class A extends Array {} var a = new A; a.push(1); a.length", "1"),
        ("class E extends Error { constructor(m) { super(m); this.name = 'E' } } String(new E('x'))", "E: x"),
        ("class A { toString() { return 'A!' } } `${new A}`", "A!"),
    ]);
}

#[test]
fn printing() {
    assert_eq!(printed("print(1, 'a', [1, 2]); console.log({})"), "1 a 1,2\n[object Object]");
}
