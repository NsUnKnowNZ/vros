//! The media stack below a page's video element (docs/plans/media.md).
//!
//! What is here so far is the container side: [`webm`] reads WebM, the
//! file format sites send VP9 and AV1 video and Opus sound in. The
//! decoders are crates of their own (`vros-vp9`); the stream sources and
//! the player that keeps picture and sound in step come next.
//!
//! Nothing in the crate knows what system it runs on: it is given bytes
//! and times and gives packets back, so it is the same under VROS and
//! under a browser built for Windows, Linux or macOS.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod ebml;
pub mod webm;

/// Why a file was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The data breaks the format's rules.
    Invalid(&'static str),
    /// The data may be right, and uses something not read here.
    Unsupported(&'static str),
    /// An element is larger than the reader was told to hold.
    TooLarge,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Invalid(what) => write!(f, "not valid: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::TooLarge => f.write_str("an element larger than the limit"),
        }
    }
}

impl core::error::Error for Error {}
