//! `habitat review`: reviews a change to a git repository with agents.
//!
//! A recipe built only from public pieces of Habitat. Code, not a model,
//! runs it:
//!
//! 1. Resolve the base and head commits; read the project's settings from
//!    `.habitat/review/` at the base, so a change can't loosen its own
//!    review; write the diff.
//! 2. Make a `review-...` agent that holds the budget, and one child per
//!    reviewer, side by side, each reading the repository at the head with
//!    the `repo.*` tools and writing `findings.json`, held to a schema.
//! 3. Merge their findings, one per problem.
//! 4. A verifier child keeps or drops each, with a reason.
//! 5. Write `REVIEW.md` and `review.json`.
//!
//! Each step is an agent with its own history, so running the same review
//! again resumes it: no model call is made twice.

use crate::tree::{self, ChildReach};
use crate::{NewAgent, daemon, service};
use habitat_core::grants::{Grants, Permission};
use habitat_core::history::{self, History};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

mod actions;
mod budget;
mod github;
mod progress;
mod regression;
mod reliability;
mod state;
mod unit;
use reliability::{checked_findings, checked_verdicts, exact_ids};

const REVIEWER: &str = include_str!("reviewer.md");
const VERIFIER: &str = include_str!("verifier.md");
const CORRECTNESS: &str = include_str!("correctness.md");
const SECURITY: &str = include_str!("security.md");
const FIXER: &str = include_str!("fixer.md");

/// Where a project keeps its review settings, at the base commit.
pub const CONFIG_DIR: &str = ".habitat/review";
/// The settings file in [`CONFIG_DIR`].
pub const CONFIG_FILE: &str = "review.toml";
/// The whole review's budget when the settings don't say.
pub const DEFAULT_BUDGET_USD: f64 = 1.0;
/// The remaining roles split the unused budget as each starts.
const REVIEWERS_SHARE: f64 = 0.5;
/// The largest diff reviewed when the settings don't say, in KiB.
const DEFAULT_MAX_DIFF_KIB: u64 = 400;
/// A larger change is split into parts of about this size ...
const DEFAULT_PART_KIB: u64 = 50;
/// ... or this many files, each part read by its own copy of every reviewer.
const DEFAULT_PART_FILES: usize = 20;
/// At most this many parts: past it, the parts grow.
const DEFAULT_MAX_PARTS: usize = 8;

/// What `habitat review` was asked.
#[derive(Debug)]
pub struct Request {
    pub pr: Option<u64>,
    pub incremental: bool,
    pub actions_state: bool,
    pub post: bool,
    pub repo: PathBuf,
    pub base: String,
    pub head: String,
    pub mind: Option<String>,
    pub budget: Option<f64>,
    pub out: Option<PathBuf>,
}

/// `.habitat/review/review.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The mind of every agent that does not name its own.
    pub mind: Option<String>,
    /// The language findings are written in. Default: English.
    pub language: Option<String>,
    pub budget_usd: Option<f64>,
    budget: Option<budget::Policy>,
    #[serde(default)]
    limits: state::Limits,
    #[serde(default)]
    verification: unit::Verification,
    environment: Option<unit::Environment>,
    #[serde(default)]
    network: unit::Network,
    #[serde(default)]
    cache: unit::CacheOptions,
    /// `zdr` (default), `no-training` or `none`.
    pub privacy: Option<String>,
    /// A file of [`CONFIG_DIR`] about the repository, given to every agent.
    /// Default: `context.md`, when it exists.
    pub context: Option<String>,
    pub max_diff_kib: Option<u64>,
    #[serde(default)]
    pub split: SplitConfig,
    #[serde(default)]
    pub reviewers: Vec<ReviewerConfig>,
    pub verifier: Option<VerifierConfig>,
    pub fixer: Option<VerifierConfig>,
    regression: Option<VerifierConfig>,
}

/// `[split]`: how a large change is split among copies of each reviewer.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitConfig {
    /// Most KiB of diff in one part. Default 50.
    pub part_kib: Option<u64>,
    /// Most files in one part. Default 20.
    pub part_files: Option<usize>,
    /// Most parts; past it, parts grow. Default 8; 1 never splits.
    pub max_parts: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerConfig {
    pub name: String,
    /// A file of [`CONFIG_DIR`], or `builtin:correctness`,
    /// `builtin:security`.
    pub instructions: String,
    pub mind: Option<String>,
    pub max_steps: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifierConfig {
    pub enabled: Option<bool>,
    pub mind: Option<String>,
    pub max_steps: Option<u64>,
}

/// One problem a reviewer found, as `findings.json` holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    pub title: String,
    pub severity: String,
    pub file: String,
    pub line_start: u64,
    pub line_end: u64,
    pub what: String,
    pub why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
}

/// A finding after merging, with the reviewers that found it.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: String,
    pub found_by: Vec<String>,
    #[serde(flatten)]
    pub finding: Finding,
}

/// What the verifier said of one candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    pub id: String,
    pub keep: bool,
    pub severity: String,
    pub reason: String,
    /// For a dropped duplicate: the id of the finding kept in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
}

/// How one agent of the review went.
#[derive(Debug, Serialize)]
pub struct AgentReport {
    pub name: String,
    pub role: String,
    pub mind: String,
    /// How it ended, in a few words: "Goal met", "did not finish: ...".
    pub outcome: String,
    /// What it said when it finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub spent_usd: f64,
    pub seconds: u64,
}

/// The schema of `findings.json`.
pub fn findings_schema() -> Value {
    let level = json!({"enum": ["high", "medium", "low"]});
    json!({
        "type": "object",
        "required": ["findings"],
        "additionalProperties": false,
        "properties": {"findings": {"type": "array", "items": {
            "type": "object",
            "required": ["rule", "title", "severity", "file", "line_start", "line_end", "what", "why"],
            "additionalProperties": false,
            "properties": {
                "rule": {"type": "string", "minLength": 1},
                "title": {"type": "string", "minLength": 1, "maxLength": 200},
                "severity": level,
                "file": {"type": "string", "minLength": 1},
                "line_start": {"type": "integer", "minimum": 1},
                "line_end": {"type": "integer", "minimum": 1},
                "what": {"type": "string", "minLength": 1},
                "why": {"type": "string", "minLength": 1},
                "suggestion": {"type": "string"},
                "confidence": level
            }
        }}}
    })
}

/// The schema of `fixes.json`.
pub fn fixes_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fixes", "skipped"],
        "additionalProperties": false,
        "properties": {
            "fixes": {"type": "array", "items": {
                "type": "object",
                "required": ["id", "edits", "note"],
                "additionalProperties": false,
                "properties": {
                    "id": {"type": "string", "pattern": "^F[0-9]+$"},
                    "edits": {"type": "array", "minItems": 1, "items": {
                        "type": "object",
                        "required": ["file", "old", "new"],
                        "additionalProperties": false,
                        "properties": {
                            "file": {"type": "string", "minLength": 1},
                            "old": {"type": "string", "minLength": 1},
                            "new": {"type": "string"}
                        }
                    }},
                    "note": {"type": "string", "minLength": 1}
                }
            }},
            "skipped": {"type": "array", "items": {
                "type": "object",
                "required": ["id", "reason"],
                "additionalProperties": false,
                "properties": {
                    "id": {"type": "string", "pattern": "^F[0-9]+$"},
                    "reason": {"type": "string", "minLength": 1}
                }
            }}
        }
    })
}

/// One replacement of a fix.
#[derive(Debug, Clone, Deserialize)]
pub struct Edit {
    pub file: String,
    pub old: String,
    pub new: String,
}

/// What the fixer proposed for one finding.
#[derive(Debug, Clone, Deserialize)]
pub struct Fix {
    pub id: String,
    pub edits: Vec<Edit>,
    pub note: String,
}

/// A finding the fixer did not fix.
#[derive(Debug, Clone, Deserialize)]
pub struct Skip {
    pub id: String,
    pub reason: String,
}

/// The fixes and skips in a `fixes.json`, or why it can't be read.
pub fn read_fixes(text: &str) -> Result<(Vec<Fix>, Vec<Skip>), String> {
    #[derive(Deserialize)]
    struct File {
        fixes: Vec<Fix>,
        skipped: Vec<Skip>,
    }
    serde_json::from_str::<File>(text)
        .map(|f| (f.fixes, f.skipped))
        .map_err(|e| e.to_string())
}

/// What became of the fix for one finding.
#[derive(Debug, Clone, Serialize)]
pub struct FixResult {
    pub id: String,
    /// What the fixer said the fix does, or why it skipped it.
    pub note: String,
    /// The patch, when it applies to the head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// Why there is no patch: skipped, or the edits don't apply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Applies `edit` to `text`: its `old` must be there exactly once. A file
/// with Windows line ends takes edits written with `\n`.
pub fn apply_edit(text: &str, edit: &Edit) -> Result<String, String> {
    let mut old = edit.old.clone();
    let mut new = edit.new.clone();
    if text.matches(&old).count() == 0 && text.contains("\r\n") && !old.contains('\r') {
        old = old.replace('\n', "\r\n");
        new = new.replace('\n', "\r\n");
    }
    match text.matches(&old).count() {
        1 => Ok(text.replacen(&old, &new, 1)),
        0 => Err(format!(
            "{}: the text to replace is not in the file",
            edit.file
        )),
        n => Err(format!(
            "{}: the text to replace is there {n} times; it must be there once",
            edit.file
        )),
    }
}

/// Turns fixes into patches against `head`, each checked with
/// `git apply --check`, and one patch with every fix that applies on top of
/// the others. `scratch` is an empty folder to work in.
pub fn build_patches(
    repo: &Path,
    head: &str,
    fixes: &[Fix],
    scratch: &Path,
) -> Result<(Vec<FixResult>, Option<String>), Box<dyn Error>> {
    let mut results = Vec::new();
    let mut originals: std::collections::BTreeMap<String, String> = Default::default();
    let mut together: std::collections::BTreeMap<String, String> = Default::default();
    for fix in fixes {
        let mut changed: std::collections::BTreeMap<String, String> = Default::default();
        let mut problem = None;
        for edit in &fix.edits {
            if !habitat_core::definition::valid_export(&edit.file) {
                problem = Some(format!("{}: not a path inside the repository", edit.file));
                break;
            }
            let current = match changed.get(&edit.file) {
                Some(text) => text.clone(),
                None => match file_at(repo, head, &edit.file, &mut originals) {
                    Ok(text) => text,
                    Err(why) => {
                        problem = Some(why);
                        break;
                    }
                },
            };
            match apply_edit(&current, edit) {
                Ok(text) => {
                    changed.insert(edit.file.clone(), text);
                }
                Err(why) => {
                    problem = Some(why);
                    break;
                }
            }
        }
        let patch = match problem {
            Some(_) => None,
            None => {
                let patch = diff(&originals, &changed, scratch)?;
                match check(repo, head, &patch, scratch) {
                    Ok(()) => Some(patch),
                    Err(why) => {
                        problem = Some(format!("the patch does not apply: {why}"));
                        None
                    }
                }
            }
        };
        if patch.is_some() {
            let mut next = together.clone();
            let mut fits = true;
            for edit in &fix.edits {
                let current = next
                    .get(&edit.file)
                    .cloned()
                    .unwrap_or_else(|| originals[&edit.file].clone());
                match apply_edit(&current, edit) {
                    Ok(text) => {
                        next.insert(edit.file.clone(), text);
                    }
                    Err(_) => {
                        fits = false;
                        break;
                    }
                }
            }
            if fits {
                together = next;
            } else {
                problem = Some("it overlaps an earlier fix; apply it alone".into());
            }
        }
        results.push(FixResult {
            id: fix.id.clone(),
            note: fix.note.clone(),
            patch,
            problem,
        });
    }
    let combined = if together.is_empty() {
        None
    } else {
        let patch = diff(&originals, &together, scratch)?;
        check(repo, head, &patch, scratch).ok().map(|()| patch)
    };
    Ok((results, combined))
}

fn file_at(
    repo: &Path,
    head: &str,
    file: &str,
    originals: &mut std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    if let Some(text) = originals.get(file) {
        return Ok(text.clone());
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &format!("{head}:{file}")])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("can't run git: {e}"))?;
    if !output.status.success() {
        return Err(format!("{file}: not a file at the head"));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| format!("{file}: not text"))?;
    originals.insert(file.to_owned(), text.clone());
    Ok(text)
}

/// A patch from `originals` to `changed`, with `a/` and `b/` paths.
fn diff(
    originals: &std::collections::BTreeMap<String, String>,
    changed: &std::collections::BTreeMap<String, String>,
    scratch: &Path,
) -> Result<String, Box<dyn Error>> {
    let mut patch = String::new();
    for (file, text) in changed {
        let _ = std::fs::remove_dir_all(scratch);
        for (side, content) in [("a", &originals[file]), ("b", text)] {
            let path = scratch.join(side).join(file);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, content)?;
        }
        let output = Command::new("git")
            .arg("-C")
            .arg(scratch)
            .args([
                "-c",
                "core.autocrlf=false",
                "diff",
                "--no-index",
                "--no-color",
                "--no-ext-diff",
                "--src-prefix=",
                "--dst-prefix=",
                "--",
                &format!("a/{file}"),
                &format!("b/{file}"),
            ])
            .stdin(Stdio::null())
            .output()?;
        patch.push_str(&String::from_utf8_lossy(&output.stdout));
    }
    let _ = std::fs::remove_dir_all(scratch);
    Ok(patch)
}

/// Whether `patch` applies to `head`, checked in an index of its own: the
/// working tree and the repository's index are not touched.
fn check(repo: &Path, head: &str, patch: &str, scratch: &Path) -> Result<(), String> {
    std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let index = scratch.join("index");
    let file = scratch.join("fix.patch");
    std::fs::write(&file, patch).map_err(|e| e.to_string())?;
    let run = |args: &[&std::ffi::OsStr]| {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())
    };
    let read = run(&["read-tree".as_ref(), head.as_ref()])?;
    let result = if !read.status.success() {
        Err(String::from_utf8_lossy(&read.stderr).trim().to_owned())
    } else {
        let applied = run(&[
            "apply".as_ref(),
            "--cached".as_ref(),
            "--check".as_ref(),
            file.as_os_str(),
        ])?;
        if applied.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&applied.stderr).trim().to_owned())
        }
    };
    let _ = std::fs::remove_dir_all(scratch);
    result
}

/// The schema of `verdicts.json`.
pub fn verdicts_schema() -> Value {
    json!({
        "type": "object",
        "required": ["verdicts"],
        "additionalProperties": false,
        "properties": {"verdicts": {"type": "array", "items": {
            "type": "object",
            "required": ["id", "keep", "severity", "reason"],
            "additionalProperties": false,
            "properties": {
                "id": {"type": "string", "pattern": "^F[0-9]+$"},
                "keep": {"type": "boolean"},
                "severity": {"enum": ["high", "medium", "low"]},
                "reason": {"type": "string", "minLength": 1},
                "duplicate_of": {"type": "string", "pattern": "^F[0-9]+$"}
            }
        }}}
    })
}

fn rank(severity: &str) -> u8 {
    match severity {
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

/// One candidate per problem: findings on the same file, with lines that
/// overlap and the same rule, are one, at the highest severity found and
/// with every reviewer that found it. Ids follow file and line order.
pub fn merge(found: Vec<(String, Finding)>) -> Vec<Candidate> {
    let mut merged: Vec<Candidate> = Vec::new();
    for (reviewer, finding) in found {
        let same = merged.iter_mut().find(|c| {
            let other = &c.finding;
            other.file == finding.file
                && other.rule.eq_ignore_ascii_case(&finding.rule)
                && other.line_start <= finding.line_end.max(finding.line_start)
                && finding.line_start <= other.line_end.max(other.line_start)
        });
        match same {
            Some(candidate) => {
                if !candidate.found_by.contains(&reviewer) {
                    candidate.found_by.push(reviewer);
                }
                if rank(&finding.severity) > rank(&candidate.finding.severity) {
                    let found_by = std::mem::take(&mut candidate.found_by);
                    *candidate = Candidate {
                        id: String::new(),
                        found_by,
                        finding,
                    };
                }
            }
            None => merged.push(Candidate {
                id: String::new(),
                found_by: vec![reviewer],
                finding,
            }),
        }
    }
    merged.sort_by(|a, b| {
        (&a.finding.file, a.finding.line_start).cmp(&(&b.finding.file, b.finding.line_start))
    });
    for (i, candidate) in merged.iter_mut().enumerate() {
        candidate.id = format!("F{}", i + 1);
    }
    merged
}

/// The findings in a `findings.json`, or why it can't be read.
pub fn read_findings(text: &str) -> Result<Vec<Finding>, String> {
    #[derive(Deserialize)]
    struct File {
        findings: Vec<Finding>,
    }
    serde_json::from_str::<File>(text)
        .map(|f| f.findings)
        .map_err(|e| e.to_string())
}

/// The verdicts in a `verdicts.json`, or why it can't be read.
pub fn read_verdicts(text: &str) -> Result<Vec<Verdict>, String> {
    #[derive(Deserialize)]
    struct File {
        verdicts: Vec<Verdict>,
    }
    serde_json::from_str::<File>(text)
        .map(|f| f.verdicts)
        .map_err(|e| e.to_string())
}

/// Whether `name` can name a reviewer: a-z, 0-9, `-`, up to 32.
/// Part of a change: some of its files, with their diff.
#[derive(Debug, Clone, PartialEq)]
struct Part {
    files: Vec<String>,
    text: String,
}

/// Splits `diff` into parts of whole files, in their order, so that related
/// files stay together. Parts hold at most `part_kib` of diff and `part_files`
/// files (a larger file is a part alone); if that makes more than
/// `max_parts`, both grow until it does not. A small change is one part.
fn split_diff(diff: &str, settings: &SplitConfig) -> Vec<Part> {
    let mut files: Vec<Part> = Vec::new();
    for chunk in diff.split_inclusive('\n') {
        if chunk.starts_with("diff --git ") || files.is_empty() {
            files.push(Part {
                files: vec![diff_path(chunk)],
                text: String::new(),
            });
        }
        if let Some(last) = files.last_mut() {
            last.text.push_str(chunk);
        }
    }
    let max_parts = settings.max_parts.unwrap_or(DEFAULT_MAX_PARTS).max(1);
    let mut bytes = (settings.part_kib.unwrap_or(DEFAULT_PART_KIB).max(1) * 1024) as usize;
    let mut count = settings.part_files.unwrap_or(DEFAULT_PART_FILES).max(1);
    loop {
        let mut parts: Vec<Part> = Vec::new();
        for file in &files {
            match parts.last_mut() {
                Some(part)
                    if part.text.len() + file.text.len() <= bytes && part.files.len() < count =>
                {
                    part.files.extend(file.files.iter().cloned());
                    part.text.push_str(&file.text);
                }
                _ => parts.push(file.clone()),
            }
        }
        if parts.len() <= max_parts {
            return parts;
        }
        bytes += bytes / 4 + 1;
        count += count / 4 + 1;
    }
}

/// The path a `diff --git a/X b/Y` line is about: `Y`, the file at the head.
fn diff_path(line: &str) -> String {
    let line = line.trim_end();
    match line.rfind(" b/") {
        Some(at) if line.starts_with("diff --git ") => line[at + 3..].to_owned(),
        _ => line.to_owned(),
    }
}

/// What a reviewer is told about the diff it has: the whole change, or one
/// part of it and what the other parts hold.
fn part_note(file: &str, index: usize, parts: &[Part]) -> String {
    if parts.len() == 1 {
        return format!(
            "`{file}` in your workspace is the whole change, from the base to the\n  head. Read it first with `file.read`."
        );
    }
    const SHOWN: usize = 60;
    let others: Vec<&String> = parts
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .flat_map(|(_, p)| &p.files)
        .collect();
    let mut listed: String = others
        .iter()
        .take(SHOWN)
        .map(|f| format!("`{f}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if others.len() > SHOWN {
        listed.push_str(&format!(" and {} more", others.len() - SHOWN));
    }
    format!(
        "The change is large, so it is split in {} parts, each with its own\n  reviewers. `{file}` in your workspace is part {} of {}: the diff of\n  {}. Read it first with `file.read`. Review these files; read others\n  only to understand them.\n- The other parts change: {listed}.",
        parts.len(),
        index + 1,
        parts.len(),
        parts[index]
            .files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn valid_role(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

// Keep existing checkpoint and agent keys independent of the digest array type.
fn review_hash(bytes: &[u8]) -> String {
    history::sha256_hex(bytes)
        .trim_start_matches("sha256:")
        .to_owned()
}

/// Four hex digits that tell apart reviews of the same commits: FNV-1a over
/// `parts`.
fn fingerprint(parts: &[&str]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for byte in part.bytes().chain([0]) {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    format!("{:04x}", hash & 0xffff)
}

/// Text written by people, made safe for a definition: `{{` would be read
/// as an input to fill.
fn plain(text: &str) -> String {
    text.replace("{{", "{ {").trim().to_owned()
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("can't run git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

fn commit(repo: &Path, rev: &str) -> Result<String, String> {
    if rev.is_empty() || rev.starts_with('-') {
        return Err(format!("`{rev}` is not a commit"));
    }
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .map(|sha| sha.trim().to_owned())
    .map_err(|_| format!("`{rev}` is not a commit in {}", repo.display()))
}

/// A file of [`CONFIG_DIR`] at `base`, if it is there.
fn config_file(repo: &Path, base: &str, name: &str) -> Result<Option<String>, String> {
    if !habitat_core::definition::valid_export(name) {
        return Err(format!(
            "`{name}`: name a file inside {CONFIG_DIR}, such as rules.md"
        ));
    }
    let path = format!("{base}:{CONFIG_DIR}/{name}");
    if git(repo, &["cat-file", "-e", &path]).is_err() {
        return Ok(None);
    }
    git(repo, &["show", &path]).map(Some)
}

/// One agent to make: its role, name and definition.
struct Role {
    role: String,
    /// Whom its findings are from: the reviewer's name, for every part.
    reviewer: String,
    name: String,
    mind: String,
    definition: String,
    budget_usd: f64,
    files: Vec<String>,
}

struct Change<'a> {
    repo: &'a Path,
    base: &'a str,
    head: &'a str,
    language: &'a str,
    privacy: Option<&'a str>,
    context: Option<&'a str>,
}

impl Change<'_> {
    fn fill(&self, template: &str) -> String {
        template
            .replace("%REPO%", &self.repo.display().to_string())
            .replace("%BASE%", self.base)
            .replace("%HEAD%", self.head)
            .replace("%LANGUAGE%", self.language)
    }

    #[allow(clippy::too_many_arguments)]
    fn definition(
        &self,
        name: &str,
        goal: &str,
        done: &str,
        mind: &str,
        max_steps: Option<u64>,
        output: &str,
        schema: &Value,
        body: &str,
    ) -> String {
        let schema = serde_json::to_string_pretty(schema).unwrap_or_default();
        let schema: String = schema.lines().map(|l| format!("  {l}\n")).collect();
        let privacy = self
            .privacy
            .map(|p| format!("privacy: {p}\n"))
            .unwrap_or_default();
        let max_steps = max_steps.map_or_else(|| "none".to_owned(), |m| m.to_string());
        let mut text = format!(
            "---\nname: {name}\ngoal: {goal}\ndone_when: {done}\nmind: {mind}\nbody: host\n\
             tools: [repo, file.read, file.write]\nmax_steps: {max_steps}\n{privacy}\
             verify:\n  - schema: {output}\noutput_schema: |\n{schema}exports: [{output}]\n---\n{}\n",
            body.trim()
        );
        if let Some(context) = self.context {
            text.push_str("\n## About this repository\n\n");
            text.push_str(&plain(context));
            text.push('\n');
        }
        text
    }
}

/// Runs `habitat review`.
pub fn review(root: &Path, mut request: Request) -> Result<ExitCode, Box<dyn Error>> {
    let repo = PathBuf::from(
        git(&request.repo, &["rev-parse", "--show-toplevel"])
            .map_err(|_| format!("{} is not in a git repository", request.repo.display()))?
            .trim(),
    );
    let pull = request
        .pr
        .map(|n| github::Pull::resolve(&repo, n))
        .transpose()?;
    if let Some(pr) = &pull {
        request.base.clone_from(&pr.base);
        request.head.clone_from(&pr.head);
    }
    let base = commit(&repo, &request.base)?;
    let head = commit(&repo, &request.head)?;
    let merge_base = git(&repo, &["merge-base", &base, &head])
        .map_err(|_| format!("`{}` and `{}` share no history", request.base, request.head))?
        .trim()
        .to_owned();
    let short = |sha: &str| sha.chars().take(8).collect::<String>();

    let config_text = config_file(&repo, &base, CONFIG_FILE)?;
    let config: Config = match &config_text {
        Some(text) => toml::from_str(text)
            .map_err(|e| format!("{CONFIG_DIR}/{CONFIG_FILE} at {}: {e}", short(&base)))?,
        None => Config::default(),
    };
    let mut unit_plan = config
        .verification
        .plan(config.environment, config.network)?;
    let regression = config.regression.unwrap_or_default();
    let generating = regression.enabled.unwrap_or(false);
    if generating
        && (unit_plan.is_none()
            || config
                .verifier
                .as_ref()
                .is_some_and(|v| v.enabled == Some(false)))
    {
        return Err("[regression] requires unit verification and an enabled verifier".into());
    }
    config.cache.validate()?;
    if config.cache.enabled {
        let plan = unit_plan
            .as_mut()
            .ok_or("[cache] requires unit verification")?;
        let folder = root
            .parent()
            .ok_or("missing Habitat home")?
            .join("cache")
            .join("unit")
            .join(review_hash(repo.to_string_lossy().as_bytes()));
        plan.enable_cache(config.cache, folder);
    }
    if config_text.is_none() {
        println!(
            "note: no {CONFIG_DIR}/{CONFIG_FILE} at {} ({}); using the built-in reviewers. \
             Settings are read from the base, never from the change itself.",
            request.base,
            short(&base)
        );
    }
    let Some(mind) = request.mind.clone().or(config.mind.clone()) else {
        eprintln!(
            "habitat review: say which mind reviews: --mind <provider>/<model>, or `mind` in {CONFIG_DIR}/{CONFIG_FILE}."
        );
        return Ok(ExitCode::from(2));
    };
    let privacy = match config.privacy.as_deref().unwrap_or("zdr") {
        "none" => None,
        p @ ("zdr" | "no-training") => Some(p),
        other => {
            return Err(format!("privacy = \"{other}\": use zdr, no-training or none").into());
        }
    };
    let language = config.language.clone().unwrap_or_else(|| "English".into());
    let context_name = config
        .context
        .clone()
        .unwrap_or_else(|| "context.md".into());
    let context = config_file(&repo, &base, &context_name)?;
    if config.context.is_some() && context.is_none() {
        return Err(format!("{CONFIG_DIR}/{context_name} is not at the base commit").into());
    }

    let settings = review_hash(&serde_json::to_vec(&(
        env!("CARGO_PKG_VERSION"),
        &mind,
        request.budget,
        request.post && request.actions_state,
    ))?);
    let mut store = pull
        .as_ref()
        .filter(|_| request.incremental || config.limits.cumulative() || request.actions_state)
        .map(|pr| state::Store::open(root, pr, request.actions_state.then_some(repo.as_path())))
        .transpose()?;
    let since = match (&store, &pull) {
        (Some(store), Some(pr)) if request.incremental => {
            if request.actions_state && store.state.reviewed(pr, &settings) {
                println!("Already reviewed this PR revision.");
                return Ok(ExitCode::SUCCESS);
            }
            store.state.start(&repo, pr, &settings, &merge_base)
        }
        _ => merge_base.clone(),
    };
    let delta = since != merge_base;
    if delta {
        println!("Incremental review since {}", short(&since));
    }
    let diff = git(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &since,
            &head,
        ],
    )?;
    if diff.trim().is_empty() {
        println!(
            "Nothing to review: {} adds nothing to {}.",
            request.head, request.base
        );
        return Ok(ExitCode::SUCCESS);
    }
    let max_kib = config.max_diff_kib.unwrap_or(DEFAULT_MAX_DIFF_KIB);
    if diff.len() as u64 > max_kib * 1024 {
        eprintln!(
            "habitat review: the change is {} KiB, more than {max_kib} KiB. Review a smaller range, or raise `max_diff_kib` in {CONFIG_DIR}/{CONFIG_FILE}.",
            diff.len() / 1024
        );
        return Ok(ExitCode::from(2));
    }
    let stat = git(&repo, &["diff", "--shortstat", &since, &head])?;

    let mut reviewers = config.reviewers;
    if reviewers.is_empty() {
        reviewers.push(ReviewerConfig {
            name: "correctness".into(),
            instructions: "builtin:correctness".into(),
            mind: None,
            max_steps: None,
        });
    }
    let mut instructions = Vec::new();
    for reviewer in &reviewers {
        if !valid_role(&reviewer.name)
            || matches!(reviewer.name.as_str(), "verifier" | "fixer" | "regression")
        {
            return Err(format!(
                "reviewer `{}`: name it with a-z, 0-9 and `-` (verifier, fixer and regression are reserved)",
                reviewer.name
            )
            .into());
        }
        if reviewers.iter().filter(|r| r.name == reviewer.name).count() > 1 {
            return Err(format!("two reviewers are named `{}`", reviewer.name).into());
        }
        let text = match reviewer.instructions.strip_prefix("builtin:") {
            Some("correctness") => CORRECTNESS.to_owned(),
            Some("security") => SECURITY.to_owned(),
            Some(other) => {
                return Err(format!(
                    "reviewer `{}`: no builtin:{other}; there are builtin:correctness and builtin:security",
                    reviewer.name
                )
                .into());
            }
            None => config_file(&repo, &base, &reviewer.instructions)?.ok_or_else(|| {
                format!(
                    "reviewer `{}`: {CONFIG_DIR}/{} is not at the base commit",
                    reviewer.name, reviewer.instructions
                )
            })?,
        };
        instructions.push(text);
    }
    let verifier = config.verifier.unwrap_or_default();
    let fixer = config.fixer.unwrap_or_default();
    let fixing = fixer.enabled.unwrap_or(true);
    let total = config.limits.budget(
        request
            .budget
            .or(config.budget_usd)
            .unwrap_or(DEFAULT_BUDGET_USD),
    )?;

    // The agent that holds the budget: one per base, head, settings and
    // mind, so running the same review again resumes it, and another mind
    // or other settings make a new one.
    let digest = fingerprint(&[
        config_text.as_deref().unwrap_or(""),
        request.mind.as_deref().unwrap_or(""),
        &request.budget.map(|b| b.to_string()).unwrap_or_default(),
    ]);
    let name = if delta || config.limits.cumulative() {
        let key = serde_json::to_vec(&(&base, &head, &since, &settings))?;
        format!("review-{:.24}", review_hash(&key))
    } else {
        format!("review-{}-{}-{digest}", short(&head), short(&base))
    };
    let change = Change {
        repo: &repo,
        base: &since,
        head: &head,
        language: &language,
        privacy,
        context: context.as_deref(),
    };
    println!(
        "Reviewing {} ({}) against {} ({}):{}",
        request.head,
        short(&head),
        request.base,
        short(&base),
        stat.trim_end()
    );
    let parts = split_diff(&diff, &config.split);
    if parts.len() > 1 {
        println!(
            "A large change ({} files, {} KiB): each reviewer reads it in {} parts, side by side.",
            parts.iter().map(|p| p.files.len()).sum::<usize>(),
            diff.len() / 1024,
            parts.len()
        );
    }
    let children = (reviewers.len() * parts.len()) as u32 + 2 + u32::from(generating);
    let count = reviewers.len() * parts.len();
    let allocation = config
        .budget
        .as_ref()
        .map(|b| {
            b.allocate(
                total,
                count,
                verifier.enabled.unwrap_or(true),
                fixing,
                generating,
            )
        })
        .transpose()?;
    let pause_after = config
        .budget
        .as_ref()
        .and_then(|policy| policy.pause_after_incomplete);
    if let (Some(limit), Some(store)) = (pause_after, &store)
        && let Some(remote) = &store.remote
        && store.state.incomplete_runs >= limit
        && !remote.manual_retry
    {
        eprintln!(
            "Automatic review paused after {} incomplete runs. Re-run this workflow manually or apply the habitat-review label. No model calls were made.",
            store.state.incomplete_runs
        );
        return Ok(ExitCode::from(3));
    }
    let existing = History::open(root, &name);
    let reservation = match (&mut store, &pull) {
        (Some(store), Some(pr)) if config.limits.cumulative() => {
            Some(store.reserve(&config.limits, pr, total, &name, existing.is_ok())?)
        }
        _ => None,
    };
    let mut parent = match existing {
        Ok(mut history) => {
            println!("Resuming `{name}`: what is done is not done again.");
            let mut grants = Grants::open(&crate::grants_path(root))?;
            let id = history.manifest()?.agent_id.0;
            if let Some((most, depth)) = grants.spawn_of(&id)
                && most < children
            {
                grants.revoke(
                    &mut history,
                    Some(&[Permission::Spawn {
                        children: most,
                        depth,
                    }]),
                    "the review needs more agents",
                )?;
                grants.grant(
                    &mut history,
                    &[Permission::Spawn { children, depth: 1 }],
                    &crate::host_label(),
                )?;
            }
            history
        }
        Err(_) => {
            let made = crate::prepare_agent(
                NewAgent {
                    goal: Some(format!("Review {} against {}", short(&head), short(&base))),
                    done: Some("REVIEW.md lists what the verifier kept".into()),
                    budget: Some(total),
                    ttl_days: Some(7),
                    ..NewAgent::default()
                },
                &crate::Defaults::default(),
            )??;
            let mut history = crate::make_agent(root, &name, &made)?;
            let mut grants = Grants::open(&crate::grants_path(root))?;
            grants.grant(
                &mut history,
                &[
                    Permission::folder(&repo, false)?,
                    Permission::Spawn { children, depth: 1 },
                ],
                &crate::host_label(),
            )?;
            history
        }
    };
    let _lock = crate::lock_run(&parent)
        .map_err(|_| format!("`{name}` is running in another `habitat review`"))?;
    let workspace = parent.dir().join("workspace");
    std::fs::create_dir_all(workspace.join("rules"))?;
    std::fs::write(workspace.join("diff.patch"), &diff)?;
    if parts.len() > 1 {
        for (index, part) in parts.iter().enumerate() {
            std::fs::write(
                workspace.join(format!("diff-{}.patch", index + 1)),
                &part.text,
            )?;
        }
    }
    for (reviewer, text) in reviewers.iter().zip(&instructions) {
        std::fs::write(
            workspace
                .join("rules")
                .join(format!("{}.md", reviewer.name)),
            text,
        )?;
    }
    if let Some(context) = &context {
        std::fs::write(workspace.join("rules").join("context.md"), context)?;
    }

    // Reviewers, side by side: one per part of the change for each.
    let share = allocation
        .as_ref()
        .map_or(total * REVIEWERS_SHARE / count as f64, |pool| pool.initial);
    let mut roles = Vec::new();
    for (reviewer, text) in reviewers.iter().zip(&instructions) {
        let mind = reviewer.mind.clone().unwrap_or_else(|| mind.clone());
        for index in 0..parts.len() {
            let (role, agent, file) = if parts.len() == 1 {
                (
                    reviewer.name.clone(),
                    format!("{name}-{}", reviewer.name),
                    "diff.patch".to_owned(),
                )
            } else {
                let n = index + 1;
                (
                    format!("{} {n}/{}", reviewer.name, parts.len()),
                    format!("{name}-{}-{n}", reviewer.name),
                    format!("diff-{n}.patch"),
                )
            };
            let body = change
                .fill(REVIEWER)
                .replace("%DIFF%", &part_note(&file, index, &parts))
                .replace("%FOCUS%", &plain(text));
            roles.push(Role {
                role,
                reviewer: reviewer.name.clone(),
                name: agent,
                definition: change.definition(
                    &reviewer.name,
                    &format!("Review {} for: {}", short(&head), reviewer.name),
                    "findings.json lists the problems found, or none",
                    &mind,
                    reviewer.max_steps,
                    "findings.json",
                    &findings_schema(),
                    &body,
                ),
                mind: mind.clone(),
                budget_usd: share,
                files: vec![file],
            });
        }
    }
    let mut agents = Vec::new();
    let mut found = Vec::new();
    let mut lengths = std::collections::HashMap::new();
    let cache_path = (request.actions_state && request.incremental)
        .then(progress::path)
        .flatten();
    let scope = review_hash(&serde_json::to_vec(&(
        "review-progress-v1",
        &base,
        &since,
        &settings,
        &config_text,
        pull.as_ref().map(|p| (p.repository(), p.number)),
    ))?);
    let previous = cache_path.as_deref().and_then(|path| {
        let digest = store.as_ref()?.state.progress_digest.as_deref()?;
        progress::Progress::load(path, digest, &scope)
    });
    let mut progress = progress::Progress::new(scope, &head);
    if let Some(saved) = previous {
        roles.retain_mut(|role| {
            if let Some((agent, items)) = saved.restore(&repo, &head, role, &workspace) {
                progress.record(role, true, &items);
                found.extend(items.into_iter().map(|f| (role.reviewer.clone(), f)));
                agents.push(agent);
                false
            } else {
                true
            }
        });
    }
    run_roles(root, &mut parent, &roles, "reviewers")?;
    if let Some(pool) = &allocation {
        pool.extend(root, &mut parent, &roles)?;
    }
    for role in &roles {
        let (mut report, file) = gather(root, &mut parent, role, "findings.json")?;
        let file = file.or_else(|| progress::partial(root, role));
        match file.map(|text| checked_findings(&text, &repo, &head, &mut lengths)) {
            Some(Ok(findings)) => {
                progress.record(role, report.completed(), &findings);
                if !report.completed() && !findings.is_empty() {
                    report.outcome.push_str(&format!(
                        "; recovered {} partial finding(s)",
                        findings.len()
                    ));
                }
                println!("  {}: {} finding(s)", role.role, findings.len());
                found.extend(findings.into_iter().map(|f| (role.reviewer.clone(), f)));
            }
            Some(Err(why)) => report.outcome = format!("invalid findings.json: {why}"),
            None => println!("  {}: {}", role.role, report.outcome),
        }
        agents.push(report);
    }

    let reviewers_complete = agents.iter().all(AgentReport::completed);
    let fixing = fixing && reviewers_complete;
    let generating = generating && reviewers_complete;
    let candidates = merge(found);
    std::fs::write(
        workspace.join("candidates.json"),
        serde_json::to_string_pretty(&json!({"findings": candidates}))?,
    )?;
    let mut verdicts = None;
    if verifier.enabled.unwrap_or(true) && !candidates.is_empty() {
        let records = parent.records()?;
        let left = parent.manifest()?.limits.budget_usd - history::set_aside_usd(&records);
        let mind = verifier.mind.clone().unwrap_or_else(|| mind.clone());
        let role = Role {
            role: "verifier".into(),
            reviewer: "verifier".into(),
            name: format!("{name}-verifier"),
            definition: change.definition(
                "verifier",
                &format!("Keep or drop each finding about {}", short(&head)),
                "verdicts.json has a verdict for every finding in candidates.json",
                &mind,
                verifier.max_steps,
                "verdicts.json",
                &verdicts_schema(),
                &change.fill(VERIFIER),
            ),
            mind,
            budget_usd: left / f64::from(1 + u32::from(fixing) + u32::from(generating)),
            files: vec![
                "diff.patch".into(),
                "candidates.json".into(),
                "rules".into(),
            ],
        };
        if left <= 0.0 && History::open(root, &role.name).is_err() {
            agents.push(role.unfunded());
            println!("  verifier: no budget left; the findings are not verified");
        } else {
            run_roles(root, &mut parent, std::slice::from_ref(&role), "verifier")?;
            let (mut report, file) = gather(root, &mut parent, &role, "verdicts.json")?;
            match file.map(|text| checked_verdicts(&text, &candidates)) {
                Some(Ok(list)) => verdicts = Some(list),
                Some(Err(why)) => report.outcome = format!("invalid verdicts.json: {why}"),
                None => println!("  verifier: {}", report.outcome),
            }
            agents.push(report);
        }
    }

    let mut summary = Summary {
        repo: repo.display().to_string(),
        base: request.base.clone(),
        base_sha: base.clone(),
        head: request.head.clone(),
        head_sha: head.clone(),
        candidates,
        verdicts,
        agents: Vec::new(),
        fixes: Vec::new(),
        unit: None,
        regressions: vec![],
    };
    let kept: Vec<Value> = summary
        .shown()
        .iter()
        .map(|j| {
            let mut value = serde_json::to_value(j.candidate).unwrap_or_default();
            value["severity"] = json!(j.severity);
            value
        })
        .collect();
    // Generate independently of the proposed fix and only for confirmed findings.
    let mut generation_report = None;
    if generating && summary.verdicts.is_some() && !kept.is_empty() {
        let targets = &kept[..kept.len().min(regression::LIMIT)];
        std::fs::write(
            workspace.join("targets.json"),
            serde_json::to_vec_pretty(&json!({"findings": targets}))?,
        )?;
        let left =
            parent.manifest()?.limits.budget_usd - history::set_aside_usd(&parent.records()?);
        let mind = regression.mind.unwrap_or_else(|| mind.clone());
        let role = Role {
            role: "regression".into(),
            reviewer: "regression".into(),
            name: format!("{name}-regression"),
            definition: change.definition(
                "regression",
                &format!("Design regression tests for {}", short(&head)),
                "regressions.json has a test or skip reason for every finding in targets.json",
                &mind,
                regression.max_steps,
                "regressions.json",
                &regression::schema(),
                &change.fill(include_str!("regression.md")),
            ),
            mind,
            budget_usd: if fixing { left / 2.0 } else { left },
            files: vec!["diff.patch".into(), "targets.json".into()],
        };
        generation_report = Some(if left <= 0.0 && History::open(root, &role.name).is_err() {
            role.unfunded()
        } else {
            run_roles(root, &mut parent, std::slice::from_ref(&role), "regression")?;
            let (mut report, file) = gather(root, &mut parent, &role, "regressions.json")?;
            if let Some(text) = file {
                match regression::parse(&text, targets.iter().filter_map(|t| t["id"].as_str())) {
                    Ok(cases) => summary.regressions = cases,
                    Err(why) => report.outcome = format!("invalid regressions.json: {why}"),
                }
            }
            report
        });
    }
    let mut combined = None;
    if fixing && !kept.is_empty() {
        std::fs::write(
            workspace.join("kept.json"),
            serde_json::to_string_pretty(&json!({"findings": kept}))?,
        )?;
        let records = parent.records()?;
        let left = parent.manifest()?.limits.budget_usd - history::set_aside_usd(&records);
        let mind = fixer.mind.clone().unwrap_or_else(|| mind.clone());
        let role = Role {
            role: "fixer".into(),
            reviewer: "fixer".into(),
            name: format!("{name}-fixer"),
            definition: change.definition(
                "fixer",
                &format!(
                    "Write the smallest fix for each finding kept about {}",
                    short(&head)
                ),
                "fixes.json has a fix or a reason to skip for every finding in kept.json",
                &mind,
                fixer.max_steps,
                "fixes.json",
                &fixes_schema(),
                &change.fill(FIXER),
            ),
            mind,
            budget_usd: left,
            files: vec!["diff.patch".into(), "kept.json".into()],
        };
        if left <= 0.0 && History::open(root, &role.name).is_err() {
            agents.push(role.unfunded());
            println!("  fixer: no budget left; no fixes are proposed");
        } else {
            run_roles(root, &mut parent, std::slice::from_ref(&role), "fixer")?;
            let (mut report, file) = gather(root, &mut parent, &role, "fixes.json")?;
            let ids: Vec<_> = summary
                .shown()
                .iter()
                .map(|j| j.candidate.id.as_str())
                .collect();
            match file.map(|text| {
                let (fixes, skipped) = read_fixes(&text)?;
                exact_ids(
                    ids.iter().copied(),
                    fixes
                        .iter()
                        .map(|f| f.id.as_str())
                        .chain(skipped.iter().map(|s| s.id.as_str())),
                )?;
                Ok::<_, String>((fixes, skipped))
            }) {
                Some(Ok((fixes, skipped))) => {
                    let (mut results, together) =
                        build_patches(&repo, &head, &fixes, &workspace.join(".fix"))?;
                    if results.iter().any(|r| r.patch.is_none()) {
                        report.outcome = "one or more fixes did not apply".into();
                    }
                    for skip in skipped {
                        results.push(FixResult {
                            id: skip.id,
                            note: skip.reason,
                            patch: None,
                            problem: Some("skipped".into()),
                        });
                    }
                    println!(
                        "  fixer: {} of {} fix(es) apply to the head",
                        results.iter().filter(|r| r.patch.is_some()).count(),
                        ids.len()
                    );
                    summary.fixes = results;
                    combined = together;
                }
                Some(Err(why)) => report.outcome = format!("invalid fixes.json: {why}"),
                None => println!("  fixer: {}", report.outcome),
            }
            agents.push(report);
        }
    }
    // A generation failure must not suppress the configured suite.
    let run_suite = agents.iter().all(|a| a.completed());
    agents.extend(generation_report);
    summary.agents = agents;
    if let Some(mut plan) = unit_plan
        && run_suite
    {
        plan.enable_resume(parent.dir().join("verification"));
        println!("Running unit checks in isolated VMs...");
        let evidence = plan.verify(
            &crate::images_dir(root),
            &workspace.join("unit"),
            &repo,
            &head,
            combined.as_deref(),
        );
        println!("Unit checks: {}", evidence.outcome);
        let can_run = evidence.outcome != "error";
        summary.unit = Some(evidence);
        for case in &mut summary.regressions {
            if can_run && !case.source.is_empty() {
                let patch = summary
                    .fixes
                    .iter()
                    .find(|f| f.id == case.id)
                    .and_then(|f| f.patch.as_deref());
                case.evidence = Some(plan.compare(
                    &crate::images_dir(root),
                    &workspace.join("regression").join(&case.id),
                    &repo,
                    &head,
                    patch,
                    Some(&case.source),
                ));
            }
            println!("Regression {}: {}", case.id, case.outcome());
        }
    }
    if let Some(store) = &mut store
        && store.remote.is_some()
    {
        store.state.incomplete_runs = if summary.status() == reliability::Status::Complete {
            0
        } else {
            store.state.incomplete_runs.saturating_add(1)
        };
    }
    if let (Some(store), Some(path)) = (&mut store, cache_path) {
        store.state.progress_digest = if summary.status() == reliability::Status::Complete {
            None
        } else {
            progress.save(&path)
        };
    }
    if let (Some(store), Some(ticket)) = (&mut store, reservation) {
        store.settle(
            ticket,
            &name,
            summary.spent_usd(),
            summary.status() == reliability::Status::Complete,
        )?;
    }
    let out = request.out.clone().unwrap_or_else(|| workspace.clone());
    std::fs::create_dir_all(&out)?;
    let patch_path = out.join("fixes.patch");
    match &combined {
        Some(patch) => std::fs::write(&patch_path, patch)?,
        None => {
            let _ = std::fs::remove_file(&patch_path);
        }
    }
    let mut markdown = summary.markdown();
    if let (Some(limit), Some(store)) = (pause_after, &store)
        && store.remote.is_some()
        && store.state.incomplete_runs >= limit
    {
        markdown.push_str("\n\n**Automatic reviews paused.** Re-run the latest workflow manually or apply the habitat-review label to retry within the remaining budget.\n");
    }
    let mut report = summary.json();
    report["diff_base_sha"] = json!(since);
    report["incremental"] = json!(delta);
    if delta {
        markdown.insert_str(0,&format!("**Incremental review** - only changes since {}. Earlier findings are outside this report.\n\n",short(&since)));
    }
    std::fs::write(out.join("REVIEW.md"), &markdown)?;
    std::fs::write(
        out.join("review.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    // Keep completed sides through interruptions, but never reuse evidence
    // from a finished verification on a subsequent manual run.
    let checks = summary.unit.iter().chain(
        summary
            .regressions
            .iter()
            .filter_map(|case| case.evidence.as_ref()),
    );
    if checks.clone().all(|e| e.outcome != "error") {
        for check in checks {
            check.clear_checkpoint();
        }
    }
    println!("Review status: {}", summary.status().label());
    println!("{}", summary.headline());
    for line in summary.kept_lines() {
        println!("  {line}");
    }
    println!("Report: {}", out.join("REVIEW.md").display());
    println!("        {}", out.join("review.json").display());
    if combined.is_some() {
        println!(
            "Fixes:  {}  (apply them with `git apply {}`)",
            patch_path.display(),
            patch_path.display()
        );
    }
    if let Some(pr) = pull {
        pr.report(&repo, &merge_base, &summary, &out, request.post)?;
        if let Some(store) = &mut store {
            if summary.status() == reliability::Status::Complete {
                store.state.advance(&pr, since, settings);
            }
            if let Some(remote) = &mut store.remote {
                remote.message = markdown;
            }
            store.save()?;
        }
    }
    Ok(summary.status().exit_code())
}

/// Makes the agents of `roles` that don't exist yet and runs, side by side,
/// those that have not ended.
fn run_roles(
    root: &Path,
    parent: &mut History,
    roles: &[Role],
    label: &str,
) -> Result<(), Box<dyn Error>> {
    for role in roles {
        let child = tree::make_child(
            root,
            parent,
            Some(role.name.clone()),
            NewAgent {
                text: Some(role.definition.clone()),
                budget: Some(role.budget_usd),
                ..NewAgent::default()
            },
            ChildReach {
                permissions: vec![Permission::folder(Path::new(&repo_of(parent)?), false)?],
                files: role.files.clone(),
                ..ChildReach::default()
            },
            None,
        )??;
        if let Some(record) = child.record {
            parent.append(record)?;
        }
    }
    let waiting: Vec<&Role> = roles
        .iter()
        .filter(|r| !tree::ended(root, &r.name))
        .collect();
    launch_roles(root, parent, waiting, label)
}

fn launch_roles(
    root: &Path,
    parent: &History,
    waiting: Vec<&Role>,
    label: &str,
) -> Result<(), Box<dyn Error>> {
    if waiting.is_empty() {
        return Ok(());
    }
    let logs = parent.dir().join("workspace").join("logs");
    std::fs::create_dir_all(&logs)?;
    println!(
        "Running the {label}: {} (logs in {})",
        waiting
            .iter()
            .map(|r| format!("{} ({})", r.role, r.mind))
            .collect::<Vec<_>>()
            .join(", "),
        logs.display()
    );
    let home = root.parent().unwrap_or(root).to_owned();
    std::thread::scope(|scope| {
        for role in waiting {
            let (root, home, logs) = (root, &home, &logs);
            scope.spawn(move || run_until_ended(root, home, &role.name, logs));
        }
    });
    Ok(())
}

/// The folder the review agent may read: the repository under review.
fn repo_of(parent: &History) -> Result<String, Box<dyn Error>> {
    let grants = Grants::open(&crate::grants_path(
        parent.dir().parent().unwrap_or(parent.dir()),
    ))?;
    let id = parent.manifest()?.agent_id.0;
    grants
        .of(&id)
        .iter()
        .find_map(|g| match &g.permission {
            Permission::Read { path } => Some(path.display().to_string()),
            _ => None,
        })
        .ok_or_else(|| "the review agent may not read the repository".into())
}

/// Runs `name` until it ends, once: if another process (the daemon) is
/// running it, waits for that run instead.
fn run_until_ended(root: &Path, home: &Path, name: &str, logs: &Path) {
    let dir = root.join(name);
    let mut tried = false;
    while !tree::ended(root, name) {
        if tree::running_now(&dir) {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if tried {
            return;
        }
        tried = true;
        let Ok(log) = std::fs::File::create(logs.join(format!("{name}.log"))) else {
            return;
        };
        let launch = daemon::this_program(service::load_env(home));
        match launch(root, name, log) {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(_) => return,
        }
    }
}

/// Gives the parent what `role`'s agent left, and reads its `output`.
fn gather(
    root: &Path,
    parent: &mut History,
    role: &Role,
    output: &str,
) -> Result<(AgentReport, Option<String>), Box<dyn Error>> {
    let result = tree::collect(root, parent, &role.name)?;
    budget::account(parent, &role.name, result.spent_usd)?;
    let file = result
        .folder
        .as_ref()
        .map(|_| {
            parent
                .dir()
                .join("workspace")
                .join("children")
                .join(&role.name)
                .join(output)
        })
        .and_then(|path| std::fs::read_to_string(path).ok());
    let mut summary = None;
    let outcome = match &result.outcome {
        Some(outcome) if outcome.starts_with("Goal met") => {
            let rest = outcome["Goal met".len()..].trim_start_matches('.').trim();
            summary = (!rest.is_empty()).then(|| rest.to_owned());
            if file.is_some() {
                "Goal met".to_owned()
            } else {
                format!("Goal met, but no {output}")
            }
        }
        Some(outcome) => outcome.clone(),
        None => {
            let manifest = History::open(root, &role.name)?.manifest()?;
            match manifest.halt {
                Some(halt) => format!("did not finish: {}", halt.reason),
                None => "did not finish".into(),
            }
        }
    };
    let file = file.filter(|_| outcome == "Goal met");
    Ok((
        AgentReport {
            name: role.name.clone(),
            role: role.role.clone(),
            mind: role.mind.clone(),
            outcome,
            summary,
            spent_usd: result.spent_usd,
            seconds: seconds(&History::open(root, &role.name)?.records()?),
        },
        file,
    ))
}

/// Seconds from an agent's first record to its last.
fn seconds(records: &[history::Record]) -> u64 {
    use time::format_description::well_known::Rfc3339;
    let at = |r: &history::Record| time::OffsetDateTime::parse(&r.at, &Rfc3339).ok();
    match (records.first().and_then(at), records.last().and_then(at)) {
        (Some(first), Some(last)) => (last - first).whole_seconds().max(0) as u64,
        _ => 0,
    }
}

/// A ref for a person: `main` (`4c48bdd2`), or the short sha alone when
/// the ref is the sha itself.
fn name_of(reference: &str, sha: &str) -> String {
    let short: String = sha.chars().take(8).collect();
    if sha.starts_with(reference) {
        format!("`{short}`")
    } else {
        format!("`{reference}` (`{short}`)")
    }
}

/// A severity a reader spots at a glance.
fn badge(severity: &str) -> &'static str {
    match severity {
        "high" => "🔴 High",
        "medium" => "🟠 Medium",
        "low" => "🟡 Low",
        _ => "⚪ Unknown",
    }
}

/// `file:line` or `file:start-end`.
fn place(f: &Finding) -> String {
    if f.line_end > f.line_start {
        format!("{}:{}-{}", f.file, f.line_start, f.line_end)
    } else {
        format!("{}:{}", f.file, f.line_start)
    }
}

/// Everything the report says.
pub struct Summary {
    pub repo: String,
    pub base: String,
    pub base_sha: String,
    pub head: String,
    pub head_sha: String,
    pub candidates: Vec<Candidate>,
    /// `None` when the verifier did not run or left nothing readable.
    pub verdicts: Option<Vec<Verdict>>,
    pub agents: Vec<AgentReport>,
    /// What the fixer proposed for the findings shown.
    pub fixes: Vec<FixResult>,
    unit: Option<unit::Evidence>,
    regressions: Vec<regression::Case>,
}

/// A candidate with what became of it.
struct Judged<'a> {
    candidate: &'a Candidate,
    severity: &'a str,
    verdict: Option<&'a Verdict>,
    /// Its reviewers, and those of the duplicates dropped in its favor.
    found_by: Vec<String>,
}

impl Summary {
    fn judged(&self) -> Vec<Judged<'_>> {
        self.candidates
            .iter()
            .map(|candidate| {
                let verdict = self
                    .verdicts
                    .as_ref()
                    .and_then(|list| list.iter().find(|v| v.id == candidate.id));
                let mut found_by = candidate.found_by.clone();
                for other in self.verdicts.iter().flatten() {
                    if other.duplicate_of.as_deref() == Some(candidate.id.as_str())
                        && let Some(duplicate) = self.candidates.iter().find(|c| c.id == other.id)
                    {
                        for reviewer in &duplicate.found_by {
                            if !found_by.contains(reviewer) {
                                found_by.push(reviewer.clone());
                            }
                        }
                    }
                }
                Judged {
                    candidate,
                    severity: verdict.map_or(&candidate.finding.severity, |v| &v.severity),
                    verdict,
                    found_by,
                }
            })
            .collect()
    }

    /// Kept by the verifier, or not checked: what a person should read,
    /// highest severity first.
    fn shown(&self) -> Vec<Judged<'_>> {
        let mut shown: Vec<Judged> = self
            .judged()
            .into_iter()
            .filter(|j| j.verdict.is_none_or(|v| v.keep))
            .collect();
        shown.sort_by_key(|j| std::cmp::Reverse(rank(j.severity)));
        shown
    }

    pub fn spent_usd(&self) -> f64 {
        self.agents.iter().map(|a| a.spent_usd).sum::<f64>() + 0.0
    }

    pub fn headline(&self) -> String {
        let shown = self.shown();
        let unchecked = shown.iter().filter(|j| j.verdict.is_none()).count();
        let dropped = self.candidates.len() - shown.len();
        let mut line = format!(
            "{} finding(s) to look at, of {} found",
            shown.len(),
            self.candidates.len()
        );
        if dropped > 0 {
            line.push_str(&format!("; {dropped} dropped by the verifier"));
        }
        if unchecked > 0 {
            line.push_str(&format!("; {unchecked} not verified"));
        }
        line.push_str(&format!(". Spent ${:.4}.", self.spent_usd()));
        line
    }

    pub fn kept_lines(&self) -> Vec<String> {
        self.shown()
            .iter()
            .map(|j| {
                let f = &j.candidate.finding;
                format!(
                    "{} {:<6} {}:{} {}",
                    j.candidate.id, j.severity, f.file, f.line_start, f.title
                )
            })
            .collect()
    }

    pub fn markdown(&self) -> String {
        let shown = self.shown();
        let dropped: Vec<Judged> = self
            .judged()
            .into_iter()
            .filter(|j| j.verdict.is_some_and(|v| !v.keep))
            .collect();
        let mut md = format!(
            "## Habitat review of {} against {}\n\n",
            name_of(&self.head, &self.head_sha),
            name_of(&self.base, &self.base_sha)
        );
        let (finished, total) = self.coverage();
        md.push_str(&format!(
            "**Status: {}** - Reviewers completed: {finished}/{total}\n\n",
            self.status().label()
        ));
        if let Some(unit) = &self.unit {
            md.push_str(&format!(
                "**Unit checks (isolated VM):** {}. {} See review.json for step outputs.\n\n",
                unit.outcome,
                unit.description()
            ));
        }
        for agent in self.agents.iter().filter(|a| !a.completed()) {
            md.push_str(&format!("- {}: {}\n", agent.role, agent.outcome));
        }
        md.push('\n');
        let mut counts = Vec::new();
        if self.candidates.len() > shown.len() || !shown.is_empty() {
            counts.push(format!("{} found", self.candidates.len()));
        }
        if !dropped.is_empty() {
            counts.push(format!("{} dropped by the verifier", dropped.len()));
        }
        let unchecked = shown.iter().filter(|j| j.verdict.is_none()).count();
        if unchecked > 0 {
            counts.push(format!("{unchecked} not verified"));
        }
        counts.push(format!("${:.4}", self.spent_usd()));
        let lead = match shown.len() {
            0 if self.status() != reliability::Status::Complete => {
                "**Review incomplete. No reliable all-clear.**".to_owned()
            }
            0 => "**No problems to look at.**".to_owned(),
            1 => "**1 problem to look at**".to_owned(),
            n => format!("**{n} problems to look at**"),
        };
        md.push_str(&format!("{lead} · {}\n", counts.join(" · ")));
        if !shown.is_empty() {
            md.push_str("\n| | Severity | Where | Finding |\n| --- | --- | --- | --- |\n");
            for j in &shown {
                md.push_str(&format!(
                    "| {} | {} | `{}` | {} |\n",
                    j.candidate.id,
                    badge(j.severity),
                    place(&j.candidate.finding),
                    j.candidate.finding.title.replace('|', "\\|")
                ));
            }
        }
        for j in &shown {
            let c = j.candidate;
            let f = &c.finding;
            md.push_str(&format!(
                "\n---\n\n### {} · {} · `{}`\n\n**{}**\n\n{}\n\n**Why it matters:** {}\n",
                c.id,
                badge(j.severity),
                place(f),
                f.title,
                f.what.trim(),
                f.why.trim()
            ));
            if let Some(suggestion) = &f.suggestion {
                md.push_str(&format!("\n**Suggestion:** {}\n", suggestion.trim()));
            }
            if let Some(case) = self.regressions.iter().find(|x| x.id == c.id) {
                md.push_str(&format!(
                    "\n**Regression test:** {} — {}\n",
                    case.outcome(),
                    case.description()
                ));
            }
            if let Some(fix) = self.fixes.iter().find(|x| x.id == c.id) {
                match (&fix.patch, &fix.problem) {
                    (Some(patch), _) => md.push_str(&format!(
                        "\n<details><summary>Fix, checked to apply</summary>\n\n{}\n\n```diff\n{}```\n</details>\n",
                        fix.note.trim(),
                        patch
                    )),
                    (None, Some(problem)) if problem == "skipped" => md.push_str(&format!(
                        "\n<details><summary>No fix: skipped</summary>\n\n{}\n</details>\n",
                        fix.note.trim()
                    )),
                    (None, problem) => md.push_str(&format!(
                        "\n<details><summary>No fix that applies</summary>\n\n{} The fixer proposed: {}\n</details>\n",
                        problem.as_deref().unwrap_or("It does not apply."),
                        fix.note.trim()
                    )),
                }
            }
            if let Some(v) = j.verdict {
                md.push_str(&format!(
                    "\n<details><summary>Why the verifier kept it</summary>\n\n{}\n</details>\n",
                    v.reason.trim()
                ));
            }
            md.push_str(&format!(
                "\n<sub>Rule {} · found by {}{}</sub>\n",
                f.rule,
                j.found_by.join(", "),
                if j.verdict.is_none() {
                    " · not verified"
                } else {
                    ""
                }
            ));
        }
        if !dropped.is_empty() {
            md.push_str(&format!(
                "\n---\n\n<details><summary>{} dropped by the verifier</summary>\n\n",
                dropped.len()
            ));
            for j in &dropped {
                let f = &j.candidate.finding;
                let reason = match j.verdict {
                    Some(Verdict {
                        duplicate_of: Some(kept),
                        ..
                    }) => format!("duplicate of {kept}"),
                    Some(v) => v.reason.trim().to_owned(),
                    None => String::new(),
                };
                md.push_str(&format!(
                    "- {} `{}` {}: {reason}\n",
                    j.candidate.id,
                    place(f),
                    f.title,
                ));
            }
            md.push_str("\n</details>\n");
        }
        if !self.agents.is_empty() {
            md.push_str(&format!(
                "\n<details><summary>Agents: {}, ${:.4}</summary>\n\n| Agent | Mind | Outcome | Spent | Time |\n| --- | --- | --- | --- | --- |\n",
                self.agents.len(),
                self.spent_usd()
            ));
            for a in &self.agents {
                md.push_str(&format!(
                    "| {} | {} | {} | ${:.4} | {} s |\n",
                    a.role,
                    a.mind,
                    a.outcome.replace('|', "/"),
                    a.spent_usd,
                    a.seconds
                ));
            }
            md.push_str("\n</details>\n");
        }
        md
    }

    pub fn json(&self) -> Value {
        let entry = |j: &Judged| {
            let mut value = serde_json::to_value(j.candidate).unwrap_or_default();
            value["severity"] = json!(j.severity);
            value["found_by"] = json!(j.found_by);
            value["fix"] = self
                .fixes
                .iter()
                .find(|x| x.id == j.candidate.id)
                .map_or(Value::Null, |x| serde_json::to_value(x).unwrap_or_default());
            if let Some(case) = self.regressions.iter().find(|x| x.id == j.candidate.id) {
                value["regression"] = json!(case);
                value["regression"]["outcome"] = json!(case.outcome());
            }
            value["verdict"] = match j.verdict {
                Some(v) => {
                    json!({"keep": v.keep, "reason": v.reason, "duplicate_of": v.duplicate_of})
                }
                None => Value::Null,
            };
            value
        };
        let (finished, total) = self.coverage();
        json!({
            "status": self.status().label(),
            "coverage": {"completed": finished, "total": total},
            "repo": self.repo,
            "base": {"ref": self.base, "sha": self.base_sha},
            "head": {"ref": self.head, "sha": self.head_sha},
            "findings": self.shown().iter().map(entry).collect::<Vec<_>>(),
            "dropped": self.judged().iter().filter(|j| j.verdict.is_some_and(|v| !v.keep)).map(entry).collect::<Vec<_>>(),
            "verified": self.verdicts.as_ref().is_some_and(|v| v.len() == self.candidates.len()),
            "agents": self.agents,
            "unit": self.unit,
            "spent_usd": self.spent_usd(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A diff of `n` files, each with `lines` added lines.
    fn diff_of(n: usize, lines: usize) -> String {
        (0..n)
            .map(|i| {
                let body: String = (0..lines).map(|l| format!("+line {l}\n")).collect();
                format!(
                    "diff --git a/src/f{i}.rs b/src/f{i}.rs\n--- a/src/f{i}.rs\n+++ b/src/f{i}.rs\n@@ -0,0 +1,{lines} @@\n{body}"
                )
            })
            .collect()
    }

    #[test]
    fn a_small_change_is_one_part_and_the_whole_diff() {
        let diff = diff_of(3, 10);
        let parts = split_diff(&diff, &SplitConfig::default());
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, diff);
        assert_eq!(parts[0].files, ["src/f0.rs", "src/f1.rs", "src/f2.rs"]);
        assert!(part_note("diff.patch", 0, &parts).contains("is the whole change"));
    }

    #[test]
    fn a_change_with_many_files_is_split_in_order_without_losing_a_line() {
        let diff = diff_of(45, 5);
        let parts = split_diff(&diff, &SplitConfig::default());
        assert_eq!(
            parts.iter().map(|p| p.files.len()).collect::<Vec<_>>(),
            [20, 20, 5]
        );
        assert_eq!(
            parts.iter().map(|p| p.text.as_str()).collect::<String>(),
            diff
        );
        assert_eq!(parts[1].files[0], "src/f20.rs");
        let note = part_note("diff-2.patch", 1, &parts);
        assert!(note.contains("part 2 of 3"), "{note}");
        assert!(
            note.contains("`src/f20.rs`") && note.contains("`src/f0.rs`"),
            "{note}"
        );
    }

    #[test]
    fn a_large_file_is_a_part_alone_and_parts_grow_past_the_most() {
        // 3 files of about 20 KiB and one of about 120 KiB.
        let mut diff = diff_of(3, 2000);
        diff.push_str(&diff_of(1, 12_000).replace("f0.rs", "big.rs"));
        let parts = split_diff(&diff, &SplitConfig::default());
        assert_eq!(
            parts.len(),
            3,
            "{:?}",
            parts.iter().map(|p| &p.files).collect::<Vec<_>>()
        );
        assert_eq!(parts[2].files, ["src/big.rs"]);

        let many = diff_of(400, 1);
        let capped = split_diff(
            &many,
            &SplitConfig {
                max_parts: Some(4),
                ..SplitConfig::default()
            },
        );
        assert!(capped.len() <= 4, "{}", capped.len());
        assert_eq!(capped.iter().map(|p| p.files.len()).sum::<usize>(), 400);
        let never = SplitConfig {
            max_parts: Some(1),
            ..SplitConfig::default()
        };
        assert_eq!(split_diff(&many, &never).len(), 1);
    }

    fn finding(file: &str, start: u64, end: u64, rule: &str, severity: &str) -> Finding {
        Finding {
            rule: rule.into(),
            title: format!("{rule} at {file}:{start}"),
            severity: severity.into(),
            file: file.into(),
            line_start: start,
            line_end: end,
            what: "w".into(),
            why: "y".into(),
            suggestion: None,
            confidence: None,
        }
    }

    #[test]
    fn findings_about_one_problem_become_one_candidate() {
        let merged = merge(vec![
            ("rules".into(), finding("b.py", 10, 12, "R3", "low")),
            ("correctness".into(), finding("a.py", 5, 5, "bug", "medium")),
            ("security".into(), finding("b.py", 12, 14, "r3", "high")),
            ("correctness".into(), finding("b.py", 11, 11, "bug", "low")),
            ("rules".into(), finding("b.py", 40, 40, "R3", "low")),
        ]);
        let ids: Vec<(&str, &str, u64, &str)> = merged
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.finding.file.as_str(),
                    c.finding.line_start,
                    c.finding.severity.as_str(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                ("F1", "a.py", 5, "medium"),
                ("F2", "b.py", 11, "low"),
                ("F3", "b.py", 12, "high"),
                ("F4", "b.py", 40, "low"),
            ]
        );
        assert_eq!(merged[2].found_by, vec!["rules", "security"]);
    }

    #[test]
    fn the_report_shows_what_the_verifier_kept_and_why_it_dropped_the_rest() {
        let candidates = merge(vec![
            ("correctness".into(), finding("a.py", 5, 5, "bug", "medium")),
            ("correctness".into(), finding("a.py", 30, 31, "bug", "low")),
            ("rules".into(), finding("c.py", 1, 1, "R1", "low")),
        ]);
        let verdict = |id: &str, keep, severity: &str, reason: &str| Verdict {
            id: id.into(),
            keep,
            severity: severity.into(),
            reason: reason.into(),
            duplicate_of: None,
        };
        let summary = Summary {
            repo: "/r".into(),
            base: "main".into(),
            base_sha: "aaaaaaaaaa".into(),
            head: "HEAD".into(),
            head_sha: "bbbbbbbbbb".into(),
            candidates,
            verdicts: Some(vec![
                verdict("F1", true, "high", "Reachable from the API."),
                verdict("F2", false, "low", "Guarded on line 28."),
            ]),
            agents: vec![AgentReport {
                name: "review-x-correctness".into(),
                role: "correctness".into(),
                mind: "openrouter/a/b".into(),
                outcome: "Goal met".into(),
                summary: Some("Read the diff.".into()),
                spent_usd: 0.0123,
                seconds: 42,
            }],
            fixes: Vec::new(),
            unit: None,
            regressions: vec![],
        };
        assert_eq!(
            summary.headline(),
            "2 finding(s) to look at, of 3 found; 1 dropped by the verifier; 1 not verified. Spent $0.0123."
        );
        assert_eq!(
            summary.kept_lines(),
            vec![
                "F1 high   a.py:5 bug at a.py:5",
                "F3 low    c.py:1 R1 at c.py:1"
            ]
        );
        let md = summary.markdown();
        assert!(
            md.starts_with("## Habitat review of `HEAD` (`bbbbbbbb`) against `main` (`aaaaaaaa`)"),
            "{md}"
        );
        assert!(
            md.contains("**2 problems to look at** · 3 found · 1 dropped by the verifier · 1 not verified · $0.0123"),
            "{md}"
        );
        assert!(
            md.contains("| F1 | 🔴 High | `a.py:5` | bug at a.py:5 |"),
            "{md}"
        );
        assert!(md.contains("### F1 · 🔴 High · `a.py:5`"), "{md}");
        assert!(
            md.contains("<summary>Why the verifier kept it</summary>\n\nReachable from the API."),
            "{md}"
        );
        assert!(
            md.contains("<sub>Rule R1 · found by rules · not verified</sub>"),
            "{md}"
        );
        assert!(
            md.contains("- F2 `a.py:30-31` bug at a.py:30: Guarded on line 28."),
            "{md}"
        );
        assert!(md.contains("| correctness | openrouter/a/b | Goal met | $0.0123 | 42 s |"));
        let json = summary.json();
        assert_eq!(json["findings"][0]["id"], "F1");
        assert_eq!(json["findings"][0]["severity"], "high");
        assert_eq!(json["findings"][1]["verdict"], Value::Null);
        assert_eq!(json["dropped"][0]["verdict"]["keep"], false);
    }

    #[test]
    fn a_dropped_duplicate_credits_its_reviewers_to_the_finding_kept() {
        let candidates = merge(vec![
            ("rules".into(), finding("a.rs", 4, 9, "H7", "high")),
            ("security".into(), finding("a.rs", 4, 9, "security", "high")),
        ]);
        let summary = Summary {
            repo: "/r".into(),
            base: "main".into(),
            base_sha: "a".into(),
            head: "HEAD".into(),
            head_sha: "b".into(),
            candidates,
            verdicts: Some(vec![
                Verdict {
                    id: "F1".into(),
                    keep: true,
                    severity: "high".into(),
                    reason: "Real.".into(),
                    duplicate_of: None,
                },
                Verdict {
                    id: "F2".into(),
                    keep: false,
                    severity: "high".into(),
                    reason: "Same as F1.".into(),
                    duplicate_of: Some("F1".into()),
                },
            ]),
            agents: Vec::new(),
            fixes: Vec::new(),
            unit: None,
            regressions: vec![],
        };
        let md = summary.markdown();
        assert!(md.contains("found by rules, security</sub>"), "{md}");
        assert!(
            md.contains("- F2 `a.rs:4-9` security at a.rs:4: duplicate of F1"),
            "{md}"
        );
        assert_eq!(
            summary.json()["findings"][0]["found_by"],
            json!(["rules", "security"])
        );
        let same = Summary {
            base: "aaaa".into(),
            base_sha: "aaaaaaaaaaaa".into(),
            ..summary
        };
        assert!(same.markdown().contains("against `aaaaaaaa`\n"));
    }

    #[test]
    fn fixes_become_patches_that_apply_to_the_head() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        std::fs::write(
            repo.join("src/price.py"),
            "def unit(total, n):\n    return total / n\n\n\ndef tax(x):\n    return x * 16\n",
        )
        .unwrap();
        std::fs::write(repo.join("win.txt"), "one\r\ntwo\r\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        let head = git(&["rev-parse", "HEAD"]);
        let edit = |file: &str, old: &str, new: &str| Edit {
            file: file.into(),
            old: old.into(),
            new: new.into(),
        };
        let fix = |id: &str, edits: Vec<Edit>| Fix {
            id: id.into(),
            edits,
            note: format!("fix {id}"),
        };
        let fixes = vec![
            fix(
                "F1",
                vec![edit(
                    "src/price.py",
                    "    return total / n\n",
                    "    if n == 0:\n        return 0\n    return total / n\n",
                )],
            ),
            fix("F2", vec![edit("src/price.py", "x * 16", "x * 0.16")]),
            fix("F3", vec![edit("src/price.py", "not there", "x")]),
            fix("F4", vec![edit("src/price.py", "return", "yield")]),
            fix("F5", vec![edit("src/price.py", "x * 16", "x * 0.15")]),
            fix("F6", vec![edit("win.txt", "two\n", "2\n")]),
            fix("F7", vec![edit("../outside", "a", "b")]),
        ];
        let scratch = dir.path().join("scratch");
        let (results, together) = build_patches(&repo, &head, &fixes, &scratch).unwrap();
        let by = |id: &str| results.iter().find(|r| r.id == id).unwrap();
        assert!(
            by("F1")
                .patch
                .as_deref()
                .unwrap()
                .contains("+    if n == 0:")
        );
        assert!(
            by("F1")
                .patch
                .as_deref()
                .unwrap()
                .starts_with("diff --git a/src/price.py b/src/price.py")
        );
        assert!(by("F2").patch.is_some());
        assert!(
            by("F3")
                .problem
                .as_deref()
                .unwrap()
                .contains("not in the file")
        );
        assert!(by("F4").problem.as_deref().unwrap().contains("2 times"));
        assert!(by("F5").patch.is_some(), "applies alone");
        assert!(
            by("F5")
                .problem
                .as_deref()
                .unwrap()
                .contains("overlaps an earlier fix")
        );
        assert!(by("F6").patch.as_deref().unwrap().contains("+2\r"));
        assert!(
            by("F7")
                .problem
                .as_deref()
                .unwrap()
                .contains("not a path inside")
        );
        let together = together.unwrap();
        assert!(together.contains("x * 0.16") && !together.contains("x * 0.15"));
        assert!(!scratch.exists(), "the scratch folder is cleaned up");
        assert_eq!(
            git(&["status", "--porcelain"]),
            "",
            "the working tree is untouched"
        );
    }

    #[test]
    fn the_schemas_are_valid_and_hold_the_files() {
        for schema in [findings_schema(), verdicts_schema(), fixes_schema()] {
            habitat_runtime::verify::check_schema(&schema).unwrap();
        }
        let good = r#"{"findings": [{"rule": "bug", "title": "t", "severity": "high", "file": "a.py",
            "line_start": 1, "line_end": 2, "what": "w", "why": "y"}]}"#;
        assert_eq!(read_findings(good).unwrap().len(), 1);
        assert!(read_findings(r#"{"findings": "none"}"#).is_err());
    }

    #[test]
    fn settings_are_read_strictly() {
        let config: Config = toml::from_str(
            "mind = \"openrouter/a/b\"\nlanguage = \"Spanish\"\n\n[[reviewers]]\nname = \"rules\"\ninstructions = \"rules.md\"\n\n[verifier]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(config.reviewers[0].instructions, "rules.md");
        assert_eq!(config.verifier.unwrap().enabled, Some(false));
        let err = toml::from_str::<Config>("reviewer = []\n").unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }
}
