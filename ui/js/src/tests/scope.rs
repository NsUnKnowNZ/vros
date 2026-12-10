use crate::parse;
use crate::scope::{self, BindKind, ScopeKind, Scopes};
use std::format;
use std::string::String;
use std::vec::Vec;

fn scopes(src: &str) -> Scopes {
    let p = parse::script(src).unwrap_or_else(|e| panic!("{src:?}: {} at {}", e.what, e.at));
    scope::analyse(&p).unwrap_or_else(|e| panic!("{src:?}: {} at {}", e.what, e.at))
}

fn check(oks: &[&str], bads: &[&str], module: bool) {
    let mut wrong = Vec::new();
    let read = |src: &str| match module {
        true => parse::module(src),
        false => parse::script(src),
    };
    for src in oks {
        match read(src) {
            Err(e) => wrong.push(format!("not parsed: {src:?}: {}", e.what)),
            Ok(p) => {
                if let Err(e) = scope::analyse(&p) {
                    wrong.push(format!("refused: {src:?}: {}", e.what));
                }
            }
        }
    }
    for src in bads {
        match read(src) {
            Err(e) => wrong.push(format!("not parsed: {src:?}: {}", e.what)),
            Ok(p) => {
                if scope::analyse(&p).is_ok() {
                    wrong.push(format!("accepted: {src:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Every variable of the program as `name:kind:c|l` (captured or
/// local) in the order of the scopes.
fn places(s: &Scopes) -> String {
    let mut out = Vec::new();
    for sc in &s.list {
        for b in &sc.bindings {
            let kind = match b.kind {
                BindKind::Var => "var",
                BindKind::Function => "fn",
                BindKind::Param => "param",
                BindKind::Let => "let",
                BindKind::Const => "const",
                BindKind::Class => "class",
                BindKind::Catch => "catch",
                BindKind::FnName => "self",
                BindKind::Import => "import",
                BindKind::Implicit => "implicit",
                BindKind::Private => "private",
            };
            let place = match (sc.kind == ScopeKind::Script, b.captured) {
                (true, _) => String::from("g"),
                (false, true) => format!("c{}", b.slot),
                (false, false) => format!("l{}", b.slot),
            };
            out.push(format!("{}:{kind}:{place}", b.name));
        }
    }
    out.join(" ")
}

#[test]
fn declared_twice() {
    check(
        &[
            "var a; var a; function a() {} function a() {}",
            "let a; { let a; { let a } }",
            "function f(a) { var a; function a() {} }",
            "function f(a, a) {}",
            "{ function f() {} function f() {} }",
            "try {} catch (e) { var e }",
            "try {} catch (e) { { let e } }",
            "for (let i;;) { let i }",
            "switch (0) { case 0: let a; break; case 1: { let a } }",
            "let a; function f() { var a }",
            "function f() { let a } function g() { let a }",
            "class A {} { class A {} }",
            "function f(a = 1) { var a }",
            "var f; { function f() {} }",
            "l: function f() {} var f",
        ],
        &[
            "let a; let a",
            "let a; var a",
            "var a; let a",
            "const a = 1; function a() {}",
            "function a() {} let a",
            "class A {} class A {}",
            "let a; { var a }",
            "{ var a } let a",
            "{ let a; var a }",
            "{ let a; { var a } }",
            "{ function f() {} let f }",
            "{ function f() {} var f }",
            "'use strict'; { function f() {} function f() {} }",
            "{ let f; function f() {} }",
            "function f(a) { let a }",
            "function f(a = 1) { let a }",
            "(a) => { let a }",
            "try {} catch (e) { let e }",
            "try {} catch ([e]) { var e }",
            "try {} catch ({e, e}) {}",
            "for (let i;;) { var i }",
            "for (let i of []) { var i }",
            "switch (0) { case 0: let a; case 1: let a }",
            "switch (0) { case 0: let a; case 1: var a }",
            "let [a, a] = []",
            "const {a, b: a} = {}",
        ],
        false,
    );
    check(
        &[
            "import a, {b, c as d} from 'x'; export {a, b, d}; export var e; export function f() {} export default class {}",
            "var a; export {a as b, a as c}",
            "export default function () {} ",
            "export {a}; var a",
            "export * as a from 'x'; export {b as c} from 'x'",
        ],
        &[
            "import a from 'x'; let a",
            "import a from 'x'; var a",
            "import {a, b as a} from 'x'",
            "function f() {} function f() {}",
            "export {a}",
            "var a; export {a, a}",
            "var a, b; export {a as c, b as c}",
            "export default 1; export default 2",
            "var a; export {a as default}; export default 1",
            "export var a; export function a() {}",
            "export var a; var b; export {b as a}",
        ],
        true,
    );
}

#[test]
fn where_variables_live() {
    // Nothing shared: everything in the frame.
    let s = scopes("function f(a, b) { var c = a + b; let d = c; return d }");
    assert_eq!(places(&s), "f:fn:g a:param:l0 b:param:l1 c:var:l2 d:let:l3");
    // What an inner function uses lives in the environment.
    let s = scopes("function f(a, b) { var c; return function () { return a + c } }");
    assert_eq!(places(&s), "f:fn:g a:param:c0 b:param:l0 c:var:c1");
    // Blocks have their own scopes; slots are per function.
    let s = scopes(
        "function f() { let a; { let b; { let c = () => b } } for (let i = 0;;) g(() => i) }",
    );
    assert_eq!(places(&s), "f:fn:g a:let:l0 b:let:c0 c:let:l1 i:let:c0");
    assert!(!s.list[1].has_env() && s.list[2].has_env());
    // A function expression's own name, `arguments`, `this` in arrows.
    let s = scopes("x = function g() { return [g, arguments, () => this, () => arguments] }");
    assert_eq!(
        places(&s),
        "g:self:l0 arguments:implicit:c0 this:implicit:c1"
    );
    let s = scopes("function f() { return this }");
    assert_eq!(places(&s), "f:fn:g");
    let s = scopes("function f(arguments) { return arguments }");
    assert_eq!(places(&s), "f:fn:g arguments:param:l0");
    // Classes: the inner name and the private names.
    let s = scopes("class A { #p; static m(o) { return o.#p + A.x } } new A");
    assert_eq!(places(&s), "A:class:g A:const:c0 #p:private:c1 o:param:l0");
    let s = scopes(
        "function f() { class A extends (() => new.target) { constructor() { super(); (() => super.x)() } } }",
    );
    assert!(places(&s).contains("new.target:implicit:c0"));
    assert!(places(&s).contains("%fn:implicit:c0 this:implicit:c1"));
    // Parameters with defaults: the body's variables are apart.
    let s = scopes("function f(a, b = () => a) { var a; var c }");
    assert_eq!(places(&s), "f:fn:g a:param:c0 b:param:l0 a:var:l1 c:var:l2");
    // Catch parameters and loops.
    let s = scopes("try {} catch ({a, b}) { (() => a)() }");
    assert_eq!(places(&s), "a:catch:c0 b:catch:l0");
}

#[test]
fn eval_and_with_make_scopes_dynamic() {
    let s = scopes("function f(a) { var b; { let c; eval('') } return () => 1 }");
    // Everything around the eval is captured, and the function keeps
    // `this` and the like for the code that eval may run.
    assert_eq!(
        places(&s),
        "f:fn:g a:param:c0 b:var:c1 this:implicit:c2 new.target:implicit:c3 %fn:implicit:c4 arguments:implicit:c5 c:let:c0"
    );
    assert!(s.list[1].dynamic && s.list[1].eval_vars && s.list[2].dynamic);
    assert!(s.list[0].dynamic && !s.list[0].eval_vars);
    // In strict code eval declares nothing outside itself.
    let s = scopes("function f(a) { 'use strict'; eval('') }");
    assert!(s.list[1].dynamic && !s.list[1].eval_vars);
    // Not a direct call.
    let s = scopes("function f(a) { (0, eval)(''); eval?.(''); (eval)('') }");
    assert!(!s.list[1].dynamic);
    let s = scopes("function f(a) { var b; with (a) { let c; b } }");
    assert_eq!(places(&s), "f:fn:g a:param:c0 b:var:c1 c:let:l0");
    assert!(s.list[1].dynamic && !s.list[1].eval_vars);
}

#[test]
fn functions_in_blocks_also_declare_a_var() {
    let s = scopes("function f() { { function g() {} } }");
    assert_eq!(places(&s), "f:fn:g g:var:l0 g:fn:l1");
    assert_eq!(s.also_var.len(), 1);
    // Not in strict code, not past a `let`, not for a parameter.
    let s = scopes("function f() { 'use strict'; { function g() {} } }");
    assert_eq!(places(&s), "f:fn:g g:fn:l0");
    let s = scopes("function f() { let g; { function g() {} } }");
    assert_eq!(places(&s), "f:fn:g g:let:l0 g:fn:l1");
    assert!(s.also_var.is_empty());
    let s = scopes("function f() { { let g; { function g() {} } } }");
    assert!(s.also_var.is_empty());
    let s = scopes("function f(g) { { function g() {} } }");
    assert!(s.also_var.is_empty());
    let s = scopes("if (a) function g() {}");
    assert_eq!(places(&s), "g:var:g g:fn:l0");
    let s = scopes("{ async function g() {} function* h() {} }");
    assert!(s.also_var.is_empty());
}
