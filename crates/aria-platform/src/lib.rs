//! What differs between operating systems. So far: where keys are kept, and finding
//! other computers.

#[cfg(windows)]
pub mod capture;
pub mod discover;
pub mod player;
pub mod store;
