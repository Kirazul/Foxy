//! Foxy's brain: talks to the model and runs the see → think → act loop.

mod agent;
mod knowledge;
mod llm;
mod prompt;
pub mod skills;
mod tools;

pub use agent::{Host, Outcome, run_task, run_tool};
pub use llm::{Client, Reply, ToolCall};
