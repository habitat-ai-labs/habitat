//! The daemon's supervisor: it wakes agents that are due and runs several at
//! once, each in its own `habitat run` process, as many as this machine's
//! memory allows. The rest wait in a queue, oldest wake time first.
//!
//! A run in its own process keeps agents apart: one that crashes or hangs
//! does not take the others with it, its output goes to its own `run.log`,
//! and the run lock still keeps it from running twice.

use crate::{daemon_log, end_if_expired};
use habitat_core::definition::AgentDefinition;
use habitat_core::history::{HaltKind, History};
use habitat_core::{LifecycleState, when};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// Memory a VM needs beyond what it is given: QEMU itself.
const VM_OVERHEAD_MIB: u64 = 64;
/// What an agent on the host is counted as.
const HOST_RESERVE_MIB: u64 = 64;

/// Starts `habitat run NAME`, writing its output to `log`.
pub type Launcher = Box<dyn Fn(&Path, &str, std::fs::File) -> std::io::Result<Child>>;

/// The launcher the daemon uses: this same program, with the same home.
/// `env` holds what the runs need beyond the daemon's own variables: the
/// model keys from `env` in Habitat's home.
#[cfg(not(test))]
pub fn this_program(env: Vec<(String, String)>) -> Launcher {
    Box::new(move |root, name, log| {
        let home = root.parent().unwrap_or(root);
        let mut command = Command::new(std::env::current_exe()?);
        command.envs(env.iter().map(|(k, v)| (k, v)));
        if name.starts_with("review-") {
            command.env_remove("GH_TOKEN").env_remove("GITHUB_TOKEN");
        }
        command
            .arg("--home")
            .arg(home)
            .args(["run", name])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
    })
}

struct Running {
    name: String,
    child: Child,
    reserve_mib: u64,
    started: SystemTime,
}

/// A run that writes nothing to its history or its output for this long is
/// stuck, by default. Longer than anything a step may take: a shell command
/// (10 minutes) or a model call tried four times (about 23 minutes).
pub const DEFAULT_STALL: Duration = Duration::from_secs(30 * 60);

/// Runs due agents, several at once.
pub struct Supervisor {
    root: PathBuf,
    launcher: Launcher,
    /// Memory the running agents may take together, in MiB.
    budget_mib: u64,
    /// At most this many at once, if set.
    max_parallel: Option<usize>,
    running: Vec<Running>,
    /// Due agents waiting for room, in order.
    queue: Vec<String>,
    /// The agents already told they wait, so it is said once.
    told_to_wait: Vec<String>,
    /// A run with no progress for this long is stopped and tried again.
    stall: Duration,
}

impl Supervisor {
    /// A supervisor for the agents under `root`.
    pub fn new(
        root: &Path,
        launcher: Launcher,
        budget_mib: u64,
        max_parallel: Option<usize>,
    ) -> Self {
        Self {
            root: root.to_owned(),
            launcher,
            budget_mib,
            max_parallel,
            running: Vec::new(),
            queue: Vec::new(),
            told_to_wait: Vec::new(),
            stall: DEFAULT_STALL,
        }
    }

    /// How long a run may go without progress before it is stopped.
    pub fn set_stall(&mut self, stall: Duration) {
        self.stall = stall;
    }

    /// Stops the runs that made no progress for too long: nothing new in the
    /// agent's history or its output. The agent tries again later, like
    /// after a provider failure; after too many in a row it is blocked.
    pub fn watch(&mut self) {
        let stall = self.stall;
        let root = self.root.clone();
        let mut stuck = Vec::new();
        self.running.retain_mut(|run| {
            let last = last_progress(&root.join(&run.name)).max(run.started);
            if SystemTime::now().duration_since(last).unwrap_or_default() < stall {
                return true;
            }
            habitat_bodies::kill_tree(&mut run.child);
            stuck.push(run.name.clone());
            false
        });
        for name in stuck {
            let minutes = stall.as_secs().div_ceil(60);
            let reason = format!(
                "its run made no progress for {minutes} minute{} and was stopped",
                if minutes == 1 { "" } else { "s" }
            );
            let Ok(mut history) = History::open(&root, &name) else {
                continue;
            };
            let failures = history.manifest().map(|m| m.failures).unwrap_or(1).max(1);
            let (event, text) = if failures < crate::MAX_RETRIES {
                let at = when::in_seconds(crate::retry_wait(failures));
                let _ = history.halt(HaltKind::Retrying, &reason, Some(&at));
                (
                    "retrying",
                    format!("`{name}` stopped: {reason}; it tries again at {at}"),
                )
            } else {
                let _ = history.halt(HaltKind::Blocked, &reason, None);
                (
                    "blocked",
                    format!(
                        "`{name}` is blocked: {reason}, {failures} runs in a row; see `habitat log {name}`, then `habitat wake {name}`"
                    ),
                )
            };
            daemon_log(&root, &text);
            crate::notify::tell(&root, event, &name, &text);
        }
    }

    /// True when nothing runs and nothing waits.
    pub fn idle(&self) -> bool {
        self.running.is_empty() && self.queue.is_empty()
    }

    /// Looks at every agent: ends those whose lifetime is over, queues those
    /// that are due, and starts what fits.
    pub fn scan(&mut self) {
        let names = match History::list(&self.root) {
            Ok(names) => names,
            Err(e) => {
                daemon_log(&self.root, &format!("cannot list agents: {e}"));
                return;
            }
        };
        let mut due = Vec::new();
        for name in names {
            if self.running.iter().any(|r| r.name == name) || self.queue.contains(&name) {
                continue;
            }
            match end_if_expired(&self.root, &name) {
                Ok(true) => {
                    daemon_log(&self.root, &format!("`{name}` retired: its lifetime ended"));
                    crate::notify::tell(
                        &self.root,
                        "stopped",
                        &name,
                        &format!("`{name}` retired: its lifetime ended before its goal was met."),
                    );
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    daemon_log(&self.root, &format!("`{name}`: {e}"));
                    continue;
                }
            }
            let manifest = History::open(&self.root, &name).and_then(|h| h.manifest());
            let Ok(m) = manifest else { continue };
            let children_done = m
                .waiting
                .as_ref()
                .is_some_and(|w| crate::tree::wait_over(&self.root, w));
            if m.state == LifecycleState::Sleeping
                && (children_done || m.wake_at.as_deref().is_none_or(when::has_passed))
            {
                due.push((m.wake_at.unwrap_or_default(), name));
            } else if m.state == LifecycleState::Working
                && let Some(halt) = &m.halt
                && halt.kind == HaltKind::Retrying
                && halt.retry_at.as_deref().is_none_or(when::has_passed)
                // Run elsewhere now (another terminal): its mark is not a halt.
                && !crate::tree::running_now(&self.root.join(&name))
            {
                // A run that failed for a reason that may pass: try again.
                due.push((halt.retry_at.clone().unwrap_or_default(), name));
            } else if m.state == LifecycleState::Born && m.parent.is_some() && m.mind.is_some() {
                // A spawned child starts as soon as there is room.
                due.push((m.created_at, name));
            }
        }
        due.sort();
        self.queue.extend(due.into_iter().map(|(_, name)| name));
        self.admit();
    }

    /// Starts queued agents while they fit. One always runs, whatever its
    /// size, so a large agent is never stuck.
    pub fn admit(&mut self) {
        while let Some(name) = self.queue.first().cloned() {
            let reserve = reserve_mib(&self.root, &name);
            let used: u64 = self.running.iter().map(|r| r.reserve_mib).sum();
            let full = self
                .max_parallel
                .is_some_and(|max| self.running.len() >= max.max(1))
                || used + reserve > self.budget_mib;
            if !self.running.is_empty() && full {
                if !self.told_to_wait.contains(&name) {
                    daemon_log(
                        &self.root,
                        &format!(
                            "`{name}` waits: {} running, {used} of {} MiB in use, it needs {reserve} MiB",
                            self.running.len(),
                            self.budget_mib
                        ),
                    );
                    self.told_to_wait.push(name);
                }
                return;
            }
            self.queue.remove(0);
            self.told_to_wait.retain(|n| *n != name);
            self.start(&name, reserve);
        }
    }

    fn start(&mut self, name: &str, reserve_mib: u64) {
        let Ok(mut history) = History::open(&self.root, name) else {
            daemon_log(&self.root, &format!("`{name}` is gone"));
            return;
        };
        let manifest = history.manifest();
        let started = match manifest.as_ref().map(|m| (m.state, m.parent.clone())) {
            Ok((LifecycleState::Sleeping, _)) => {
                let waited = manifest.as_ref().is_ok_and(|m| m.waiting.is_some());
                history.wake().map(|()| {
                    if waited {
                        "wakes up: the children it waited for ended".to_owned()
                    } else {
                        "wakes up".to_owned()
                    }
                })
            }
            // Marked as working now, so a run that fails early is not
            // started again at every check.
            Ok((LifecycleState::Born, Some(parent))) => history
                .set_state(LifecycleState::Working)
                .map(|()| format!("starts, spawned by `{parent}`")),
            Ok((LifecycleState::Working, _))
                if manifest.as_ref().is_ok_and(|m| m.halt.is_some()) =>
            {
                Ok(
                    match manifest.as_ref().map(|m| m.failures).unwrap_or_default() {
                        0 => "tries again".to_owned(),
                        n => format!(
                            "tries again after {n} failed run{}",
                            if n == 1 { "" } else { "s" }
                        ),
                    },
                )
            }
            _ => Ok("wakes up".to_owned()),
        };
        match started {
            Ok(what) => daemon_log(&self.root, &format!("`{name}` {what}")),
            Err(e) => {
                daemon_log(&self.root, &format!("`{name}` cannot start: {e}"));
                return;
            }
        }
        let log_path = self.root.join(name).join("run.log");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .and_then(|mut file| {
                std::io::Write::write_all(
                    &mut file,
                    format!(
                        "\n== run started by the daemon at {} ==\n",
                        when::format(when::now())
                    )
                    .as_bytes(),
                )?;
                Ok(file)
            });
        match log.and_then(|file| (self.launcher)(&self.root, name, file)) {
            Ok(child) => self.running.push(Running {
                name: name.to_owned(),
                child,
                reserve_mib,
                started: SystemTime::now(),
            }),
            Err(e) => daemon_log(&self.root, &format!("`{name}` cannot start: {e}")),
        }
    }

    /// Notes the runs that ended, making room for the queue.
    pub fn reap(&mut self) {
        let mut ended = Vec::new();
        self.running.retain_mut(|run| match run.child.try_wait() {
            Ok(Some(status)) => {
                ended.push((run.name.clone(), status.success(), status.code()));
                false
            }
            Ok(None) => true,
            Err(_) => {
                ended.push((run.name.clone(), false, None));
                false
            }
        });
        for (name, ok, code) in ended {
            let halt = History::open(&self.root, &name)
                .and_then(|h| h.manifest())
                .ok()
                .and_then(|m| m.halt);
            let message = if ok {
                format!("`{name}` finished its run")
            } else if let Some(halt) = halt {
                match (halt.kind, halt.retry_at) {
                    (HaltKind::Retrying, Some(at)) => {
                        format!("`{name}` stopped: {}; it tries again at {at}", halt.reason)
                    }
                    (HaltKind::Retrying, None) => {
                        format!("`{name}` stopped: {}; it tries again", halt.reason)
                    }
                    (HaltKind::Blocked, _) => format!(
                        "`{name}` is blocked: {}; it waits for `habitat wake {name}`",
                        halt.reason
                    ),
                }
            } else {
                let code = code.map(|c| format!(" (exit {c})")).unwrap_or_default();
                format!(
                    "`{name}` stopped early{code}; see `habitat log {name}` and {}",
                    self.root.join(&name).join("run.log").display()
                )
            };
            daemon_log(&self.root, &message);
        }
    }

    /// Runs until stopped: reaps and starts every second, looks at every
    /// agent every `interval`. With `once`, looks once and returns when every
    /// run it started, and every agent that waited, is done.
    pub fn serve(&mut self, interval: Duration, once: bool) {
        let mut last_scan: Option<Instant> = None;
        loop {
            self.watch();
            self.reap();
            if last_scan.is_none_or(|t| !once && t.elapsed() >= interval) {
                self.scan();
                last_scan = Some(Instant::now());
            } else {
                self.admit();
            }
            if once && self.idle() {
                return;
            }
            std::thread::sleep(Duration::from_millis(if once { 100 } else { 1000 }));
        }
    }
}

/// For tests: a quick program in place of `habitat run`, so the test binary
/// does not run itself. It lists the tests and exits.
#[cfg(test)]
pub fn this_program(_env: Vec<(String, String)>) -> Launcher {
    Box::new(|_, _, log| {
        Command::new(std::env::current_exe()?)
            .arg("--list")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
    })
}

/// Memory to set aside for `name`'s run: its VM's memory and QEMU, or a
/// little for an agent on the host.
fn reserve_mib(root: &Path, name: &str) -> u64 {
    let definition = History::open(root, name)
        .and_then(|h| h.instructions())
        .ok()
        .flatten()
        .and_then(|text| AgentDefinition::parse(&text).ok())
        .unwrap_or_default();
    if definition.runs_in.as_deref() == Some("host") {
        return HOST_RESERVE_MIB;
    }
    let memory =
        definition
            .memory_mib
            .unwrap_or(if definition.browser.as_deref() == Some("lightpanda") {
                habitat_bodies::vm::BROWSER_MEMORY_MIB
            } else {
                habitat_bodies::vm::DEFAULT_MEMORY_MIB
            });
    u64::from(memory) + VM_OVERHEAD_MIB
}

/// Memory the daemon lets its agents take: half of this machine's, so the
/// owner keeps the other half; 2 GiB when it cannot be read.
pub fn default_budget_mib() -> (u64, Option<u64>) {
    let total = habitat_bodies::total_memory_mib();
    (total.map_or(2048, |t| (t / 2).max(512)), total)
}

/// The last time anything was written to an agent's history or its output.
fn last_progress(dir: &Path) -> SystemTime {
    let mtime = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    };
    let mut last = mtime(&dir.join("run.log")).max(mtime(&dir.join("agent.json")));
    if let Ok(entries) = std::fs::read_dir(dir.join("log")) {
        for entry in entries.flatten() {
            last = last.max(mtime(&entry.path()));
        }
    }
    last
}
