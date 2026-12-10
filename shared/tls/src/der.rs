//! A DER reader: tag, length, contents; enough for X.509.

/// Elements one after the other.
#[derive(Clone, Copy)]
pub struct Der<'a> {
    rest: &'a [u8],
}

/// One element: its tag, contents and whole encoding.
#[derive(Clone, Copy, Debug)]
pub struct Element<'a> {
    pub tag: u8,
    pub contents: &'a [u8],
    pub whole: &'a [u8],
}

impl<'a> Element<'a> {
    /// The elements inside a constructed one.
    pub fn inner(&self) -> Der<'a> {
        Der::new(self.contents)
    }
}

pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const BOOLEAN: u8 = 0x01;

impl<'a> Der<'a> {
    pub fn new(data: &'a [u8]) -> Der<'a> {
        Der { rest: data }
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub fn peek_tag(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    /// The next element.
    pub fn read(&mut self) -> Option<Element<'a>> {
        let d = self.rest;
        let tag = *d.first()?;
        let first = *d.get(1)?;
        let (len, head) = if first < 0x80 {
            (usize::from(first), 2)
        } else {
            let n = usize::from(first & 0x7f);
            if n == 0 || n > 4 {
                return None;
            }
            let mut len = 0usize;
            for &b in d.get(2..2 + n)? {
                len = (len << 8) | usize::from(b);
            }
            (len, 2 + n)
        };
        let end = head.checked_add(len)?;
        let whole = d.get(..end)?;
        self.rest = &d[end..];
        Some(Element {
            tag,
            contents: &whole[head..],
            whole,
        })
    }

    /// The next element, if it has `tag`.
    pub fn expect(&mut self, tag: u8) -> Option<Element<'a>> {
        (self.peek_tag()? == tag).then(|| self.read()).flatten()
    }

    /// Skips the next element if it has `tag`; it, if so.
    pub fn optional(&mut self, tag: u8) -> Option<Element<'a>> {
        if self.peek_tag() == Some(tag) {
            self.read()
        } else {
            None
        }
    }
}

/// An INTEGER's contents without the sign byte.
pub fn unsigned(i: &[u8]) -> &[u8] {
    match i {
        [0, rest @ ..] if !rest.is_empty() => rest,
        _ => i,
    }
}
