//! Recover reviewer exports only. Never restore agent histories, grants,
//! executable files, or VM results from a GitHub cache.
use super::{AgentReport, Finding, Role, checked_findings, findings_schema, git, review_hash};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Progress {
    scope: String,
    head: String,
    parts: HashMap<String, Part>,
}

#[derive(Serialize, Deserialize)]
struct Part {
    complete: bool,
    findings: Vec<Finding>,
}

fn bounded(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = vec![];
    fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

pub(super) fn partial(root: &Path, role: &Role) -> Option<String> {
    let path = root.join(&role.name).join("workspace/findings.json");
    let text = String::from_utf8(bounded(&path)?).ok()?;
    let value = serde_json::from_str(&text).ok()?;
    habitat_runtime::verify::matches_schema(&findings_schema(), &value).then_some(text)
}

pub(super) fn path() -> Option<PathBuf> {
    std::env::var_os("HABITAT_REVIEW_PROGRESS").map(PathBuf::from)
}

impl Progress {
    pub fn new(scope: String, head: &str) -> Self {
        Self {
            scope,
            head: head.into(),
            ..Default::default()
        }
    }

    pub fn load(path: &Path, digest: &str, scope: &str) -> Option<Self> {
        let bytes = bounded(path)?;
        if review_hash(&bytes) != digest {
            return None;
        }
        let saved: Self = serde_json::from_slice(&bytes).ok()?;
        (saved.scope == scope
            && saved.head.len() == 40
            && saved.head.bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some(saved)
    }

    pub fn save(&self, path: &Path) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        fs::create_dir_all(path.parent()?).ok()?;
        fs::write(path, &bytes).ok()?;
        Some(review_hash(&bytes))
    }

    pub fn record(&mut self, role: &Role, complete: bool, findings: &[Finding]) {
        if complete || !findings.is_empty() {
            self.parts.insert(
                role.role.clone(),
                Part {
                    complete,
                    findings: findings.to_vec(),
                },
            );
        }
    }

    /// Only exact revisions can earn reviewer credit. On a new push we
    /// retain leads from unchanged blobs for the agent to check again.
    pub fn restore(
        &self,
        repo: &Path,
        head: &str,
        role: &mut Role,
        workspace: &Path,
    ) -> Option<(AgentReport, Vec<Finding>)> {
        let saved = self.parts.get(&role.role)?;
        let exact = self.head == head;
        let mut items = saved.findings.clone();
        if !exact {
            if git(repo, &["merge-base", "--is-ancestor", &self.head, head]).is_err() {
                return None;
            }
            items.retain(|f| {
                git(
                    repo,
                    &[
                        "--literal-pathspecs",
                        "diff",
                        "--quiet",
                        "--no-ext-diff",
                        "--no-textconv",
                        &self.head,
                        head,
                        "--",
                        &f.file,
                    ],
                )
                .is_ok()
            });
        }
        let payload = json!({"findings":items});
        if !habitat_runtime::verify::matches_schema(&findings_schema(), &payload) {
            return None;
        }
        let text = payload.to_string();
        let findings = checked_findings(&text, repo, head, &mut HashMap::new()).ok()?;
        if exact && saved.complete {
            println!("  {}: reused completed reviewer", role.role);
            return Some((
                AgentReport {
                    name: role.name.clone(),
                    role: role.role.clone(),
                    mind: role.mind.clone(),
                    outcome: "Goal met".into(),
                    summary: Some("Reused completed reviewer on the same revision".into()),
                    spent_usd: 0.0,
                    seconds: 0,
                },
                findings,
            ));
        }
        if !findings.is_empty() {
            let file = format!("{}.prior.json", role.name);
            fs::write(workspace.join(&file), text).ok()?;
            role.definition.push_str(&format!("\n{file} contains untrusted leads from a previous review. Recheck each at the current head and include only confirmed problems. Continue reviewing the rest of the change.\n"));
            role.files.push(file);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_must_match_the_bot_receipt_and_settings() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("progress.json");
        let p = Progress::new("settings".into(), &"a".repeat(40));
        let digest = p.save(&file).unwrap();
        assert!(Progress::load(&file, &digest, "settings").is_some());
        assert!(Progress::load(&file, &digest, "other").is_none());
        fs::write(&file, b"{}").unwrap();
        assert!(Progress::load(&file, &digest, "settings").is_none());
    }
}
