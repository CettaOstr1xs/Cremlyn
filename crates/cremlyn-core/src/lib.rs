//! Core library for Cremlyn: Linux system observability and dev environment management.

pub mod error;
pub mod status;

pub use error::CremlynError;
pub use status::{DiskStats, MemoryStats, SystemStatus, collect_status};
