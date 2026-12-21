#![doc = include_str!("../README.md")]
mod binutil;
pub mod chip;
#[cfg(any(feature = "mdx", feature = "s98"))]
pub mod encoding;
mod error;
pub mod execution;
#[cfg(feature = "mdx")]
pub mod mdx;
pub mod meta;
#[cfg(feature = "s98")]
pub mod s98;
pub mod stream_budget;
pub mod vgm;
#[cfg(feature = "xgm")]
pub mod xgm;

/// Default maximum number of commands retained in a parsed document.
pub const DEFAULT_MAX_DOCUMENT_COMMANDS: usize = 1_000_000;

pub use error::ParseError;
pub use execution::ExecutionEvent;
pub use vgm::command::*;
pub use vgm::stream::StreamResult as VgmStreamResult;
pub use vgm::{
    VgmBuilder, VgmCallbackStream, VgmCommandGenerator, VgmDocument, VgmExtraHeader, VgmHeader,
    VgmParseLimits, VgmSeekOutcome, VgmStream,
};
