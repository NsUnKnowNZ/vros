//! Statements, declarations and modules (ECMA-262 §14 to §16).

use super::{Label, Parsed, Parser};
use crate::ast::*;
use crate::lex::{Kw, P, Tok};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

impl Parser<'_> {
    /// Whether `let` here starts a declaration: a name, `[` or `{`
    /// follows.
    fn let_declares(&self) -> Parsed<bool> {
        if !self.is_word(Kw::Let) {
            return Ok(false);
        }
        let next = self.peek()?;
        Ok(match next.tok {
            Tok::Punct(P::LBracket | P::LBrace) => true,
            Tok::Ident { .. } => true,
            // `let` then a word: a declaration unless the word is an
            // operator here (`let in x`, `let instanceof x`).
            Tok::Word(k) => matches!(k, Kw::Yield | Kw::Await | Kw::Let) || (!k.reserved()),
            _ => false,
        })
    }

    /// A statement, or a declaration where one may stand.
    pub(super) fn statement_or_declaration(&mut self, top: bool) -> Parsed<Stmt> {
        let at = self.at();
        match self.tok.tok {
            Tok::Word(Kw::Function) => {
                self.advance()?;
                let f = self.function_declaration(at, false, false)?;
                Ok(Stmt {
                    at,
                    kind: StmtKind::Function(f),
                })
            }
            Tok::Word(Kw::Async) => {
                let next = self.peek()?;
                if next.tok == Tok::Word(Kw::Function) && !next.newline {
                    self.advance()?;
                    self.advance()?;
                    let f = self.function_declaration(at, true, false)?;
                    return Ok(Stmt {
                        at,
                        kind: StmtKind::Function(f),
                    });
                }
                self.statement()
            }
            Tok::Word(Kw::Class) => {
                let c = self.class(true)?;
                Ok(Stmt {
                    at,
                    kind: StmtKind::Class(c),
                })
            }
            Tok::Word(Kw::Const) => {
                self.advance()?;
                let decls = self.declarators(VarKind::Const, false)?;
                self.semicolon()?;
                Ok(Stmt {
                    at,
                    kind: StmtKind::Var(VarKind::Const, decls),
                })
            }
            Tok::Word(Kw::Let) if self.let_declares()? => {
                self.advance()?;
                let decls = self.declarators(VarKind::Let, false)?;
                self.semicolon()?;
                Ok(Stmt {
                    at,
                    kind: StmtKind::Var(VarKind::Let, decls),
                })
            }
            Tok::Word(Kw::Import) => {
                // `import(` and `import.` are expressions.
                let next = self.peek()?;
                if matches!(next.tok, Tok::Punct(P::LParen | P::Dot)) {
                    return self.statement();
                }
                if !top {
                    return self.fail("import that is not at the top of a module");
                }
                self.import_declaration()
            }
            Tok::Word(Kw::Export) if top => self.export_declaration(),
            _ => self.statement(),
        }
    }

    /// A function declaration after `function`. `default` allows it to
    /// have no name (`export default function () {}`).
    fn function_declaration(
        &mut self,
        at: u32,
        is_async: bool,
        default: bool,
    ) -> Parsed<Rc<Function>> {
        let is_generator = self.eat(P::Star)?;
        let name = if default && self.is(P::LParen) {
            None
        } else {
            let name_at = self.tok.start;
            Some((self.binding_name()?, name_at))
        };
        self.function_rest(at as usize, name, FnKind::Normal, is_async, is_generator)
    }

    /// The `a = 1, b` of a declaration.
    fn declarators(&mut self, kind: VarKind, no_in: bool) -> Parsed<Vec<Declarator>> {
        let mut out = Vec::new();
        loop {
            let at = self.tok.start;
            let target = self.binding_target()?;
            if kind != VarKind::Var {
                let mut names = Vec::new();
                target.names(&mut names);
                if names.iter().any(|n| &***n == "let") {
                    return self.fail_at(at, "let as a name declared by let or const");
                }
            }
            let init = match self.eat(P::Assign)? {
                true => Some(self.assign(no_in)?),
                false => None,
            };
            // Without a value: only a plain name of `var` or `let`,
            // or the head of `for in` and `for of`.
            let for_head = no_in && (self.is_word(Kw::In) || self.is_word(Kw::Of));
            if init.is_none() && !for_head {
                if kind == VarKind::Const {
                    return self.fail_at(at, "a const without a value");
                }
                if !matches!(target, Pattern::Name(..)) {
                    return self.fail_at(at, "a pattern without a value");
                }
            }
            out.push(Declarator { target, init });
            if !self.eat(P::Comma)? {
                return Ok(out);
            }
        }
    }

    pub(super) fn block(&mut self) -> Parsed<Block> {
        let scope = self.new_scope();
        self.expect(P::LBrace)?;
        let mut body = Vec::new();
        while !self.is(P::RBrace) {
            if self.tok.tok == Tok::Eof {
                return self.unexpected();
            }
            body.push(self.statement_or_declaration(false)?);
        }
        self.advance()?;
        Ok(Block { scope, body })
    }

    /// The body of an `if`, a loop or a label: one statement. In plain
    /// code a function may be declared as an `if`'s body, as if in a
    /// block of its own.
    fn sub_statement(&mut self, allow_function: bool) -> Parsed<Stmt> {
        let at = self.at();
        if self.is_word(Kw::Function) {
            if !allow_function || self.ctx.strict {
                return self.fail("a function declared where only a statement may stand");
            }
            self.advance()?;
            if self.is(P::Star) {
                return self.fail("a generator declared where only a statement may stand");
            }
            let scope = self.new_scope();
            let f = self.function_declaration(at, false, false)?;
            return Ok(Stmt {
                at,
                kind: StmtKind::Block(Block {
                    scope,
                    body: vec![Stmt {
                        at,
                        kind: StmtKind::Function(f),
                    }],
                }),
            });
        }
        self.statement()
    }

    fn loop_body(&mut self) -> Parsed<Box<Stmt>> {
        self.loops += 1;
        let body = self.sub_statement(false)?;
        self.loops -= 1;
        Ok(Box::new(body))
    }

    pub(super) fn statement(&mut self) -> Parsed<Stmt> {
        self.enter()?;
        let s = self.statement_inner();
        self.leave();
        s
    }

    fn statement_inner(&mut self) -> Parsed<Stmt> {
        let at = self.at();
        let kind = match self.tok.tok {
            Tok::Punct(P::LBrace) => StmtKind::Block(self.block()?),
            Tok::Punct(P::Semi) => {
                self.advance()?;
                StmtKind::Empty
            }
            Tok::Word(Kw::Var) => {
                self.advance()?;
                let decls = self.declarators(VarKind::Var, false)?;
                self.semicolon()?;
                StmtKind::Var(VarKind::Var, decls)
            }
            Tok::Word(Kw::If) => {
                // A chain of `else if` is read in a loop: it can be
                // thousands long.
                let mut arms = Vec::new();
                let mut other = None;
                loop {
                    let arm_at = self.at();
                    self.advance()?;
                    self.expect(P::LParen)?;
                    let test = self.expression(false)?;
                    self.expect(P::RParen)?;
                    let then = Box::new(self.sub_statement(true)?);
                    arms.push((arm_at, test, then));
                    if !self.eat_word(Kw::Else)? {
                        break;
                    }
                    if !self.is_word(Kw::If) {
                        other = Some(Box::new(self.sub_statement(true)?));
                        break;
                    }
                }
                while arms.len() > 1 {
                    let Some((arm_at, test, then)) = arms.pop() else {
                        break;
                    };
                    other = Some(Box::new(Stmt {
                        at: arm_at,
                        kind: StmtKind::If(test, then, other),
                    }));
                }
                match arms.pop() {
                    Some((_, test, then)) => StmtKind::If(test, then, other),
                    None => return self.unexpected(),
                }
            }
            Tok::Word(Kw::For) => return self.for_statement(),
            Tok::Word(Kw::While) => {
                self.advance()?;
                self.expect(P::LParen)?;
                let test = self.expression(false)?;
                self.expect(P::RParen)?;
                StmtKind::While(test, self.loop_body()?)
            }
            Tok::Word(Kw::Do) => {
                self.advance()?;
                let body = self.loop_body()?;
                self.expect_word(Kw::While)?;
                self.expect(P::LParen)?;
                let test = self.expression(false)?;
                self.expect(P::RParen)?;
                // A `;` after `do ... while (x)` may always be left out.
                self.eat(P::Semi)?;
                StmtKind::DoWhile(body, test)
            }
            Tok::Word(Kw::Return) => {
                if !self.ctx.in_function {
                    return self.fail("return outside a function");
                }
                self.advance()?;
                let value = if self.is(P::Semi)
                    || self.is(P::RBrace)
                    || self.tok.tok == Tok::Eof
                    || self.tok.newline
                {
                    None
                } else {
                    Some(self.expression(false)?)
                };
                self.semicolon()?;
                StmtKind::Return(value)
            }
            Tok::Word(Kw::Break) | Tok::Word(Kw::Continue) => {
                let is_break = self.is_word(Kw::Break);
                self.advance()?;
                let label = match self.tok.newline {
                    true => None,
                    false => self.name_here()?,
                };
                match &label {
                    Some(l) => {
                        self.advance()?;
                        match self.labels.iter().rev().find(|x| x.name == *l) {
                            None => {
                                return self
                                    .fail_at(at as usize, "a label that is not around this");
                            }
                            Some(x) if !is_break && !x.is_loop => {
                                return self
                                    .fail_at(at as usize, "continue to a label that is no loop");
                            }
                            Some(_) => {}
                        }
                    }
                    None => {
                        if self.loops == 0 && (!is_break || self.switches == 0) {
                            return self.fail_at(at as usize, "break or continue outside a loop");
                        }
                    }
                }
                self.semicolon()?;
                match is_break {
                    true => StmtKind::Break(label),
                    false => StmtKind::Continue(label),
                }
            }
            Tok::Word(Kw::Throw) => {
                self.advance()?;
                if self.tok.newline {
                    return self.fail("a line end after throw");
                }
                let value = self.expression(false)?;
                self.semicolon()?;
                StmtKind::Throw(value)
            }
            Tok::Word(Kw::Try) => {
                self.advance()?;
                let block = self.block()?;
                let mut catch = None;
                if self.eat_word(Kw::Catch)? {
                    let scope = self.new_scope();
                    let mut param = None;
                    if self.eat(P::LParen)? {
                        param = Some(self.binding_target()?);
                        self.expect(P::RParen)?;
                    }
                    catch = Some(Catch {
                        scope,
                        param,
                        body: self.block()?,
                    });
                }
                let finally = match self.eat_word(Kw::Finally)? {
                    true => Some(self.block()?),
                    false => None,
                };
                if catch.is_none() && finally.is_none() {
                    return self.fail("a try with neither catch nor finally");
                }
                StmtKind::Try {
                    block,
                    catch,
                    finally,
                }
            }
            Tok::Word(Kw::Switch) => {
                self.advance()?;
                self.expect(P::LParen)?;
                let subject = self.expression(false)?;
                self.expect(P::RParen)?;
                self.expect(P::LBrace)?;
                let scope = self.new_scope();
                let mut cases: Vec<Case> = Vec::new();
                let mut has_default = false;
                self.switches += 1;
                while !self.eat(P::RBrace)? {
                    let test = if self.eat_word(Kw::Default)? {
                        if has_default {
                            return self.fail("a second default in a switch");
                        }
                        has_default = true;
                        None
                    } else {
                        self.expect_word(Kw::Case)?;
                        Some(self.expression(false)?)
                    };
                    self.expect(P::Colon)?;
                    let mut body = Vec::new();
                    while !matches!(
                        self.tok.tok,
                        Tok::Word(Kw::Case | Kw::Default) | Tok::Punct(P::RBrace)
                    ) {
                        if self.tok.tok == Tok::Eof {
                            return self.unexpected();
                        }
                        body.push(self.statement_or_declaration(false)?);
                    }
                    cases.push(Case { test, body });
                }
                self.switches -= 1;
                StmtKind::Switch {
                    scope,
                    subject,
                    cases,
                }
            }
            Tok::Word(Kw::With) => {
                if self.ctx.strict {
                    return self.fail("with in strict code");
                }
                self.advance()?;
                self.expect(P::LParen)?;
                let object = self.expression(false)?;
                self.expect(P::RParen)?;
                let scope = self.new_scope();
                let body = Box::new(self.sub_statement(false)?);
                StmtKind::With {
                    object,
                    scope,
                    body,
                }
            }
            Tok::Word(Kw::Debugger) => {
                self.advance()?;
                self.semicolon()?;
                StmtKind::Debugger
            }
            Tok::Word(Kw::Function) => {
                return self.fail("a function declared where only a statement may stand");
            }
            Tok::Word(Kw::Class) => {
                return self.fail("a class declared where only a statement may stand");
            }
            Tok::Word(Kw::Let) if self.peek()?.tok == Tok::Punct(P::LBracket) => {
                return self.fail("let declared where only a statement may stand");
            }
            Tok::Word(Kw::Import)
                if !matches!(self.peek()?.tok, Tok::Punct(P::LParen | P::Dot)) =>
            {
                return self.fail("import that is not at the top of a module");
            }
            Tok::Word(Kw::Export) => {
                return self.fail("export that is not at the top of a module");
            }
            _ => {
                // A label, or an expression.
                if let Some(name) = self.name_here()? {
                    let next = self.peek()?;
                    if next.tok == Tok::Punct(P::Colon) {
                        return self.labeled(name);
                    }
                    if &*name == "async"
                        && self.is_word(Kw::Async)
                        && next.tok == Tok::Word(Kw::Function)
                        && !next.newline
                    {
                        return self.fail("a function declared where only a statement may stand");
                    }
                }
                let e = self.expression(false)?;
                self.semicolon()?;
                StmtKind::Expr(e)
            }
        };
        Ok(Stmt { at, kind })
    }

    fn labeled(&mut self, name: Name) -> Parsed<Stmt> {
        let at = self.at();
        if self.labels.iter().any(|l| l.name == name) {
            return self.fail("a label used twice");
        }
        self.advance()?;
        self.advance()?;
        // Labels on labels on a loop all name the loop.
        let mut probe = self.tok.tok.clone();
        let mut ahead = None;
        let is_loop = loop {
            match probe {
                Tok::Word(Kw::For | Kw::While | Kw::Do) => break true,
                Tok::Ident { .. } | Tok::Word(_) if ahead.is_none() => {
                    // `a: b: for (...)`: look past one more label by
                    // reading on from here and coming back.
                    let pos = self.lex.pos();
                    let colon = self.lex.token();
                    let after = self.lex.token();
                    self.lex.seek(pos);
                    match (colon, after) {
                        (Ok(c), Ok(a)) if c.tok == Tok::Punct(P::Colon) => {
                            probe = a.tok;
                            ahead = Some(());
                        }
                        _ => break false,
                    }
                }
                _ => break false,
            }
        };
        self.labels.push(Label {
            name: name.clone(),
            is_loop,
        });
        // A labelled function is allowed in plain code only.
        let body = if self.is_word(Kw::Function) {
            if self.ctx.strict {
                return self.fail("a function declared where only a statement may stand");
            }
            let at = self.at();
            self.advance()?;
            if self.is(P::Star) {
                return self.fail("a generator declared where only a statement may stand");
            }
            let f = self.function_declaration(at, false, false)?;
            Stmt {
                at,
                kind: StmtKind::Function(f),
            }
        } else {
            self.statement()?
        };
        self.labels.pop();
        Ok(Stmt {
            at,
            kind: StmtKind::Labeled(name, Box::new(body)),
        })
    }

    fn for_statement(&mut self) -> Parsed<Stmt> {
        let at = self.at();
        self.advance()?;
        let each_awaited = self.is_word(Kw::Await) && self.ctx.is_async;
        if each_awaited {
            self.await_at = Some(self.tok.start);
            self.advance()?;
        }
        self.expect(P::LParen)?;
        let scope = self.new_scope();
        // What stands before the first `;`, `in` or `of`.
        let head_at = self.tok.start;
        let mut init = None;
        let mut head = None;
        let starts_with_let = self.is_word(Kw::Let);
        let starts_with_async = self.is_word(Kw::Async);
        if self.is(P::Semi) {
        } else if self.is_word(Kw::Var) || self.is_word(Kw::Const) || self.let_declares()? {
            let kind = match self.tok.tok {
                Tok::Word(Kw::Var) => VarKind::Var,
                Tok::Word(Kw::Const) => VarKind::Const,
                _ => VarKind::Let,
            };
            self.advance()?;
            let mut decls = self.declarators(kind, true)?;
            if self.is_word(Kw::In) || self.is_word(Kw::Of) {
                if decls.len() != 1 {
                    return self.fail_at(head_at, "more than one declaration before in or of");
                }
                let d = decls.remove(0);
                // A value is allowed only in the old
                // `for (var a = 1 in o)` of plain code.
                if d.init.is_some()
                    && (self.is_word(Kw::Of)
                        || self.ctx.strict
                        || kind != VarKind::Var
                        || !matches!(d.target, Pattern::Name(..)))
                {
                    return self.fail_at(head_at, "a value in the head of for in or for of");
                }
                head = Some(ForHead::Var {
                    kind,
                    target: d.target,
                    init: d.init,
                });
            } else {
                init = Some(ForInit::Var(kind, decls));
            }
        } else {
            let outer = self.pending.take();
            self.arrow_at = self.tok.start;
            let e = {
                // Read as `expression(true)`, but keeping what may be
                // a pattern for `in` and `of`.
                let first = self.assign_cover(true)?;
                if self.is(P::Comma) {
                    self.settle()?;
                    let mut list = vec![first];
                    while self.eat(P::Comma)? {
                        list.push(self.assign(true)?);
                    }
                    Expr::new(head_at as u32, ExprKind::Seq(list))
                } else {
                    first
                }
            };
            if self.is_word(Kw::In) || self.is_word(Kw::Of) {
                if self.is_word(Kw::Of) {
                    if starts_with_let {
                        return self.fail_at(head_at, "let before of");
                    }
                    if starts_with_async
                        && !each_awaited
                        && matches!(&e.kind, ExprKind::Ident(n) if &**n == "async")
                        && !e.paren
                    {
                        return self.fail_at(head_at, "async before of");
                    }
                }
                self.pending = None;
                if matches!(e.kind, ExprKind::Assign(..)) {
                    return self.fail_at(head_at, "not something that can be assigned to");
                }
                head = Some(ForHead::Target(self.pattern_of(e)?));
            } else {
                self.settle()?;
                init = Some(ForInit::Expr(e));
            }
            self.pending = outer;
        }
        let kind = if let Some(head) = head {
            if self.eat_word(Kw::Of)? {
                let iterable = self.assign(false)?;
                self.expect(P::RParen)?;
                StmtKind::ForOf {
                    scope,
                    head,
                    iterable,
                    body: self.loop_body()?,
                    each_awaited,
                }
            } else {
                if each_awaited {
                    return self.fail("for await needs of");
                }
                self.advance()?;
                let object = self.expression(false)?;
                self.expect(P::RParen)?;
                StmtKind::ForIn {
                    scope,
                    head,
                    object,
                    body: self.loop_body()?,
                }
            }
        } else {
            if each_awaited {
                return self.fail("for await needs of");
            }
            self.expect(P::Semi)?;
            let test = match self.is(P::Semi) {
                true => None,
                false => Some(self.expression(false)?),
            };
            self.expect(P::Semi)?;
            let update = match self.is(P::RParen) {
                true => None,
                false => Some(self.expression(false)?),
            };
            self.expect(P::RParen)?;
            StmtKind::For {
                scope,
                init,
                test,
                update,
                body: self.loop_body()?,
            }
        };
        Ok(Stmt { at, kind })
    }

    // ----- Modules -----

    /// A name in an import or export list: any word, or a string.
    fn module_name(&mut self) -> Parsed<Units> {
        let n = match &self.tok.tok {
            Tok::Str { value, .. } => {
                // It must be well-formed Unicode.
                if char::decode_utf16(value.iter().copied()).any(|c| c.is_err()) {
                    return self.fail("a module name that is not well-formed text");
                }
                Rc::from(value.as_slice())
            }
            _ => match self.property_name_here() {
                Some(n) => n,
                None => return self.unexpected(),
            },
        };
        self.advance()?;
        Ok(n)
    }

    fn module_source(&mut self) -> Parsed<Units> {
        self.expect_word(Kw::From)?;
        let Tok::Str { value, .. } = &self.tok.tok else {
            return self.unexpected();
        };
        let from = Rc::from(value.as_slice());
        self.advance()?;
        Ok(from)
    }

    /// `with { type: "json" }` after a module's name.
    fn attributes(&mut self) -> Parsed<Vec<(Units, Units)>> {
        let mut out: Vec<(Units, Units)> = Vec::new();
        if self.tok.newline || !self.eat_word(Kw::With)? {
            return Ok(out);
        }
        self.expect(P::LBrace)?;
        while !self.eat(P::RBrace)? {
            let key = self.module_name()?;
            self.expect(P::Colon)?;
            let Tok::Str { value, .. } = &self.tok.tok else {
                return self.unexpected();
            };
            let value: Units = Rc::from(value.as_slice());
            if out.iter().any(|(k, _)| *k == key) {
                return self.fail("an import attribute given twice");
            }
            self.advance()?;
            out.push((key, value));
            if !self.is(P::RBrace) {
                self.expect(P::Comma)?;
            }
        }
        Ok(out)
    }

    fn import_declaration(&mut self) -> Parsed<Stmt> {
        let at = self.at();
        if !self.module {
            return self.fail("import outside a module");
        }
        self.advance()?;
        let mut import = Import {
            from: Rc::from(&[][..]),
            default: None,
            namespace: None,
            names: Vec::new(),
            attributes: Vec::new(),
        };
        if let Tok::Str { value, .. } = &self.tok.tok {
            // `import "module"`.
            import.from = Rc::from(value.as_slice());
            self.advance()?;
        } else {
            let mut more = true;
            if self.is_name() && !self.is(P::LBrace) {
                import.default = Some(self.binding_name()?);
                more = self.eat(P::Comma)?;
            }
            if more {
                if self.eat(P::Star)? {
                    self.expect_word(Kw::As)?;
                    import.namespace = Some(self.binding_name()?);
                } else {
                    self.expect(P::LBrace)?;
                    while !self.eat(P::RBrace)? {
                        let was_string = matches!(self.tok.tok, Tok::Str { .. });
                        let local_ok = self.is_name();
                        let name_at = self.tok.start;
                        let name = self.module_name()?;
                        let local: Name = if self.eat_word(Kw::As)? {
                            self.binding_name()?
                        } else {
                            if was_string || !local_ok {
                                return self.fail_at(name_at, "an import that needs a local name");
                            }
                            let text: alloc::string::String =
                                char::decode_utf16(name.iter().copied()).flatten().collect();
                            self.check_binding_name(&text, name_at)?;
                            Rc::from(text.as_str())
                        };
                        import.names.push((name, local));
                        if !self.is(P::RBrace) {
                            self.expect(P::Comma)?;
                        }
                    }
                }
            }
            import.from = self.module_source()?;
        }
        import.attributes = self.attributes()?;
        self.semicolon()?;
        Ok(Stmt {
            at,
            kind: StmtKind::Import(import),
        })
    }

    fn export_declaration(&mut self) -> Parsed<Stmt> {
        let at = self.at();
        if !self.module {
            return self.fail("export outside a module");
        }
        self.advance()?;
        let export = if self.eat(P::Star)? {
            let name = match self.eat_word(Kw::As)? {
                true => Some(self.module_name()?),
                false => None,
            };
            let from = self.module_source()?;
            let attributes = self.attributes()?;
            self.semicolon()?;
            Export::All {
                name,
                from,
                attributes,
            }
        } else if self.eat(P::LBrace)? {
            let mut names = Vec::new();
            let mut needs_from = None;
            while !self.eat(P::RBrace)? {
                // Without `from`, the local side must be a name that
                // can be a variable.
                if needs_from.is_none()
                    && (matches!(self.tok.tok, Tok::Str { .. }) || !self.is_name())
                {
                    needs_from = Some(self.tok.start);
                }
                let local = self.module_name()?;
                let exported = match self.eat_word(Kw::As)? {
                    true => self.module_name()?,
                    false => local.clone(),
                };
                names.push((local, exported));
                if !self.is(P::RBrace) {
                    self.expect(P::Comma)?;
                }
            }
            let mut from = None;
            let mut attributes = Vec::new();
            if self.is_word(Kw::From) {
                from = Some(self.module_source()?);
                attributes = self.attributes()?;
            } else if let Some(at) = needs_from {
                return self.fail_at(at, "an export of something that is no variable");
            }
            self.semicolon()?;
            Export::Names {
                names,
                from,
                attributes,
            }
        } else if self.eat_word(Kw::Default)? {
            let at = self.at();
            let kind = match self.tok.tok {
                Tok::Word(Kw::Function) => {
                    self.advance()?;
                    StmtKind::Function(self.function_declaration(at, false, true)?)
                }
                Tok::Word(Kw::Async)
                    if {
                        let next = self.peek()?;
                        next.tok == Tok::Word(Kw::Function) && !next.newline
                    } =>
                {
                    self.advance()?;
                    self.advance()?;
                    StmtKind::Function(self.function_declaration(at, true, true)?)
                }
                Tok::Word(Kw::Class) => StmtKind::Class(self.class(false)?),
                _ => {
                    let e = self.assign(false)?;
                    self.semicolon()?;
                    StmtKind::Expr(e)
                }
            };
            Export::Default(Box::new(Stmt { at, kind }))
        } else {
            match self.tok.tok {
                Tok::Word(Kw::Var | Kw::Let | Kw::Const | Kw::Function | Kw::Class | Kw::Async) => {
                    let s = match self.is_word(Kw::Var) {
                        true => self.statement()?,
                        false => self.statement_or_declaration(false)?,
                    };
                    if !matches!(
                        s.kind,
                        StmtKind::Var(..) | StmtKind::Function(_) | StmtKind::Class(_)
                    ) {
                        return self
                            .fail_at(at as usize, "an export of something that is no declaration");
                    }
                    Export::Decl(Box::new(s))
                }
                _ => return self.unexpected(),
            }
        };
        Ok(Stmt {
            at,
            kind: StmtKind::Export(export),
        })
    }
}
