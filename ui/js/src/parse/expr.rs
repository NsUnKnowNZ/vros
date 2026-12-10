//! Expressions (ECMA-262 §13).

use super::{Parsed, Parser, units};
use crate::ast::*;
use crate::lex::{Kw, P, Tok};
use crate::num;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

/// An arrow function not in parentheses: nothing may be applied to it.
fn is_arrow(e: &Expr) -> bool {
    !e.paren && matches!(&e.kind, ExprKind::Function(f) if f.kind == FnKind::Arrow)
}

/// A binary operator's strength and what it is.
enum Op {
    Binary(Binary),
    Logical(Logical),
}

fn binary_op(t: &Tok) -> Option<(u8, Op)> {
    use Binary::*;
    Some(match t {
        Tok::Punct(p) => match p {
            P::Nullish => (1, Op::Logical(Logical::Nullish)),
            P::OrOr => (2, Op::Logical(Logical::Or)),
            P::AndAnd => (3, Op::Logical(Logical::And)),
            P::Or => (4, Op::Binary(BitOr)),
            P::Xor => (5, Op::Binary(BitXor)),
            P::And => (6, Op::Binary(BitAnd)),
            P::Eq => (7, Op::Binary(Eq)),
            P::Ne => (7, Op::Binary(Ne)),
            P::StrictEq => (7, Op::Binary(StrictEq)),
            P::StrictNe => (7, Op::Binary(StrictNe)),
            P::Lt => (8, Op::Binary(Lt)),
            P::Gt => (8, Op::Binary(Gt)),
            P::Le => (8, Op::Binary(Le)),
            P::Ge => (8, Op::Binary(Ge)),
            P::Shl => (9, Op::Binary(Shl)),
            P::Shr => (9, Op::Binary(Shr)),
            P::UShr => (9, Op::Binary(UShr)),
            P::Plus => (10, Op::Binary(Add)),
            P::Minus => (10, Op::Binary(Sub)),
            P::Star => (11, Op::Binary(Mul)),
            P::Slash => (11, Op::Binary(Div)),
            P::Percent => (11, Op::Binary(Rem)),
            P::StarStar => (12, Op::Binary(Exp)),
            _ => return None,
        },
        Tok::Word(Kw::In) => (8, Op::Binary(In)),
        Tok::Word(Kw::Instanceof) => (8, Op::Binary(Instanceof)),
        _ => return None,
    })
}

fn assign_op(p: P) -> Option<Op> {
    use Binary::*;
    Some(match p {
        P::PlusAssign => Op::Binary(Add),
        P::MinusAssign => Op::Binary(Sub),
        P::StarAssign => Op::Binary(Mul),
        P::SlashAssign => Op::Binary(Div),
        P::PercentAssign => Op::Binary(Rem),
        P::StarStarAssign => Op::Binary(Exp),
        P::ShlAssign => Op::Binary(Shl),
        P::ShrAssign => Op::Binary(Shr),
        P::UShrAssign => Op::Binary(UShr),
        P::AndAssign => Op::Binary(BitAnd),
        P::OrAssign => Op::Binary(BitOr),
        P::XorAssign => Op::Binary(BitXor),
        P::AndAndAssign => Op::Logical(Logical::And),
        P::OrOrAssign => Op::Logical(Logical::Or),
        P::NullishAssign => Op::Logical(Logical::Nullish),
        _ => return None,
    })
}

impl Parser<'_> {
    /// Expressions with commas between.
    pub(super) fn expression(&mut self, no_in: bool) -> Parsed<Expr> {
        let at = self.at();
        let first = self.assign(no_in)?;
        if !self.is(P::Comma) {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat(P::Comma)? {
            list.push(self.assign(no_in)?);
        }
        Ok(Expr::new(at, ExprKind::Seq(list)))
    }

    /// One expression without commas, which is certainly no pattern.
    pub(super) fn assign(&mut self, no_in: bool) -> Parsed<Expr> {
        let outer = self.pending.take();
        let e = self.assign_cover(no_in)?;
        self.settle()?;
        self.pending = outer;
        Ok(e)
    }

    /// One expression without commas, which the caller may still turn
    /// into a pattern: what is only valid in one stays in `pending`.
    pub(super) fn assign_cover(&mut self, no_in: bool) -> Parsed<Expr> {
        self.enter()?;
        let e = self.assign_inner(no_in);
        self.leave();
        e
    }

    fn assign_inner(&mut self, no_in: bool) -> Parsed<Expr> {
        let start = self.tok.start;
        let at = self.at();
        self.arrow_at = start;
        if self.is_word(Kw::Yield) && self.ctx.is_generator {
            return self.yield_expr(no_in);
        }
        let outer = self.pending.take();
        let was_async = self.is_word(Kw::Async);
        let left = self.conditional(no_in)?;
        if is_arrow(&left) {
            self.pending = outer.or(self.pending);
            return Ok(left);
        }
        // `x => ...` and `async x => ...`.
        if !left.paren
            && let ExprKind::Ident(n) = &left.kind
        {
            if self.is(P::Arrow) {
                let param = PatElem {
                    target: Pattern::Name(n.clone(), left.at),
                    default: None,
                };
                self.check_binding_name(n, start)?;
                return self.arrow_rest(start, vec![param], None, false, no_in);
            }
            if was_async && &**n == "async" && !self.tok.newline && self.is_name() {
                let name_at = self.at();
                let name = self.binding_name()?;
                if &*name == "await" || !self.is(P::Arrow) {
                    return self.unexpected();
                }
                let param = PatElem {
                    target: Pattern::Name(name, name_at),
                    default: None,
                };
                return self.arrow_rest(start, vec![param], None, true, no_in);
            }
        }
        let bare_literal =
            !left.paren && matches!(left.kind, ExprKind::Object(_) | ExprKind::Array(_));
        if !bare_literal {
            self.settle()?;
        }
        let Tok::Punct(p) = self.tok.tok else {
            self.pending = outer.or(self.pending);
            return Ok(left);
        };
        if p == P::Assign {
            let target = self.pattern_of(left)?;
            self.pending = None;
            self.advance()?;
            let value = self.assign(no_in)?;
            self.pending = outer;
            return Ok(Expr::new(
                at,
                ExprKind::Assign(Box::new(target), Box::new(value)),
            ));
        }
        let Some(op) = assign_op(p) else {
            self.pending = outer.or(self.pending);
            return Ok(left);
        };
        self.settle()?;
        self.check_simple_target(&left)?;
        self.advance()?;
        let value = Box::new(self.assign(no_in)?);
        self.pending = outer;
        let left = Box::new(left);
        Ok(Expr::new(
            at,
            match op {
                Op::Binary(b) => ExprKind::AssignOp(b, left, value),
                Op::Logical(l) => ExprKind::AssignLogical(l, left, value),
            },
        ))
    }

    fn yield_expr(&mut self, no_in: bool) -> Parsed<Expr> {
        let at = self.at();
        if self.ctx.params {
            return self.fail("yield in a function's parameters");
        }
        self.yield_at = Some(self.tok.start);
        self.advance()?;
        let mut delegate = false;
        let value = if self.tok.newline {
            None
        } else if self.eat(P::Star)? {
            delegate = true;
            Some(Box::new(self.assign(no_in)?))
        } else {
            match self.tok.tok {
                Tok::Eof
                | Tok::Word(Kw::In | Kw::Of)
                | Tok::Punct(
                    P::RParen
                    | P::RBracket
                    | P::RBrace
                    | P::Comma
                    | P::Semi
                    | P::Colon
                    | P::Question,
                ) => None,
                _ => Some(Box::new(self.assign(no_in)?)),
            }
        };
        Ok(Expr::new(at, ExprKind::Yield { value, delegate }))
    }

    /// An arrow function from its `=>` on.
    fn arrow_rest(
        &mut self,
        start: usize,
        params: Vec<PatElem>,
        rest: Option<Pattern>,
        is_async: bool,
        no_in: bool,
    ) -> Parsed<Expr> {
        if self.tok.newline {
            return self.fail("a line end before =>");
        }
        if self.yield_at.is_some_and(|p| p >= start) {
            return self.fail_at(start, "yield in an arrow function's parameters");
        }
        if self.await_at.is_some_and(|p| p >= start) {
            return self.fail_at(start, "await in an arrow function's parameters");
        }
        for p in &params {
            self.check_declares(&p.target, start)?;
        }
        if is_async {
            let mut names = Vec::new();
            for p in &params {
                p.target.names(&mut names);
            }
            if let Some(r) = &rest {
                r.names(&mut names);
            }
            if names.iter().any(|n| &***n == "await") {
                return self.fail_at(start, "await as a parameter of an async function");
            }
        }
        let saved = self.function_enter(FnKind::Arrow, is_async, false);
        // The token after the arrow is read inside the function.
        self.expect(P::Arrow)?;
        let id = self.functions;
        self.functions += 1;
        let scope = self.new_scope();
        let f = if self.is(P::LBrace) {
            self.function_body(
                start,
                id,
                scope,
                None,
                FnKind::Arrow,
                params,
                rest,
                saved.0.strict,
            )?
        } else {
            let simple = rest.is_none()
                && params
                    .iter()
                    .all(|p| p.default.is_none() && matches!(p.target, Pattern::Name(..)));
            let has_exprs = params.iter().any(super::has_expression)
                || rest.as_ref().is_some_and(super::pattern_has_expression);
            let body_scope = has_exprs.then(|| self.new_scope());
            let at = self.at();
            let e = self.assign(no_in)?;
            self.check_parameters(&params, &rest, None, FnKind::Arrow, simple, false, start)?;
            let length = params
                .iter()
                .position(|p| p.default.is_some())
                .unwrap_or(params.len()) as u32;
            Rc::new(Function {
                id,
                name: None,
                kind: FnKind::Arrow,
                is_async,
                is_generator: false,
                strict: self.ctx.strict,
                params,
                rest,
                simple,
                length,
                body: vec![Stmt {
                    at,
                    kind: StmtKind::Return(Some(e)),
                }],
                expr_body: true,
                scope,
                body_scope,
                src: (start as u32, self.prev_end as u32),
            })
        };
        self.function_leave(saved);
        Ok(Expr::new(start as u32, ExprKind::Function(f)))
    }

    fn conditional(&mut self, no_in: bool) -> Parsed<Expr> {
        let at = self.at();
        let test = self.binary(0, no_in)?;
        if is_arrow(&test) || !self.is(P::Question) {
            return Ok(test);
        }
        self.settle()?;
        self.advance()?;
        let then = self.assign(false)?;
        self.expect(P::Colon)?;
        let other = self.assign(no_in)?;
        Ok(Expr::new(
            at,
            ExprKind::Cond(Box::new(test), Box::new(then), Box::new(other)),
        ))
    }

    fn binary(&mut self, min: u8, no_in: bool) -> Parsed<Expr> {
        let at = self.at();
        let mut left = if let Tok::Private(name) = &self.tok.tok {
            // `#name in object`.
            let name: Name = Rc::from(name.as_str());
            let name_at = self.tok.start;
            self.advance()?;
            if !self.is_word(Kw::In) || min > 8 || no_in {
                return self.fail_at(name_at, "a private name that stands alone");
            }
            self.use_private(&name, name_at)?;
            self.advance()?;
            let right = self.binary(9, no_in)?;
            Expr::new(at, ExprKind::PrivateIn(name, Box::new(right)))
        } else {
            self.unary()?
        };
        let mut links = 0;
        loop {
            if is_arrow(&left) {
                break;
            }
            links += 1;
            if links > self.chain_max {
                return self.fail("code nested too deeply");
            }
            let Some((prec, op)) = binary_op(&self.tok.tok) else {
                break;
            };
            if prec < min || (no_in && self.is_word(Kw::In)) {
                break;
            }
            self.settle()?;
            self.advance()?;
            self.enter()?;
            // `**` groups from the right.
            let right = self.binary(if prec == 12 { 12 } else { prec + 1 }, no_in)?;
            self.leave();
            if is_arrow(&right) {
                return self.fail_at(right.at as usize, "an arrow function as an operand");
            }
            let kind = match op {
                Op::Binary(b) => ExprKind::Binary(b, Box::new(left), Box::new(right)),
                Op::Logical(l) => {
                    // `??` does not mix with `&&` and `||` unless
                    // parentheses say how.
                    let mixes = |e: &Expr| match &e.kind {
                        ExprKind::Logical(other, ..) if !e.paren => {
                            (*other == Logical::Nullish) != (l == Logical::Nullish)
                        }
                        _ => false,
                    };
                    if mixes(&left) || mixes(&right) {
                        return self
                            .fail_at(at as usize, "?? mixed with && or || without parentheses");
                    }
                    ExprKind::Logical(l, Box::new(left), Box::new(right))
                }
            };
            left = Expr::new(at, kind);
        }
        Ok(left)
    }

    fn unary(&mut self) -> Parsed<Expr> {
        let at = self.at();
        let op = match self.tok.tok {
            Tok::Punct(P::Not) => Unary::Not,
            Tok::Punct(P::Tilde) => Unary::BitNot,
            Tok::Punct(P::Plus) => Unary::Plus,
            Tok::Punct(P::Minus) => Unary::Neg,
            Tok::Word(Kw::Typeof) => Unary::Typeof,
            Tok::Word(Kw::Void) => Unary::Void,
            Tok::Word(Kw::Delete) => Unary::Delete,
            Tok::Punct(P::Inc | P::Dec) => {
                let inc = self.is(P::Inc);
                self.advance()?;
                self.enter()?;
                let target = self.unary()?;
                self.leave();
                self.check_simple_target(&target)?;
                return Ok(Expr::new(
                    at,
                    ExprKind::Update {
                        inc,
                        prefix: true,
                        target: Box::new(target),
                    },
                ));
            }
            Tok::Word(Kw::Await) if self.ctx.is_async => {
                if self.ctx.params {
                    return self.fail("await in a function's parameters");
                }
                self.await_at = Some(self.tok.start);
                self.advance()?;
                self.enter()?;
                let value = self.unary()?;
                self.leave();
                if self.is(P::StarStar) {
                    return self.fail("a unary operator right before **");
                }
                return Ok(Expr::new(at, ExprKind::Await(Box::new(value))));
            }
            _ => return self.postfix(),
        };
        self.advance()?;
        self.enter()?;
        let operand = self.unary()?;
        self.leave();
        if op == Unary::Delete {
            match &operand.kind {
                ExprKind::Ident(_) if self.ctx.strict => {
                    return self.fail_at(at as usize, "delete of a name in strict code");
                }
                ExprKind::Private { .. } => {
                    return self.fail_at(at as usize, "delete of a private name");
                }
                ExprKind::Chain(inner) if matches!(inner.kind, ExprKind::Private { .. }) => {
                    return self.fail_at(at as usize, "delete of a private name");
                }
                _ => {}
            }
        }
        if self.is(P::StarStar) {
            return self.fail("a unary operator right before **");
        }
        Ok(Expr::new(at, ExprKind::Unary(op, Box::new(operand))))
    }

    fn postfix(&mut self) -> Parsed<Expr> {
        let at = self.at();
        let e = self.lhs()?;
        if (self.is(P::Inc) || self.is(P::Dec)) && !self.tok.newline && !is_arrow(&e) {
            self.settle()?;
            self.check_simple_target(&e)?;
            let inc = self.is(P::Inc);
            self.advance()?;
            return Ok(Expr::new(
                at,
                ExprKind::Update {
                    inc,
                    prefix: false,
                    target: Box::new(e),
                },
            ));
        }
        Ok(e)
    }

    /// A value with what is applied to it: `.name`, `[index]`, calls.
    pub(super) fn lhs(&mut self) -> Parsed<Expr> {
        let at = self.at();
        let can_arrow = self.tok.start == self.arrow_at;
        let async_word = self.is_word(Kw::Async);
        let e = match self.tok.tok {
            Tok::Word(Kw::New) => self.new_expr()?,
            Tok::Word(Kw::Super) => self.super_expr()?,
            Tok::Word(Kw::Import) => self.import_expr()?,
            _ => self.primary(can_arrow)?,
        };
        if is_arrow(&e) {
            return Ok(e);
        }
        self.chain(e, at, true, can_arrow && async_word)
    }

    fn chain(&mut self, mut e: Expr, at: u32, calls: bool, mut async_arrow: bool) -> Parsed<Expr> {
        let start = e.at as usize;
        let mut optional_seen = false;
        let mut links = 0;
        loop {
            links += 1;
            if links > self.chain_max {
                return self.fail("code nested too deeply");
            }
            match &self.tok.tok {
                Tok::Punct(P::Dot) => {
                    self.settle()?;
                    self.advance()?;
                    e = self.member(e, at, false)?;
                }
                Tok::Punct(P::OptionalDot) => {
                    self.settle()?;
                    if !calls {
                        return self.fail("?. in what new is applied to");
                    }
                    self.advance()?;
                    optional_seen = true;
                    e = match self.tok.tok {
                        Tok::Punct(P::LParen) => {
                            let (args, _) = self.arguments(false)?;
                            Expr::new(
                                at,
                                ExprKind::Call {
                                    callee: Box::new(e),
                                    args,
                                    optional: true,
                                },
                            )
                        }
                        Tok::Punct(P::LBracket) => {
                            self.advance()?;
                            let index = self.expression(false)?;
                            self.expect(P::RBracket)?;
                            Expr::new(
                                at,
                                ExprKind::Index {
                                    object: Box::new(e),
                                    index: Box::new(index),
                                    optional: true,
                                },
                            )
                        }
                        Tok::Template { .. } => {
                            return self.fail("a template after ?.");
                        }
                        _ => self.member(e, at, true)?,
                    };
                }
                Tok::Punct(P::LBracket) => {
                    self.settle()?;
                    self.advance()?;
                    let index = self.expression(false)?;
                    self.expect(P::RBracket)?;
                    e = Expr::new(
                        at,
                        ExprKind::Index {
                            object: Box::new(e),
                            index: Box::new(index),
                            optional: false,
                        },
                    );
                }
                Tok::Punct(P::LParen) if calls => {
                    self.settle()?;
                    let is_async_call = async_arrow
                        && !self.tok.newline
                        && matches!(&e.kind, ExprKind::Ident(n) if &**n == "async");
                    if is_async_call {
                        let outer = self.pending.take();
                        let (args, rest_comma) = self.arguments(true)?;
                        if self.is(P::Arrow) && !self.tok.newline {
                            self.pending = outer;
                            if rest_comma {
                                return self.fail("a comma after the rest parameter");
                            }
                            let mut params = Vec::new();
                            let mut rest = None;
                            let count = args.len();
                            for (i, a) in args.into_iter().enumerate() {
                                match a {
                                    Element::Expr(x) => params.push(self.element_of(x)?),
                                    Element::Spread(x) if i + 1 == count => {
                                        rest = Some(self.pattern_of(x)?);
                                    }
                                    _ => {
                                        return self
                                            .fail_at(start, "the rest parameter is not last");
                                    }
                                }
                            }
                            if let Some(r) = &rest {
                                self.check_declares(r, start)?;
                            }
                            return self.arrow_rest(start, params, rest, true, false);
                        }
                        self.settle()?;
                        self.pending = outer;
                        e = Expr::new(
                            at,
                            ExprKind::Call {
                                callee: Box::new(e),
                                args,
                                optional: false,
                            },
                        );
                    } else {
                        let (args, _) = self.arguments(false)?;
                        e = Expr::new(
                            at,
                            ExprKind::Call {
                                callee: Box::new(e),
                                args,
                                optional: false,
                            },
                        );
                    }
                }
                Tok::Template { .. } => {
                    self.settle()?;
                    if optional_seen {
                        return self.fail("a template after ?.");
                    }
                    let (cooked, raw, exprs) = self.template()?;
                    e = Expr::new(
                        at,
                        ExprKind::Tagged {
                            tag: Box::new(e),
                            cooked,
                            raw: raw.into_iter().collect(),
                            exprs,
                        },
                    );
                }
                _ => break,
            }
            async_arrow = false;
        }
        if optional_seen {
            e = Expr::new(at, ExprKind::Chain(Box::new(e)));
        }
        Ok(e)
    }

    /// After a `.` or `?.`: a name or a private name.
    fn member(&mut self, object: Expr, at: u32, optional: bool) -> Parsed<Expr> {
        if let Tok::Private(name) = &self.tok.tok {
            let name: Name = Rc::from(name.as_str());
            self.use_private(&name, self.tok.start)?;
            self.advance()?;
            return Ok(Expr::new(
                at,
                ExprKind::Private {
                    object: Box::new(object),
                    name,
                    optional,
                },
            ));
        }
        let Some(name) = self.property_name_here() else {
            return self.unexpected();
        };
        self.advance()?;
        Ok(Expr::new(
            at,
            ExprKind::Member {
                object: Box::new(object),
                name,
                optional,
            },
        ))
    }

    /// Arguments in parentheses. With `cover`, they may yet be an
    /// async arrow function's parameters; the flag says a comma
    /// followed a spread.
    fn arguments(&mut self, cover: bool) -> Parsed<(Vec<Element>, bool)> {
        self.expect(P::LParen)?;
        let mut args = Vec::new();
        let mut rest_comma = false;
        while !self.is(P::RParen) {
            let spread = self.eat(P::Ellipsis)?;
            let e = match cover {
                true => self.assign_cover(false)?,
                false => self.assign(false)?,
            };
            args.push(match spread {
                true => Element::Spread(e),
                false => Element::Expr(e),
            });
            if !self.is(P::RParen) {
                self.expect(P::Comma)?;
                rest_comma |= spread;
            }
        }
        self.advance()?;
        Ok((args, rest_comma))
    }

    fn new_expr(&mut self) -> Parsed<Expr> {
        let at = self.at();
        self.advance()?;
        if self.eat(P::Dot)? {
            let ok = matches!(self.tok.tok, Tok::Word(Kw::Target));
            if !ok {
                return self.unexpected();
            }
            if !self.ctx.new_target {
                return self.fail("new.target outside a function");
            }
            self.advance()?;
            return Ok(Expr::new(at, ExprKind::NewTarget));
        }
        self.enter()?;
        let inner_at = self.at();
        let callee = match self.tok.tok {
            Tok::Word(Kw::New) => self.new_expr()?,
            Tok::Word(Kw::Super) => self.super_expr()?,
            Tok::Word(Kw::Import) => {
                let e = self.import_expr()?;
                if matches!(e.kind, ExprKind::ImportCall(..)) {
                    return self.fail_at(inner_at as usize, "new applied to import()");
                }
                e
            }
            _ => self.primary(false)?,
        };
        self.leave();
        if is_arrow(&callee) {
            return self.fail_at(inner_at as usize, "new applied to an arrow function");
        }
        let callee = self.chain(callee, inner_at, false, false)?;
        let args = match self.is(P::LParen) {
            true => self.arguments(false)?.0,
            false => Vec::new(),
        };
        Ok(Expr::new(at, ExprKind::New(Box::new(callee), args)))
    }

    fn super_expr(&mut self) -> Parsed<Expr> {
        let at = self.at();
        self.advance()?;
        match self.tok.tok {
            Tok::Punct(P::LParen) => {
                if !self.ctx.super_call {
                    return self
                        .fail_at(at as usize, "super() outside a derived class's constructor");
                }
                let (args, _) = self.arguments(false)?;
                Ok(Expr::new(at, ExprKind::SuperCall(args)))
            }
            Tok::Punct(P::Dot) => {
                if !self.ctx.super_prop {
                    return self.fail_at(at as usize, "super outside a method");
                }
                self.advance()?;
                let Some(name) = self.property_name_here() else {
                    return self.unexpected();
                };
                self.advance()?;
                Ok(Expr::new(at, ExprKind::SuperMember(name)))
            }
            Tok::Punct(P::LBracket) => {
                if !self.ctx.super_prop {
                    return self.fail_at(at as usize, "super outside a method");
                }
                self.advance()?;
                let index = self.expression(false)?;
                self.expect(P::RBracket)?;
                Ok(Expr::new(at, ExprKind::SuperIndex(Box::new(index))))
            }
            _ => self.unexpected(),
        }
    }

    /// `import(...)` and `import.meta`.
    fn import_expr(&mut self) -> Parsed<Expr> {
        let at = self.at();
        self.advance()?;
        if self.eat(P::Dot)? {
            if !self.is_word(Kw::Meta) {
                return self.unexpected();
            }
            if !self.module {
                return self.fail("import.meta outside a module");
            }
            self.advance()?;
            return Ok(Expr::new(at, ExprKind::ImportMeta));
        }
        self.expect(P::LParen)?;
        let what = self.assign(false)?;
        let mut options = None;
        if self.eat(P::Comma)? && !self.is(P::RParen) {
            options = Some(Box::new(self.assign(false)?));
            self.eat(P::Comma)?;
        }
        self.expect(P::RParen)?;
        Ok(Expr::new(at, ExprKind::ImportCall(Box::new(what), options)))
    }

    fn primary(&mut self, can_arrow: bool) -> Parsed<Expr> {
        let at = self.at();
        let kind = match &self.tok.tok {
            Tok::Word(Kw::This) => ExprKind::This,
            Tok::Word(Kw::Null) => ExprKind::Null,
            Tok::Word(Kw::True) => ExprKind::Bool(true),
            Tok::Word(Kw::False) => ExprKind::Bool(false),
            Tok::Number(n) => {
                if self.tok.legacy && self.ctx.strict {
                    return self.fail("a number with a zero in front in strict code");
                }
                ExprKind::Number(*n)
            }
            Tok::BigInt { digits, radix } => {
                ExprKind::BigInt(Rc::from(num::radix_to_decimal(digits, *radix).as_str()))
            }
            Tok::Str { value, legacy } => {
                if *legacy && self.ctx.strict {
                    return self.fail("an octal escape in strict code");
                }
                ExprKind::Str(Rc::from(value.as_slice()))
            }
            Tok::Template { .. } => {
                let (cooked, raw, exprs) = self.template()?;
                let mut quasis = Vec::new();
                for c in cooked {
                    match c {
                        Some(c) => quasis.push(c),
                        None => return self.fail_at(at as usize, "an escape that is not valid"),
                    }
                }
                let _ = raw;
                return Ok(Expr::new(at, ExprKind::Template { quasis, exprs }));
            }
            Tok::Punct(P::LBracket) => return self.array_literal(),
            Tok::Punct(P::LBrace) => return self.object_literal(),
            Tok::Punct(P::LParen) => return self.paren(can_arrow),
            Tok::Punct(P::Slash | P::SlashAssign) => {
                self.tok = self.lex.regex(&self.tok)?;
                let Tok::Regex { body, flags } = &self.tok.tok else {
                    return self.unexpected();
                };
                let mut seen = 0u32;
                for f in flags.chars() {
                    let Some(bit) = "dgimsuvy".find(f) else {
                        return self.fail("a flag that regular expressions do not have");
                    };
                    if seen & 1 << bit != 0 {
                        return self.fail("a regular expression's flag given twice");
                    }
                    seen |= 1 << bit;
                }
                if flags.contains('u') && flags.contains('v') {
                    return self.fail("the flags u and v together");
                }
                ExprKind::Regex {
                    body: Rc::from(body.as_str()),
                    flags: Rc::from(flags.as_str()),
                }
            }
            Tok::Word(Kw::Function) => {
                self.advance()?;
                return self.function_expr(at, false);
            }
            Tok::Word(Kw::Class) => {
                let c = self.class(false)?;
                return Ok(Expr::new(at, ExprKind::Class(c)));
            }
            Tok::Word(Kw::Async) => {
                // `async function` on one line is a function.
                let next = self.peek()?;
                if next.tok == Tok::Word(Kw::Function) && !next.newline {
                    self.advance()?;
                    self.advance()?;
                    return self.function_expr(at, true);
                }
                ExprKind::Ident(self.name()?)
            }
            _ => {
                let name = self.name()?;
                return Ok(Expr::new(at, ExprKind::Ident(name)));
            }
        };
        if !matches!(kind, ExprKind::Ident(_)) {
            self.advance()?;
        }
        Ok(Expr::new(at, kind))
    }

    /// A function expression, after `function`.
    fn function_expr(&mut self, at: u32, is_async: bool) -> Parsed<Expr> {
        let is_generator = self.eat(P::Star)?;
        let mut name = None;
        if !self.is(P::LParen) {
            // Its own name is read as inside it.
            let saved = self.ctx;
            self.ctx.is_async = is_async;
            self.ctx.is_generator = is_generator;
            self.ctx.static_block = false;
            let name_at = self.tok.start;
            let n = self.binding_name();
            self.ctx = saved;
            name = Some((n?, name_at));
        }
        let f = self.function_rest(at as usize, name, FnKind::Normal, is_async, is_generator)?;
        Ok(Expr::new(at, ExprKind::Function(f)))
    }

    /// The pieces of a template: cooked values, raw values, and the
    /// expressions between them.
    #[allow(clippy::type_complexity)]
    fn template(&mut self) -> Parsed<(Vec<Option<Units>>, Vec<Units>, Vec<Expr>)> {
        let mut cooked = Vec::new();
        let mut raws = Vec::new();
        let mut exprs = Vec::new();
        loop {
            let Tok::Template {
                cooked: c,
                raw,
                tail,
            } = &self.tok.tok
            else {
                return self.unexpected();
            };
            cooked.push(c.as_ref().map(|c| Rc::from(c.as_slice())));
            raws.push(Rc::from(raw.as_slice()));
            let tail = *tail;
            self.advance()?;
            if tail {
                break;
            }
            exprs.push(self.expression(false)?);
            if !self.is(P::RBrace) {
                return self.unexpected();
            }
            self.tok = self.lex.template_rest(&self.tok)?;
        }
        Ok((cooked, raws, exprs))
    }

    fn array_literal(&mut self) -> Parsed<Expr> {
        let at = self.at();
        self.advance()?;
        let mut elems = Vec::new();
        loop {
            if self.eat(P::RBracket)? {
                break;
            }
            if self.eat(P::Comma)? {
                elems.push(Element::Hole);
                continue;
            }
            let spread = self.eat(P::Ellipsis)?;
            let e = self.assign_cover(false)?;
            elems.push(match spread {
                true => Element::Spread(e),
                false => Element::Expr(e),
            });
            if !self.is(P::RBracket) {
                self.expect(P::Comma)?;
                if spread {
                    self.spread_comma.push(at);
                }
            }
        }
        Ok(Expr::new(at, ExprKind::Array(elems)))
    }

    /// A property's key: a name, a string, a number, `[computed]` or a
    /// private name.
    pub(super) fn property_key(&mut self) -> Parsed<Key> {
        let key = match &self.tok.tok {
            Tok::Str { value, legacy } => {
                if *legacy && self.ctx.strict {
                    return self.fail("an octal escape in strict code");
                }
                Key::Name(Rc::from(value.as_slice()))
            }
            Tok::Number(n) => {
                if self.tok.legacy && self.ctx.strict {
                    return self.fail("a number with a zero in front in strict code");
                }
                Key::Name(units(&num::to_string(*n)))
            }
            Tok::BigInt { digits, radix } => {
                Key::Name(units(&num::radix_to_decimal(digits, *radix)))
            }
            Tok::Private(name) => Key::Private(Rc::from(name.as_str())),
            Tok::Punct(P::LBracket) => {
                self.advance()?;
                let e = self.assign(false)?;
                if !self.is(P::RBracket) {
                    return self.unexpected();
                }
                Key::Computed(Box::new(e))
            }
            _ => match self.property_name_here() {
                Some(n) => Key::Name(n),
                None => return self.unexpected(),
            },
        };
        self.advance()?;
        Ok(key)
    }

    fn object_literal(&mut self) -> Parsed<Expr> {
        let at = self.at();
        self.advance()?;
        let mut props = Vec::new();
        let mut proto_seen = false;
        while !self.eat(P::RBrace)? {
            if self.eat(P::Ellipsis)? {
                props.push(Prop::Spread(self.assign_cover(false)?));
            } else {
                props.push(self.property(&mut proto_seen)?);
            }
            if !self.is(P::RBrace) {
                self.expect(P::Comma)?;
            }
        }
        Ok(Expr::new(at, ExprKind::Object(props)))
    }

    fn property(&mut self, proto_seen: &mut bool) -> Parsed<Prop> {
        let start = self.tok.start;
        let mut is_async = false;
        let mut is_generator = false;
        let mut accessor = None;
        // `async`, `get` and `set` are modifiers unless they are the
        // key itself.
        if let Tok::Word(k @ (Kw::Async | Kw::Get | Kw::Set)) = self.tok.tok {
            let next = self.peek()?;
            let is_key = matches!(
                next.tok,
                Tok::Punct(P::LParen | P::Comma | P::RBrace | P::Colon | P::Assign)
            );
            if !is_key {
                if k == Kw::Async {
                    if next.newline {
                        return self.fail("a line end after async");
                    }
                    is_async = true;
                } else {
                    accessor = Some(k);
                }
                self.advance()?;
            }
        }
        if accessor.is_none() && self.eat(P::Star)? {
            is_generator = true;
        }
        let name_at = self.tok.start;
        let plain_name = match (
            is_async || is_generator || accessor.is_some(),
            self.name_here(),
        ) {
            (false, Ok(n)) => n,
            _ => None,
        };
        let is_name_token = matches!(self.tok.tok, Tok::Word(_) | Tok::Ident { .. });
        let key = self.property_key()?;
        if matches!(key, Key::Private(_)) {
            return self.fail_at(name_at, "a private name in an object literal");
        }
        if let Some(k) = accessor {
            let f = self.function_rest(start, None, FnKind::Method, false, false)?;
            return match k {
                Kw::Get => {
                    if !f.params.is_empty() || f.rest.is_some() {
                        return self.fail_at(start, "a getter with parameters");
                    }
                    Ok(Prop::Getter(key, f))
                }
                _ => {
                    if f.params.len() != 1 || f.rest.is_some() {
                        return self.fail_at(start, "a setter must have one parameter");
                    }
                    Ok(Prop::Setter(key, f))
                }
            };
        }
        if self.is(P::LParen) || is_async || is_generator {
            let f = self.function_rest(start, None, FnKind::Method, is_async, is_generator)?;
            return Ok(Prop::Method(key, f));
        }
        if self.eat(P::Colon)? {
            let is_proto =
                matches!(&key, Key::Name(n) if n.iter().copied().eq("__proto__".encode_utf16()));
            if is_proto {
                if *proto_seen {
                    self.pending
                        .get_or_insert((name_at, "__proto__ twice in an object literal"));
                }
                *proto_seen = true;
            }
            let value = self.assign_cover(false)?;
            return Ok(Prop::Value {
                key,
                value,
                shorthand: false,
            });
        }
        // `{a}` and `{a = 1}`.
        let Some(name) = plain_name else {
            if is_name_token {
                return self.fail_at(name_at, "a reserved word as a value");
            }
            return self.unexpected();
        };
        if &*name == "arguments" && self.ctx.no_arguments {
            return self.fail_at(name_at, "arguments in a class field or static block");
        }
        if self.eat(P::Assign)? {
            self.pending
                .get_or_insert((name_at, "a default in an object literal that is no pattern"));
            let default = self.assign(false)?;
            return Ok(Prop::CoverInit(name, default));
        }
        Ok(Prop::Value {
            key,
            value: Expr::new(name_at as u32, ExprKind::Ident(name)),
            shorthand: true,
        })
    }

    /// From a `(`: an expression in parentheses, or an arrow
    /// function's parameters.
    fn paren(&mut self, can_arrow: bool) -> Parsed<Expr> {
        let start = self.tok.start;
        let at = self.at();
        self.advance()?;
        let outer = self.pending.take();
        let mut items = Vec::new();
        let mut rest = None;
        let mut trailing = false;
        while !self.is(P::RParen) {
            if self.eat(P::Ellipsis)? {
                rest = Some(self.binding_target()?);
                if !self.is(P::RParen) {
                    return self.fail("the rest parameter is not last");
                }
                break;
            }
            items.push(self.assign_cover(false)?);
            if !self.eat(P::Comma)? {
                break;
            }
            trailing = self.is(P::RParen);
        }
        self.expect(P::RParen)?;
        if self.is(P::Arrow) && can_arrow {
            self.pending = None;
            let mut params = Vec::new();
            for e in items {
                params.push(self.element_of(e)?);
            }
            self.pending = outer;
            return self.arrow_rest(start, params, rest, false, false);
        }
        if rest.is_some() || trailing || items.is_empty() {
            return self.unexpected();
        }
        self.settle()?;
        self.pending = outer;
        let mut e = match items.len() {
            1 => items.remove(0),
            _ => Expr::new(at, ExprKind::Seq(items)),
        };
        e.paren = true;
        Ok(e)
    }
}
