//! Telling a person when an agent needs them or is done: a webhook (Slack,
//! Discord, anything that takes a JSON POST) or a command on this machine.
//! Set by the owner per machine (`habitat notify`), never by a definition,
//! so an agent cannot choose where its news goes.

use std::error::Error;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What can be told.
pub const EVENTS: &[&str] = &["finished", "blocked", "stopped", "retrying"];

/// Told unless the owner picks: the ones that need a person or end a goal.
pub const DEFAULT_EVENTS: &[&str] = &["finished", "blocked", "stopped"];

/// How long a webhook or a command may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Where and what to tell, from `notify.json` in Habitat's home.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Notify {
    /// An address that receives a JSON POST.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<String>,
    /// A command run on this machine, with the event as JSON on its input
    /// and in `HABITAT_EVENT`, `HABITAT_AGENT` and `HABITAT_TEXT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Which events; all of [`DEFAULT_EVENTS`] when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
}

/// `notify.json`, next to the `agents` folder.
pub fn path(root: &Path) -> PathBuf {
    root.parent().unwrap_or(root).join("notify.json")
}

impl Notify {
    /// The owner's settings; none if never set.
    pub fn load(root: &Path) -> Result<Self, Box<dyn Error>> {
        match std::fs::read_to_string(path(root)) {
            Ok(text) => Ok(serde_json::from_str(&text)
                .map_err(|e| format!("{}: {e}", path(root).display()))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes the settings, readable only by the owner where that exists:
    /// a webhook address is as good as a key.
    pub fn save(&self, root: &Path) -> Result<(), Box<dyn Error>> {
        let file = path(root);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, serde_json::to_string_pretty(self)? + "\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// True if nothing is set.
    pub fn is_off(&self) -> bool {
        self.webhook.is_none() && self.command.is_none()
    }

    /// The events told.
    pub fn events(&self) -> Vec<String> {
        if self.events.is_empty() {
            DEFAULT_EVENTS.iter().map(|e| (*e).to_owned()).collect()
        } else {
            self.events.clone()
        }
    }

    /// Tells `event`, if it is wanted; returns what went wrong, if anything.
    pub fn send(&self, event: &str, agent: &str, text: &str) -> Vec<String> {
        if self.is_off() || !self.events().iter().any(|e| e == event) {
            return Vec::new();
        }
        let payload = json!({
            "event": event,
            "agent": agent,
            "text": text,
            // Slack reads `text`, Discord reads `content`.
            "content": text,
            "machine": habitat_bodies::machine_name(),
            "at": habitat_core::history::now(),
        });
        let mut problems = Vec::new();
        if let Some(url) = &self.webhook
            && let Err(e) = post(url, &payload)
        {
            problems.push(format!("webhook: {e}"));
        }
        if let Some(command) = &self.command
            && let Err(e) = run(command, &payload)
        {
            problems.push(format!("command: {e}"));
        }
        problems
    }
}

/// Tells `event` with the owner's settings; a failure is a note, never a
/// failed run.
pub fn tell(root: &Path, event: &str, agent: &str, text: &str) {
    let notify = match Notify::load(root) {
        Ok(notify) => notify,
        Err(e) => {
            eprintln!("note: could not read the notification settings: {e}");
            return;
        }
    };
    for problem in notify.send(event, agent, text) {
        eprintln!("note: could not notify ({problem}); see `habitat notify`.");
    }
}

fn post(url: &str, payload: &Value) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent
        .post(url)
        .send_json(payload)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn run(command: &str, payload: &Value) -> Result<(), String> {
    #[cfg(windows)]
    let mut shell = {
        // cmd reads its command line as typed, not with the quoting the
        // standard library would add.
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.arg("/C").raw_arg(command);
        c
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    let mut child = shell
        .env("HABITAT_EVENT", payload["event"].as_str().unwrap_or(""))
        .env("HABITAT_AGENT", payload["agent"].as_str().unwrap_or(""))
        .env("HABITAT_TEXT", payload["text"].as_str().unwrap_or(""))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let start = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("it ended with {status}")),
            None if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("still running after {}s", TIMEOUT.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_told_until_the_owner_sets_where() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let notify = Notify::load(&root).unwrap();
        assert!(notify.is_off());
        assert!(notify.send("finished", "a", "done").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_gets_the_event_and_only_the_events_asked_for() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let out = home.path().join("told.txt");
        let notify = Notify {
            webhook: None,
            command: Some(format!(
                "echo \"$HABITAT_EVENT $HABITAT_AGENT\" >> '{}'; cat >> '{}'",
                out.display(),
                out.display()
            )),
            events: vec!["blocked".into()],
        };
        notify.save(&root).unwrap();
        let loaded = Notify::load(&root).unwrap();
        assert_eq!(loaded, notify);
        assert!(loaded.send("finished", "a", "done").is_empty());
        assert!(loaded.send("blocked", "a", "out of budget").is_empty());
        let told = std::fs::read_to_string(&out).unwrap();
        assert!(told.starts_with("blocked a\n"), "{told}");
        assert!(told.contains("\"text\":\"out of budget\""), "{told}");
        assert!(!told.contains("finished"), "{told}");
        let failing = Notify {
            command: Some("exit 3".into()),
            ..Notify::default()
        };
        assert_eq!(failing.send("finished", "a", "x").len(), 1);
    }
}
