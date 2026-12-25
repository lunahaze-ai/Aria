//! Everything the app does, without a window. `aria-cli run` drives the same code.

#[cfg(windows)]
pub mod engine;
pub use aria_core::realtime::Guard;

pub mod lock;
pub mod sender;
