//! Verification: when the agent says its goal is met, Habitat checks it
//! (files exist, commands pass) before the run ends. The model's word is
//! not enough; the checks are the owner's.

use std::path::Path;
use std::rc::Rc;

use habitat_core::definition::Check;
use serde_json::{Value, json};

use crate::StepContext;
use crate::tools::Tool;

/// Checks to pass before `finish` ends the run.
#[derive(Clone)]
pub struct Verify {
    /// The checks, in order.
    pub checks: Vec<Check>,
    /// Failed `finish` calls in a row before the run stops for a person.
    pub attempts: u32,
    /// Runs `run:` checks: the agent's shell, in its body. Without it, a
    /// `run:` check fails and says why.
    pub shell: Option<Rc<dyn Tool>>,
    /// The definition's `output_schema`, for `schema:` checks.
    pub schema: Option<Value>,
}

impl std::fmt::Debug for Verify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verify")
            .field("checks", &self.checks)
            .field("attempts", &self.attempts)
            .field("shell", &self.shell.is_some())
            .field("schema", &self.schema.is_some())
            .finish()
    }
}

/// Default for `verify_attempts`.
pub const DEFAULT_ATTEMPTS: u32 = 3;

/// The most schema errors a failed `schema:` check lists.
const SCHEMA_ERRORS: usize = 10;

/// The longest the output schema shown to the agent may be, in characters.
const SCHEMA_SHOWN: usize = 4000;

/// Whether `schema` is a JSON Schema Habitat can check files against.
pub fn check_schema(schema: &Value) -> Result<(), String> {
    jsonschema::validator_for(schema)
        .map(|_| ())
        .map_err(|e| format!("output_schema is not a valid JSON Schema: {e}"))
}

/// Validate a recovered agent export without executing any commands.
pub fn matches_schema(schema: &Value, value: &Value) -> bool {
    jsonschema::validator_for(schema).is_ok_and(|validator| validator.is_valid(value))
}

/// The longest a `run:` check may take, in seconds.
pub const RUN_TIMEOUT_SECONDS: u64 = 300;

impl Verify {
    /// What the agent is told about the checks, in the `finish` tool.
    pub fn describe(&self) -> String {
        let list: Vec<String> = self.checks.iter().map(ToString::to_string).collect();
        let mut text = format!(
            " Before the run ends, Habitat checks: {}. If a check fails, you get why and \
             keep working; call finish again once it is fixed.",
            list.join("; ")
        );
        if let Some(schema) = &self.schema
            && self.checks.iter().any(|c| matches!(c, Check::Schema(_)))
        {
            let shown = schema.to_string();
            let shown = if shown.chars().count() > SCHEMA_SHOWN {
                format!(
                    "{}...",
                    shown.chars().take(SCHEMA_SHOWN).collect::<String>()
                )
            } else {
                shown
            };
            text.push_str(&format!(" The output schema (JSON Schema): {shown}"));
        }
        text
    }

    /// Runs every check; returns the ones that failed, each with why.
    pub fn failures(&self, workspace: &Path, ctx: &StepContext) -> Vec<Value> {
        self.checks
            .iter()
            .filter_map(|check| {
                let why = match check {
                    Check::File(path) => check_file(&workspace.join(path)),
                    Check::Run(command) => self.check_run(command, ctx),
                    Check::Schema(path) => self.check_json(&workspace.join(path)),
                }?;
                Some(json!({"check": check.to_string(), "why": why}))
            })
            .collect()
    }

    fn check_json(&self, path: &Path) -> Option<String> {
        let Some(schema) = &self.schema else {
            return Some("the definition has no output_schema".into());
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(_) => return Some("no such file in the workspace".into()),
        };
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(e) => return Some(format!("not valid JSON: {e}")),
        };
        let validator = match jsonschema::validator_for(schema) {
            Ok(validator) => validator,
            Err(e) => return Some(format!("output_schema is not a valid JSON Schema: {e}")),
        };
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|e| {
                let at = e.instance_path().to_string();
                format!("at {}: {e}", if at.is_empty() { "the top" } else { &at })
            })
            .collect();
        if errors.is_empty() {
            return None;
        }
        let shown = errors.len().min(SCHEMA_ERRORS);
        let more = if errors.len() > shown {
            format!(" (and {} more)", errors.len() - shown)
        } else {
            String::new()
        };
        Some(format!(
            "it does not match the output schema: {}{more}",
            errors[..shown].join("; ")
        ))
    }

    fn check_run(&self, command: &str, ctx: &StepContext) -> Option<String> {
        let Some(shell) = &self.shell else {
            return Some("no shell to run it in this body".into());
        };
        // A check reads; running it again after an interruption is safe.
        let fresh = StepContext {
            step: ctx.step,
            idempotency_key: format!("{}-verify", ctx.idempotency_key),
            resumed: false,
        };
        let input = json!({"command": command, "timeout_seconds": RUN_TIMEOUT_SECONDS});
        match shell.call(&fresh, &input) {
            Err(error) => Some(error),
            Ok(out) if out["exit_code"].as_i64() == Some(0) => None,
            Ok(out) => {
                let how = match out["exit_code"].as_i64() {
                    Some(code) => format!("exit {code}"),
                    None if out["timed_out"].as_bool() == Some(true) => {
                        format!("still running after {RUN_TIMEOUT_SECONDS}s")
                    }
                    None => "killed".into(),
                };
                let tail = |key: &str| {
                    let text = out[key].as_str().unwrap_or("").trim();
                    let lines: Vec<&str> = text.lines().collect();
                    lines[lines.len().saturating_sub(15)..].join("\n")
                };
                let output = [tail("stdout"), tail("stderr")]
                    .into_iter()
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(if output.is_empty() {
                    how
                } else {
                    format!("{how}; last output:\n{output}")
                })
            }
        }
    }
}

fn check_file(path: &Path) -> Option<String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => None,
        Ok(meta) if meta.is_file() => Some("the file is empty".into()),
        Ok(_) => Some("it is a folder, not a file".into()),
        Err(_) => Some("no such file in the workspace".into()),
    }
}
