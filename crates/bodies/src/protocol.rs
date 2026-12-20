//! The protocol between Habitat and the guest agent inside a VM.
//!
//! One JSON object per line, in both directions, over a serial port. The host
//! sends a [`Request`]; the guest answers with exactly one [`Response`] with
//! the same `id`. Bytes travel as base64. The workspace is mirrored as a tar
//! archive: `put` replaces the guest's `/workspace`, `get` returns it.
//!
//! The guest prints [`READY`] on its own line when it can take requests.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};

/// Printed by the guest when it is ready.
pub const READY: &str = "habitat-guest ready";

/// The protocol's version. The guest reports it in its answer to
/// [`Op::Ping`]; the host refuses a guest that speaks another one. A guest
/// that reports none speaks version 1. Raise it when a change breaks either
/// side.
///
/// - 1: serial ports.
/// - 2: virtio-serial ports; `network` takes a port that is not a terminal.
/// - 3: `set_clock`; commands run with `HOME` set to the workspace.
pub const PROTOCOL: u32 = 3;

/// A request from the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Echoed in the response.
    pub id: u64,
    /// What to do.
    #[serde(flatten)]
    pub op: Op,
}

/// Operations the guest understands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Answers with `ok`.
    Ping,
    /// Runs a program in the workspace.
    Exec {
        /// Program.
        program: String,
        /// Arguments.
        args: Vec<String>,
        /// Folder inside the workspace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dir: Option<String>,
        /// Extra environment.
        #[serde(default)]
        env: Vec<(String, String)>,
        /// Standard input, base64.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdin: Option<String>,
        /// Time limit in milliseconds.
        timeout_ms: u64,
    },
    /// Replaces the workspace with this tar archive, base64.
    Put {
        /// The archive.
        tar: String,
    },
    /// Returns the workspace as a tar archive.
    Get,
    /// Starts the network tunnel: a proxy at `listen` inside the VM, carried
    /// over the serial port at `port` to the host's broker.
    Network {
        /// Serial device, such as `/dev/ttyS2`.
        port: String,
        /// Address to listen on, such as `127.0.0.1:3128`.
        listen: String,
    },
    /// Starts the browser inside the VM as a CDP server on
    /// `127.0.0.1:port`, using the network proxy when there is one.
    Browser {
        /// Port for the CDP server.
        port: u16,
        /// Proxy for its requests, such as `http://127.0.0.1:3128`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy: Option<String>,
    },
    /// Sets the VM's clock to the host's. A VM may boot without a working
    /// clock (ARM64's starts in 1970), and HTTPS fails with a wrong date.
    SetClock {
        /// Seconds since 1970-01-01 UTC.
        unix_seconds: u64,
    },
    /// Powers the VM off.
    Shutdown,
}

/// The guest's answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Response {
    /// The request's id.
    pub id: u64,
    /// Whether it worked.
    pub ok: bool,
    /// Why not, when `ok` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `exec`: exit code; absent when killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// `exec`: standard output, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// `exec`: standard error, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// `exec`: killed for running too long.
    #[serde(default)]
    pub timed_out: bool,
    /// `exec`: output was cut.
    #[serde(default)]
    pub truncated: bool,
    /// `get`: the workspace as tar, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tar: Option<String>,
    /// `ping`: the guest's [`PROTOCOL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
}

/// Encodes bytes for the wire.
pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decodes bytes from the wire.
pub fn decode(text: &str) -> Result<Vec<u8>, String> {
    STANDARD.decode(text).map_err(|e| e.to_string())
}

/// Writes one message as a line.
pub fn send<T: Serialize>(out: &mut impl Write, message: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// Reads the next message, skipping lines that are not one (a serial port
/// can carry stray bytes). `None` at the end of the stream.
pub fn receive<T: for<'de> Deserialize<'de>>(
    input: &mut impl BufRead,
) -> std::io::Result<Option<T>> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let text = line.trim();
        if text.starts_with('{')
            && let Ok(message) = serde_json::from_str(text)
        {
            return Ok(Some(message));
        }
    }
}

/// Packs a folder as a tar archive (files and folders only).
pub fn pack(dir: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    tar.follow_symlinks(false);
    if dir.exists() {
        tar.append_dir_all(".", dir)?;
    }
    tar.into_inner()
}

/// Makes `dir` hold exactly what the archive holds: changed and new files
/// are written with their time (and, on Unix, whether they can be run), files
/// that did not change are left alone, and files and folders missing from it
/// are removed. Entries that are not plain files or folders, or that leave
/// `dir`, are refused.
pub fn mirror(archive: &[u8], dir: &std::path::Path) -> std::io::Result<()> {
    use std::collections::HashSet;
    use std::path::{Component, PathBuf};
    std::fs::create_dir_all(dir)?;
    let mut kept: HashSet<PathBuf> = HashSet::new();
    let mut tar = tar::Archive::new(archive);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path: PathBuf = entry
            .path()?
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        if path.as_os_str().is_empty() {
            continue;
        }
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(std::io::Error::other(format!(
                "archive entry leaves the workspace: {}",
                path.display()
            )));
        }
        let target = dir.join(&path);
        match entry.header().entry_type() {
            tar::EntryType::Directory => std::fs::create_dir_all(&target)?,
            tar::EntryType::Regular => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut bytes)?;
                let header = entry.header();
                write_if_changed(&target, &bytes, header.mtime().ok(), header.mode().ok())?;
            }
            _ => continue,
        }
        let mut p = path.as_path();
        loop {
            kept.insert(p.to_owned());
            match p.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => p = parent,
                _ => break,
            }
        }
    }
    remove_missing(dir, dir, &kept)
}

/// Writes `bytes` to `path` unless it already holds them, then gives it the
/// archive's modification time and, on Unix, its execute bits.
fn write_if_changed(
    path: &std::path::Path,
    bytes: &[u8],
    mtime: Option<u64>,
    mode: Option<u32>,
) -> std::io::Result<()> {
    let same = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
        && std::fs::read(path).is_ok_and(|old| old == bytes);
    if !same {
        if std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
            std::fs::remove_dir_all(path)?;
        }
        std::fs::write(path, bytes)?;
    }
    // The time is a courtesy: a file open elsewhere or read-only keeps its own.
    if !same && let Some(secs) = mtime.filter(|s| *s > 0) {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        if std::fs::metadata(path)?.modified().ok() != Some(time)
            && let Ok(file) = std::fs::File::options().write(true).open(path)
        {
            let _ = file.set_modified(time);
        }
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        let current = std::fs::metadata(path)?.permissions().mode();
        let wanted = (current & !0o111) | (mode & 0o111);
        if wanted != current {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(wanted))?;
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

fn remove_missing(
    root: &std::path::Path,
    dir: &std::path::Path,
    kept: &std::collections::HashSet<std::path::PathBuf>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root).map_err(std::io::Error::other)?;
        let kind = entry.file_type()?;
        if !kept.contains(rel) {
            if kind.is_dir() {
                std::fs::remove_dir_all(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        } else if kind.is_dir() {
            remove_missing(root, &path, kept)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_stray_bytes() {
        let mut wire = b"booting...\n\x1b[0m garbage\n".to_vec();
        send(
            &mut wire,
            &Request {
                id: 7,
                op: Op::Exec {
                    program: "sh".into(),
                    args: vec!["-c".into(), "echo hi".into()],
                    dir: None,
                    env: vec![("A".into(), "b".into())],
                    stdin: Some(encode(b"in")),
                    timeout_ms: 1000,
                },
            },
        )
        .unwrap();
        let got: Request = receive(&mut wire.as_slice()).unwrap().unwrap();
        assert_eq!(got.id, 7);
        assert!(matches!(got.op, Op::Exec { .. }));
        let none: Option<Request> = receive(&mut &b"no json here\n"[..]).unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn mirroring_copies_and_removes() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(a.path().join("notes")).unwrap();
        std::fs::write(a.path().join("notes/one.md"), "1").unwrap();
        std::fs::write(b.path().join("stale.md"), "old").unwrap();
        std::fs::create_dir_all(b.path().join("old-dir")).unwrap();
        mirror(&pack(a.path()).unwrap(), b.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(b.path().join("notes/one.md")).unwrap(),
            "1"
        );
        assert!(!b.path().join("stale.md").exists());
        assert!(!b.path().join("old-dir").exists());
    }

    #[test]
    fn unchanged_files_keep_their_time() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("old.md"), "same").unwrap();
        std::fs::write(a.path().join("new.md"), "v1").unwrap();
        let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for name in ["old.md", "new.md"] {
            std::fs::File::options()
                .write(true)
                .open(a.path().join(name))
                .unwrap()
                .set_modified(then)
                .unwrap();
        }
        mirror(&pack(a.path()).unwrap(), b.path()).unwrap();
        let time = |p: std::path::PathBuf| std::fs::metadata(p).unwrap().modified().unwrap();
        assert_eq!(
            time(b.path().join("old.md")),
            then,
            "the archive's time is kept"
        );

        // Only the file that changed is rewritten.
        std::fs::write(a.path().join("new.md"), "v2").unwrap();
        let later = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        std::fs::File::options()
            .write(true)
            .open(a.path().join("new.md"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        // A guest may repack identical bytes with a newer timestamp.
        std::fs::File::options()
            .write(true)
            .open(a.path().join("old.md"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        mirror(&pack(a.path()).unwrap(), b.path()).unwrap();
        assert_eq!(time(b.path().join("old.md")), then);
        assert_eq!(time(b.path().join("new.md")), later);
        assert_eq!(
            std::fs::read_to_string(b.path().join("new.md")).unwrap(),
            "v2"
        );
    }

    #[cfg(unix)]
    #[test]
    fn scripts_stay_runnable() {
        use std::os::unix::fs::PermissionsExt;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let script = a.path().join("run.sh");
        std::fs::write(&script, "echo hi").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        mirror(&pack(a.path()).unwrap(), b.path()).unwrap();
        let mode = std::fs::metadata(b.path().join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    }
}
