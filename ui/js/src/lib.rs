//! The JavaScript engine of the browser (docs/plans/browser.md, stages
//! J1 to J4).
#![forbid(unsafe_code)]

extern crate alloc;

pub mod ast;
pub mod atom;
pub mod bigint;
pub mod builtins;
pub mod code;
pub mod compile;
pub mod function;
pub mod heap;
pub mod lex;
pub mod num;
pub mod object;
pub mod parse;
pub mod scope;
pub mod stack;
pub mod value;
pub mod vm;

#[cfg(test)]
mod tests;
