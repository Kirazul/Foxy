//! Foxy's brain: talks to the model and runs the see → think → act loop.

mod agent;
mod clocks;
pub mod environment;
pub mod instant;
pub mod interrupt;
pub mod knowledge;
pub mod learn;
mod llm;
mod prompt;
pub mod router;
pub mod skills;
mod tools;

pub use agent::{Host, Outcome, run_task, run_tool};
pub use clocks::path as clocks_path;
pub use llm::{Client, Event, Opts, Reply, ToolCall};
