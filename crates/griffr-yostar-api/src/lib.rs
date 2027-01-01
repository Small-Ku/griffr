//! YoStar launcher protocol and HTTP client.

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "client")]
mod error;
#[cfg(feature = "client")]
mod media;
mod target;

#[cfg(feature = "client")]
pub use client::*;
#[cfg(feature = "client")]
pub use error::{Error, Result};
#[cfg(feature = "client")]
pub use media::*;
pub use target::*;
