//! Bodies: the disposable places where an agent executes.
//!
//! An agent runs in one of two kinds of body:
//!
//! - [`BodyKind::Host`]: directly on the owner's computer, with their files,
//!   shell and browser sessions. Powerful and risky; needs the owner's grant.
//! - [`BodyKind::Vm`]: in its own microVM with its own kernel. Only its
//!   workspace is shared, the network goes through the broker, and the VM is
//!   thrown away after use.
//!
//! Every body implements [`Body`], so tools work the same in both. A body
//! declares what it can do in a [`Capabilities`] manifest.
//!
//! VMs are started by a [`Backend`] (a VMM) behind the same interface, so the
//! engine can change without touching the rest: libkrun on Linux and macOS,
//! QEMU with WHPX on Windows, later OpenVMM and Firecracker. [`detect`] tells
//! which ones this machine can use.
//!
//! See `docs/architecture/bodies.md`.

#[cfg(feature = "net")]
pub mod cdp;
mod detect;
mod host;
#[cfg(feature = "net")]
pub mod image;
pub mod netmux;
pub mod protocol;
pub mod vm;

pub use detect::{Backend, BackendStatus, Facts, detect, facts};
pub use host::{HostBody, kill_tree, machine_name, total_memory_mib};
pub use vm::{Accel, VmBody, VmConfig};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// What a body offers to the agent living in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// A shell.
    pub shell: bool,
    /// A browser the agent can drive.
    pub browser: bool,
    /// A GPU available for local models.
    pub gpu: bool,
    /// CPU cores the agent can use.
    pub cpus: u32,
    /// Memory the agent can use, in MiB. 0 when not limited.
    pub memory_mib: u32,
}

/// Where an agent runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyKind {
    /// Directly on the owner's computer.
    Host,
    /// In its own microVM.
    Vm,
}

/// How strongly a body separates the agent from the machine it runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// None: the agent acts as the owner.
    None,
    /// A VM shared with other agents (WSL2): separate from the host, not from
    /// each other.
    SharedVm,
    /// A microVM with its own kernel, one per agent.
    MicroVm,
}

/// A program to run in a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    /// Program name or path.
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Working directory, relative to the workspace. `None` is the workspace.
    pub dir: Option<PathBuf>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Bytes written to standard input.
    pub stdin: Option<Vec<u8>>,
    /// Killed after this long.
    pub timeout: Duration,
}

impl Exec {
    /// Runs `program` with `args`, 60 seconds at most.
    pub fn new(program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            dir: None,
            env: Vec::new(),
            stdin: None,
            timeout: Duration::from_secs(60),
        }
    }

    /// Runs a command line in this computer's shell: `sh -c` on Linux and
    /// macOS, `cmd /C` on Windows. For a body, use [`Body::shell`], which
    /// knows the shell inside it.
    pub fn shell(line: &str) -> Self {
        if cfg!(windows) {
            Self::new("cmd", &["/C", line])
        } else {
            Self::sh(line)
        }
    }

    /// Runs a command line with `sh -c`, as inside a Linux VM.
    pub fn sh(line: &str) -> Self {
        Self::new("sh", &["-c", line])
    }

    /// Sets the time limit.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// What a program left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// Exit code. `None` when it was killed.
    pub code: Option<i32>,
    /// Standard output, cut at [`OUTPUT_LIMIT`] bytes.
    pub stdout: Vec<u8>,
    /// Standard error, cut at [`OUTPUT_LIMIT`] bytes.
    pub stderr: Vec<u8>,
    /// Whether it was killed for running past its time limit.
    pub timed_out: bool,
    /// Whether some output was cut.
    pub truncated: bool,
}

impl ExecOutput {
    /// Whether it exited with code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Output kept per stream; the rest is dropped and `truncated` is set.
pub const OUTPUT_LIMIT: usize = 256 * 1024;

/// Errors from bodies.
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    /// The program could not be started.
    #[error("cannot start `{program}`: {reason}")]
    Spawn {
        /// The program.
        program: String,
        /// Why.
        reason: String,
    },
    /// A path left the workspace.
    #[error("path outside the workspace: {0}")]
    OutsideWorkspace(String),
    /// The body is not running.
    #[error("the body is not running")]
    NotRunning,
    /// No VMM can run here.
    #[error("no VM backend available: {0}")]
    Unavailable(String),
    /// The program inside the VM could not be run.
    #[error("inside the VM: {0}")]
    Guest(String),
    /// A filesystem operation failed.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// A place where an agent executes.
pub trait Body {
    /// Host or VM.
    fn kind(&self) -> BodyKind;
    /// How separated it is from the machine.
    fn isolation(&self) -> Isolation;
    /// How it is named in the agent's log, for example `host:LAPTOP`.
    fn label(&self) -> String;
    /// What it offers.
    fn capabilities(&self) -> Capabilities;
    /// The agent's folder, as seen from this machine.
    fn workspace(&self) -> &std::path::Path;
    /// Prepares the body. Starting a running body does nothing.
    fn start(&mut self) -> Result<(), BodyError>;
    /// Runs a program inside the body, in the workspace.
    fn exec(&self, exec: &Exec) -> Result<ExecOutput, BodyError>;
    /// A command line in the shell inside this body.
    fn shell(&self, line: &str) -> Exec {
        Exec::shell(line)
    }
    /// The shell's name, for tool descriptions.
    fn shell_name(&self) -> &'static str {
        if cfg!(windows) { "cmd /C" } else { "sh -c" }
    }
    /// Releases the body. The workspace stays; a VM is thrown away.
    fn stop(&mut self) -> Result<(), BodyError>;
}
