use crate::ast::*;
use crate::parse;
use std::format;
use std::string::{String, ToString};

fn ok(src: &str) -> Program {
    parse::script(src).unwrap_or_else(|e| panic!("{src:?}: {} at {}", e.what, e.at))
}

fn bad(src: &str) {
    if parse::script(src).is_ok() {
        panic!("{src:?} was read");
    }
}

/// Reads every text of `oks` and none of `bads`; all that go the wrong
/// way are named together.
fn check(oks: &[&str], bads: &[&str]) {
    let mut wrong = std::vec::Vec::new();
    for src in oks {
        if let Err(e) = parse::script(src) {
            wrong.push(format!("not read: {src:?}: {} at {}", e.what, e.at));
        }
    }
    for src in bads {
        if parse::script(src).is_ok() {
            wrong.push(format!("read: {src:?}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

fn module_ok(src: &str) {
    parse::module(src).unwrap_or_else(|e| panic!("{src:?}: {} at {}", e.what, e.at));
}

fn module_bad(src: &str) {
    if parse::module(src).is_ok() {
        panic!("{src:?} was read");
    }
}

fn strict_bad(src: &str) {
    ok(src);
    bad(&format!("'use strict'; {src}"));
    bad(&format!("function f() {{ 'use strict'; {src} }}"));
}

fn dump(src: &str) -> String {
    format!("{:?}", ok(src).body)
}

#[test]
fn expressions() {
    check(
        &[
            "a + b * c - d / e % f ** g ** h",
            "a = b = c",
            "a ? b : c ? d : e",
            "a || b && c | d ^ e & f == g < h << i",
            "(a ?? b) || c",
            "a ?? b ?? c",
            "x = a ? b : c, y",
            "typeof a === 'x' && void 0 !== !b",
            "(-a) ** 2 === 0 || (-a) ** 2",
            "a++ + ++b - -c",
            "new A; new A(); new A.B(c); new new A()(); new (a.b()).c",
            "a.b.c[d](e, ...f)?.g?.[h]?.(i)",
            "f`a${b}c${d}`",
            "`a${`b${c}`}d`",
            "x = /re/g.test(y) / 2 / 3",
            "a = b / c / d",
            "x = a\n/re/g.source",
            "[a, , b, ...c]",
            "({a, b: c, [d]: e, 'f': g, 1: h, get i() {}, set i(v) {}, j() {}, async k() {}, *l() {}, async *m() {}, ...n})",
            "({get: 1, set: 2, async: 3, static: 4, get() {}, set() {}, async() {}})",
            "({__proto__: a, ['__proto__']: b, __proto__() {}})",
            "({if: 1, class: 2, new: 3}).if",
            "a.if.class.new",
            "delete a.b, delete a[b]",
            "x = function () {}; y = function* g() { yield; yield 1; yield* x }",
            "x = async function () { await 1; for await (a of b) ; }",
            "x = class {}; y = class A extends (B, C) {}",
            "a = b => c; d = (e, f) => { return e }; g = () => ({}); h = async i => await i",
            "a = async (b, c) => b; a = async () => {}; async(1, 2); async = 1; async\n(x)",
            "a = (b = 1, {c, d = 2}, [e, ...f], ...g) => 0",
            "a = ({b = 1}) => b; a = async ({b = 1}) => b; [{a = 1}] = b; ({a = 1} = b); ({a = 1}) => a",
            "[a, b] = [b, a]; ({a, b: [c]} = d); [a.b, c[d], ...e.f] = g; ({a: b.c, ...d.e} = f)",
            "[(a), (b.c)] = d; (a) = 1; (a.b) = 2",
            "a += 1; a.b -= 2; a[b] **= 3; a &&= b; a ||= c; a ??= d; a >>>= 1",
            "let = 1; let\nx; yield = 1; await = 2; static = 3; var let, yield, await, async, of, get, set",
            "a in b; a instanceof b; for (var i = 0 in {}) ;",
            "x = a ? b => c : d => e",
            "x = y => z => y + z",
            "0.5.toFixed(); 1..x; 1.0.x; 0x10.y",
            "a\n++b",
            "a = b\n(c)",
            "if (a) b; else c",
            "x = {}\n/foo/g",
            "a = 1n + 0xffn",
            "x = y => {}\n/foo/g",
            "import('x').then(a => a); import('x', {with: {}})",
            "({a, b} = c) => 0",
            "(a, b) => {}; (a, b,) => {}; (...a) => {}; (a, ...b) => {}",
            "x = (a, b)",
            "yield\n/1/g",
        ],
        &[
            "a +",
            "a = ",
            "(a, b) = 1",
            "a + b = 1",
            "a++ = 1",
            "++a++",
            "(a = 1) = 2",
            "({a}) = 1",
            "([a]) = 1",
            "({a = 1})",
            "f({a = 1})",
            "x = {a = 1}",
            "({a = 1}).b",
            "({a = 1}) + 1",
            "[{a = 1}].length",
            "({__proto__: a, __proto__: b})",
            "({__proto__: a, '__proto__': b})",
            "-a ** 2",
            "typeof a ** 2",
            "a ?? b || c",
            "a || b ?? c",
            "a && b ?? c",
            "a ?? b && c",
            "new a?.b()",
            "a?.b = 1",
            "a?.b++",
            "a?.`x`",
            "a?.b`x`",
            "() => {}()",
            "a => {} + 1",
            "a + b => c",
            "a\n=> b",
            "(a, b)\n=> c",
            "(a, a) => 1",
            "(a.b) => 1",
            "(a, ...b, c) => 1",
            "(...a,) => 1",
            "((a)) => 1",
            "([(a)]) => 1",
            "(a,)",
            "()",
            "(...a)",
            "async (a, a) => 1",
            "async (...a,) => 1",
            "async a\n=> 1",
            "({a b})",
            "({get a(b) {}})",
            "({set a() {}})",
            "({set a(...b) {}})",
            "({class})",
            "({a: 1} = 1) => 2",
            "[...a, b] = c",
            "[...a,] = c",
            "({...{a}} = b)",
            "({...a, b} = c)",
            "({a() {}} = b)",
            "a = 08n",
            "1 = 2",
            "this = 1",
            "new.target",
            "x = 1 +* 2",
            "`${a`",
            "`a${b}\\u{z}`",
            "/(?<a>x)/gg",
            "/x/z",
            "#a in b",
            "class A { #a; b() { return 1 + #a in this } }",
            "a.#b",
            "super.x",
            "super()",
            "import.meta",
            "new import('x')",
            "yield => {} ; function* g() { yield => 1 }",
            "function* g() { (a = yield) => 1 }",
            "async function f() { (a = await 1) => 1 }",
            "function* g(a = yield) {}",
            "async function f(a = await 1) {}",
            "async function f() { function await() {} }",
            "(function* yield() {})",
            "(async function await() {})",
            "x = {a: 1, b: 2",
            "a ? b",
            "for (let of x) ;",
            "for (let.x of y) ;",
            "for (async of x) ;",
            "delete this.#a",
        ],
    );
    bad("new.target");
    ok("function f() { new.target }");
    ok("function f() { () => new.target }");
    bad("() => new.target");
    // Words that are names in plain code only.
    for src in [
        "var let",
        "var static",
        "var yield",
        "var implements",
        "interface = 1",
        "package: 1",
        "x = 010",
        "x = 08",
        "x = '\\07'",
        "with (a) b",
        "delete a",
        "delete (a)",
        "eval = 1",
        "arguments++",
        "[eval] = a",
        "({arguments} = a)",
        "var eval",
        "function eval() {}",
        "function f(eval) {}",
        "function f(a, a) {}",
        "(function arguments() {})",
        "a => { var arguments }",
        "if (a) function f() {}",
        "l: function f() {}",
        "x = {yield}",
    ] {
        strict_bad(src);
    }
    // What makes a function strict from inside.
    bad("function f(a = 1) { 'use strict' }");
    bad("function f({a}) { 'use strict' }");
    bad("function f(...a) { 'use strict' }");
    bad("(a = 1) => { 'use strict' }");
    ok("function f(a) { 'use strict' }");
    bad("function f() { 'use strict'; var public }");
    bad("function f(public) { 'use strict' }");
    bad("function static() { 'use strict' }");
    bad("function f() { '\\07'; 'use strict' }");
    ok("function f() { '\\07' }");
    ok("function f() { 'use strict' + 1; var public }");
    ok("function f() { ('use strict'); var public }");
    ok("function f() { 'use\\x20strict'; var public }");
    ok("'use strict'\nvar a");
    // The words of a number as keys.
    assert!(dump("({1e3: a, 0x10: b, 1.50: c})").contains("Name([49, 48, 48, 48])"));
    assert!(dump("x = 0xffn").contains("BigInt(\"255\")"));
}

#[test]
fn statements() {
    check(
        &[
            "var a, b = 1, {c, d: [e]} = f, [g = 1, ...h] = i",
            "let a, b = 1; const c = 2, {d} = e; let [f] = g; let\n{h} = i",
            "{ let a; { let a } }",
            ";;;",
            "if (a) b; else if (c) d; else { e }",
            "for (;;) break; for (var i = 0, j; i < j; i++) continue",
            "for (let i = 0; i < 1; i++) ; for (const a of b) ; for (let [a, b] of c) ; for (var {a} in b) ;",
            "for (a in b) ; for (a.b of c) ; for ([a, b] of c) ; for ({a, b} of c) ; for (let in b) ; for (let = 0;;) break",
            "for (var a = 1 in b) ;",
            "for (x = (a in b); ;) break",
            "for (let\n{} = a;;) break",
            "for (async of => {}; ;) break",
            "for (let.x in y) ;",
            "while (a) do b; while (c)",
            "do a\nwhile (b) c",
            "a: b: for (;;) { continue a; break b }",
            "a: { break a }",
            "a: if (b) break a",
            "switch (a) { case 1: b; case 2: default: c; break; case 3: { } }",
            "try { a } catch (e) { b } finally { c }",
            "try { a } catch { b }",
            "try { a } finally { b }",
            "try { } catch ({a, b: [c]}) { }",
            "throw new Error('x')",
            "function f(a, b = 1, {c}, [d], ...e) { return a }",
            "function f() { return\na }",
            "function* g() { yield* g() }",
            "async function f() { await f() }",
            "async function* f() { yield await 1 }",
            "async\nfunction f() {}",
            "debugger",
            "with (a) b",
            "x\n++\ny",
            "var a = 1\nvar b = 2",
            "a\n;b",
            "{ function f() {} function f() {} }",
            "if (a) function f() {} else function g() {}",
            "l: function f() {}",
            "class A { }",
            "class A extends B { constructor() { super(); super.a; super[b] } }",
            "class A { a() {} static b() {} get c() { return 1 } set c(v) {} static get d() {} async e() {} *f() {} async *g() {} [h]() {} 'i'() {} 1() {} }",
            "class A { a; b = 1; static c; static d = 2; 'e' = 3; [f] = 4; #g; #h = 5; static #i = 6; }",
            "class A { #a; b() { return #a in this && this.#a } static c(o) { return o?.#a } }",
            "class A { get #a() {} set #a(v) {} }",
            "class A { static { this.a = 1; var b; } static { } }",
            "class A { static; get; set; async; static static; static get; a\nb }",
            "class A { static() {} get() {} set() {} async() {} static static() {} static async *a() {} }",
            "class A { accessor a = 1; static accessor b; accessor }",
            "class A { #a; b = class { c() { return this.#a } } }",
            "class A extends B { a() { return () => super.a } b = super.c }",
            "x = class A { static a = new.target }",
            "var o = { a() { super.b } }",
            "<!-- comment\nx --> y\n--> z",
        ],
        &[
            "if (a) let\n[b] = c",
            "if (a) class A {}",
            "if (a) const b = 1",
            "while (a) function f() {}",
            "for (;;) function f() {}",
            "if (a) function* f() {}",
            "if (a) async function f() {}",
            "l: async function f() {}",
            "const a",
            "let [a]",
            "var {a}",
            "let let = 1",
            "const [let] = a",
            "for (let let of a) ;",
            "for (var a, b of c) ;",
            "for (var a = 1 of b) ;",
            "for (let a = 1 in b) ;",
            "for (var [a] = 1 in b) ;",
            "for (a = 1 of b) ;",
            "for (a of b, c) ;",
            "for (a, b of c) ;",
            "for (a;) ;",
            "for await (a of b) ;",
            "async function f() { for await (a in b) ; }",
            "async function f() { for await (;;) ; }",
            "break",
            "continue",
            "a: { continue a }",
            "a: for (;;) { function f() { break a } }",
            "a: a: ;",
            "break a",
            "switch (a) { case 1: continue }",
            "switch (a) { default: default: }",
            "return 1",
            "try { }",
            "try { } catch (a, b) { }",
            "throw\na",
            "function f(a, ...b, c) {}",
            "function f(...a = 1) {}",
            "function f(a,, b) {}",
            "function f() { break }",
            "function () {}",
            "class {}",
            "class A { constructor() {} constructor() {} }",
            "class A { get constructor() {} }",
            "class A { *constructor() {} }",
            "class A { async constructor() {} }",
            "class A { constructor = 1 }",
            "class A { static prototype() {} }",
            "class A { static prototype = 1 }",
            "class A { #a; #a }",
            "class A { #a() {} get #a() {} }",
            "class A { get #a() {} get #a() {} }",
            "class A { static get #a() {} set #a(v) {} }",
            "class A { #constructor }",
            "class A { a() { this.#b } }",
            "class A { constructor() { super() } }",
            "class A extends B { a() { super() } }",
            "class A { a = arguments }",
            "class A { static { arguments } }",
            "class A { static { await } }",
            "class A { static { return } }",
            "class A { a b }",
            "class A { a() {}; b: 1 }",
            "class A extends B, C {}",
            "class A { 'use strict'; with (a) b }",
            "class A { a() { var let } }",
            "class implements {}",
            "function f() { super.a }",
            "var o = { a: function () { super.b } }",
            "import a from 'b'",
            "export var a",
            "{ import('a') } import.meta",
            "await 1",
            "function f() { await 1 }",
            "function f() { yield 1 }",
            "function* g() { var yield }",
            "async function f() { var await }",
            "x = {a:1} {",
            "a b",
            "var a = 1 var b",
            "}",
            "x = 1; )",
            "'abc",
            "/* a",
            "a.1",
            "a.'b'",
            "@",
        ],
    );
    ok("if (a) let\nb = c");
    assert!(matches!(
        ok("a\n++b").body.as_slice(),
        [
            Stmt {
                kind: StmtKind::Expr(_),
                ..
            },
            Stmt {
                kind: StmtKind::Expr(_),
                ..
            }
        ]
    ));
    assert_eq!(ok("x = y => {}\n/foo/g").body.len(), 2);
    assert_eq!(ok("x = {}\n/foo/g").body.len(), 1);
}

#[test]
fn modules() {
    for src in [
        "import a from 'b'; import * as c from 'd'; import e, * as f from 'g'; import h, {i, j as k, default as l, 'm n' as o} from 'p'; import {} from 'q'; import 'r'",
        "import a from 'b' with { type: 'json' }",
        "export var a = 1; export let b; export const c = 2; export function d() {} export class E {} export async function f() {} export function* g() {}",
        "var a, b; export {a, b as c, a as default, b as 'd e'}; export {}",
        "export * from 'a'; export * as b from 'c'; export {d, e as f, default} from 'g'; export {'h i' as j} from 'k'",
        "export default function () {}",
        "export default function f() {}",
        "export default async function () {}",
        "export default class {}",
        "export default class A {}",
        "export default 1 + 2;",
        "export default (a, b)",
        "await 1; for await (a of b) ;",
        "import.meta.url; import('a')",
        "var x = async; x\nfunction f() {}",
    ] {
        module_ok(src);
    }
    for src in [
        "import a",
        "import {a} 'b'",
        "import {'a'} from 'b'",
        "import {if} from 'b'",
        "import {a as if} from 'b'",
        "import * from 'a'",
        "import a, b from 'c'",
        "import {eval} from 'a'",
        "{ import a from 'b' }",
        "function f() { export var a }",
        "if (a) import 'b'",
        "export a",
        "export {if}",
        "export {'a'}",
        "export default var a",
        "export * as default",
        "export 1",
        "var await",
        "with (a) b",
        "x = 010",
        "<!-- a",
        "function f() { await 1 }",
        "import a from 'b' with { type: 'json', type: 'css' }",
    ] {
        module_bad(src);
    }
}

#[test]
fn deep_nesting_is_refused_not_a_crash() {
    let deep = "(".repeat(5000) + "1" + &")".repeat(5000);
    let e = parse::script(&deep).unwrap_err();
    assert_eq!(e.what, "code nested too deeply");
    let deep = "[".repeat(5000);
    assert!(parse::script(&deep).is_err());
    let deep = "{".repeat(5000);
    assert!(parse::script(&deep).is_err());
    let deep = "a ? b : ".repeat(5000) + "c";
    assert!(parse::script(&deep).is_err());
    let deep = "!".repeat(5000) + "a";
    assert!(parse::script(&deep).is_err());
    let long = "a + ".repeat(50000) + "a";
    assert!(parse::script(&long).is_err());
    let long = "a.b".to_string() + &"()".repeat(50000);
    assert!(parse::script(&long).is_err());
    let long = "a + ".repeat(3000) + "a";
    assert!(parse::script(&long).is_ok());
    let long = "a".to_string() + &".b()".repeat(1500);
    assert!(parse::script(&long).is_ok());
    let long = "a;".repeat(50000);
    assert_eq!(parse::script(&long).unwrap().body.len(), 50000);
    let chain = "if (a) b; else ".repeat(900) + "c";
    assert!(parse::script(&chain).is_ok());
}

#[test]
fn function_constructor_pieces() {
    assert!(
        parse::function(
            "(function anonymous(a, b\n) {\nreturn a + b\n})",
            "a, b",
            "return a + b"
        )
        .is_ok()
    );
    // A body cannot close the function and add another.
    assert!(
        parse::function(
            "(function anonymous(\n) {\n}), (function () {\n})",
            "",
            "}), (function () {"
        )
        .is_err()
    );
    assert!(
        parse::function(
            "(function anonymous(a = 1) {'use strict'\n})",
            "a = 1",
            "'use strict'"
        )
        .is_err()
    );
    assert!(parse::function("(function anonymous(a) {\n})", "a) {}, function (b", "").is_err());
}
