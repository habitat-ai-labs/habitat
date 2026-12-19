//! Agents that spawn agents: a parent and its children on one machine.
//!
//! A child is an agent like any other, with its own history, workspace and
//! body, that works for its parent. The runtime keeps three promises about
//! a tree, whoever drives it (the owner, the developer's code, later the
//! model itself):
//!
//! - a child never holds more than its parent: the same permissions or
//!   narrower ones, and domains the parent reaches;
//! - a child's budget is set aside from its parent's, so a tree never
//!   spends more than its owner gave the first agent;
//! - when a parent stops (retired, finished, out of time), its children stop
//!   too, so no orphan is left working.
//!
//! See `docs/guides/orchestration.md`.

use crate::{
    Defaults, NewAgent, Prepared, grants_path, host_label, lock_run, make_agent, prepare_agent,
    reach, refuse_if,
};
use habitat_core::definition::{self, AgentDefinition};
use habitat_core::grants::{Grants, Permission};
use habitat_core::history::{self, HaltKind, History, Manifest, Waiting};
use habitat_core::{LifecycleState, LogEntry, when};
use habitat_runtime::lifecycle::{self, Ending};
use serde::Serialize;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Children an agent may spawn when `habitat grant --spawn` does not say.
pub const DEFAULT_CHILDREN: u32 = 10;
/// Levels below an agent when `habitat grant --spawn` does not say: its
/// children, and theirs.
pub const DEFAULT_DEPTH: u32 = 2;
/// A child's budget when neither its flags nor its definition say, at most
/// what its parent has left.
pub const DEFAULT_CHILD_BUDGET_USD: f64 = 1.0;
/// The most a child may be given from its parent's workspace, in bytes.
pub const MAX_CHILD_FILES_BYTES: u64 = 64 * 1024 * 1024;

/// What the child may do beyond its workspace: each must be covered by
/// what its parent holds.
#[derive(Debug, Default)]
pub struct ChildReach {
    pub permissions: Vec<Permission>,
    /// Let it spawn its own children: how many and how many levels, by
    /// default as many as its parent and one level less.
    pub spawn: Option<(Option<u32>, Option<u32>)>,
    /// Files or folders of the parent's workspace, copied to the same
    /// place in the child's before it starts.
    pub files: Vec<String>,
}

/// A child made by [`make_child`].
#[derive(Debug)]
pub struct Child {
    pub name: String,
    pub child_id: String,
    pub budget_usd: f64,
    /// What its parent has left to give after it, when known.
    pub parent_left_usd: Option<f64>,
    pub granted: Vec<Permission>,
    pub notes: Vec<String>,
    pub has_mind: bool,
    /// The files copied from its parent's workspace, relative to its own.
    pub files: Vec<String>,
    /// What the parent's log must record, unless it is there already (the
    /// child was spawned before): one `spawned` entry.
    pub record: Option<LogEntry>,
}

/// `habitat spawn`: makes a child for `parent`, which must not be running.
pub fn spawn(
    root: &Path,
    parent: &str,
    name: Option<String>,
    spec: NewAgent,
    reach_wanted: ChildReach,
) -> Result<ExitCode, Box<dyn Error>> {
    let mut parent_history = History::open(root, parent)?;
    let _lock = lock_run(&parent_history).map_err(|_| {
        format!("`{parent}` is running right now; spawn its children while it is not running")
    })?;
    let child = match make_child(root, &parent_history, name, spec, reach_wanted, None)? {
        Ok(child) => child,
        Err(usage) => {
            eprintln!("habitat spawn: {usage}");
            return Ok(ExitCode::from(2));
        }
    };
    let Some(record) = child.record else {
        println!(
            "`{}` is already a child of `{parent}`; nothing to do.",
            child.name
        );
        return Ok(ExitCode::SUCCESS);
    };
    parent_history.append(record)?;
    let name = &child.name;
    let left = child
        .parent_left_usd
        .map(|left| format!("; `{parent}` has ${left:.2} left"))
        .unwrap_or_default();
    println!(
        "Spawned `{name}` ({}) for `{parent}`, with ${:.2} of its budget{left}.",
        child.child_id, child.budget_usd
    );
    for permission in &child.granted {
        println!("granted  {permission}");
    }
    for file in &child.files {
        println!("gave     {file}");
    }
    for note in &child.notes {
        println!("note: {note}");
    }
    if child.has_mind {
        println!(
            "The daemon starts it when there is room (`habitat daemon`), or run it now: habitat run {name}"
        );
    } else {
        println!(
            "Next: give it a mind with `habitat set {name} --mind <provider>/<model>`, then the daemon starts it."
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Makes a child for `parent` under the tree's rules, without writing to the
/// parent's log: the caller records [`Child::record`] (the CLI appends it;
/// `agent.spawn` puts it in its result). A child with that name already
/// spawned by `parent` is not made again. `number` names an unnamed child
/// (`PARENT-<definition>-N`); by default, how many it spawned plus one. The
/// inner error is a usage message.
pub fn make_child(
    root: &Path,
    parent_history: &History,
    name: Option<String>,
    spec: NewAgent,
    reach_wanted: ChildReach,
    number: Option<u64>,
) -> Result<Result<Child, String>, Box<dyn Error>> {
    let parent_manifest = parent_history.manifest()?;
    let parent = parent_manifest.name.as_str();
    refuse_if(
        &parent_manifest,
        &[LifecycleState::Retired, LifecycleState::Moving],
        "spawn a child for",
    )?;
    let parent_id = parent_manifest.agent_id.0.clone();
    let mut grants = Grants::open(&grants_path(root))?;
    let Some((most, levels)) = grants.spawn_of(&parent_id) else {
        return Err(format!(
            "`{parent}` may not spawn agents. Let it with `habitat grant {parent} --spawn`."
        )
        .into());
    };
    let records = parent_history.records()?;
    if let Some(name) = &name
        && let Some(existing) = existing_child(root, parent, &records, name)?
    {
        return Ok(Ok(existing));
    }

    let spawned = history::effects(&records)
        .iter()
        .filter(|e| matches!(e, LogEntry::Spawned { .. }))
        .count() as u32;
    if spawned >= most {
        return Err(format!(
            "`{parent}` has spawned the {most} children it may. Let it spawn more with \
             `habitat grant {parent} --spawn --max-children N`."
        )
        .into());
    }
    let spent: f64 = records
        .iter()
        .filter_map(|r| match &r.entry {
            LogEntry::ModelCall { response, .. } => response["cost_usd"].as_f64(),
            _ => None,
        })
        .fold(0.0, |total, cost| total + cost);
    let left = parent_manifest.limits.budget_usd - spent - history::set_aside_usd(&records);
    if left <= 0.0 {
        return Err(format!(
            "`{parent}` has no budget left for a child (${:.2} of ${:.2} spent or given to children). \
             Add to it with `habitat mutate {parent} --add-budget USD`.",
            parent_manifest.limits.budget_usd - left.max(0.0),
            parent_manifest.limits.budget_usd
        )
        .into());
    }
    let days_left = days_left(parent_history, &parent_manifest)?;
    let defaults = Defaults {
        budget_usd: DEFAULT_CHILD_BUDGET_USD.min(left),
        ttl_days: days_left,
        mind: parent_manifest.mind.clone(),
    };
    let mut made = match prepare_agent(spec, &defaults)? {
        Ok(made) => made,
        Err(usage) => return Ok(Err(usage)),
    };
    let name = match name {
        Some(name) => name,
        None => {
            let base = made.def.name.as_deref().unwrap_or("child");
            let name = format!(
                "{parent}-{base}-{}",
                number.unwrap_or(u64::from(spawned) + 1)
            );
            if let Some(existing) = existing_child(root, parent, &records, &name)? {
                return Ok(Ok(existing));
            }
            name
        }
    };
    if made.limits.budget_usd > left + 1e-9 {
        return Err(format!(
            "`{name}` would get ${:.2}, but `{parent}` has ${left:.2} left to give. \
             Ask for a smaller budget.",
            made.limits.budget_usd
        )
        .into());
    }
    let mut notes = Vec::new();
    if made.limits.ttl_days > days_left {
        notes.push(format!(
            "its lifetime is {days_left} day(s), what `{parent}` has left, not {}",
            made.limits.ttl_days
        ));
        made.limits.ttl_days = days_left;
    }
    limit_domains(parent_history, &mut made, &name, parent)?;

    let given = files_to_give(parent_history, &reach_wanted.files)?;
    let mut wanted = reach_wanted.permissions;
    if let Some((children, depth)) = reach_wanted.spawn {
        wanted.push(Permission::Spawn {
            children: children.unwrap_or(most),
            depth: depth.unwrap_or(levels.saturating_sub(1)),
        });
    }
    if let Some(over) = wanted.iter().find(|p| !grants.covers(&parent_id, p)) {
        let why = match over {
            Permission::Spawn { .. } if levels <= 1 => format!(
                "`{parent}` may spawn only one level below it, so its children may not spawn"
            ),
            _ => format!("`{parent}` does not hold it"),
        };
        return Err(format!(
            "`{name}` cannot get {over}: a child never holds more than its parent, and {why}."
        )
        .into());
    }

    let mut child = make_agent(root, &name, &made)?;
    let child_id = child.manifest()?.agent_id.0;
    // Before it is its parent's child: a child that exists has its files.
    let files = give_files(&given, &child.dir().join("workspace"))?;
    child.set_parent(parent, &parent_id)?;
    let granted = grants.grant(&mut child, &wanted, &host_label())?;
    Ok(Ok(Child {
        record: Some(LogEntry::Spawned {
            child: name.clone(),
            child_id: child_id.clone(),
            budget_usd: made.limits.budget_usd,
        }),
        name,
        child_id,
        budget_usd: made.limits.budget_usd,
        parent_left_usd: Some(left - made.limits.budget_usd),
        granted,
        notes,
        has_mind: made.mind.is_some(),
        files,
    }))
}

/// The files of `parent`'s workspace named in `wanted`, checked before
/// anything is made: inside the workspace, there, not a link, and within
/// [`MAX_CHILD_FILES_BYTES`] in all. Each comes with its path relative to
/// the workspace.
fn files_to_give(
    parent: &History,
    wanted: &[String],
) -> Result<Vec<(PathBuf, String)>, Box<dyn Error>> {
    let workspace = parent.dir().join("workspace");
    let mut given = Vec::new();
    let mut bytes = 0;
    for path in wanted {
        let relative = path.trim().trim_end_matches(['/', '\\']);
        if !definition::valid_export(relative) || relative == "." {
            return Err(format!(
                "`{path}`: give a file or folder inside your workspace, such as diff.patch"
            )
            .into());
        }
        let from = workspace.join(relative);
        match std::fs::symlink_metadata(&from) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("`{path}` is a link; give the file itself").into());
            }
            Ok(meta) if meta.is_dir() => bytes += dir_bytes(&from)?,
            Ok(meta) => bytes += meta.len(),
            Err(_) => return Err(format!("`{path}` is not in your workspace").into()),
        }
        if bytes > MAX_CHILD_FILES_BYTES {
            return Err(format!(
                "the files come to more than {} MiB; give a child less",
                MAX_CHILD_FILES_BYTES / (1024 * 1024)
            )
            .into());
        }
        given.push((from, relative.replace('\\', "/")));
    }
    Ok(given)
}

/// Copies what [`files_to_give`] checked into `workspace`. Returns the
/// files copied, relative to it.
fn give_files(given: &[(PathBuf, String)], workspace: &Path) -> std::io::Result<Vec<String>> {
    if given.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(workspace)?;
    for (from, relative) in given {
        let to = workspace.join(relative);
        if from.is_dir() {
            copy_dir(from, &to)?;
        } else {
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::copy(from, &to)?;
        }
    }
    list_files(workspace, workspace)
}

/// The bytes of the files under `dir`, links not followed.
fn dir_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut bytes = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            bytes += dir_bytes(&entry.path())?;
        } else if kind.is_file() {
            bytes += entry.metadata()?.len();
        }
    }
    Ok(bytes)
}

/// A child of `parent` named `name` that already exists. If the parent's
/// log does not record it yet (it was made, then the parent stopped before
/// recording it), it comes with its record.
fn existing_child(
    root: &Path,
    parent: &str,
    records: &[history::Record],
    name: &str,
) -> Result<Option<Child>, Box<dyn Error>> {
    let Ok(existing) = History::open(root, name) else {
        return Ok(None);
    };
    let manifest = existing.manifest()?;
    if manifest.parent.as_deref() != Some(parent) {
        return Err(format!("agent `{name}` already exists").into());
    }
    let record = (!history::spawned(records, name)).then(|| LogEntry::Spawned {
        child: name.to_owned(),
        child_id: manifest.agent_id.0.clone(),
        budget_usd: manifest.limits.budget_usd,
    });
    Ok(Some(Child {
        name: name.to_owned(),
        child_id: manifest.agent_id.0,
        budget_usd: manifest.limits.budget_usd,
        parent_left_usd: None,
        granted: Vec::new(),
        notes: Vec::new(),
        has_mind: manifest.mind.is_some(),
        files: Vec::new(),
        record,
    }))
}

/// Whole days left in the agent's lifetime, at least one.
fn days_left(history: &History, manifest: &Manifest) -> Result<u32, Box<dyn Error>> {
    let start = history.lifetime_start()?;
    let Some(end) = when::lifetime_end(&start, manifest.limits.ttl_days) else {
        return Ok(manifest.limits.ttl_days.max(1));
    };
    let seconds = (end - when::now()).whole_seconds().max(0) as u64;
    Ok(seconds.div_ceil(86_400).max(1) as u32)
}

/// Keeps the child's domains within its parent's: with none of its own, it
/// gets its parent's; with its own, each must be one its parent reaches.
fn limit_domains(
    parent: &History,
    made: &mut Prepared,
    name: &str,
    parent_name: &str,
) -> Result<(), Box<dyn Error>> {
    let Some(theirs) = parent
        .instructions()?
        .and_then(|text| AgentDefinition::parse(&text).ok())
        .and_then(|def| def.allow_domains)
    else {
        return Ok(());
    };
    if theirs.iter().any(|d| d == "*") {
        return Ok(());
    }
    let own = made
        .text
        .as_deref()
        .and_then(|text| AgentDefinition::parse(text).ok())
        .and_then(|def| def.allow_domains);
    match own {
        None => {
            made.text = Some(definition::with_list(
                made.text.as_deref().unwrap_or(""),
                "allow_domains",
                &theirs,
            ));
        }
        Some(own) => {
            if let Some(outside) = own.iter().find(|d| !within(d, &theirs)) {
                return Err(format!(
                    "`{name}` may reach only what `{parent_name}` reaches ({}); `{outside}` is not among them",
                    reach(&theirs)
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Whether `domain` is one of `allowed`, or under one of them.
fn within(domain: &str, allowed: &[String]) -> bool {
    let domain = domain.trim_start_matches("*.").to_ascii_lowercase();
    allowed.iter().any(|a| {
        let a = a.trim_start_matches("*.").to_ascii_lowercase();
        a == "*" || domain == a || domain.ends_with(&format!(".{a}"))
    })
}

/// Stops every agent below `name`, deepest first. An agent that is not
/// running is retired now; a running one is asked to stop and retires
/// before its next step. Returns one line per agent.
pub fn stop_children(root: &Path, name: &str, reason: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut lines = Vec::new();
    for child in History::children(root, name)? {
        let mut history = History::open(root, &child)?;
        if matches!(
            history.manifest()?.state,
            LifecycleState::Retired | LifecycleState::Moving
        ) {
            continue;
        }
        lines.extend(stop_children(
            root,
            &child,
            &format!("its parent `{child}` was stopped"),
        )?);
        match lock_run(&history) {
            Ok(_lock) => {
                retire(root, &mut history, Ending::Stopped(reason))?;
                lines.push(format!("`{child}` stopped: {reason}"));
            }
            Err(_) => {
                lifecycle::request_stop(history.dir(), reason)?;
                lines.push(format!(
                    "`{child}` is running; it stops before its next step ({reason})"
                ));
            }
        }
    }
    Ok(lines)
}

/// Retires an agent now with its legacy, and drops its permissions.
pub fn retire(
    root: &Path,
    history: &mut History,
    ending: Ending<'_>,
) -> Result<PathBuf, Box<dyn Error>> {
    let manifest = history.manifest()?;
    let legacy = lifecycle::compose_legacy(
        &manifest,
        &history.records()?,
        ending,
        &history.dir().join("workspace"),
        &when::format(when::now()),
    );
    let path = history.retire(&legacy)?;
    Grants::open(&grants_path(root))?.revoke(history, None, "retired")?;
    let _ = std::fs::remove_file(history.dir().join(lifecycle::STOP_FILE));
    Ok(path)
}

/// The agent's parent and its id, if it has one on this machine.
pub fn parent_of(root: &Path, manifest: &Manifest) -> Option<(String, String)> {
    let parent = manifest.parent.as_ref()?;
    let id = History::open(root, parent)
        .ok()?
        .manifest()
        .ok()?
        .agent_id
        .0;
    Some((parent.clone(), id))
}

/// After permissions were taken from `name`, takes from its children (and
/// theirs) what it no longer covers. Returns one line per permission.
pub fn prune(root: &Path, grants: &mut Grants, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let parent_id = History::open(root, name)?.manifest()?.agent_id.0;
    let mut lines = Vec::new();
    for child in History::children(root, name)? {
        let mut history = History::open(root, &child)?;
        let child_id = history.manifest()?.agent_id.0;
        let uncovered: Vec<Permission> = grants
            .of(&child_id)
            .iter()
            .map(|g| g.permission.clone())
            .filter(|p| !grants.covers(&parent_id, p))
            .collect();
        if !uncovered.is_empty() {
            for permission in grants.revoke(
                &mut history,
                Some(&uncovered),
                &format!("its parent `{name}` no longer holds it"),
            )? {
                lines.push(format!("revoked  {permission} from `{child}` too"));
            }
        }
        lines.extend(prune(root, grants, &child)?);
    }
    Ok(lines)
}

/// Why the agent cannot move now, if it cannot: a tree moves as a whole
/// or not at all, for now.
pub fn holds_move(root: &Path, manifest: &Manifest) -> Result<Option<String>, Box<dyn Error>> {
    let live = |name: &str| {
        History::open(root, name)
            .and_then(|h| h.manifest())
            .is_ok_and(|m| !matches!(m.state, LifecycleState::Retired | LifecycleState::Moving))
    };
    let working: Vec<String> = History::children(root, &manifest.name)?
        .into_iter()
        .filter(|c| live(c))
        .collect();
    if !working.is_empty() {
        return Ok(Some(format!(
            "`{}` has children that have not ended here ({}); wait for them to end or retire them before it moves",
            manifest.name,
            working.join(", ")
        )));
    }
    if let Some(parent) = &manifest.parent
        && live(parent)
    {
        return Ok(Some(format!(
            "`{}` works for `{parent}`, which lives on this machine; a child moves only after its parent is done",
            manifest.name
        )));
    }
    Ok(None)
}

/// Prints every agent, children under their parent.
pub fn print_tree(root: &Path) -> Result<(), Box<dyn Error>> {
    let names = History::list(root)?;
    if names.is_empty() {
        println!("No agents yet. Create one with `habitat create`.");
        return Ok(());
    }
    let mut manifests = Vec::new();
    for name in &names {
        manifests.push(History::open(root, name)?.manifest()?);
    }
    let here = |name: &str| names.iter().any(|n| n == name);
    for manifest in manifests
        .iter()
        .filter(|m| m.parent.as_deref().is_none_or(|p| !here(p)))
    {
        print_branch(root, &manifests, manifest, "", "");
    }
    Ok(())
}

/// Whether a run of the agent in `dir` holds its run lock now, in any
/// process. Its halt, if any, is then the mark of a run in progress.
pub fn running_now(dir: &Path) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join("run.lock"))
        .is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// A reason cut to fit one line.
fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 90 {
        format!("{}...", line.chars().take(87).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn print_branch(root: &Path, all: &[Manifest], manifest: &Manifest, lead: &str, indent: &str) {
    let wake = match (&manifest.waiting, &manifest.wake_at) {
        (Some(w), Some(at)) => format!(
            " waiting for {} child{} until {at}",
            w.children.len(),
            if w.children.len() == 1 { "" } else { "ren" }
        ),
        (None, Some(at)) => format!(" until {at}"),
        _ => String::new(),
    };
    let running = manifest.state == LifecycleState::Working
        && History::open(root, &manifest.name).is_ok_and(|h| running_now(h.dir()));
    let wake = match &manifest.halt {
        _ if running => format!("{wake}, running"),
        Some(halt) if halt.kind == HaltKind::Blocked => {
            format!("{wake}, blocked: {}", short(&halt.reason))
        }
        Some(halt) => format!(
            "{wake}, retrying at {}: {}",
            halt.retry_at.as_deref().unwrap_or("next check"),
            short(&halt.reason)
        ),
        None => wake,
    };
    let label = format!("{lead}{}", manifest.name);
    println!("{label:<32} {:?}{wake}", manifest.state);
    let children: Vec<&Manifest> = all
        .iter()
        .filter(|m| m.parent.as_deref() == Some(manifest.name.as_str()))
        .collect();
    for (i, child) in children.iter().enumerate() {
        let last = i + 1 == children.len();
        let (branch, more) = if last {
            ("└─ ", "   ")
        } else {
            ("├─ ", "│  ")
        };
        print_branch(
            root,
            all,
            child,
            &format!("{indent}{branch}"),
            &format!("{indent}{more}"),
        );
    }
}

/// Whether an agent has ended: retired, moved away or gone.
pub fn ended(root: &Path, name: &str) -> bool {
    History::open(root, name)
        .and_then(|h| h.manifest())
        .ok()
        .is_none_or(|m| matches!(m.state, LifecycleState::Retired | LifecycleState::Moving))
}

/// Whether a wait is over: all its children ended, or one with `any`.
pub fn wait_over(root: &Path, waiting: &Waiting) -> bool {
    let mut ends = waiting.children.iter().map(|c| ended(root, c));
    if waiting.any {
        ends.any(|e| e)
    } else {
        ends.all(|e| e)
    }
}

/// The children of `parent` to wait for or read: the ones named (each must
/// be its child), or else all whose results it has not received yet.
pub fn pick_children(
    root: &Path,
    parent: &History,
    named: &[String],
) -> Result<Vec<String>, Box<dyn Error>> {
    let name = parent.manifest()?.name;
    let children = History::children(root, &name)?;
    if let Some(stranger) = named.iter().find(|n| !children.contains(n)) {
        return Err(format!("`{stranger}` is not a child of `{name}`").into());
    }
    if !named.is_empty() {
        return Ok(named.to_vec());
    }
    let records = parent.records()?;
    Ok(children
        .into_iter()
        .filter(|c| !history::collected(&records, c))
        .collect())
}

/// What a child left its parent.
#[derive(Debug, Serialize)]
pub struct ChildResult {
    pub child: String,
    /// `born`, `working`, `sleeping`, `moving` or `retired`.
    pub state: String,
    /// Whether it ended (retired or moved away).
    pub ended: bool,
    /// How it ended, from its legacy: "Goal met. ...", "Stopped ...".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub spent_usd: f64,
    pub budget_usd: f64,
    /// What came back to the parent's budget, once it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned_usd: Option<f64>,
    /// Where its files are, in the parent's workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Files copied there, relative to it.
    pub files: Vec<String>,
    /// Exports it declared that did not exist.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

impl ChildResult {
    /// One line for a person, and one for the files.
    pub fn describe(&self, parent: &str) -> String {
        let mut text = format!("`{}`  ", self.child);
        match &self.outcome {
            Some(outcome) => text.push_str(outcome),
            None => text.push_str(&format!("still {} (not ended)", self.state)),
        }
        text.push_str(&format!(
            "\n  spent ${:.4} of ${:.2}",
            self.spent_usd, self.budget_usd
        ));
        if let Some(back) = self.returned_usd {
            text.push_str(&format!("; ${back:.2} back to `{parent}`"));
        }
        if let Some(folder) = &self.folder {
            text.push_str(&format!("\n  files in {folder}: {}", self.files.join(", ")));
        }
        if !self.missing.is_empty() {
            text.push_str(&format!(
                "\n  exports not found: {}",
                self.missing.join(", ")
            ));
        }
        text
    }
}

/// Reads what `child` left and, the first time after it ended, gives it to
/// its parent: the budget it did not spend, and its legacy and exported
/// files under `children/<child>/` in the parent's workspace. The parent
/// must not be running: this writes to its log.
pub fn collect(
    root: &Path,
    parent: &mut History,
    child: &str,
) -> Result<ChildResult, Box<dyn Error>> {
    let (result, record) = gather(root, parent, child)?;
    if let Some(record) = record {
        parent.append(record)?;
    }
    Ok(result)
}

/// Like [`collect`], without writing to the parent's log: the caller
/// records the `collected` entry it returns, the first time.
pub fn gather(
    root: &Path,
    parent: &History,
    child: &str,
) -> Result<(ChildResult, Option<LogEntry>), Box<dyn Error>> {
    let history = History::open(root, child)?;
    let manifest = history.manifest()?;
    let records = history.records()?;
    let spent_usd: f64 = records
        .iter()
        .filter_map(|r| match &r.entry {
            LogEntry::ModelCall { response, .. } => response["cost_usd"].as_f64(),
            _ => None,
        })
        .fold(0.0, |total, cost| total + cost);
    let budget_usd = manifest.limits.budget_usd;
    let ended = matches!(
        manifest.state,
        LifecycleState::Retired | LifecycleState::Moving
    );
    let state = serde_json::to_value(manifest.state)?
        .as_str()
        .unwrap_or("?")
        .to_owned();
    let mut result = ChildResult {
        child: child.to_owned(),
        state,
        ended,
        outcome: None,
        spent_usd,
        budget_usd,
        returned_usd: None,
        folder: None,
        files: Vec::new(),
        missing: Vec::new(),
    };
    if !ended {
        return Ok((result, None));
    }
    let legacy = records.iter().rev().find_map(|r| match &r.entry {
        LogEntry::Legacy { text } => Some(text.clone()),
        _ => None,
    });
    result.outcome = Some(
        legacy
            .as_deref()
            .and_then(outcome_of)
            .unwrap_or_else(|| "moved away from this machine".to_owned()),
    );
    let folder = format!("children/{child}");
    result.folder = Some(format!("{folder}/"));
    let dest = parent.dir().join("workspace").join(&folder);
    let parent_records = parent.records()?;
    if history::collected(&parent_records, child) {
        // Already given: list what is there.
        if dest.is_dir() {
            result.files = list_files(&dest, &dest)?;
        }
        result.returned_usd = history::effects(&parent_records)
            .iter()
            .find_map(|e| match e {
                LogEntry::Collected {
                    child: c,
                    returned_usd,
                    ..
                } if c == child => Some(*returned_usd),
                _ => None,
            });
        return Ok((result, None));
    }

    std::fs::create_dir_all(&dest)?;
    if let Some(text) = &legacy {
        std::fs::write(dest.join("legacy.md"), text)?;
        result.files.push("legacy.md".to_owned());
    }
    let exports = history
        .instructions()?
        .and_then(|text| AgentDefinition::parse(&text).ok())
        .and_then(|def| def.exports)
        .unwrap_or_default();
    let workspace = history.dir().join("workspace");
    for export in &exports {
        let relative = export.trim().trim_end_matches(['/', '\\']);
        if !definition::valid_export(relative) {
            continue;
        }
        let from = workspace.join(relative);
        let to = dest.join(relative);
        let meta = match std::fs::symlink_metadata(&from) {
            Ok(meta) if !meta.file_type().is_symlink() => meta,
            _ => {
                result.missing.push(export.clone());
                continue;
            }
        };
        if meta.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::copy(&from, &to)?;
        }
    }
    result.files = list_files(&dest, &dest)?;
    let returned = (budget_usd - spent_usd).max(0.0);
    result.returned_usd = Some(returned);
    let record = LogEntry::Collected {
        child: child.to_owned(),
        returned_usd: returned,
        files: result.files.clone(),
    };
    Ok((result, Some(record)))
}

/// The outcome line of a legacy, without its Markdown bold.
fn outcome_of(legacy: &str) -> Option<String> {
    let rest = legacy.split("## Outcome\n").nth(1)?;
    let line = rest.lines().find(|l| !l.trim().is_empty())?;
    Some(line.replace("**", "").trim().to_owned())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Files under `dir`, relative to `base`, with `/`, sorted.
fn list_files(dir: &Path, base: &Path) -> std::io::Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            files.extend(list_files(&path, base)?);
        } else if let Ok(relative) = path.strip_prefix(base) {
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            files.push(parts.join("/"));
        }
    }
    files.sort();
    Ok(files)
}

/// Gives `parent` what its children that ended left it, if it has not
/// received it yet. Returns what to tell the agent, if anything came.
pub fn collect_ended(root: &Path, parent: &mut History) -> Result<Option<String>, Box<dyn Error>> {
    let name = parent.manifest()?.name;
    let records = parent.records()?;
    let mut lines = Vec::new();
    let mut back = 0.0;
    for child in History::children(root, &name)? {
        if history::collected(&records, &child) || !ended(root, &child) {
            continue;
        }
        let result = collect(root, parent, &child)?;
        back += result.returned_usd.unwrap_or(0.0);
        let files = if result.files.is_empty() {
            String::new()
        } else {
            format!(
                " Its files are in {}: {}.",
                result.folder.as_deref().unwrap_or(""),
                result.files.join(", ")
            )
        };
        lines.push(format!(
            "- `{child}`: {}.{files}",
            result
                .outcome
                .as_deref()
                .unwrap_or("ended")
                .trim_end_matches('.')
        ));
    }
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "Agents you spawned have ended since your last step:\n{}\n${back:.2} of the budget you set aside for them came back to you.",
        lines.join("\n")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_domain_is_within_the_same_one_or_a_parent_domain() {
        let allowed = vec!["example.com".to_owned(), "api.other.org".to_owned()];
        assert!(within("example.com", &allowed));
        assert!(within("docs.example.com", &allowed));
        assert!(within("*.example.com", &allowed));
        assert!(!within("other.org", &allowed));
        assert!(!within("badexample.com", &allowed));
        assert!(!within("*", &allowed));
        assert!(within("anything.net", &["*".to_owned()]));
    }
}
