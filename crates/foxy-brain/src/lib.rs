//! Foxy's brain: talks to the model and runs the see → think → act loop.

mod agent;
mod clocks;
mod knowledge;
mod llm;
mod prompt;
pub mod router;
pub mod skills;
mod tools;

pub use agent::{Host, Outcome, run_task};
pub use llm::{Client, Event, Opts, Reply, ToolCall};
