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
                let _ = child.kill();
                let _ = child.wait();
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
