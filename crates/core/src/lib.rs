//! Core types for Habitat AI.
//!
//! An agent is its **history**, not the machine it runs on. This crate defines the
//! types that make up that history and travel with the agent between bodies:
//! the goal and lifecycle, the append-only log, and references to secrets.
//!
//! The on-disk format is described in `docs/spec/history-v0.md`. Everything here is
//! pre-alpha and will change.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Version of the history format implemented by this crate.
pub const HISTORY_FORMAT_VERSION: u32 = 0;

/// Stable identifier of an agent. It never changes when the agent moves.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub String);

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the agent is for, and how we know it is finished.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    /// Plain-language objective.
    pub objective: String,
    /// Plain-language or checkable condition that marks the goal as done.
    /// An agent cannot be created without one.
    pub done_when: String,
}

/// Limits that keep an agent from running forever or spending without control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Maximum spend on models and compute, in US dollars.
    pub budget_usd: f64,
    /// Maximum lifetime in days.
    pub ttl_days: u32,
}

/// Where the agent is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    /// Created, not yet running.
    Born,
    /// Running steps inside a body.
    Working,
    /// Waiting for an event or a time, holding no body.
    Sleeping,
    /// Being rehydrated into a different body.
    Moving,
    /// Goal met; legacy written, secrets revoked.
    Retired,
}

/// A reference to a secret. The value never appears in the history; the broker
/// resolves it at request time. Example: `secret://github/token`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SecretRef(pub String);

impl SecretRef {
    /// Builds a reference, checking that it uses the `secret://` scheme.
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        if s.starts_with("secret://") && s.len() > "secret://".len() {
            Ok(Self(s.to_owned()))
        } else {
            Err(CoreError::InvalidSecretRef(s.to_owned()))
        }
    }
}

/// One entry of the append-only log. Every step is written here before the
/// agent continues, so a new body can resume from the last committed entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogEntry {
    /// The agent was created.
    Born { goal: Goal, limits: Limits },
    /// The agent intends to take a step; written before the step runs.
    StepIntent { step: u64, description: String },
    /// A model call and its recorded response. On resume the response is
    /// read from here instead of calling the model again.
    ModelCall {
        step: u64,
        mind: String,
        request_digest: String,
        response: serde_json::Value,
        /// Why the model was called, when it was not to decide the next
        /// action. `compact` marks a call that summarized the agent's memory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        purpose: Option<String>,
    },
    /// A tool call and its recorded result.
    ToolCall {
        step: u64,
        tool: String,
        idempotency_key: String,
        result: serde_json::Value,
    },
    /// The agent changed body.
    Moved { from_body: String, to_body: String },
    /// The lifecycle state changed.
    State { state: LifecycleState },
    /// The agent's instructions were set or replaced. The full text is kept
    /// in the log, so the history alone says what the agent was told and when.
    Instructions { digest: String, text: String },
    /// The agent's default mind was set or changed.
    Mind { mind: String },
    /// The agent went to sleep until a time, holding no body.
    Sleep {
        until: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The agent was given a new goal. Steps from `first_step` on belong to
    /// the new goal; earlier steps stay in the log.
    Mutated {
        goal: Goal,
        limits: Limits,
        first_step: u64,
    },
    /// What the agent leaves behind when it retires: a readable account of
    /// its goal, its outcome, its cost and what it remembered.
    Legacy { text: String },
    /// The owner gave the agent a permission on a machine (see `grants`).
    Granted { permission: String, body: String },
    /// A permission was taken away.
    Revoked { permission: String, reason: String },
    /// This agent made a child agent and set aside part of its budget for it.
    Spawned {
        child: String,
        child_id: String,
        budget_usd: f64,
    },
    /// Additional USD reserved for an existing child, including provider overruns.
    ChildBudget { child: String, added_usd: f64 },
    /// This agent was made by a parent agent, which it works for.
    SpawnedBy { parent: String, parent_id: String },
    /// The agent sleeps until its children end: all of them, or the first
    /// (`any`), or until a time, whichever comes first.
    Wait {
        children: Vec<String>,
        any: bool,
        until: String,
    },
    /// The agent received what a child that ended left it: the budget it did
    /// not spend, and the files it exported (under `children/<child>/`).
    Collected {
        child: String,
        returned_usd: f64,
        files: Vec<String>,
    },
    /// New budget or lifetime, with the same goal.
    Limits { limits: Limits },
    /// A run stopped before the goal was met, and why: `retrying` (the
    /// daemon runs it again at `retry_at`) or `blocked` (it waits for a person).
    Halted {
        halt: history::HaltKind,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<String>,
    },
}

/// Errors from core types.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CoreError {
    /// A secret reference did not use the `secret://` scheme.
    #[error("invalid secret reference `{0}`: expected `secret://<provider>/<name>`")]
    InvalidSecretRef(String),
    /// An agent name used characters outside `a-z`, `0-9`, `-` and `_`, or had the wrong length.
    #[error("invalid agent name `{0}`: use 1 to 64 characters from a-z, 0-9, `-` and `_`")]
    InvalidName(String),
    /// A goal had no objective or no done condition.
    #[error("a goal needs both an objective and a done condition")]
    IncompleteGoal,
    /// An agent with this name already exists.
    #[error("agent `{0}` already exists")]
    AlreadyExists(String),
    /// No agent with this name exists.
    #[error("agent `{0}` not found")]
    NotFound(String),
    /// The history was written with a format version this build does not know.
    #[error("unsupported history format version {0}")]
    UnsupportedVersion(u32),
    /// The history on disk is not valid.
    #[error("corrupt history: {0}")]
    Corrupt(String),
    /// A bundle could not be encrypted or opened.
    #[error("encryption: {0}")]
    Crypto(String),
    /// A filesystem operation failed.
    #[error("i/o error: {0}")]
    Io(String),
}

impl From<std::io::Error> for CoreError {
    fn from(err: std::io::Error) -> Self {
        CoreError::Io(err.to_string())
    }
}

pub mod bundle;
pub mod definition;
pub mod grants;
pub mod history;
pub mod keys;
pub mod secrets;
pub mod when;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_refs_must_use_the_scheme() {
        assert!(SecretRef::parse("secret://github/token").is_ok());
        assert!(SecretRef::parse("ghp_plaintext_token").is_err());
        assert!(SecretRef::parse("secret://").is_err());
    }

    #[test]
    fn log_entries_round_trip_as_tagged_json() {
        let entry = LogEntry::StepIntent {
            step: 1,
            description: "collect supplier prices".into(),
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains("\"kind\":\"step_intent\""));
        let back: LogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
    }
}
