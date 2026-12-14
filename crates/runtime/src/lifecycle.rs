//! Lifecycle helpers: chapters of an agent's life and its legacy.
//!
//! An agent's life can have several goals. `habitat mutate` gives it a new
//! goal and records the step where the new **chapter** starts. Steps before
//! it stay in the log; the new chapter starts a fresh conversation that
//! carries what the agent left behind and the facts it saved.
//!
//! When an agent retires, it leaves a **legacy**: a readable account of its
//! goal, outcome, cost, the facts it remembered and the files it produced.
//!
//! See `docs/architecture/lifecycle.md`.

use crate::memory::{self, Facts};
use crate::tools::FINISH;
use habitat_core::history::{Manifest, Record};
use habitat_core::{Goal, LogEntry};
use std::collections::BTreeSet;
use std::path::Path;

/// The current chapter of an agent's life.
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    /// First step of the chapter.
    pub first_step: u64,
    /// The goal of the previous chapter and what the agent left from it.
    pub previous: Option<(Goal, String)>,
    /// Facts saved in earlier chapters.
    pub facts: Facts,
}

/// Reads the current chapter from the log.
pub fn current_chapter(records: &[Record]) -> Chapter {
    let mut first_step = 1;
    let mut goal: Option<Goal> = None;
    let mut previous = None;
    let mut left = None;
    for record in records {
        match &record.entry {
            LogEntry::Born { goal: born, .. } => goal = Some(born.clone()),
            LogEntry::Legacy { text } => left = Some(text.clone()),
            LogEntry::ToolCall { tool, result, .. } if tool == FINISH => {
                left = result["summary"].as_str().map(str::to_owned).or(left);
            }
            LogEntry::Mutated {
                goal: next,
                first_step: start,
                ..
            } => {
                if let Some(old) = goal.replace(next.clone()) {
                    let text = left.take().unwrap_or_else(|| {
                        "(It did not finish that goal before it was changed.)".into()
                    });
                    previous = Some((old, text));
                }
                first_step = *start;
            }
            _ => {}
        }
    }
    let earlier: Vec<Record> = records
        .iter()
        .filter(|r| step_of(&r.entry).is_some_and(|s| s < first_step))
        .cloned()
        .collect();
    Chapter {
        first_step,
        previous,
        facts: memory::recall(&earlier).facts,
    }
}

/// File in an agent's folder that asks it to stop: a running agent checks
/// for it before each step, and retires with the reason written in it.
pub const STOP_FILE: &str = "stop";

/// Asks the agent whose folder is `dir` to stop, for `reason`.
pub fn request_stop(dir: &Path, reason: &str) -> std::io::Result<()> {
    std::fs::write(dir.join(STOP_FILE), reason)
}

/// Why the agent whose folder is `dir` was asked to stop, if it was.
pub fn stop_request(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(STOP_FILE))
        .ok()
        .map(|reason| reason.trim().to_owned())
}

fn step_of(entry: &LogEntry) -> Option<u64> {
    match entry {
        LogEntry::StepIntent { step, .. }
        | LogEntry::ModelCall { step, .. }
        | LogEntry::ToolCall { step, .. } => Some(*step),
        _ => None,
    }
}

/// How an agent's life ended.
pub enum Ending<'a> {
    /// It met its goal and said how.
    GoalMet(&'a str),
    /// Its owner retired it.
    RetiredByOwner(Option<&'a str>),
    /// Its lifetime of this many days ended before it met its goal.
    LifetimeEnded(u32),
    /// It was stopped with the agent that spawned it; says why.
    Stopped(&'a str),
}

/// Writes the agent's legacy as Markdown.
pub fn compose_legacy(
    manifest: &Manifest,
    records: &[Record],
    ending: Ending<'_>,
    workspace: &Path,
    retired_at: &str,
) -> String {
    let mut steps = BTreeSet::new();
    let mut model_calls = 0;
    let mut spent = 0.0;
    let mut minds = BTreeSet::new();
    let mut goals = Vec::new();
    for record in records {
        if let Some(step) = step_of(&record.entry) {
            steps.insert(step);
        }
        match &record.entry {
            LogEntry::ModelCall { mind, response, .. } => {
                model_calls += 1;
                spent += response["cost_usd"].as_f64().unwrap_or(0.0);
                minds.insert(mind.clone());
            }
            LogEntry::Born { goal, .. } | LogEntry::Mutated { goal, .. } => {
                goals.push(goal.objective.clone());
            }
            _ => {}
        }
    }
    let recall = memory::recall(records);
    let outcome = match ending {
        Ending::GoalMet(summary) => format!("**Goal met.** {summary}"),
        Ending::RetiredByOwner(Some(reason)) => format!("**Retired by its owner.** {reason}"),
        Ending::RetiredByOwner(None) => "**Retired by its owner** before meeting its goal.".into(),
        Ending::LifetimeEnded(days) => format!(
            "**Its lifetime ended** after {days} day{} without meeting its goal.",
            if days == 1 { "" } else { "s" }
        ),
        Ending::Stopped(reason) => format!("**Stopped** before meeting its goal: {reason}"),
    };

    let mut out = format!(
        "# Legacy of {name}\n\n\
         - Agent: `{id}`\n\
         - Born: {born}\n\
         - Retired: {retired_at}\n\n\
         ## Goal\n{objective}\n\n**Done when:** {done}\n\n\
         ## Outcome\n{outcome}\n\n\
         ## Life\n\
         - Steps: {steps}, of which {model_calls} model calls\n\
         - Spent on models: ${spent:.4} of ${budget:.2}\n\
         - Minds: {minds}\n",
        name = manifest.name,
        id = manifest.agent_id,
        born = manifest.created_at,
        objective = manifest.goal.objective,
        done = manifest.goal.done_when,
        steps = steps.len(),
        budget = manifest.limits.budget_usd,
        minds = if minds.is_empty() {
            "none".to_owned()
        } else {
            minds.into_iter().collect::<Vec<_>>().join(", ")
        },
    );
    if goals.len() > 1 {
        out.push_str("- Earlier goals:\n");
        for goal in &goals[..goals.len() - 1] {
            out.push_str(&format!("  - {goal}\n"));
        }
    }
    out.push_str("\n## What it remembered\n");
    if recall.facts.is_empty() {
        out.push_str("Nothing saved.\n");
    } else {
        for (key, value) in recall.facts.iter() {
            out.push_str(&format!("- **{key}**: {value}\n"));
        }
    }
    out.push_str("\n## Files it left\n");
    let files = list_files(workspace);
    if files.is_empty() {
        out.push_str("None.\n");
    } else {
        for file in files {
            out.push_str(&format!("- `workspace/{file}`\n"));
        }
    }
    out.push_str("\nThe full history is in `log/`.\n");
    out
}

fn list_files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(dir) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use habitat_core::history::History;
    use habitat_core::{Limits, LogEntry};
    use serde_json::json;

    fn goal(objective: &str) -> Goal {
        Goal {
            objective: objective.into(),
            done_when: "done".into(),
        }
    }

    #[test]
    fn a_mutation_starts_a_new_chapter_with_what_was_left() {
        let root = tempfile::tempdir().unwrap();
        let limits = Limits {
            budget_usd: 1.0,
            ttl_days: 1,
        };
        let mut history = History::create(root.path(), "a", goal("First"), limits.clone()).unwrap();
        history
            .append(LogEntry::ModelCall {
                step: 1,
                mind: "m".into(),
                request_digest: String::new(),
                response: json!({"text": "", "model": "m", "usage": {"input_tokens": 0, "output_tokens": 0},
                    "cost_usd": 0.5,
                    "tool_calls": [{"id": "1", "name": "memory.save", "input": {"key": "k", "value": "v"}}]}),
                purpose: None,
            })
            .unwrap();
        history
            .append(LogEntry::ToolCall {
                step: 2,
                tool: "memory.save".into(),
                idempotency_key: "k".into(),
                result: json!({"saved": "k"}),
            })
            .unwrap();
        history
            .append(LogEntry::ToolCall {
                step: 3,
                tool: FINISH.into(),
                idempotency_key: "k".into(),
                result: json!({"finished": true, "summary": "First done."}),
            })
            .unwrap();
        assert_eq!(current_chapter(&history.records().unwrap()).first_step, 1);

        history.mutate(goal("Second"), limits, 4).unwrap();
        let chapter = current_chapter(&history.records().unwrap());
        assert_eq!(chapter.first_step, 4);
        let (old, left) = chapter.previous.unwrap();
        assert_eq!(old.objective, "First");
        assert_eq!(left, "First done.");
        assert_eq!(
            chapter.facts.len(),
            1,
            "facts from earlier chapters carry over"
        );

        let workspace = root.path().join("a/workspace");
        std::fs::create_dir_all(workspace.join("out")).unwrap();
        std::fs::write(workspace.join("out/report.md"), "x").unwrap();
        let legacy = compose_legacy(
            &history.manifest().unwrap(),
            &history.records().unwrap(),
            Ending::RetiredByOwner(Some("No longer needed.")),
            &workspace,
            "2026-12-04T07:00:00Z",
        );
        assert!(legacy.contains("# Legacy of a"));
        assert!(legacy.contains("**Retired by its owner.** No longer needed."));
        assert!(legacy.contains("Spent on models: $0.5000 of $1.00"));
        assert!(legacy.contains("- Earlier goals:\n  - First"));
        assert!(legacy.contains("- **k**: v"));
        assert!(legacy.contains("`workspace/out/report.md`"));
    }
}
