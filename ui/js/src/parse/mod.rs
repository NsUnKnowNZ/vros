//! The parser: tokens to a syntax tree (ECMA-262 §13 to §16), by
//! recursive descent.
//!
//! JavaScript has places where the reader cannot know what it is
//! reading until later: `(a, b)` is an expression until a `=>` follows,
//! `{a, b}` is an object until a `=` follows. Those are read as
//! expressions and turned into patterns afterwards ([`Parser::pattern_of`]);
//! what is only valid as a pattern (`{a = 1}`) is noted in
//! [`Parser::pending`] until it is known which of the two it was.
//!
//! The parser finds the mistakes that depend on where a token stands.
//! Names declared twice are found by [`crate::scope`], which sees all
//! of a scope at once.

mod class;
mod expr;
mod stmt;

use crate::ast::*;
use crate::lex::{Kw, LexError, Lexer, P, Tok, Token};
use crate::stack::Limit;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

/// A mistake in the program's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Where, in bytes from the start of the source.
    pub at: usize,
    pub what: String,
}

impl From<LexError> for ParseError {
    fn from(e: LexError) -> ParseError {
        ParseError {
            at: e.at,
            what: String::from(e.what),
        }
    }
}

pub(crate) type Parsed<T> = Result<T, ParseError>;

/// The stack a parser may use unless told otherwise: half of what a
/// thread gets by default.
pub const STACK: usize = 1 << 20;

/// What the code being read is inside of.
#[derive(Debug, Clone, Copy, Default)]
pub struct Ctx {
    pub strict: bool,
    /// `await` is an operator.
    pub is_async: bool,
    /// `yield` is an operator.
    pub is_generator: bool,
    /// `return` may stand here.
    pub in_function: bool,
    pub new_target: bool,
    pub super_prop: bool,
    pub super_call: bool,
    /// In a class field's value or a static block: no `arguments`.
    pub no_arguments: bool,
    /// In a class static block: `await` is no name.
    pub static_block: bool,
    /// Reading parameters: no `yield` or `await` expression.
    pub params: bool,
}

struct Label {
    name: Name,
    is_loop: bool,
}

/// The private names of one class body: those it declares, and those
/// used in it that are not (yet) declared.
#[derive(Default)]
struct Privates {
    /// Name, and how declared: 0 plain, 1 getter, 2 setter, 3 both;
    /// +4 when static.
    declared: Vec<(Name, u8)>,
    used: Vec<(Name, usize)>,
}

pub struct Parser<'a> {
    lex: Lexer<'a>,
    tok: Token,
    /// Where the token before `tok` ended.
    prev_end: usize,
    ctx: Ctx,
    module: bool,
    scopes: u32,
    functions: u32,
    labels: Vec<Label>,
    loops: u32,
    switches: u32,
    privates: Vec<Privates>,
    /// Something read that is only right in a pattern (`{a = 1}`), or
    /// only wrong outside one (`__proto__` twice): where and what.
    pending: Option<(usize, &'static str)>,
    /// Where an assignment expression started, the only place an arrow
    /// function's parameters can start.
    arrow_at: usize,
    /// Where the last `yield` and `await` expressions were, to refuse
    /// them in an arrow function's parameters.
    yield_at: Option<usize>,
    await_at: Option<usize>,
    /// Array literals in which a comma follows a spread: no patterns.
    spread_comma: Vec<u32>,
    /// Names written in parentheses and then made assignment targets:
    /// not valid as parameters.
    paren_names: Vec<u32>,
    /// How much stack nested statements and expressions may use.
    pub stack: Limit,
    /// How long a chain like `a + b + c` or `a.b.c` may be: the tree
    /// is as deep as the chain is long, and everything that walks the
    /// tree goes as deep.
    pub chain_max: u32,
}

/// Reads a script.
pub fn script(src: &str) -> Parsed<Program> {
    Parser::new(src, false)?.program(Ctx::default())
}

/// Reads a module.
pub fn module(src: &str) -> Parsed<Program> {
    Parser::new(src, true)?.program(Ctx {
        strict: true,
        is_async: true,
        ..Ctx::default()
    })
}

/// Reads the text given to `eval`, which stands inside `ctx`.
pub fn eval(src: &str, ctx: Ctx) -> Parsed<Program> {
    Parser::new(src, false)?.program(ctx)
}

/// Reads the pieces given to `Function(params, body)` as one function.
/// `text` is the whole function as the constructor assembles it; the
/// two pieces are also checked on their own, so that a body cannot
/// close the function and add more.
pub fn function(text: &str, params: &str, body: &str) -> Parsed<Program> {
    // The parameters alone must be a parameter list, the body alone a
    // body.
    let head = text.split('(').next().unwrap_or("");
    let is_async = head.contains("async");
    let is_generator = head.contains('*');
    let mut p = Parser::new(params, false)?;
    p.ctx.is_async = is_async;
    p.ctx.is_generator = is_generator;
    p.ctx.in_function = true;
    p.ctx.params = true;
    let mut rest = None;
    let mut list = Vec::new();
    p.formal_parameters(&mut list, &mut rest, &Tok::Eof)?;
    if p.tok.tok != Tok::Eof {
        return p.unexpected();
    }
    let mut p = Parser::new(body, false)?;
    p.ctx.is_async = is_async;
    p.ctx.is_generator = is_generator;
    p.ctx.in_function = true;
    p.ctx.new_target = true;
    let mut stmts = Vec::new();
    p.body(&mut stmts, &Tok::Eof, false)?;
    // And together they are the function.
    let mut p = Parser::new(text, false)?;
    let program = p.program(Ctx::default())?;
    match program.body.as_slice() {
        [
            Stmt {
                kind: StmtKind::Expr(e),
                ..
            },
        ] if matches!(e.kind, ExprKind::Function(_)) => Ok(program),
        _ => Err(ParseError {
            at: 0,
            what: String::from("not one function"),
        }),
    }
}

impl<'a> Parser<'a> {
    pub fn new(src: &'a str, module: bool) -> Parsed<Parser<'a>> {
        let mut lex = Lexer::new(src);
        lex.html_comments = !module;
        let tok = lex.token()?;
        Ok(Parser {
            lex,
            tok,
            prev_end: 0,
            ctx: Ctx::default(),
            module,
            scopes: 0,
            functions: 0,
            labels: Vec::new(),
            loops: 0,
            switches: 0,
            privates: Vec::new(),
            pending: None,
            arrow_at: usize::MAX,
            yield_at: None,
            await_at: None,
            spread_comma: Vec::new(),
            paren_names: Vec::new(),
            stack: Limit::new(STACK),
            chain_max: 4000,
        })
    }

    fn program(&mut self, ctx: Ctx) -> Parsed<Program> {
        self.ctx = ctx;
        let scope = self.new_scope();
        let mut body = Vec::new();
        self.body(&mut body, &Tok::Eof, true)?;
        Ok(Program {
            body,
            strict: self.ctx.strict,
            module: self.module,
            scope,
            scopes: self.scopes,
            functions: self.functions,
        })
    }

    // ----- Tokens -----

    fn fail<T>(&self, what: &str) -> Parsed<T> {
        self.fail_at(self.tok.start, what)
    }

    fn fail_at<T>(&self, at: usize, what: &str) -> Parsed<T> {
        Err(ParseError {
            at,
            what: String::from(what),
        })
    }

    fn unexpected<T>(&self) -> Parsed<T> {
        match &self.tok.tok {
            Tok::Eof => self.fail("the text ends too early"),
            _ => self.fail("a token that cannot stand here"),
        }
    }

    /// Moves to the next token; the one that was current.
    fn advance(&mut self) -> Parsed<Token> {
        self.prev_end = self.tok.end;
        let next = self.lex.token()?;
        Ok(core::mem::replace(&mut self.tok, next))
    }

    /// The token after the current one, without moving.
    fn peek(&self) -> Parsed<Token> {
        Ok(self.lex.clone().token()?)
    }

    fn is(&self, p: P) -> bool {
        self.tok.tok == Tok::Punct(p)
    }

    fn is_word(&self, k: Kw) -> bool {
        self.tok.tok == Tok::Word(k)
    }

    fn eat(&mut self, p: P) -> Parsed<bool> {
        if self.is(p) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn eat_word(&mut self, k: Kw) -> Parsed<bool> {
        if self.is_word(k) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, p: P) -> Parsed<()> {
        if self.eat(p)? {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    fn expect_word(&mut self, k: Kw) -> Parsed<()> {
        if self.eat_word(k)? {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    /// The end of a statement: a `;`, or one of the places where it
    /// may be left out.
    fn semicolon(&mut self) -> Parsed<()> {
        if self.eat(P::Semi)? || self.is(P::RBrace) || self.tok.tok == Tok::Eof || self.tok.newline
        {
            Ok(())
        } else {
            self.unexpected()
        }
    }

    fn at(&self) -> u32 {
        self.tok.start as u32
    }

    fn new_scope(&mut self) -> ScopeId {
        self.scopes += 1;
        self.scopes - 1
    }

    /// Called once per level of nesting.
    fn enter(&mut self) -> Parsed<()> {
        if self.stack.passed() {
            return self.fail("code nested too deeply");
        }
        Ok(())
    }

    fn leave(&mut self) {}

    // ----- Names -----

    /// Whether the word may be a name here.
    fn word_is_name(&self, k: Kw) -> bool {
        match k {
            Kw::Yield => !self.ctx.strict && !self.ctx.is_generator,
            Kw::Await => !self.ctx.is_async && !self.ctx.static_block && !self.module,
            k if k.reserved() => false,
            k if k.strict_reserved() => !self.ctx.strict,
            _ => true,
        }
    }

    /// The current token as a name, if it may be one here.
    fn name_here(&self) -> Parsed<Option<Name>> {
        match &self.tok.tok {
            Tok::Word(k) if self.word_is_name(*k) => Ok(Some(Rc::from(k.text()))),
            Tok::Ident { name, escaped } => {
                // A word of the language spelled with an escape is not
                // that word, and no name either where the word is none.
                if *escaped
                    && let Some(k) = Kw::of(name)
                    && !self.word_is_name(k)
                {
                    return self.fail("a reserved word written with an escape");
                }
                Ok(Some(Rc::from(name.as_str())))
            }
            _ => Ok(None),
        }
    }

    fn is_name(&self) -> bool {
        matches!(self.name_here(), Ok(Some(_)))
    }

    /// A name that is used.
    fn name(&mut self) -> Parsed<Name> {
        match self.name_here()? {
            Some(n) => {
                if &*n == "arguments" && self.ctx.no_arguments {
                    return self.fail("arguments in a class field or static block");
                }
                self.advance()?;
                Ok(n)
            }
            None => self.unexpected(),
        }
    }

    /// A name that is declared.
    fn binding_name(&mut self) -> Parsed<Name> {
        let at = self.tok.start;
        let n = match self.name_here()? {
            Some(n) => n,
            None => return self.unexpected(),
        };
        self.advance()?;
        self.check_binding_name(&n, at)?;
        Ok(n)
    }

    fn check_binding_name(&self, n: &str, at: usize) -> Parsed<()> {
        if self.ctx.strict && (n == "eval" || n == "arguments") {
            return self.fail_at(at, "eval or arguments as a name in strict code");
        }
        Ok(())
    }

    /// Checked again once a function's body turned out strict: names
    /// that were read as plain code.
    fn check_strict_name(&self, n: &str, at: usize) -> Parsed<()> {
        if n == "eval" || n == "arguments" {
            return self.fail_at(at, "eval or arguments as a name in strict code");
        }
        if Kw::of(n).is_some_and(|k| k.strict_reserved()) {
            return self.fail_at(at, "a reserved word as a name in strict code");
        }
        Ok(())
    }

    /// Any name or word, as after a `.` or as a property's key.
    fn property_name_here(&self) -> Option<Units> {
        match &self.tok.tok {
            Tok::Word(k) => Some(units(k.text())),
            Tok::Ident { name, .. } => Some(units(name)),
            _ => None,
        }
    }

    // ----- Patterns -----

    /// A pattern in a declaration or a parameter.
    fn binding_target(&mut self) -> Parsed<Pattern> {
        self.enter()?;
        let at = self.at();
        let p = if self.eat(P::LBracket)? {
            let mut elems = Vec::new();
            let mut rest = None;
            loop {
                if self.eat(P::RBracket)? {
                    break;
                }
                if self.eat(P::Comma)? {
                    elems.push(None);
                    continue;
                }
                if self.eat(P::Ellipsis)? {
                    rest = Some(alloc::boxed::Box::new(self.binding_target()?));
                    self.expect(P::RBracket)?;
                    break;
                }
                elems.push(Some(self.binding_element()?));
                if !self.is(P::RBracket) {
                    self.expect(P::Comma)?;
                }
            }
            Pattern::Array { elems, rest }
        } else if self.eat(P::LBrace)? {
            let mut props = Vec::new();
            let mut rest = None;
            loop {
                if self.eat(P::RBrace)? {
                    break;
                }
                if self.eat(P::Ellipsis)? {
                    let at = self.at();
                    rest = Some(alloc::boxed::Box::new(Pattern::Name(
                        self.binding_name()?,
                        at,
                    )));
                    self.expect(P::RBrace)?;
                    break;
                }
                // `{a}` and `{a = 1}`: a name that is the key too.
                let name_at = self.tok.start;
                let shorthand = match self.name_here() {
                    Ok(Some(n)) => {
                        let next = self.peek()?;
                        matches!(next.tok, Tok::Punct(P::Comma | P::RBrace | P::Assign))
                            .then_some(n)
                    }
                    _ => None,
                };
                if let Some(n) = shorthand {
                    self.advance()?;
                    self.check_binding_name(&n, name_at)?;
                    let default = match self.eat(P::Assign)? {
                        true => Some(self.assign(false)?),
                        false => None,
                    };
                    props.push(PatProp {
                        key: Key::Name(units(&n)),
                        value: PatElem {
                            target: Pattern::Name(n, name_at as u32),
                            default,
                        },
                    });
                } else {
                    let key = self.property_key()?;
                    self.expect(P::Colon)?;
                    props.push(PatProp {
                        key,
                        value: self.binding_element()?,
                    });
                }
                if !self.is(P::RBrace) {
                    self.expect(P::Comma)?;
                }
            }
            Pattern::Object { props, rest }
        } else {
            Pattern::Name(self.binding_name()?, at)
        };
        self.leave();
        Ok(p)
    }

    fn binding_element(&mut self) -> Parsed<PatElem> {
        let target = self.binding_target()?;
        let default = match self.eat(P::Assign)? {
            true => Some(self.assign(false)?),
            false => None,
        };
        Ok(PatElem { target, default })
    }

    /// Turns what was read as an expression into the left side of an
    /// assignment.
    fn pattern_of(&mut self, e: Expr) -> Parsed<Pattern> {
        let at = e.at as usize;
        match e.kind {
            ExprKind::Ident(n) => {
                self.check_binding_name(&n, at)?;
                if e.paren {
                    self.paren_names.push(e.at);
                }
                Ok(Pattern::Name(n, e.at))
            }
            ExprKind::Member {
                optional: false, ..
            }
            | ExprKind::Index {
                optional: false, ..
            }
            | ExprKind::Private {
                optional: false, ..
            }
            | ExprKind::SuperMember(_)
            | ExprKind::SuperIndex(_) => Ok(Pattern::Target(alloc::boxed::Box::new(e))),
            ExprKind::Object(props) if !e.paren => {
                let mut out = Vec::new();
                let mut rest = None;
                let count = props.len();
                for (i, p) in props.into_iter().enumerate() {
                    match p {
                        Prop::Value { key, value, .. } => out.push(PatProp {
                            key,
                            value: self.element_of(value)?,
                        }),
                        Prop::CoverInit(n, default) => {
                            self.check_binding_name(&n, at)?;
                            out.push(PatProp {
                                key: Key::Name(units(&n)),
                                value: PatElem {
                                    target: Pattern::Name(n, e.at),
                                    default: Some(default),
                                },
                            });
                        }
                        Prop::Spread(target) if i + 1 == count => {
                            let p = self.pattern_of(target)?;
                            if !matches!(p, Pattern::Name(..) | Pattern::Target(_)) {
                                return self
                                    .fail_at(at, "a pattern after ... in an object pattern");
                            }
                            rest = Some(alloc::boxed::Box::new(p));
                        }
                        _ => return self.fail_at(at, "not something that can be assigned to"),
                    }
                }
                Ok(Pattern::Object { props: out, rest })
            }
            ExprKind::Array(elems) if !e.paren => {
                if self.spread_comma.contains(&e.at) {
                    return self.fail_at(at, "a comma after the rest of an array pattern");
                }
                let mut out = Vec::new();
                let mut rest = None;
                let count = elems.len();
                for (i, el) in elems.into_iter().enumerate() {
                    match el {
                        Element::Hole => out.push(None),
                        Element::Expr(x) => out.push(Some(self.element_of(x)?)),
                        Element::Spread(x) if i + 1 == count => {
                            rest = Some(alloc::boxed::Box::new(self.pattern_of(x)?));
                        }
                        Element::Spread(_) => {
                            return self.fail_at(at, "the rest of an array pattern is not last");
                        }
                    }
                }
                Ok(Pattern::Array { elems: out, rest })
            }
            _ => self.fail_at(at, "not something that can be assigned to"),
        }
    }

    /// An element of a pattern: a target, perhaps with a default,
    /// which was read as an assignment.
    fn element_of(&mut self, e: Expr) -> Parsed<PatElem> {
        match e.kind {
            ExprKind::Assign(target, default) if !e.paren => Ok(PatElem {
                target: *target,
                default: Some(*default),
            }),
            _ => Ok(PatElem {
                target: self.pattern_of(e)?,
                default: None,
            }),
        }
    }

    /// Checks that a pattern made from an expression may declare names:
    /// an arrow function's parameters.
    fn check_declares(&self, p: &Pattern, at: usize) -> Parsed<()> {
        match p {
            Pattern::Name(_, name_at) => {
                if self.paren_names.contains(name_at) {
                    return self.fail_at(at, "a parameter in parentheses");
                }
                Ok(())
            }
            Pattern::Target(_) => self.fail_at(at, "a parameter that is not a name or a pattern"),
            Pattern::Object { props, rest } => {
                for p in props {
                    self.check_declares(&p.value.target, at)?;
                }
                match rest {
                    Some(r) => self.check_declares(r, at),
                    None => Ok(()),
                }
            }
            Pattern::Array { elems, rest } => {
                for e in elems.iter().flatten() {
                    self.check_declares(&e.target, at)?;
                }
                match rest {
                    Some(r) => self.check_declares(r, at),
                    None => Ok(()),
                }
            }
        }
    }

    /// The target of `+=`, `++` and the like: a name or a property.
    fn check_simple_target(&self, e: &Expr) -> Parsed<()> {
        match &e.kind {
            ExprKind::Ident(n) => self.check_binding_name(n, e.at as usize),
            ExprKind::Member {
                optional: false, ..
            }
            | ExprKind::Index {
                optional: false, ..
            }
            | ExprKind::Private {
                optional: false, ..
            }
            | ExprKind::SuperMember(_)
            | ExprKind::SuperIndex(_) => Ok(()),
            _ => self.fail_at(e.at as usize, "not something that can be assigned to"),
        }
    }

    /// Fails if something read is only valid in a pattern and this was
    /// none.
    fn settle(&mut self) -> Parsed<()> {
        match self.pending.take() {
            Some((at, what)) => self.fail_at(at, what),
            None => Ok(()),
        }
    }

    // ----- Functions -----

    /// Parameters up to (not including) `end`.
    fn formal_parameters(
        &mut self,
        params: &mut Vec<PatElem>,
        rest: &mut Option<Pattern>,
        end: &Tok,
    ) -> Parsed<()> {
        while self.tok.tok != *end {
            if self.eat(P::Ellipsis)? {
                *rest = Some(self.binding_target()?);
                if self.tok.tok != *end {
                    return self.fail("the rest parameter is not last");
                }
                break;
            }
            params.push(self.binding_element()?);
            if self.tok.tok != *end {
                self.expect(P::Comma)?;
            }
        }
        Ok(())
    }

    /// Statements up to (not including) `end`, the first of which may
    /// be directives. Sets the context strict on `"use strict"`; says
    /// whether it did.
    fn body(&mut self, out: &mut Vec<Stmt>, end: &Tok, top: bool) -> Parsed<bool> {
        let mut prologue = true;
        let mut made_strict = false;
        let mut legacy_at = None;
        while self.tok.tok != *end {
            if self.tok.tok == Tok::Eof {
                return self.unexpected();
            }
            let (start, stop) = (self.tok.start, self.tok.end);
            let was_legacy = matches!(self.tok.tok, Tok::Str { legacy: true, .. });
            let is_string = matches!(self.tok.tok, Tok::Str { .. });
            if prologue && is_string && was_legacy && self.ctx.strict {
                return self.fail("an octal escape in strict code");
            }
            let s = self.statement_or_declaration(top)?;
            if prologue {
                let directive = is_string
                    && matches!(&s.kind, StmtKind::Expr(e) if !e.paren && matches!(e.kind, ExprKind::Str(_)));
                if directive {
                    if was_legacy {
                        legacy_at.get_or_insert(start);
                    }
                    let raw = &self.lex.source()[start + 1..stop - 1];
                    if raw == "use strict" && !self.ctx.strict {
                        self.ctx.strict = true;
                        made_strict = true;
                    }
                    if self.ctx.strict
                        && let Some(at) = legacy_at
                    {
                        return self.fail_at(at, "an octal escape in strict code");
                    }
                } else {
                    prologue = false;
                }
            }
            out.push(s);
        }
        Ok(made_strict)
    }

    /// A function from its `(` on. `name_at` is where its name stands.
    #[allow(clippy::too_many_arguments)]
    fn function_rest(
        &mut self,
        start: usize,
        name: Option<(Name, usize)>,
        kind: FnKind,
        is_async: bool,
        is_generator: bool,
    ) -> Parsed<Rc<Function>> {
        let outer = self.function_enter(kind, is_async, is_generator);
        let id = self.functions;
        self.functions += 1;
        let scope = self.new_scope();
        self.expect(P::LParen)?;
        self.ctx.params = true;
        let mut params = Vec::new();
        let mut rest = None;
        self.formal_parameters(&mut params, &mut rest, &Tok::Punct(P::RParen))?;
        self.ctx.params = false;
        self.expect(P::RParen)?;
        let f = self.function_body(start, id, scope, name, kind, params, rest, outer.0.strict)?;
        self.function_leave(outer);
        Ok(f)
    }

    /// Saves what belongs to the function around and starts a new
    /// function's context.
    fn function_enter(&mut self, kind: FnKind, is_async: bool, is_generator: bool) -> Saved {
        let saved = Saved(
            self.ctx,
            core::mem::take(&mut self.labels),
            self.loops,
            self.switches,
            self.yield_at.take(),
            self.await_at.take(),
        );
        self.loops = 0;
        self.switches = 0;
        let old = self.ctx;
        self.ctx = match kind {
            FnKind::Arrow => Ctx {
                is_async,
                is_generator: false,
                in_function: true,
                params: false,
                static_block: false,
                ..old
            },
            _ => Ctx {
                strict: old.strict,
                is_async,
                is_generator,
                in_function: kind != FnKind::StaticBlock,
                new_target: true,
                super_prop: !matches!(kind, FnKind::Normal),
                super_call: kind == FnKind::Derived,
                no_arguments: matches!(kind, FnKind::Field | FnKind::StaticBlock),
                static_block: kind == FnKind::StaticBlock,
                params: false,
            },
        };
        saved
    }

    fn function_leave(&mut self, saved: Saved) {
        self.ctx = saved.0;
        self.labels = saved.1;
        self.loops = saved.2;
        self.switches = saved.3;
        self.yield_at = saved.4;
        self.await_at = saved.5;
    }

    /// A function's `{ body }` and the checks that wait for it.
    #[allow(clippy::too_many_arguments)]
    fn function_body(
        &mut self,
        start: usize,
        id: u32,
        scope: ScopeId,
        name: Option<(Name, usize)>,
        kind: FnKind,
        params: Vec<PatElem>,
        rest: Option<Pattern>,
        outer_strict: bool,
    ) -> Parsed<Rc<Function>> {
        let simple = rest.is_none()
            && params
                .iter()
                .all(|p| p.default.is_none() && matches!(p.target, Pattern::Name(..)));
        let has_exprs =
            params.iter().any(has_expression) || rest.as_ref().is_some_and(pattern_has_expression);
        let body_scope = has_exprs.then(|| self.new_scope());
        let brace_at = self.tok.start;
        self.expect(P::LBrace)?;
        let mut body = Vec::new();
        let made_strict = self.body(&mut body, &Tok::Punct(P::RBrace), false)?;
        let end = self.tok.end;
        // The token after the brace belongs to the code around, which
        // may be less strict: read it there.
        let strict = self.ctx.strict;
        self.ctx.strict = outer_strict;
        self.expect(P::RBrace)?;
        self.ctx.strict = strict;
        if made_strict && !simple {
            return self.fail_at(
                brace_at,
                "\"use strict\" in a function whose parameters are not plain names",
            );
        }
        self.check_parameters(
            &params,
            &rest,
            name.as_ref(),
            kind,
            simple,
            made_strict,
            start,
        )?;
        let length = params
            .iter()
            .position(|p| p.default.is_some())
            .unwrap_or(params.len()) as u32;
        Ok(Rc::new(Function {
            id,
            name: name.map(|n| n.0),
            kind,
            is_async: self.ctx.is_async,
            is_generator: self.ctx.is_generator,
            strict,
            params,
            rest,
            simple,
            length,
            body,
            expr_body: false,
            scope,
            body_scope,
            src: (start as u32, end as u32),
        }))
    }

    /// The checks on a function's name and parameters that depend on
    /// whether its body is strict.
    #[allow(clippy::too_many_arguments)]
    fn check_parameters(
        &self,
        params: &[PatElem],
        rest: &Option<Pattern>,
        name: Option<&(Name, usize)>,
        kind: FnKind,
        simple: bool,
        made_strict: bool,
        start: usize,
    ) -> Parsed<()> {
        let mut names = Vec::new();
        for p in params {
            p.target.names(&mut names);
        }
        if let Some(r) = rest {
            r.names(&mut names);
        }
        if made_strict {
            if let Some((n, at)) = name {
                self.check_strict_name(n, *at)?;
            }
            for n in &names {
                self.check_strict_name(n, start)?;
            }
        }
        // The same name twice: allowed only in a plain function with
        // plain parameters outside strict code.
        if self.ctx.strict || !simple || kind != FnKind::Normal {
            for (i, n) in names.iter().enumerate() {
                if names[..i].contains(n) {
                    return self.fail_at(start, "two parameters with one name");
                }
            }
        }
        Ok(())
    }
}

struct Saved(Ctx, Vec<Label>, u32, u32, Option<usize>, Option<usize>);

pub(crate) fn units(s: &str) -> Units {
    s.encode_utf16().collect()
}

fn has_expression(p: &PatElem) -> bool {
    p.default.is_some() || pattern_has_expression(&p.target)
}

/// A default or a computed key somewhere in the pattern.
fn pattern_has_expression(p: &Pattern) -> bool {
    match p {
        Pattern::Name(..) | Pattern::Target(_) => false,
        Pattern::Object { props, rest } => {
            props
                .iter()
                .any(|p| matches!(p.key, Key::Computed(_)) || has_expression(&p.value))
                || rest.as_deref().is_some_and(pattern_has_expression)
        }
        Pattern::Array { elems, rest } => {
            elems.iter().flatten().any(has_expression)
                || rest.as_deref().is_some_and(pattern_has_expression)
        }
    }
}
