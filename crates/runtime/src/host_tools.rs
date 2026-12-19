//! Tools that reach beyond the workspace on the owner's computer.
//!
//! They run in a [`Body`] and act only with the owner's grants (see
//! `habitat_core::grants`). Grants are read again on every call, so a
//! `habitat revoke` takes effect at the agent's next action, even mid-run.
//!
//! | Tool | Grant | Effect | What it does |
//! | --- | --- | --- | --- |
//! | `shell` | `shell` | External | Run a command line in the body, in the workspace |
//! | `browser.show` | `browser` | External | Open a web page in the owner's browser |
//!
//! `file.read` and `file.write` also accept absolute paths inside folders
//! granted with `read:` or `write:`.

use crate::tools::{MAX_CONTENT_CHARS, Tool, cut};
use crate::{Effect, StepContext};
use habitat_bodies::Body;
use habitat_broker::EgressPolicy;
use habitat_core::grants::{Grants, Permission};
use habitat_minds::ToolSpec;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Who is asking and where their grants live.
#[derive(Debug, Clone)]
pub struct HostAccess {
    /// The agent's id; grants are keyed by it.
    pub agent_id: String,
    /// `grants.json` on this machine.
    pub grants_path: PathBuf,
}

impl HostAccess {
    fn grants(&self) -> Result<Grants, String> {
        Grants::open(&self.grants_path).map_err(|e| format!("cannot read grants: {e}"))
    }

    /// Whether the agent holds `permission` now.
    pub fn allows(&self, permission: &Permission) -> bool {
        self.grants()
            .map(|g| g.allows(&self.agent_id, permission))
            .unwrap_or(false)
    }

    /// Whether the agent may read (or write) `path` now.
    pub fn allows_path(&self, path: &Path, write: bool) -> bool {
        self.grants()
            .map(|g| g.allows_path(&self.agent_id, path, write))
            .unwrap_or(false)
    }

    /// The folders granted now, read or read and write.
    pub fn granted_folders(&self) -> Vec<PathBuf> {
        let Ok(grants) = self.grants() else {
            return Vec::new();
        };
        grants
            .of(&self.agent_id)
            .iter()
            .filter_map(|g| match &g.permission {
                Permission::Read { path } | Permission::Write { path } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    /// The folders granted now, as `path (read)` or `path (read and write)`.
    pub fn folders(&self) -> Vec<String> {
        let Ok(grants) = self.grants() else {
            return Vec::new();
        };
        grants
            .of(&self.agent_id)
            .iter()
            .filter_map(|g| match &g.permission {
                Permission::Read { path } => Some(format!("{} (read)", path.display())),
                Permission::Write { path } => Some(format!("{} (read and write)", path.display())),
                _ => None,
            })
            .collect()
    }

    fn require(&self, permission: &Permission) -> Result<(), String> {
        if self.allows(permission) {
            Ok(())
        } else {
            Err(format!(
                "not allowed: this agent has no `{permission}` permission on this machine. \
                 Its owner can give it with `habitat grant <agent> --{permission}`."
            ))
        }
    }
}

/// The host tools whose grant the agent holds now.
pub fn granted(
    body: Arc<dyn Body + Send + Sync>,
    access: &HostAccess,
    egress: Option<EgressPolicy>,
) -> Vec<Box<dyn Tool>> {
    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    if access.allows(&Permission::Shell) {
        tools.push(Box::new(Shell {
            body,
            access: Some(access.clone()),
        }));
    }
    if access.allows(&Permission::Browser) {
        tools.push(Box::new(BrowserOpen {
            access: access.clone(),
            egress,
        }));
    }
    tools
}

/// Default and longest time a command may run.
const SHELL_DEFAULT: Duration = Duration::from_secs(120);
const SHELL_MAX: Duration = Duration::from_secs(600);

/// `shell`: run a command line in the body.
pub struct Shell {
    /// Where commands run.
    pub body: Arc<dyn Body + Send + Sync>,
    /// The grants to check; `None` in an isolated body, where no grant is needed.
    pub access: Option<HostAccess>,
}

impl Tool for Shell {
    fn spec(&self) -> ToolSpec {
        let isolated = self.body.isolation() != habitat_bodies::Isolation::None;
        let shell = if isolated {
            format!(
                "`{}` in your own Linux VM (Ubuntu with Python, curl and git)",
                self.body.shell_name()
            )
        } else {
            format!(
                "`{}` on the owner's computer, as the owner,",
                self.body.shell_name()
            )
        };
        ToolSpec {
            name: "shell".into(),
            description: format!(
                "Run a command line with {shell} starting in your workspace. Returns \
                 the exit code and output. Prefer reversible commands. Default time \
                 limit {}s, at most {}s.",
                SHELL_DEFAULT.as_secs(),
                SHELL_MAX.as_secs()
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_seconds": {"type": "integer", "minimum": 1}
                },
                "required": ["command"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::External
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        if let Some(access) = &self.access {
            access.require(&Permission::Shell)?;
        }
        let command = input["command"].as_str().ok_or("`command` is required")?;
        if ctx.resumed {
            // The body died between starting this command and recording its
            // result: it may have run. Never run it twice on our own.
            return Err(format!(
                "this command was interrupted before its result was recorded, so it may \
                 or may not have run: `{command}`. Check its effects before running it again."
            ));
        }
        let timeout = input["timeout_seconds"]
            .as_u64()
            .map_or(SHELL_DEFAULT, Duration::from_secs)
            .min(SHELL_MAX);
        let out = self
            .body
            .exec(&self.body.shell(command).timeout(timeout))
            .map_err(|e| e.to_string())?;
        let text = |bytes: &[u8]| cut(&String::from_utf8_lossy(bytes), MAX_CONTENT_CHARS);
        let (stdout, cut_out) = text(&out.stdout);
        let (stderr, cut_err) = text(&out.stderr);
        Ok(json!({
            "exit_code": out.code,
            "stdout": stdout,
            "stderr": stderr,
            "timed_out": out.timed_out,
            "truncated": out.truncated || cut_out || cut_err,
        }))
    }
}

/// `browser.show`: open a page in the owner's browser.
pub struct BrowserOpen {
    /// The grants to check.
    pub access: HostAccess,
    /// Domains allowed, if limited.
    pub egress: Option<EgressPolicy>,
}

impl Tool for BrowserOpen {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser.show".into(),
            description: "Open an http(s) page in the owner's own browser, where they are \
                          signed in, for them to see or continue. It does not return the \
                          page; use web.fetch to read public pages."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"url": {"type": "string"}},
                "required": ["url"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        // Opening a page again is harmless, so a resumed call simply opens it.
        Effect::External
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        self.access.require(&Permission::Browser)?;
        let url = input["url"].as_str().ok_or("`url` is required")?.trim();
        let host = crate::tools::check_url(url)?;
        if url.contains('"') {
            return Err("the url has quotes; encode them as %22".into());
        }
        if let Some(policy) = &self.egress
            && !policy.permits(&host)
        {
            return Err(format!("not allowed by the domain list: {host}"));
        }
        open_in_browser(url).map_err(|e| format!("cannot open the browser: {e}"))?;
        Ok(json!({"opened": url}))
    }
}

/// Hands a URL to the system, which opens the default browser. No shell
/// parses it.
fn open_in_browser(url: &str) -> std::io::Result<()> {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use habitat_bodies::HostBody;
    use habitat_core::history::History;
    use habitat_core::{Goal, Limits};

    fn setup() -> (
        tempfile::TempDir,
        History,
        HostAccess,
        Arc<dyn Body + Send + Sync>,
    ) {
        let home = tempfile::tempdir().unwrap();
        let history = History::create(
            &home.path().join("agents"),
            "pa",
            Goal {
                objective: "o".into(),
                done_when: "d".into(),
            },
            Limits {
                budget_usd: 1.0,
                ttl_days: 1,
            },
        )
        .unwrap();
        let access = HostAccess {
            agent_id: history.manifest().unwrap().agent_id.0,
            grants_path: home.path().join("grants.json"),
        };
        let mut body = HostBody::new(history.dir().join("workspace"));
        body.start().unwrap();
        (home, history, access, Arc::new(body))
    }

    fn ctx(resumed: bool) -> StepContext {
        StepContext {
            step: 1,
            idempotency_key: "k".into(),
            resumed,
        }
    }

    #[test]
    fn tools_appear_and_work_only_with_their_grant() {
        let (_home, mut history, access, body) = setup();
        assert!(granted(body.clone(), &access, None).is_empty());
        let shell = Shell {
            body: body.clone(),
            access: Some(access.clone()),
        };
        let err = shell
            .call(&ctx(false), &json!({"command": "echo hi"}))
            .unwrap_err();
        assert!(err.contains("habitat grant"), "{err}");

        let mut grants = Grants::open(&access.grants_path).unwrap();
        grants
            .grant(&mut history, &[Permission::Shell], "host:test")
            .unwrap();
        let names: Vec<_> = granted(body.clone(), &access, None)
            .iter()
            .map(|t| t.spec().name)
            .collect();
        assert_eq!(names, ["shell"]);

        let out = shell
            .call(&ctx(false), &json!({"command": "echo hi"}))
            .unwrap();
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "hi");

        let resumed = shell
            .call(&ctx(true), &json!({"command": "echo hi"}))
            .unwrap_err();
        assert!(resumed.contains("may or may not have run"));

        // A revoke takes effect at the next call, mid-run.
        grants.revoke(&mut history, None, "test").unwrap();
        assert!(
            shell
                .call(&ctx(false), &json!({"command": "echo hi"}))
                .is_err()
        );
    }

    #[test]
    fn browser_open_checks_its_input_before_opening() {
        let (_home, mut history, access, _body) = setup();
        let tool = BrowserOpen {
            access: access.clone(),
            egress: Some(EgressPolicy::allow(["example.com"])),
        };
        assert!(
            tool.call(&ctx(false), &json!({"url": "https://example.com"}))
                .unwrap_err()
                .contains("browser")
        );
        Grants::open(&access.grants_path)
            .unwrap()
            .grant(&mut history, &[Permission::Browser], "host:test")
            .unwrap();
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://a.com/x y",
        ] {
            assert!(
                tool.call(&ctx(false), &json!({"url": bad})).is_err(),
                "{bad}"
            );
        }
        let blocked = tool
            .call(&ctx(false), &json!({"url": "https://evil.test/"}))
            .unwrap_err();
        assert!(blocked.contains("domain list"), "{blocked}");
    }

    #[test]
    fn file_tools_reach_granted_folders_only() {
        let (home, mut history, access, _body) = setup();
        let shared = home.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("in.txt"), "owner's notes").unwrap();
        let tools = crate::tools::builtin_with(
            &history.dir().join("workspace"),
            None,
            Some(access.clone()),
        );
        let tool = |name: &str| tools.iter().find(|t| t.spec().name == name).unwrap();
        let file = shared.join("in.txt").display().to_string();
        let out = shared.join("out.txt").display().to_string();

        assert!(
            tool("file.read")
                .call(&ctx(false), &json!({"path": file}))
                .is_err()
        );
        Grants::open(&access.grants_path)
            .unwrap()
            .grant(
                &mut history,
                &[Permission::folder(&shared, false).unwrap()],
                "host:test",
            )
            .unwrap();
        let read = tool("file.read")
            .call(&ctx(false), &json!({"path": file}))
            .unwrap();
        assert_eq!(read["content"], "owner's notes");
        let denied = tool("file.write")
            .call(&ctx(false), &json!({"path": out, "content": "x"}))
            .unwrap_err();
        assert!(denied.contains("granted for writing"), "{denied}");
        let escape = shared.join("..").join("grants.json").display().to_string();
        assert!(
            tool("file.read")
                .call(&ctx(false), &json!({"path": escape}))
                .is_err()
        );

        Grants::open(&access.grants_path)
            .unwrap()
            .grant(
                &mut history,
                &[Permission::folder(&shared, true).unwrap()],
                "host:test",
            )
            .unwrap();
        tool("file.write")
            .call(&ctx(false), &json!({"path": out, "content": "done"}))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(shared.join("out.txt")).unwrap(),
            "done"
        );
    }
}
