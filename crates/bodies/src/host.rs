//! The host body: the agent runs directly on the owner's computer.
//!
//! Programs run as the owner, with the workspace as their working directory.
//! There is no isolation: what the owner can do, the agent can do. Which
//! tools it gets, and with what limits, is decided by the owner's grants
//! (see `docs/architecture/bodies.md`).

use crate::{Body, BodyError, BodyKind, Capabilities, Exec, ExecOutput, Isolation, OUTPUT_LIMIT};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// This computer's name: `COMPUTERNAME` on Windows, else what `hostname`
/// says (without a domain such as `.local`), else `this-machine`.
pub fn machine_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .or_else(|| {
                let out = std::process::Command::new("hostname").output().ok()?;
                out.status
                    .success()
                    .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
            });
        short_name(name.as_deref().unwrap_or(""))
    })
    .clone()
}

/// `MacBook-Air.local` as `MacBook-Air`; empty as `this-machine`.
fn short_name(name: &str) -> String {
    let name = name.trim().split('.').next().unwrap_or("").trim();
    if name.is_empty() {
        "this-machine".into()
    } else {
        name.to_owned()
    }
}

/// This computer's memory in MiB, or `None` if it cannot be read: from
/// `/proc/meminfo` on Linux, `sysctl` on macOS and PowerShell on Windows.
pub fn total_memory_mib() -> Option<u64> {
    if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
        let kib: u64 = info
            .lines()
            .find(|l| l.starts_with("MemTotal:"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        return Some(kib / 1024);
    }
    let output = if cfg!(target_os = "macos") {
        Command::new("sysctl").args(["-n", "hw.memsize"]).output()
    } else if cfg!(windows) {
        Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory",
            ])
            .output()
    } else {
        return None;
    };
    let bytes: u64 = String::from_utf8_lossy(&output.ok()?.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(bytes / 1024 / 1024)
}

/// Runs the agent on this computer.
#[derive(Debug, Clone)]
pub struct HostBody {
    workspace: PathBuf,
    machine: String,
}

impl HostBody {
    /// A host body working in `workspace`.
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        let machine = machine_name();
        Self {
            workspace: workspace.into(),
            machine,
        }
    }

    fn dir(&self, dir: Option<&Path>) -> Result<PathBuf, BodyError> {
        let Some(dir) = dir else {
            return Ok(self.workspace.clone());
        };
        let inside = dir
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !inside {
            return Err(BodyError::OutsideWorkspace(dir.display().to_string()));
        }
        Ok(self.workspace.join(dir))
    }
}

impl Body for HostBody {
    fn kind(&self) -> BodyKind {
        BodyKind::Host
    }

    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    fn label(&self) -> String {
        format!("host:{}", self.machine)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            shell: true,
            browser: true,
            gpu: false,
            cpus: thread::available_parallelism().map_or(1, |n| n.get() as u32),
            memory_mib: 0,
        }
    }

    fn workspace(&self) -> &Path {
        &self.workspace
    }

    fn start(&mut self) -> Result<(), BodyError> {
        std::fs::create_dir_all(&self.workspace)?;
        Ok(())
    }

    fn exec(&self, exec: &Exec) -> Result<ExecOutput, BodyError> {
        let dir = self.dir(exec.dir.as_deref())?;
        if !dir.is_dir() {
            return Err(BodyError::NotRunning);
        }
        let mut command = Command::new(&exec.program);
        command
            .args(&exec.args)
            .current_dir(&dir)
            .envs(exec.env.iter().map(|(k, v)| (k, v)))
            .stdin(if exec.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| BodyError::Spawn {
            program: exec.program.clone(),
            reason: e.to_string(),
        })?;

        if let (Some(bytes), Some(mut stdin)) = (exec.stdin.clone(), child.stdin.take()) {
            thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        let stdout = child.stdout.take().map(collect);
        let stderr = child.stderr.take().map(collect);

        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if started.elapsed() >= exec.timeout {
                kill_tree(&mut child);
                timed_out = true;
                break None;
            }
            thread::sleep(Duration::from_millis(10));
        };

        // Children of the program can keep its pipes open after it ends;
        // give the readers a moment, then take what they have.
        let grace = Instant::now() + Duration::from_millis(500);
        for reader in [&stdout, &stderr].into_iter().flatten() {
            while !reader.1.is_finished() && Instant::now() < grace {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let take = |reader: Option<Reader>| {
            reader.map_or((Vec::new(), false), |(buf, _)| {
                let mut buf = buf.lock().unwrap_or_else(|e| e.into_inner());
                (std::mem::take(&mut buf.0), buf.1)
            })
        };
        let (stdout, cut_out) = take(stdout);
        let (stderr, cut_err) = take(stderr);
        Ok(ExecOutput {
            code: status.and_then(|s| s.code()),
            stdout,
            stderr,
            timed_out,
            truncated: cut_out || cut_err,
        })
    }

    fn stop(&mut self) -> Result<(), BodyError> {
        Ok(())
    }
}

/// Ends `child` and every program it started, so nothing it launched keeps
/// running (or keeps its output open) after the command's time is up.
pub fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id();
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // Every descendant, found before any is killed: once a parent dies,
        // its children move to another parent and can no longer be traced.
        let tree = descendants(pid);
        if !tree.is_empty() {
            let list: Vec<String> = tree.iter().map(u32::to_string).collect();
            let _ = Command::new("sh")
                .args(["-c", &format!("kill -9 {} 2>/dev/null", list.join(" "))])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The processes started by `pid`, and by those, and so on.
#[cfg(unix)]
fn descendants(pid: u32) -> Vec<u32> {
    let pairs = process_parents();
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        for &(child, of) in &pairs {
            if of == parent && !found.contains(&child) && child != pid {
                found.push(child);
                frontier.push(child);
            }
        }
    }
    found
}

/// (process, its parent) for every process: from `/proc` on Linux (the VM
/// has no `ps` to spare), from `ps` elsewhere.
#[cfg(unix)]
fn process_parents() -> Vec<(u32, u32)> {
    let mut pairs = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // `pid (name) state ppid ...`; the name may hold spaces or `)`.
            let ppid = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1))
                .and_then(|p| p.parse().ok());
            if let Some(ppid) = ppid {
                pairs.push((pid, ppid));
            }
        }
    }
    if pairs.is_empty()
        && let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace().filter_map(|p| p.parse().ok());
            if let (Some(pid), Some(ppid)) = (parts.next(), parts.next()) {
                pairs.push((pid, ppid));
            }
        }
    }
    pairs
}

type Reader = (Arc<Mutex<(Vec<u8>, bool)>>, thread::JoinHandle<()>);

/// Reads a stream on its own thread, keeping at most [`OUTPUT_LIMIT`] bytes
/// so a chatty program cannot fill memory or block.
fn collect(mut stream: impl Read + Send + 'static) -> Reader {
    let buf = Arc::new(Mutex::new((Vec::new(), false)));
    let shared = Arc::clone(&buf);
    let handle = thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut kept = shared.lock().unwrap_or_else(|e| e.into_inner());
            let room = OUTPUT_LIMIT.saturating_sub(kept.0.len());
            kept.0.extend_from_slice(&chunk[..n.min(room)]);
            kept.1 |= n > room;
        }
    });
    (buf, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body() -> (tempfile::TempDir, HostBody) {
        let dir = tempfile::tempdir().unwrap();
        let mut body = HostBody::new(dir.path().join("workspace"));
        body.start().unwrap();
        (dir, body)
    }

    #[test]
    fn runs_programs_in_the_workspace() {
        let (_dir, body) = body();
        std::fs::write(body.workspace().join("note.txt"), "hi").unwrap();
        let line = if cfg!(windows) {
            "type note.txt"
        } else {
            "cat note.txt"
        };
        let out = body.exec(&Exec::shell(line)).unwrap();
        assert!(out.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");
        assert!(body.label().starts_with("host:"));
        assert_eq!(body.isolation(), Isolation::None);
    }

    #[test]
    fn reports_exit_codes_and_errors() {
        let (_dir, body) = body();
        let out = body.exec(&Exec::shell("exit 3")).unwrap();
        assert_eq!(out.code, Some(3));
        assert!(matches!(
            body.exec(&Exec::new("habitat-no-such-program", &[])),
            Err(BodyError::Spawn { .. })
        ));
        let mut outside = Exec::shell("echo x");
        outside.dir = Some("../..".into());
        assert!(matches!(
            body.exec(&outside),
            Err(BodyError::OutsideWorkspace(_))
        ));
    }

    #[test]
    fn passes_stdin_and_env() {
        let (_dir, body) = body();
        let mut exec = if cfg!(windows) {
            Exec::shell("echo %GREETING%& more")
        } else {
            Exec::shell("echo $GREETING; cat")
        };
        exec.env.push(("GREETING".into(), "hola".into()));
        exec.stdin = Some(b"from stdin\n".to_vec());
        let out = body.exec(&exec).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("hola") && text.contains("from stdin"),
            "{text}"
        );
    }

    #[test]
    fn kills_programs_that_run_too_long() {
        let (_dir, body) = body();
        let line = if cfg!(windows) {
            "ping -n 30 127.0.0.1 >NUL"
        } else {
            "sleep 30"
        };
        let started = Instant::now();
        let out = body
            .exec(&Exec::shell(line).timeout(Duration::from_millis(300)))
            .unwrap();
        assert!(out.timed_out);
        assert!(!out.success());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn programs_it_started_are_ended_too() {
        let (dir, body) = body();
        // A shell that starts a long program in the background and waits.
        let out = body
            .exec(
                &Exec::shell("sleep 30 & echo $! > child.pid; wait")
                    .timeout(Duration::from_millis(500)),
            )
            .unwrap();
        assert!(out.timed_out);
        let pid: u32 = std::fs::read_to_string(dir.path().join("workspace/child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Ended: gone, or a zombie waiting for a parent that never reaps.
        let alive = || {
            Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .map(|o| {
                    let stat = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                    !stat.is_empty() && !stat.starts_with('Z')
                })
                .unwrap_or(false)
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "the background `sleep` was left running");
    }

    #[test]
    fn keeps_only_the_first_part_of_huge_output() {
        let (_dir, body) = body();
        let line = if cfg!(windows) {
            "for /L %i in (1,1,40000) do @echo 0123456789"
        } else {
            "yes 0123456789 | head -n 40000"
        };
        let out = body
            .exec(&Exec::shell(line).timeout(Duration::from_secs(60)))
            .unwrap();
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), OUTPUT_LIMIT);
    }

    #[test]
    fn this_machine_has_memory() {
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(total_memory_mib().is_some_and(|m| m > 256));
        }
    }

    #[test]
    fn machine_names_are_short() {
        assert_eq!(
            short_name("MacBook-Air-de-Yamilet.local\n"),
            "MacBook-Air-de-Yamilet"
        );
        assert_eq!(short_name("DESKTOP-3RPIH61"), "DESKTOP-3RPIH61");
        assert_eq!(short_name("  "), "this-machine");
        assert_ne!(machine_name(), "");
    }
}
