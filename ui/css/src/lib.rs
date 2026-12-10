//! CSS for the browser (docs/plans/browser.md, stage B1). A style sheet
//! is read by [`sheet::parse`]; [`cascade::cascade`] gives every element
//! of a page its computed [`style::Style`], from the default sheet
//! ([`default_sheet`]), the page's sheets, its `style` attributes and
//! the old attributes that stand for styles.
//!
//! Read: the properties in [`style::KNOWN`], `var()`, `calc()`, `min()`,
//! `max()`, `clamp()`, `@media`, `@supports`, `@import` (named for the
//! caller to fetch), `!important`. Not read: `@font-face`, animations,
//! nesting, `:has()`, layers' order.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod cascade;
pub mod select;
pub mod sheet;
pub mod style;
pub mod token;
mod ua;
pub mod value;

#[cfg(test)]
mod tests;

/// Reads a style sheet.
pub fn parse(css: &str) -> sheet::Sheet {
    sheet::parse(css, &style::known)
}

/// The sheet every page starts from.
pub fn default_sheet() -> sheet::Sheet {
    parse(ua::SHEET)
}
