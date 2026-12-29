//! Computes speech from prepared text.

mod blocks;
mod engine;
mod robot;

pub use blocks::Blocks;
pub use engine::{Engine, EngineError, Generation};
pub use robot::Robot;
