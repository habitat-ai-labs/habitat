//! What the owner lets an agent do on this machine, outside its own workspace.
//!
//! An agent that runs on the host acts as the owner, so every reach beyond
//! its workspace is a grant: running a shell, driving the owner's browser,
//! reading or writing a folder. Grants belong to the machine, not the agent:
//! they live in `grants.json` in the Habitat home, are never put in bundles,
//! and are dropped when the agent moves away or retires. Every change is also
//! written to the agent's log, so its history shows what it was allowed to do.
//!
//! See `docs/architecture/bodies.md`.

use crate::history::History;
use crate::{CoreError, LogEntry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const FORMAT_VERSION: u32 = 0;

/// One thing an agent may do outside its workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Permission {
    /// Run programs in a shell, as the owner.
    Shell,
    /// Drive the owner's browser, with their sessions.
    Browser,
    /// Read files under a folder.
    Read {
        /// Absolute folder.
        path: PathBuf,
    },
    /// Read and write files under a folder.
    Write {
        /// Absolute folder.
        path: PathBuf,
    },
    /// Have the broker use a secret from this machine's registry in its
    /// requests, on the secret's own domains. The agent never sees the value.
    Secret {
        /// Name in the registry.
        name: String,
    },
    /// Use the tools of an MCP server from this machine's `mcp.json`. The
    /// server runs on this machine, as the owner.
    Mcp {
        /// Name in `mcp.json`.
        name: String,
    },
    /// Spawn child agents (`habitat spawn`), each with part of its budget
    /// and no more permissions than it holds.
    Spawn {
        /// How many children it may spawn in all.
        children: u32,
        /// How many levels below it: 1 for children only, 2 for children
        /// that may spawn their own.
        depth: u32,
    },
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Permission::Shell => write!(f, "shell"),
            Permission::Browser => write!(f, "browser"),
            Permission::Read { path } => write!(f, "read:{}", path.display()),
            Permission::Write { path } => write!(f, "write:{}", path.display()),
            Permission::Secret { name } => write!(f, "secret:{name}"),
            Permission::Mcp { name } => write!(f, "mcp:{name}"),
            Permission::Spawn { children, depth } => {
                let kids = if *children == 1 { "child" } else { "children" };
                let levels = if *depth == 1 { "level" } else { "levels" };
                write!(f, "spawn:{children} {kids}, {depth} {levels}")
            }
        }
    }
}

impl Permission {
    /// A folder permission for an existing folder, stored as its absolute path.
    pub fn folder(path: &Path, write: bool) -> Result<Self, CoreError> {
        let path = absolute(path)?;
        if !path.is_dir() {
            return Err(CoreError::Io(format!("not a folder: {}", path.display())));
        }
        Ok(if write {
            Permission::Write { path }
        } else {
            Permission::Read { path }
        })
    }
}

/// A permission and when it was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// What is allowed.
    pub permission: Permission,
    /// When, RFC 3339.
    pub granted_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GrantsFile {
    format_version: u32,
    /// By agent id.
    agents: BTreeMap<String, Vec<Grant>>,
}

/// The grants of every agent on this machine.
#[derive(Debug)]
pub struct Grants {
    path: PathBuf,
    file: GrantsFile,
}

impl Grants {
    /// Opens the grants at `path`; a missing file means no grants.
    pub fn open(path: &Path) -> Result<Self, CoreError> {
        let file = match fs::read_to_string(path) {
            Ok(text) => {
                let file: GrantsFile = serde_json::from_str(&text)
                    .map_err(|e| CoreError::Corrupt(format!("{}: {e}", path.display())))?;
                if file.format_version != FORMAT_VERSION {
                    return Err(CoreError::UnsupportedVersion(file.format_version));
                }
                file
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => GrantsFile::default(),
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    /// The grants of one agent.
    pub fn of(&self, agent_id: &str) -> &[Grant] {
        self.file.agents.get(agent_id).map_or(&[], Vec::as_slice)
    }

    /// Gives `permissions` to the agent, saves and records them in its log.
    /// Permissions it already has are skipped. Returns the new ones.
    pub fn grant(
        &mut self,
        history: &mut History,
        permissions: &[Permission],
        body: &str,
    ) -> Result<Vec<Permission>, CoreError> {
        let agent_id = history.manifest()?.agent_id.0;
        let list = self.file.agents.entry(agent_id).or_default();
        let mut added = Vec::new();
        for permission in permissions {
            if list.iter().any(|g| &g.permission == permission) {
                continue;
            }
            list.push(Grant {
                permission: permission.clone(),
                granted_at: crate::history::now(),
            });
            added.push(permission.clone());
        }
        list.sort_by(|a, b| a.permission.cmp(&b.permission));
        self.save()?;
        for permission in &added {
            history.append(LogEntry::Granted {
                permission: permission.to_string(),
                body: body.to_owned(),
            })?;
        }
        Ok(added)
    }

    /// Takes permissions away (all of them when `permissions` is `None`),
    /// saves and records it. Returns the ones removed.
    pub fn revoke(
        &mut self,
        history: &mut History,
        permissions: Option<&[Permission]>,
        reason: &str,
    ) -> Result<Vec<Permission>, CoreError> {
        let agent_id = history.manifest()?.agent_id.0;
        let Some(list) = self.file.agents.get_mut(&agent_id) else {
            return Ok(Vec::new());
        };
        let mut removed = Vec::new();
        list.retain(|g| {
            let drop = permissions.is_none_or(|p| p.contains(&g.permission));
            if drop {
                removed.push(g.permission.clone());
            }
            !drop
        });
        if list.is_empty() {
            self.file.agents.remove(&agent_id);
        }
        self.save()?;
        for permission in &removed {
            history.append(LogEntry::Revoked {
                permission: permission.to_string(),
                reason: reason.to_owned(),
            })?;
        }
        Ok(removed)
    }

    /// Whether the agent holds `permission`.
    pub fn allows(&self, agent_id: &str, permission: &Permission) -> bool {
        self.of(agent_id)
            .iter()
            .any(|g| &g.permission == permission)
    }

    /// How many children and levels the agent may spawn, if it may.
    pub fn spawn_of(&self, agent_id: &str) -> Option<(u32, u32)> {
        self.of(agent_id).iter().find_map(|g| match g.permission {
            Permission::Spawn { children, depth } => Some((children, depth)),
            _ => None,
        })
    }

    /// Whether a child of this agent may hold `permission`. A child never
    /// holds more than its parent: the same permissions or narrower ones (a
    /// folder inside a granted one, read instead of write, fewer children,
    /// at least one level less).
    pub fn covers(&self, agent_id: &str, permission: &Permission) -> bool {
        match permission {
            Permission::Read { path } => self.allows_path(agent_id, path, false),
            Permission::Write { path } => self.allows_path(agent_id, path, true),
            Permission::Spawn { children, depth } => self
                .spawn_of(agent_id)
                .is_some_and(|(most, levels)| children <= &most && depth < &levels),
            other => self.allows(agent_id, other),
        }
    }

    /// The secrets the agent was granted, by name.
    pub fn secrets_of(&self, agent_id: &str) -> Vec<String> {
        self.of(agent_id)
            .iter()
            .filter_map(|g| match &g.permission {
                Permission::Secret { name } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether the agent may read (or, with `write`, change) `path`, through
    /// a folder grant that contains it. The path need not exist yet.
    pub fn allows_path(&self, agent_id: &str, path: &Path, write: bool) -> bool {
        let Ok(path) = absolute(path) else {
            return false;
        };
        self.of(agent_id).iter().any(|g| match &g.permission {
            Permission::Write { path: root } => path.starts_with(root),
            Permission::Read { path: root } => !write && path.starts_with(root),
            _ => false,
        })
    }

    fn save(&self) -> Result<(), CoreError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(&GrantsFile {
            format_version: FORMAT_VERSION,
            agents: self.file.agents.clone(),
        })
        .map_err(|e| CoreError::Corrupt(e.to_string()))?;
        let tmp = self.path.with_extension("json.tmp");
        let mut file = File::create(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// An absolute path with `.` and `..` resolved and links followed as far as
/// it exists, so `a/../b` cannot slip out of a granted folder.
fn absolute(path: &Path) -> Result<PathBuf, CoreError> {
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut clean = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other),
        }
    }
    // Follow links on the longest existing prefix, keep the rest as written.
    let mut existing = clean.clone();
    let mut rest = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => rest.push(name.to_owned()),
            None => break,
        }
        existing.pop();
    }
    let mut resolved = match fs::canonicalize(&existing) {
        Ok(real) => strip_verbatim(real),
        Err(_) => existing,
    };
    for name in rest.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Windows `canonicalize` returns `\\?\C:\...`; keep the usual form.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Goal, Limits};

    fn agent(root: &Path) -> History {
        History::create(
            root,
            "helper",
            Goal {
                objective: "Help".into(),
                done_when: "Helped".into(),
            },
            Limits {
                budget_usd: 1.0,
                ttl_days: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_child_is_covered_only_by_what_its_parent_holds() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("inner");
        fs::create_dir(&inner).unwrap();
        let mut history = agent(root.path());
        let id = history.manifest().unwrap().agent_id.0;
        let mut grants = Grants::open(&root.path().join("grants.json")).unwrap();
        grants
            .grant(
                &mut history,
                &[
                    Permission::Shell,
                    Permission::folder(dir.path(), false).unwrap(),
                    Permission::Spawn {
                        children: 5,
                        depth: 2,
                    },
                ],
                "local:test",
            )
            .unwrap();

        assert!(grants.covers(&id, &Permission::Shell));
        assert!(!grants.covers(&id, &Permission::Browser));
        assert!(grants.covers(&id, &Permission::folder(&inner, false).unwrap()));
        assert!(!grants.covers(&id, &Permission::folder(&inner, true).unwrap()));
        let spawn = |children, depth| Permission::Spawn { children, depth };
        assert!(grants.covers(&id, &spawn(5, 1)));
        assert!(!grants.covers(&id, &spawn(6, 1)), "more children");
        assert!(!grants.covers(&id, &spawn(2, 2)), "as many levels");
        assert_eq!(grants.spawn_of(&id), Some((5, 2)));
        assert_eq!(spawn(5, 2).to_string(), "spawn:5 children, 2 levels");
    }

    #[test]
    fn grants_are_kept_per_machine_and_logged() {
        let home = tempfile::tempdir().unwrap();
        let docs = home.path().join("docs");
        fs::create_dir_all(docs.join("inner")).unwrap();
        let mut history = agent(&home.path().join("agents"));
        let id = history.manifest().unwrap().agent_id.0;
        let path = home.path().join("grants.json");

        let mut grants = Grants::open(&path).unwrap();
        let read = Permission::folder(&docs, false).unwrap();
        let added = grants
            .grant(&mut history, &[Permission::Shell, read.clone()], "host:pc")
            .unwrap();
        assert_eq!(added.len(), 2);
        assert!(
            grants
                .grant(&mut history, &[Permission::Shell], "host:pc")
                .unwrap()
                .is_empty(),
            "granting twice changes nothing"
        );

        let grants = Grants::open(&path).unwrap();
        assert!(grants.allows(&id, &Permission::Shell));
        assert!(!grants.allows(&id, &Permission::Browser));
        assert!(grants.allows_path(&id, &docs.join("inner/new.txt"), false));
        assert!(!grants.allows_path(&id, &docs.join("inner/new.txt"), true));
        assert!(!grants.allows_path(&id, &docs.join("../grants.json"), false));
        assert!(!grants.allows_path("agt_other", &docs, false));

        let logged: Vec<_> = history
            .records()
            .unwrap()
            .into_iter()
            .filter(|r| matches!(r.entry, LogEntry::Granted { .. }))
            .collect();
        assert_eq!(logged.len(), 2);
    }

    #[test]
    fn write_includes_read_and_revoking_is_logged() {
        let home = tempfile::tempdir().unwrap();
        let mut history = agent(&home.path().join("agents"));
        let id = history.manifest().unwrap().agent_id.0;
        let path = home.path().join("grants.json");
        let mut grants = Grants::open(&path).unwrap();
        let write = Permission::folder(home.path(), true).unwrap();
        grants
            .grant(
                &mut history,
                &[write.clone(), Permission::Browser],
                "host:pc",
            )
            .unwrap();
        assert!(grants.allows_path(&id, &home.path().join("x.md"), true));

        let removed = grants
            .revoke(&mut history, Some(&[Permission::Browser]), "owner")
            .unwrap();
        assert_eq!(removed, vec![Permission::Browser]);
        assert!(grants.allows_path(&id, &home.path().join("x.md"), true));
        grants.revoke(&mut history, None, "moved away").unwrap();
        assert!(Grants::open(&path).unwrap().of(&id).is_empty());
        let revoked = history
            .records()
            .unwrap()
            .into_iter()
            .filter(|r| matches!(r.entry, LogEntry::Revoked { .. }))
            .count();
        assert_eq!(revoked, 2);
        assert!(Permission::folder(&home.path().join("missing"), false).is_err());
    }
}
