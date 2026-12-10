//! Classes (ECMA-262 §15.7).

use super::{Parsed, Parser, Privates};
use crate::ast::*;
use crate::lex::{Kw, P, Tok};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

fn key_is(key: &Key, text: &str) -> bool {
    matches!(key, Key::Name(n) if n.iter().copied().eq(text.encode_utf16()))
}

impl Parser<'_> {
    /// Notes the use of a private name, to be checked against the
    /// classes around when they end.
    pub(super) fn use_private(&mut self, name: &Name, at: usize) -> Parsed<()> {
        match self.privates.last_mut() {
            Some(p) => {
                p.used.push((name.clone(), at));
                Ok(())
            }
            None => self.fail_at(at, "a private name outside a class"),
        }
    }

    /// Whether the word at the current token is a modifier: something
    /// follows it that it can apply to.
    fn modifier(&self) -> Parsed<bool> {
        let next = self.peek()?;
        Ok(!matches!(
            next.tok,
            Tok::Punct(P::LParen | P::Assign | P::Semi | P::RBrace) | Tok::Eof
        ))
    }

    /// A class, from its `class`.
    pub(super) fn class(&mut self, need_name: bool) -> Parsed<Rc<Class>> {
        let start = self.tok.start;
        self.advance()?;
        // All of a class is strict code.
        let outer_strict = self.ctx.strict;
        self.ctx.strict = true;
        let name = if self.is_name() {
            Some(self.binding_name()?)
        } else if need_name {
            return self.unexpected();
        } else {
            None
        };
        let scope = self.new_scope();
        let heritage = match self.eat_word(Kw::Extends)? {
            true => Some(Box::new(self.lhs()?)),
            false => None,
        };
        self.expect(P::LBrace)?;
        self.privates.push(Privates::default());
        let mut constructor = None;
        let mut members = Vec::new();
        while !self.is(P::RBrace) {
            if self.eat(P::Semi)? {
                continue;
            }
            self.member_of_class(heritage.is_some(), &mut constructor, &mut members)?;
        }
        let end = self.tok.end;
        let mine = self.privates.pop().unwrap_or_default();
        for (n, at) in mine.used {
            if mine.declared.iter().any(|(d, _)| *d == n) {
                continue;
            }
            match self.privates.last_mut() {
                Some(outer) => outer.used.push((n, at)),
                None => return self.fail_at(at, "a private name that no class around it declares"),
            }
        }
        self.ctx.strict = outer_strict;
        self.advance()?;
        Ok(Rc::new(Class {
            name,
            scope,
            heritage,
            constructor,
            members,
            src: (start as u32, end as u32),
        }))
    }

    fn member_of_class(
        &mut self,
        derived: bool,
        constructor: &mut Option<Rc<Function>>,
        members: &mut Vec<Member>,
    ) -> Parsed<()> {
        let start = self.tok.start;
        let mut is_static = false;
        if self.is_word(Kw::Static) && self.modifier()? {
            is_static = true;
            self.advance()?;
            if self.is(P::LBrace) {
                let saved = self.function_enter(FnKind::StaticBlock, false, false);
                let id = self.functions;
                self.functions += 1;
                let fscope = self.new_scope();
                self.advance()?;
                let mut body = Vec::new();
                while !self.is(P::RBrace) {
                    if self.tok.tok == Tok::Eof {
                        return self.unexpected();
                    }
                    body.push(self.statement_or_declaration(false)?);
                }
                let end = self.tok.end;
                self.function_leave(saved);
                self.advance()?;
                members.push(Member {
                    key: Key::Name(Rc::from(&[][..])),
                    is_static: true,
                    kind: MemberKind::StaticBlock(Rc::new(Function {
                        id,
                        name: None,
                        kind: FnKind::StaticBlock,
                        is_async: false,
                        is_generator: false,
                        strict: true,
                        params: Vec::new(),
                        rest: None,
                        simple: true,
                        length: 0,
                        body,
                        expr_body: false,
                        scope: fscope,
                        body_scope: None,
                        src: (start as u32, end as u32),
                    })),
                });
                return Ok(());
            }
        }
        let mut is_async = false;
        let mut is_generator = false;
        let mut accessor = None;
        let mut auto_accessor = false;
        if let Tok::Word(k @ (Kw::Async | Kw::Get | Kw::Set | Kw::Accessor)) = self.tok.tok {
            let next = self.peek()?;
            if self.modifier()? && !(next.newline && matches!(k, Kw::Async | Kw::Accessor)) {
                match k {
                    Kw::Async => is_async = true,
                    Kw::Accessor => auto_accessor = true,
                    k => accessor = Some(k),
                }
                self.advance()?;
            }
        }
        if accessor.is_none() && !auto_accessor && self.eat(P::Star)? {
            is_generator = true;
        }
        let key_at = self.tok.start;
        let key = self.property_key()?;
        let is_method = accessor.is_some() || is_async || is_generator || self.is(P::LParen);
        let named_constructor = key_is(&key, "constructor");
        if matches!(&key, Key::Private(n) if &**n == "constructor") {
            return self.fail_at(key_at, "#constructor as a private name");
        }
        if is_static && key_is(&key, "prototype") {
            return self.fail_at(key_at, "a static member named prototype");
        }
        // Private names: each once, but for a getter and a setter of
        // the same kind.
        if let Key::Private(n) = &key {
            let how = match accessor {
                Some(Kw::Get) => 1,
                Some(_) => 2,
                None => 0,
            } + if is_static { 4 } else { 0 };
            let Some(mine) = self.privates.last_mut() else {
                return self.unexpected();
            };
            match mine.declared.iter_mut().find(|(d, _)| d == n) {
                Some((_, had)) => {
                    let pair =
                        (*had & 4) == (how & 4) && (*had & 3) + (how & 3) == 3 && (how & 3) != 0;
                    if !pair || (*had & 3) == 3 {
                        return self.fail_at(key_at, "a private name declared twice");
                    }
                    *had |= how;
                }
                None => mine.declared.push((n.clone(), how)),
            }
        }
        let kind = if !is_method {
            if named_constructor {
                return self.fail_at(key_at, "a field named constructor");
            }
            let value = match self.eat(P::Assign)? {
                true => Some(self.field_value()?),
                false => None,
            };
            self.semicolon()?;
            match auto_accessor {
                true => MemberKind::Accessor(value),
                false => MemberKind::Field(value),
            }
        } else if named_constructor && !is_static {
            if accessor.is_some() || is_async || is_generator {
                return self.fail_at(
                    key_at,
                    "a constructor that is a getter, a generator or async",
                );
            }
            if constructor.is_some() {
                return self.fail_at(key_at, "a second constructor");
            }
            let kind = match derived {
                true => FnKind::Derived,
                false => FnKind::Constructor,
            };
            *constructor = Some(self.function_rest(start, None, kind, false, false)?);
            return Ok(());
        } else {
            let f = self.function_rest(start, None, FnKind::Method, is_async, is_generator)?;
            match accessor {
                Some(Kw::Get) => {
                    if !f.params.is_empty() || f.rest.is_some() {
                        return self.fail_at(start, "a getter with parameters");
                    }
                    MemberKind::Getter(f)
                }
                Some(_) => {
                    if f.params.len() != 1 || f.rest.is_some() {
                        return self.fail_at(start, "a setter must have one parameter");
                    }
                    MemberKind::Setter(f)
                }
                None => MemberKind::Method(f),
            }
        };
        members.push(Member {
            key,
            is_static,
            kind,
        });
        Ok(())
    }

    /// The value of a field, as a function of its own.
    fn field_value(&mut self) -> Parsed<Rc<Function>> {
        let start = self.tok.start;
        let saved = self.function_enter(FnKind::Field, false, false);
        let id = self.functions;
        self.functions += 1;
        let scope = self.new_scope();
        let at = self.at();
        let e = self.assign(false)?;
        let end = self.prev_end;
        self.function_leave(saved);
        Ok(Rc::new(Function {
            id,
            name: None,
            kind: FnKind::Field,
            is_async: false,
            is_generator: false,
            strict: true,
            params: Vec::new(),
            rest: None,
            simple: true,
            length: 0,
            body: vec![Stmt {
                at,
                kind: StmtKind::Return(Some(e)),
            }],
            expr_body: true,
            scope,
            body_scope: None,
            src: (start as u32, end as u32),
        }))
    }
}
