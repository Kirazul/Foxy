//! `run_workflow`: replays a workflow that worked before, one step at a time, with the screen checked after each
//! step. Each step's control is found again on the current screen by its role, name and automation id; a step
//! whose control is missing, whose text was never stored, or that changed nothing stops the replay and hands back
//! to the model with what was done and what is left.

use std::time::Instant;

use anyhow::{Result, anyhow};
use foxy_core::clip;
use serde_json::Value;

use super::{Run, drive};
use crate::llm::ToolCall;
use crate::skills::{Skills, Stop, replay_args};

impl Run<'_> {
    pub(super) fn run_workflow(&mut self, a: &Value) -> Result<String> {
        let id = a["id"].as_str().unwrap_or_default().trim().to_string();
        let value = a["value"].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        let skill = Skills::open().and_then(|s| s.find(&id)).ok_or_else(|| anyhow!("no workflow \"{id}\": use the id shown with the plan"))?;
        let n = skill.steps.len();
        let mut done: Vec<String> = Vec::new();
        let left = |i: usize| -> String {
            skill.steps[i..].iter().enumerate().map(|(k, s)| format!("{}. {} {} {}", i + k + 1, s.tool, s.value, s.target)).collect::<Vec<_>>().join("; ")
        };
        let stopped = |done: &[String], i: usize, why: String| -> String {
            let so_far = if done.is_empty() { "nothing replayed".to_string() } else { format!("replayed: {}", done.join("; ")) };
            format!("workflow {id} stopped at step {} of {n}: {why}. {so_far}. Left to do yourself: {}", i + 1, left(i))
        };
        for (i, step) in skill.steps.iter().enumerate() {
            if self.cancelled() {
                return Err(foxy_hands::Cancelled.into());
            }
            if !std::mem::take(&mut self.fresh) {
                self.look()?;
            }
            let args = match replay_args(step, &self.scene, value.as_deref()) {
                Ok(args) => args,
                Err(Stop::Missing(t)) => return Ok(stopped(&done, i, format!("{t} is not on the screen now"))),
                Err(Stop::NeedsText) => return Ok(stopped(&done, i, "this step types text (pass value, or type it yourself)".into())),
                Err(Stop::NotReplayable) => return Ok(stopped(&done, i, format!("{} can't be replayed from the record", step.tool))),
            };
            let call = ToolCall { id: format!("workflow-{i}"), name: step.tool.clone(), arguments: args };
            if drive(self.host, &call.name) {
                self.hands_out();
            }
            let before = self.scene.fingerprint();
            let target = call.arguments["id"].as_u64().and_then(|e| self.scene.element(e as u32)).cloned();
            let result = self.execute(&call);
            crate::learn::action(&call.name, target.as_ref(), &self.scene.process, &result.as_ref().map(String::clone).map_err(|e| format!("{e:#}")));
            let text = match result {
                Ok(t) => t,
                Err(e) if self.cancelled() => return Err(e),
                Err(e) => return Ok(stopped(&done, i, format!("{} failed: {e:#}", step.tool))),
            };
            self.acted_at = Some(Instant::now());
            self.settle(Some(before))?;
            let verified = text.contains("verified") && !text.contains("unverified");
            if self.scene.fingerprint() == before && !verified && !matches!(step.tool.as_str(), "wait" | "launch_app" | "focus_window") {
                return Ok(stopped(&done, i, format!("{} {} changed nothing on screen", step.tool, step.target)));
            }
            done.push(format!("{}. {} {} ({})", i + 1, step.tool, clip(&step.target, 50), clip(&text, 80)));
        }
        Ok(format!("workflow {id}: all {n} steps replayed, each checked on screen ({}). Check the screen shows the goal, then call done.", done.join("; ")))
    }
}
