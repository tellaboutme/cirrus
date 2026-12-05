//! cirrus-player: the queue (pure logic) and the libmpv audio engine.

pub mod engine;
pub mod queue;

pub use engine::{Engine, EngineEvent};
pub use queue::Queue;
