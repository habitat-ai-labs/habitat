//! Local storage of an agent's history, following `docs/spec/history-v0.md`.
//!
//! Layout under a root directory (by default `~/.habitat/agents`):
//!
//! ```text
//! <name>/
//!   agent.json        manifest
//!   log/000000.jsonl  append-only log, one record per line
//! ```
//!
//! Every append is flushed to disk before it returns, so a record that was
//! appended survives a crash of the body.

use crate::{
    AgentId, CoreError, Goal, HISTORY_FORMAT_VERSION, LifecycleState, Limits, LogEntry, SecretRef,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const MANIFEST_FILE: &str = "agent.json";
const LOG_DIR: &str = "log";
const LOG_SEGMENT: &str = "000000.jsonl";

/// The agent's manifest (`agent.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Version of the history format.
    pub format_version: u32,
    /// Stable identity of the agent.
    pub agent_id: AgentId,
    /// Human-friendly name, unique under a root.
    pub name: String,
    /// What the agent is for.
    pub goal: Goal,
    /// Budget and lifetime.
    pub limits: Limits,
    /// Current lifecycle state.
    pub state: LifecycleState,
    /// Creation time, RFC 3339.
    pub created_at: String,
    /// Secrets the agent may use, by reference only.
    #[serde(default)]
    pub secrets: Vec<SecretRef>,
    /// Default mind, for example `openrouter/<vendor>/<model>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mind: Option<String>,
    /// Digest of the current instructions; the text is in the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_digest: Option<String>,
    /// When a sleeping agent wakes up, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<String>,
    /// The values it was created with (`habitat create --input name=value`),
    /// already filled into its goal and definition, and shown to it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// The agent that spawned it (`habitat spawn`), by name. It works for
    /// that agent: it stops when its parent stops, and never holds more
    /// than its parent does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// While it sleeps waiting for its children: which, and whether any
    /// one of them is enough. `wake_at` is when it stops waiting anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    /// Why its last run stopped before the goal, while it is not running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt: Option<Halt>,
    /// Runs in a row that stopped with a halt; back to 0 after a run that
    /// ends well.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The reason a run gives while it runs: if it is still there when nothing
/// runs the agent, the run was cut off.
pub const CUT_OFF: &str =
    "its last run was cut off before it ended (the process or the machine stopped)";

/// Why a run stopped before the goal was met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Halt {
    pub kind: HaltKind,
    pub reason: String,
    /// When the daemon tries again (`retrying` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
}

/// What happens after a halt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaltKind {
    /// It failed for a reason that may pass (the model provider was down or
    /// busy); the daemon runs it again at `retry_at`.
    Retrying,
    /// It needs a person: more budget, a key, a fix. `habitat run` or
    /// `habitat wake` lets it go on.
    Blocked,
}

/// What a sleeping agent waits for, besides its wake time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// Its children it waits for, by name.
    pub children: Vec<String>,
    /// Wake when the first of them ends, instead of all.
    #[serde(default)]
    pub any: bool,
}

/// One line of the log: an entry plus its sequence number and timestamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Strictly increasing sequence number, starting at 1.
    pub seq: u64,
    /// Time the record was written, RFC 3339.
    pub at: String,
    /// The entry itself.
    #[serde(flatten)]
    pub entry: LogEntry,
}

/// An agent's history on local disk.
#[derive(Debug)]
pub struct History {
    dir: PathBuf,
    next_seq: u64,
}

impl History {
    /// Creates a new agent under `root` and writes its `born` record.
    pub fn create(root: &Path, name: &str, goal: Goal, limits: Limits) -> Result<Self, CoreError> {
        validate_name(name)?;
        if goal.objective.trim().is_empty() || goal.done_when.trim().is_empty() {
            return Err(CoreError::IncompleteGoal);
        }
        let dir = root.join(name);
        if dir.join(MANIFEST_FILE).exists() {
            return Err(CoreError::AlreadyExists(name.to_owned()));
        }
        fs::create_dir_all(dir.join(LOG_DIR))?;

        let manifest = Manifest {
            format_version: HISTORY_FORMAT_VERSION,
            agent_id: AgentId(format!("agt_{}", ulid::Ulid::new())),
            name: name.to_owned(),
            goal: goal.clone(),
            limits: limits.clone(),
            state: LifecycleState::Born,
            created_at: now(),
            secrets: Vec::new(),
            mind: None,
            instructions_digest: None,
            wake_at: None,
            inputs: BTreeMap::new(),
            parent: None,
            waiting: None,
            halt: None,
            failures: 0,
        };
        write_manifest(&dir, &manifest)?;

        let mut history = Self { dir, next_seq: 1 };
        history.append(LogEntry::Born { goal, limits })?;
        Ok(history)
    }

    /// Opens an existing agent under `root`.
    pub fn open(root: &Path, name: &str) -> Result<Self, CoreError> {
        validate_name(name)?;
        let dir = root.join(name);
        if !dir.join(MANIFEST_FILE).exists() {
            return Err(CoreError::NotFound(name.to_owned()));
        }
        let mut history = Self { dir, next_seq: 1 };
        let manifest = history.manifest()?;
        if manifest.format_version != HISTORY_FORMAT_VERSION {
            return Err(CoreError::UnsupportedVersion(manifest.format_version));
        }
        history.next_seq = history.records()?.last().map_or(1, |r| r.seq + 1);
        Ok(history)
    }

    /// Lists the names of all agents under `root`, sorted.
    pub fn list(root: &Path) -> Result<Vec<String>, CoreError> {
        if !root.exists() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.join(MANIFEST_FILE).exists()
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Directory holding this history.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Reads the manifest.
    pub fn manifest(&self) -> Result<Manifest, CoreError> {
        let text = fs::read_to_string(self.dir.join(MANIFEST_FILE))?;
        serde_json::from_str(&text).map_err(|e| CoreError::Corrupt(format!("agent.json: {e}")))
    }

    /// Appends an entry to the log and flushes it to disk before returning.
    pub fn append(&mut self, entry: LogEntry) -> Result<Record, CoreError> {
        let record = Record {
            seq: self.next_seq,
            at: now(),
            entry,
        };
        let mut line = serde_json::to_string(&record)
            .map_err(|e| CoreError::Corrupt(format!("cannot encode record: {e}")))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())?;
        file.write_all(line.as_bytes())?;
        file.sync_data()?;

        self.next_seq += 1;
        Ok(record)
    }

    /// Changes the lifecycle state: records it in the log, then updates the manifest.
    pub fn set_state(&mut self, state: LifecycleState) -> Result<(), CoreError> {
        self.append(LogEntry::State { state })?;
        let mut manifest = self.manifest()?;
        manifest.state = state;
        write_manifest(&self.dir, &manifest)
    }

    /// Sets or replaces the instructions: records the full text in the log,
    /// then updates the manifest with its digest.
    pub fn set_instructions(&mut self, text: &str) -> Result<String, CoreError> {
        let digest = sha256_hex(text.as_bytes());
        self.append(LogEntry::Instructions {
            digest: digest.clone(),
            text: text.to_owned(),
        })?;
        let mut manifest = self.manifest()?;
        manifest.instructions_digest = Some(digest.clone());
        write_manifest(&self.dir, &manifest)?;
        Ok(digest)
    }

    /// The current instructions, if any were set.
    pub fn instructions(&self) -> Result<Option<String>, CoreError> {
        Ok(self
            .records()?
            .into_iter()
            .rev()
            .find_map(|r| match r.entry {
                LogEntry::Instructions { text, .. } => Some(text),
                _ => None,
            }))
    }

    /// Records the values the agent was created with. Only before it starts:
    /// they are part of what it is.
    pub fn set_inputs(&mut self, inputs: BTreeMap<String, String>) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        if manifest.state != LifecycleState::Born {
            return Err(CoreError::Corrupt(
                "inputs are given when an agent is created".into(),
            ));
        }
        manifest.inputs = inputs;
        write_manifest(&self.dir, &manifest)
    }

    /// Records the agent that spawned this one. Only before it starts.
    pub fn set_parent(&mut self, parent: &str, parent_id: &str) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        if manifest.state != LifecycleState::Born {
            return Err(CoreError::Corrupt(
                "a parent is given when an agent is created".into(),
            ));
        }
        self.append(LogEntry::SpawnedBy {
            parent: parent.to_owned(),
            parent_id: parent_id.to_owned(),
        })?;
        manifest.parent = Some(parent.to_owned());
        write_manifest(&self.dir, &manifest)
    }

    /// The agents under `root` spawned by `parent`, sorted by name.
    pub fn children(root: &Path, parent: &str) -> Result<Vec<String>, CoreError> {
        let mut children = Vec::new();
        for name in Self::list(root)? {
            if Self::open(root, &name)?.manifest()?.parent.as_deref() == Some(parent) {
                children.push(name);
            }
        }
        Ok(children)
    }

    /// Sets or changes the default mind.
    pub fn set_mind(&mut self, mind: &str) -> Result<(), CoreError> {
        self.append(LogEntry::Mind {
            mind: mind.to_owned(),
        })?;
        let mut manifest = self.manifest()?;
        manifest.mind = Some(mind.to_owned());
        write_manifest(&self.dir, &manifest)
    }

    /// Puts the agent to sleep until `until` (RFC 3339).
    pub fn sleep(&mut self, until: &str, reason: Option<&str>) -> Result<(), CoreError> {
        self.append(LogEntry::Sleep {
            until: until.to_owned(),
            reason: reason.map(str::to_owned),
        })?;
        self.append(LogEntry::State {
            state: LifecycleState::Sleeping,
        })?;
        let mut manifest = self.manifest()?;
        manifest.state = LifecycleState::Sleeping;
        manifest.wake_at = Some(until.to_owned());
        manifest.waiting = None;
        write_manifest(&self.dir, &manifest)
    }

    /// Puts the agent to sleep until `children` end (all, or `any` one), or
    /// until `until` (RFC 3339), whichever comes first.
    pub fn wait(&mut self, children: &[String], any: bool, until: &str) -> Result<(), CoreError> {
        self.append(LogEntry::Wait {
            children: children.to_vec(),
            any,
            until: until.to_owned(),
        })?;
        self.append(LogEntry::State {
            state: LifecycleState::Sleeping,
        })?;
        let mut manifest = self.manifest()?;
        manifest.state = LifecycleState::Sleeping;
        manifest.wake_at = Some(until.to_owned());
        manifest.waiting = Some(Waiting {
            children: children.to_vec(),
            any,
        });
        write_manifest(&self.dir, &manifest)
    }

    /// Marks a run as started: until it ends and says how, the agent counts
    /// as cut off ([`CUT_OFF`]), so if the process or the machine dies, the
    /// daemon runs it again. It counts as one more run in a row that has not
    /// ended well, until [`History::recovered`].
    pub fn mark_running(&mut self) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        manifest.halt = Some(Halt {
            kind: HaltKind::Retrying,
            reason: CUT_OFF.to_owned(),
            retry_at: Some(crate::when::format(crate::when::now())),
        });
        manifest.failures += 1;
        write_manifest(&self.dir, &manifest)
    }

    /// Records why a run stopped before the goal: the halt shows in its
    /// manifest until a run starts again. It does not count another failure:
    /// [`History::mark_running`] did when the run started.
    pub fn halt(
        &mut self,
        kind: HaltKind,
        reason: &str,
        retry_at: Option<&str>,
    ) -> Result<(), CoreError> {
        self.append(LogEntry::Halted {
            halt: kind,
            reason: reason.to_owned(),
            retry_at: retry_at.map(str::to_owned),
        })?;
        let mut manifest = self.manifest()?;
        manifest.halt = Some(Halt {
            kind,
            reason: reason.to_owned(),
            retry_at: retry_at.map(str::to_owned),
        });
        manifest.failures = manifest.failures.max(1);
        write_manifest(&self.dir, &manifest)
    }

    /// Clears the halt when a run starts; the failure count stays until a
    /// run ends well ([`History::recovered`]).
    pub fn clear_halt(&mut self) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        if manifest.halt.take().is_some() {
            write_manifest(&self.dir, &manifest)?;
        }
        Ok(())
    }

    /// A person let a halted agent go on: the daemon runs it at its next
    /// check, and the count of failed runs starts again from 0.
    pub fn release(&mut self) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        let Some(halt) = manifest.halt.as_mut() else {
            return Ok(());
        };
        halt.kind = HaltKind::Retrying;
        halt.retry_at = Some(crate::when::format(crate::when::now()));
        manifest.failures = 0;
        write_manifest(&self.dir, &manifest)
    }

    /// A run ended well: the count of failed runs goes back to 0.
    pub fn recovered(&mut self) -> Result<(), CoreError> {
        let mut manifest = self.manifest()?;
        if manifest.failures != 0 || manifest.halt.is_some() {
            manifest.failures = 0;
            manifest.halt = None;
            write_manifest(&self.dir, &manifest)?;
        }
        Ok(())
    }

    /// Wakes a sleeping agent now.
    pub fn wake(&mut self) -> Result<(), CoreError> {
        self.append(LogEntry::State {
            state: LifecycleState::Working,
        })?;
        let mut manifest = self.manifest()?;
        manifest.state = LifecycleState::Working;
        manifest.wake_at = None;
        manifest.waiting = None;
        write_manifest(&self.dir, &manifest)
    }

    /// Gives the agent a new goal and limits. Steps from `first_step` on
    /// belong to it. A retired agent comes back to work.
    pub fn mutate(&mut self, goal: Goal, limits: Limits, first_step: u64) -> Result<(), CoreError> {
        if goal.objective.trim().is_empty() || goal.done_when.trim().is_empty() {
            return Err(CoreError::IncompleteGoal);
        }
        self.append(LogEntry::Mutated {
            goal: goal.clone(),
            limits: limits.clone(),
            first_step,
        })?;
        self.append(LogEntry::State {
            state: LifecycleState::Working,
        })?;
        let mut manifest = self.manifest()?;
        manifest.goal = goal;
        manifest.limits = limits;
        manifest.state = LifecycleState::Working;
        manifest.wake_at = None;
        write_manifest(&self.dir, &manifest)
    }

    /// Changes the budget or lifetime and keeps the goal.
    pub fn set_limits(&mut self, limits: Limits) -> Result<(), CoreError> {
        self.append(LogEntry::Limits {
            limits: limits.clone(),
        })?;
        let mut manifest = self.manifest()?;
        manifest.limits = limits;
        write_manifest(&self.dir, &manifest)
    }

    /// When the current lifetime started: the last new goal (`mutated`), or
    /// birth. A new goal gives the agent a new lifetime of `ttl_days`.
    pub fn lifetime_start(&self) -> Result<String, CoreError> {
        let records = self.records()?;
        Ok(records
            .iter()
            .rev()
            .find(|r| matches!(r.entry, LogEntry::Mutated { .. }))
            .or_else(|| records.first())
            .map(|r| r.at.clone())
            .unwrap_or_else(now))
    }

    /// Retires the agent, recording its legacy in the log and in `legacy.md`.
    pub fn retire(&mut self, legacy: &str) -> Result<PathBuf, CoreError> {
        self.append(LogEntry::Legacy {
            text: legacy.to_owned(),
        })?;
        let path = self.dir.join("legacy.md");
        fs::write(&path, legacy)?;
        self.append(LogEntry::State {
            state: LifecycleState::Retired,
        })?;
        let mut manifest = self.manifest()?;
        manifest.state = LifecycleState::Retired;
        manifest.wake_at = None;
        write_manifest(&self.dir, &manifest)?;
        Ok(path)
    }

    /// The highest step number in the log, if any.
    pub fn last_step(&self) -> Result<Option<u64>, CoreError> {
        Ok(self
            .records()?
            .iter()
            .filter_map(|r| match r.entry {
                LogEntry::StepIntent { step, .. }
                | LogEntry::ModelCall { step, .. }
                | LogEntry::ToolCall { step, .. } => Some(step),
                _ => None,
            })
            .max())
    }

    /// Reads all records of the log, in order.
    ///
    /// A final line that cannot be parsed is treated as a write interrupted by
    /// a crash and ignored. An unparsable line anywhere else is corruption.
    pub fn records(&self) -> Result<Vec<Record>, CoreError> {
        let path = self.log_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let lines: Vec<String> = BufReader::new(File::open(path)?)
            .lines()
            .collect::<Result<_, _>>()?;
        let last = lines.len().saturating_sub(1);
        let mut records = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Record>(line) {
                Ok(record) => records.push(record),
                Err(_) if i == last => break,
                Err(e) => {
                    return Err(CoreError::Corrupt(format!("log line {}: {e}", i + 1)));
                }
            }
        }
        Ok(records)
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join(LOG_DIR).join(LOG_SEGMENT)
    }
}

/// Key under which a tool result carries log entries: a tool that changes
/// its agent's own history (`agent.spawn`, `agent.result`) records the change
/// in its result, so the step and its effect are one record, written once.
pub const RECORDED: &str = "recorded";

/// The log's entries, with the entries tools recorded in their results
/// (under [`RECORDED`]) right after the tool call that made them.
pub fn effects(records: &[Record]) -> Vec<LogEntry> {
    let mut entries = Vec::new();
    for record in records {
        entries.push(record.entry.clone());
        if let LogEntry::ToolCall { result, .. } = &record.entry
            && let Some(list) = result.get(RECORDED).and_then(|v| v.as_array())
        {
            entries.extend(
                list.iter()
                    .filter_map(|v| serde_json::from_value::<LogEntry>(v.clone()).ok()),
            );
        }
    }
    entries
}

/// Dollars of the agent's budget gone to the children it spawned: set aside
/// for them, less what those that ended gave back (so what they spent stays
/// counted). Part of its budget it cannot spend itself.
pub fn set_aside_usd(records: &[Record]) -> f64 {
    effects(records)
        .iter()
        .map(|entry| match entry {
            LogEntry::Spawned { budget_usd, .. } => *budget_usd,
            LogEntry::ChildBudget { added_usd, .. } => *added_usd,
            LogEntry::Collected { returned_usd, .. } => -returned_usd,
            _ => 0.0,
        })
        .sum::<f64>()
        .max(0.0)
}

/// Whether the agent already received what `child` left.
pub fn collected(records: &[Record], child: &str) -> bool {
    effects(records)
        .iter()
        .any(|e| matches!(e, LogEntry::Collected { child: c, .. } if c == child))
}

/// Whether the agent recorded spawning `child`.
pub fn spawned(records: &[Record], child: &str) -> bool {
    effects(records)
        .iter()
        .any(|e| matches!(e, LogEntry::Spawned { child: c, .. } if c == child))
}

pub fn validate_name(name: &str) -> Result<(), CoreError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(CoreError::InvalidName(name.to_owned()))
    }
}

/// Writes the manifest atomically: to a temporary file, then renamed into place.
fn write_manifest(dir: &Path, manifest: &Manifest) -> Result<(), CoreError> {
    let text = serde_json::to_string_pretty(manifest)
        .map_err(|e| CoreError::Corrupt(format!("cannot encode manifest: {e}")))?;
    let tmp = dir.join(format!("{MANIFEST_FILE}.tmp"));
    let mut file = File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, dir.join(MANIFEST_FILE))?;
    Ok(())
}

/// The current time in UTC, RFC 3339.
pub fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| String::from("1970-01-01T00:00:00Z"))
}

/// SHA-256 of `bytes`, as `sha256:<hex>`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal() -> Goal {
        Goal {
            objective: "Track supplier prices".into(),
            done_when: "8 weekly reports delivered".into(),
        }
    }

    fn limits() -> Limits {
        Limits {
            budget_usd: 30.0,
            ttl_days: 90,
        }
    }

    #[test]
    fn a_halt_shows_until_a_run_starts_and_failures_count_until_one_ends_well() {
        let root = tempfile::tempdir().unwrap();
        let mut history = History::create(root.path(), "a", goal(), limits()).unwrap();
        let fresh = std::fs::read_to_string(history.dir().join("agent.json")).unwrap();
        assert!(
            !fresh.contains("halt") && !fresh.contains("failures"),
            "{fresh}"
        );

        // A run that starts counts as cut off until it says how it ended.
        history.mark_running().unwrap();
        let m = history.manifest().unwrap();
        assert_eq!(m.halt.as_ref().unwrap().reason, CUT_OFF);
        assert_eq!(m.failures, 1);
        history
            .halt(
                HaltKind::Retrying,
                "provider down",
                Some("2999-01-01T00:00:00Z"),
            )
            .unwrap();
        history.clear_halt().unwrap();
        history.mark_running().unwrap();
        history
            .halt(HaltKind::Blocked, "out of budget", None)
            .unwrap();
        let m = history.manifest().unwrap();
        assert_eq!(m.halt.as_ref().unwrap().kind, HaltKind::Blocked);
        assert_eq!(m.failures, 2, "each run counted once");

        history.release().unwrap();
        let m = history.manifest().unwrap();
        assert_eq!(m.halt.as_ref().unwrap().kind, HaltKind::Retrying);
        assert_eq!(m.failures, 0);

        history.recovered().unwrap();
        assert!(history.manifest().unwrap().halt.is_none());
        let halts = history
            .records()
            .unwrap()
            .iter()
            .filter(|r| matches!(r.entry, LogEntry::Halted { .. }))
            .count();
        assert_eq!(halts, 2, "each halt stays in the log");
    }

    #[test]
    fn more_budget_keeps_the_goal_and_the_lifetime() {
        let root = tempfile::tempdir().unwrap();
        let mut history = History::create(root.path(), "a", goal(), limits()).unwrap();
        let start = history.lifetime_start().unwrap();
        history
            .set_limits(Limits {
                budget_usd: 31.0,
                ttl_days: 90,
            })
            .unwrap();
        let m = history.manifest().unwrap();
        assert_eq!(m.goal, goal());
        assert!((m.limits.budget_usd - 31.0).abs() < 1e-9);
        assert_eq!(history.lifetime_start().unwrap(), start);
    }

    #[test]
    fn create_writes_manifest_and_born_record() {
        let root = tempfile::tempdir().unwrap();
        let history = History::create(root.path(), "watcher", goal(), limits()).unwrap();

        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.name, "watcher");
        assert_eq!(manifest.state, LifecycleState::Born);
        assert!(manifest.agent_id.0.starts_with("agt_"));

        let records = history.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].seq, 1);
        assert!(matches!(records[0].entry, LogEntry::Born { .. }));
    }

    #[test]
    fn reopening_continues_the_sequence() {
        let root = tempfile::tempdir().unwrap();
        History::create(root.path(), "watcher", goal(), limits()).unwrap();

        let mut history = History::open(root.path(), "watcher").unwrap();
        let record = history
            .append(LogEntry::StepIntent {
                step: 1,
                description: "open supplier site".into(),
            })
            .unwrap();
        assert_eq!(record.seq, 2);
    }

    #[test]
    fn state_changes_reach_log_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let mut history = History::create(root.path(), "watcher", goal(), limits()).unwrap();
        history.set_state(LifecycleState::Working).unwrap();

        assert_eq!(history.manifest().unwrap().state, LifecycleState::Working);
        let records = history.records().unwrap();
        assert!(matches!(
            records.last().unwrap().entry,
            LogEntry::State {
                state: LifecycleState::Working
            }
        ));
    }

    #[test]
    fn a_truncated_last_line_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let history = History::create(root.path(), "watcher", goal(), limits()).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(history.log_path())
            .unwrap();
        file.write_all(b"{\"seq\":2,\"at\":\"2026").unwrap();

        let history = History::open(root.path(), "watcher").unwrap();
        assert_eq!(history.records().unwrap().len(), 1);
    }

    #[test]
    fn rejects_bad_names_duplicates_and_missing_done_condition() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            History::create(root.path(), "Bad Name", goal(), limits()).unwrap_err(),
            CoreError::InvalidName("Bad Name".into())
        );

        History::create(root.path(), "watcher", goal(), limits()).unwrap();
        assert_eq!(
            History::create(root.path(), "watcher", goal(), limits()).unwrap_err(),
            CoreError::AlreadyExists("watcher".into())
        );

        let no_done = Goal {
            objective: "x".into(),
            done_when: " ".into(),
        };
        assert_eq!(
            History::create(root.path(), "other", no_done, limits()).unwrap_err(),
            CoreError::IncompleteGoal
        );
    }

    #[test]
    fn a_child_knows_its_parent_and_the_parent_its_children() {
        let root = tempfile::tempdir().unwrap();
        let mut parent = History::create(root.path(), "lead", goal(), limits()).unwrap();
        let parent_id = parent.manifest().unwrap().agent_id.0;
        let mut child = History::create(root.path(), "helper", goal(), limits()).unwrap();
        child.set_parent("lead", &parent_id).unwrap();
        parent
            .append(LogEntry::Spawned {
                child: "helper".into(),
                child_id: child.manifest().unwrap().agent_id.0,
                budget_usd: 0.5,
            })
            .unwrap();
        History::create(root.path(), "other", goal(), limits()).unwrap();

        assert_eq!(child.manifest().unwrap().parent.as_deref(), Some("lead"));
        assert_eq!(
            History::children(root.path(), "lead").unwrap(),
            vec!["helper"]
        );
        assert_eq!(set_aside_usd(&parent.records().unwrap()), 0.5);
        parent
            .append(LogEntry::ChildBudget {
                child: "helper".into(),
                added_usd: 0.1,
            })
            .unwrap();
        assert!((set_aside_usd(&parent.records().unwrap()) - 0.6).abs() < 1e-9);
        parent
            .append(LogEntry::Collected {
                child: "helper".into(),
                returned_usd: 0.2,
                files: Vec::new(),
            })
            .unwrap();
        let records = parent.records().unwrap();
        assert!((set_aside_usd(&records) - 0.4).abs() < 1e-9, "given back");
        assert!(collected(&records, "helper"));

        // The same, recorded by a tool in its result.
        parent
            .append(LogEntry::ToolCall {
                step: 1,
                tool: "agent.spawn".into(),
                idempotency_key: "k".into(),
                result: serde_json::json!({
                    "spawned": "other",
                    RECORDED: [{"kind": "spawned", "child": "other", "child_id": "agt_y", "budget_usd": 0.25}],
                }),
            })
            .unwrap();
        let records = parent.records().unwrap();
        assert!(spawned(&records, "other"));
        assert!((set_aside_usd(&records) - 0.65).abs() < 1e-9);

        parent
            .wait(&["helper".to_owned()], false, "2099-01-01T00:00:00Z")
            .unwrap();
        let manifest = parent.manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Sleeping);
        assert_eq!(manifest.waiting.unwrap().children, vec!["helper"]);
        parent.wake().unwrap();
        assert_eq!(parent.manifest().unwrap().waiting, None);
        child.set_state(LifecycleState::Working).unwrap();
        assert!(
            child.set_parent("lead", &parent_id).is_err(),
            "only at birth"
        );
    }

    #[test]
    fn list_returns_sorted_agent_names() {
        let root = tempfile::tempdir().unwrap();
        History::create(root.path(), "zeta", goal(), limits()).unwrap();
        History::create(root.path(), "alpha", goal(), limits()).unwrap();
        assert_eq!(History::list(root.path()).unwrap(), vec!["alpha", "zeta"]);
    }

    #[test]
    fn instructions_and_mind_are_versioned_in_the_log() {
        let root = tempfile::tempdir().unwrap();
        let mut history = History::create(root.path(), "a", goal(), limits()).unwrap();
        assert_eq!(history.instructions().unwrap(), None);
        let first = history.set_instructions("Be brief.").unwrap();
        let second = history.set_instructions("Be thorough.").unwrap();
        assert_ne!(first, second);
        history.set_mind("ollama/qwen3").unwrap();

        let history = History::open(root.path(), "a").unwrap();
        assert_eq!(
            history.instructions().unwrap().as_deref(),
            Some("Be thorough.")
        );
        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.instructions_digest, Some(second));
        assert_eq!(manifest.mind.as_deref(), Some("ollama/qwen3"));
        let kinds = history
            .records()
            .unwrap()
            .iter()
            .filter(|r| matches!(r.entry, LogEntry::Instructions { .. }))
            .count();
        assert_eq!(kinds, 2, "both versions stay in the log");
    }

    #[test]
    fn sleep_wake_mutate_and_retire_are_recorded() {
        let root = tempfile::tempdir().unwrap();
        let mut history = History::create(root.path(), "a", goal(), limits()).unwrap();
        history
            .sleep("2026-12-05T08:00:00Z", Some("weekly"))
            .unwrap();
        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Sleeping);
        assert_eq!(manifest.wake_at.as_deref(), Some("2026-12-05T08:00:00Z"));
        history.wake().unwrap();
        assert_eq!(history.manifest().unwrap().wake_at, None);

        let path = history.retire("# Legacy").unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "# Legacy");
        assert_eq!(history.manifest().unwrap().state, LifecycleState::Retired);

        let new_goal = Goal {
            objective: "Next goal".into(),
            done_when: "done".into(),
        };
        history.mutate(new_goal.clone(), limits(), 7).unwrap();
        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Working);
        assert_eq!(manifest.goal, new_goal);
        assert!(
            history
                .records()
                .unwrap()
                .iter()
                .any(|r| matches!(r.entry, LogEntry::Mutated { first_step: 7, .. }))
        );
        assert_eq!(history.last_step().unwrap(), None);
    }
}
