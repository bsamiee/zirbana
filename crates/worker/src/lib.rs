//! Background work of any program: poll and complete on serialized messages, stores, decisions, and the typed Rust API over them.

mod decisions;
mod memory;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "valkey")]
mod valkey;
