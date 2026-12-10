//! The JavaScript engine of the browser (docs/plans/browser.md, stages
//! J1 to J4).
#![forbid(unsafe_code)]

extern crate alloc;

pub mod ast;
pub mod lex;
pub mod num;
pub mod parse;
pub mod scope;
pub mod stack;

#[cfg(test)]
mod tests;
