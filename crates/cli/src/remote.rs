//! Other machines reached over SSH, for `habitat move NAME --to ssh://HOST`.
//!
//! Habitat runs the system's `ssh` program (OpenSSH, built into Windows 10
//! and later, macOS and Linux), so the user's keys, agent, `~/.ssh/config`
//! aliases and known hosts all apply, and a password prompt still works. On
//! the other side it runs that machine's `habitat`, looked up in its `PATH`
//! and in `~/.local/bin`, where the install script puts it.

use std::process::{Command, Stdio};

/// The install script, run on the other machine with `--install`.
pub const INSTALL: &str =
    "curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | HABITAT_NO_SETUP=1 sh";

/// A machine reached over SSH: `ssh://[user@]host[:port]`, where host may be
/// an alias from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// `user@host` or `host`, as `ssh` takes it.
    pub dest: String,
    pub port: Option<u16>,
}

impl SshTarget {
    /// `None` when `to` is not an `ssh://` address (it is then a file).
    pub fn parse(to: &str) -> Option<Result<Self, String>> {
        let rest = to.strip_prefix("ssh://")?;
        let rest = rest.trim_end_matches('/');
        // `user@[::1]:22`: an IPv6 address keeps its colons inside brackets.
        let (dest, port) = match (rest.find('['), rest.rfind(']')) {
            (Some(open), Some(close)) if open < close => (
                format!("{}{}", &rest[..open], &rest[open + 1..close]),
                rest[close + 1..].strip_prefix(':'),
            ),
            _ => match rest.rsplit_once(':') {
                Some((dest, port)) => (dest.to_owned(), Some(port)),
                None => (rest.to_owned(), None),
            },
        };
        let port = match port.map(str::parse::<u16>) {
            None => None,
            Some(Ok(port)) => Some(port),
            Some(Err(_)) => return Some(Err(format!("bad port in {to}"))),
        };
        let host = dest.rsplit('@').next().unwrap_or("");
        let fine = |c: char| c.is_ascii_alphanumeric() || "-._:@".contains(c);
        if host.is_empty() || !dest.chars().all(fine) || dest.starts_with('-') {
            return Some(Err(format!(
                "`{to}` is not an SSH address; use ssh://user@host or ssh://host:port"
            )));
        }
        Some(Ok(Self { dest, port }))
    }

    /// How it is shown to people: `ssh://user@host:port`.
    pub fn label(&self) -> String {
        match self.port {
            Some(port) => format!("ssh://{}:{port}", self.dest),
            None => format!("ssh://{}", self.dest),
        }
    }

    /// `ssh` running `script` (a POSIX shell command) on the machine.
    pub fn shell(&self, script: &str) -> Command {
        let mut ssh = Command::new("ssh");
        if let Some(port) = self.port {
            ssh.args(["-p", &port.to_string()]);
        }
        ssh.arg("--").arg(&self.dest).arg(script);
        ssh
    }

    /// `ssh` running that machine's `habitat` with `args`.
    pub fn habitat(&self, args: &[&str]) -> Command {
        let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
        self.shell(&format!(
            "PATH=\"$HOME/.local/bin:$PATH\" habitat {}",
            args.join(" ")
        ))
    }

    /// The version of `habitat` there, or `None` when it is not installed.
    /// Fails when the machine cannot be reached.
    pub fn version(&self) -> Result<Option<String>, String> {
        let out = self
            .habitat(&["--version"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run ssh: {e} (install the OpenSSH client)"))?;
        match out.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .trim_start_matches("habitat ")
                    .to_owned(),
            )),
            // The remote shell's "command not found".
            Some(127) => Ok(None),
            _ => Err(format!(
                "cannot reach {}: {}",
                self.label(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    /// That machine's public key, created there the first time.
    pub fn public_key(&self) -> Result<String, String> {
        let out = self
            .habitat(&["key"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run ssh: {e}"))?;
        let key = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || !key.starts_with("age1") {
            return Err(format!(
                "cannot get the public key of {}: {}",
                self.label(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(key)
    }
}

/// `arg` quoted for a POSIX shell.
pub fn quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@".contains(c));
    if plain {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(to: &str) -> Result<SshTarget, String> {
        SshTarget::parse(to).expect("an ssh:// address")
    }

    #[test]
    fn ssh_addresses() {
        assert!(SshTarget::parse("agent.habitat").is_none());
        assert_eq!(
            parse("ssh://luis@example.com").unwrap(),
            SshTarget {
                dest: "luis@example.com".into(),
                port: None
            }
        );
        assert_eq!(parse("ssh://box:2222").unwrap().port, Some(2222));
        assert_eq!(parse("ssh://box:2222").unwrap().label(), "ssh://box:2222");
        assert_eq!(parse("ssh://[::1]").unwrap().dest, "::1");
        assert!(parse("ssh://box:ssh").is_err());
        assert!(parse("ssh://").is_err());
        assert!(
            parse("ssh://-oProxyCommand=evil").is_err(),
            "never an ssh option"
        );
        assert!(parse("ssh://a b").is_err());
    }

    #[test]
    fn remote_commands_are_quoted() {
        assert_eq!(quote("hn-digest"), "hn-digest");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        let target = parse("ssh://box:2222").unwrap();
        let ssh = target.habitat(&["import", "-"]);
        let args: Vec<_> = ssh
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[..4], ["-p", "2222", "--", "box"]);
        assert_eq!(args[4], "PATH=\"$HOME/.local/bin:$PATH\" habitat import -");
    }
}
