//! Reading a git repository at any commit, without checking it out.
//!
//! An agent may read a repository the owner granted with `read:` or
//! `write:` (the repository's top folder, or a folder that contains it).
//! The tools run `git` on this machine, whatever the agent's body, and only
//! read: they never check out, fetch or change the repository, so they can
//! look at a pull request's commit while the owner works in the same folder.
//!
//! | Tool | What it does |
//! | --- | --- |
//! | `repo.read` | A file at a commit, with line numbers |
//! | `repo.grep` | Search the files of a commit with a regular expression |
//! | `repo.ls` | The entries of a folder at a commit |
//! | `repo.diff` | What changed between two commits |
//! | `repo.log` | The commits that led to one |
//!
//! Grants are read again on every call, so a `habitat revoke` takes effect
//! at the agent's next action.

use crate::host_tools::HostAccess;
use crate::tools::{MAX_CONTENT_CHARS, Tool, cut};
use crate::{Effect, StepContext};
use habitat_minds::ToolSpec;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

/// Lines `repo.read` returns when no range is given.
const READ_WINDOW: usize = 400;

/// Commits `repo.log` lists when no limit is given, and the most it lists.
const LOG_DEFAULT: u64 = 20;
const LOG_MAX: u64 = 200;

/// The repositories an agent may read, through its folder grants.
#[derive(Debug, Clone)]
pub struct Repos {
    access: HostAccess,
}

/// The `repo.*` tools, if the agent may read at least one repository now.
pub fn tools(access: &HostAccess) -> Vec<Box<dyn Tool>> {
    let repos = Rc::new(Repos::new(access));
    if repos.granted().is_empty() {
        return Vec::new();
    }
    vec![
        Box::new(RepoRead(repos.clone())),
        Box::new(RepoGrep(repos.clone())),
        Box::new(RepoLs(repos.clone())),
        Box::new(RepoDiff(repos.clone())),
        Box::new(RepoLog(repos)),
    ]
}

impl Repos {
    /// The repositories `access` reaches.
    pub fn new(access: &HostAccess) -> Self {
        Self {
            access: access.clone(),
        }
    }

    /// The granted folders that are the top of a git repository.
    pub fn granted(&self) -> Vec<PathBuf> {
        self.access
            .granted_folders()
            .into_iter()
            .filter(|dir| top_level(dir).is_some_and(|top| same(&top, dir)))
            .collect()
    }

    /// The repository a call names in `repo`, or the only granted one.
    fn pick(&self, input: &Value) -> Result<PathBuf, String> {
        if let Some(path) = input["repo"].as_str().filter(|s| !s.trim().is_empty()) {
            let top = top_level(Path::new(path.trim()))
                .ok_or_else(|| format!("`{path}` is not in a git repository"))?;
            if !self.access.allows_path(&top, false) {
                return Err(format!(
                    "not allowed: the repository {} is not inside a folder granted to this agent",
                    top.display()
                ));
            }
            return Ok(top);
        }
        let mut granted = self.granted();
        match granted.len() {
            1 => Ok(granted.remove(0)),
            0 => Err("no repository is granted to this agent any more".into()),
            _ => Err(format!(
                "several repositories are granted; name one in `repo`: {}",
                granted
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The full commit id of `rev` in `repo`.
    fn commit(&self, repo: &Path, rev: &str) -> Result<String, String> {
        let rev = rev.trim();
        if rev.is_empty()
            || rev.starts_with('-')
            || rev.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!("`{rev}` is not a commit, branch or tag"));
        }
        git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{rev}^{{commit}}"),
            ],
        )
        .ok()
        .map(|out| out.trim().to_owned())
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| format!("no commit `{rev}` in {}", repo.display()))
    }

    fn rev(&self, repo: &Path, input: &Value, key: &str) -> Result<String, String> {
        self.commit(repo, input[key].as_str().unwrap_or("HEAD"))
    }
}

/// Runs `git` in `repo`, read only: no pager, no prompts, no optional locks,
/// no programs from the repository's configuration.
fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotePath=false"])
        .args(args)
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| format!("cannot run git: {e}; is git installed on this machine?"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            err.trim()
        ))
    }
}

/// The top folder of the repository holding `path`, if any.
fn top_level(path: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Whether two paths name the same folder.
fn same(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A path inside the repository, as git writes it: relative, with `/`, and
/// never above the repository's top.
fn inside(path: &str) -> Result<String, String> {
    let clean = path.trim().replace('\\', "/");
    let clean = clean.trim_start_matches("./").trim_end_matches('/');
    if clean.starts_with('/') || clean.contains(':') {
        return Err(format!(
            "`{path}`: give a path inside the repository, such as src/main.rs"
        ));
    }
    if clean.split('/').any(|part| part == "..") {
        return Err(format!("`{path}`: `..` is not allowed"));
    }
    Ok(clean.to_owned())
}

/// `text` cut to what a tool may return, saying how to see the rest.
fn bounded(text: String, hint: &str) -> (String, bool) {
    let (text, cut_short) = cut(&text, MAX_CONTENT_CHARS);
    if cut_short {
        (format!("{text}\n... (cut; {hint})"), true)
    } else {
        (text, false)
    }
}

fn repo_property() -> Value {
    json!({"type": "string", "description": "The repository's folder. Needed only when several are granted."})
}

/// `repo.read`: a file at a commit, with line numbers.
pub struct RepoRead(Rc<Repos>);

impl Tool for RepoRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "repo.read".into(),
            description: format!(
                "Read a file of a git repository at a commit, with line numbers, without checking it \
                 out. Up to {READ_WINDOW} lines at a time: give start_line and end_line for the rest."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Inside the repository, e.g. src/main.rs."},
                    "rev": {"type": "string", "description": "Commit, branch or tag. Default: HEAD."},
                    "start_line": {"type": "integer"},
                    "end_line": {"type": "integer"},
                    "repo": repo_property()
                },
                "required": ["path"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let repo = self.0.pick(input)?;
        let sha = self.0.rev(&repo, input, "rev")?;
        let path = inside(input["path"].as_str().ok_or("`path` is required")?)?;
        let object = format!("{sha}:{path}");
        let kind = git(&repo, &["cat-file", "-t", &object])
            .map_err(|_| format!("`{path}` does not exist at {}", &sha[..12]))?;
        if kind.trim() == "tree" {
            return Err(format!("`{path}` is a folder: use repo.ls"));
        }
        let text = git(&repo, &["show", &object])?;
        if text.contains('\0') {
            return Err(format!("`{path}` is a binary file"));
        }
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let start = input["start_line"]
            .as_u64()
            .map_or(1, |n| n.max(1) as usize);
        if start > total.max(1) {
            return Err(format!("`{path}` has {total} lines"));
        }
        let end = input["end_line"]
            .as_u64()
            .map_or(start + READ_WINDOW - 1, |n| n as usize)
            .min(total)
            .min(start + READ_WINDOW * 4 - 1);
        let body = (start..=end)
            .filter_map(|n| lines.get(n - 1).map(|line| format!("{n}: {line}")))
            .collect::<Vec<_>>()
            .join("\n");
        let (content, truncated) = bounded(body, "ask for fewer lines");
        Ok(json!({
            "path": path,
            "rev": &sha[..12],
            "lines": format!("{start}-{end} of {total}"),
            "more": end < total,
            "truncated": truncated,
            "content": content,
        }))
    }
}

/// `repo.grep`: search a commit's files.
pub struct RepoGrep(Rc<Repos>);

impl Tool for RepoGrep {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "repo.grep".into(),
            description:
                "Search the files of a git repository at a commit with an extended regular \
                 expression (as `grep -E`). Returns path:line:text for each match. Narrow it with \
                 `path` (a folder or a file) when there are too many."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "A folder or file to search in. Default: everything."},
                    "rev": {"type": "string", "description": "Commit, branch or tag. Default: HEAD."},
                    "ignore_case": {"type": "boolean"},
                    "repo": repo_property()
                },
                "required": ["pattern"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let repo = self.0.pick(input)?;
        let sha = self.0.rev(&repo, input, "rev")?;
        let pattern = input["pattern"].as_str().ok_or("`pattern` is required")?;
        let mut args = vec!["grep", "-n", "-I", "-E", "--no-color"];
        if input["ignore_case"].as_bool() == Some(true) {
            args.push("-i");
        }
        args.extend(["-e", pattern, &sha, "--"]);
        let path;
        if let Some(p) = input["path"].as_str().filter(|p| !p.trim().is_empty()) {
            path = inside(p)?;
            args.push(&path);
        }
        let out = match git(&repo, &args) {
            Ok(out) => out,
            // git grep exits 1 when nothing matches, with nothing on stderr.
            Err(e) if e.trim_end().ends_with("git grep:") => String::new(),
            Err(e) => return Err(e),
        };
        let prefix = format!("{sha}:");
        let matches: Vec<&str> = out.lines().collect();
        let text = matches
            .iter()
            .map(|l| l.strip_prefix(&prefix).unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let (text, truncated) = bounded(text, "narrow the search with `path` or a longer pattern");
        Ok(json!({
            "rev": &sha[..12],
            "matches": matches.len(),
            "truncated": truncated,
            "results": if matches.is_empty() { "No matches.".to_owned() } else { text },
        }))
    }
}

/// `repo.ls`: the entries of a folder at a commit.
pub struct RepoLs(Rc<Repos>);

impl Tool for RepoLs {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "repo.ls".into(),
            description: "List a folder of a git repository at a commit; folders end with `/`."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Default: the repository's top."},
                    "rev": {"type": "string", "description": "Commit, branch or tag. Default: HEAD."},
                    "repo": repo_property()
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let repo = self.0.pick(input)?;
        let sha = self.0.rev(&repo, input, "rev")?;
        let path = match input["path"].as_str().filter(|p| !p.trim().is_empty()) {
            Some(p) => inside(p)?,
            None => String::new(),
        };
        let tree = if path.is_empty() {
            sha.clone()
        } else {
            format!("{sha}:{path}")
        };
        let out = git(&repo, &["ls-tree", &tree])
            .map_err(|_| format!("`{path}` is not a folder at {}", &sha[..12]))?;
        let entries: Vec<String> = out
            .lines()
            .filter_map(|line| {
                let (meta, name) = line.split_once('\t')?;
                // Full paths, ready for repo.read.
                let name = if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}/{name}")
                };
                Some(if meta.split_whitespace().nth(1) == Some("tree") {
                    format!("{name}/")
                } else {
                    name
                })
            })
            .collect();
        let (text, truncated) = bounded(entries.join("\n"), "list a folder below this one");
        Ok(json!({
            "path": if path.is_empty() { "." } else { &path },
            "rev": &sha[..12],
            "count": entries.len(),
            "truncated": truncated,
            "entries": text,
        }))
    }
}

/// `repo.diff`: what changed between two commits.
pub struct RepoDiff(Rc<Repos>);

impl Tool for RepoDiff {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "repo.diff".into(),
            description: "What changed in a git repository from `base` to `head`, since the commit they \
                 share (as a pull request shows it). With `files_only`, just the changed files and their \
                 added and removed lines. Narrow it with `path` for one file or folder."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "base": {"type": "string", "description": "Commit, branch or tag the change starts from, e.g. main."},
                    "head": {"type": "string", "description": "Default: HEAD."},
                    "path": {"type": "string"},
                    "files_only": {"type": "boolean"},
                    "repo": repo_property()
                },
                "required": ["base"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let repo = self.0.pick(input)?;
        let base = self.0.rev(&repo, input, "base")?;
        let head = self.0.rev(&repo, input, "head")?;
        let range = format!("{base}...{head}");
        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
        let files_only = input["files_only"].as_bool() == Some(true);
        if files_only {
            args.push("--numstat");
        }
        args.extend([range.as_str(), "--"]);
        let path;
        if let Some(p) = input["path"].as_str().filter(|p| !p.trim().is_empty()) {
            path = inside(p)?;
            args.push(&path);
        }
        let out = git(&repo, &args)?;
        let text = if files_only {
            out.lines()
                .filter_map(|line| {
                    let mut parts = line.splitn(3, '\t');
                    let (added, removed, file) = (parts.next()?, parts.next()?, parts.next()?);
                    Some(format!("{file} (+{added} -{removed})"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            out
        };
        let (text, truncated) = bounded(
            text,
            "ask for one file with `path`, or for the list with `files_only`",
        );
        Ok(json!({
            "base": &base[..12],
            "head": &head[..12],
            "truncated": truncated,
            "diff": if text.trim().is_empty() { "No changes.".to_owned() } else { text },
        }))
    }
}

/// `repo.log`: the commits that led to one.
pub struct RepoLog(Rc<Repos>);

impl Tool for RepoLog {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "repo.log".into(),
            description:
                "The latest commits of a git repository up to `rev`: short id, date, author \
                 and subject. With `path`, only the commits that changed it."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "rev": {"type": "string", "description": "Default: HEAD."},
                    "path": {"type": "string"},
                    "limit": {"type": "integer", "description": format!("Default {LOG_DEFAULT}, at most {LOG_MAX}.")},
                    "repo": repo_property()
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let repo = self.0.pick(input)?;
        let sha = self.0.rev(&repo, input, "rev")?;
        let limit = input["limit"]
            .as_u64()
            .unwrap_or(LOG_DEFAULT)
            .clamp(1, LOG_MAX)
            .to_string();
        let mut args = vec![
            "log",
            "--no-color",
            "--date=short",
            "--format=%h %ad %an: %s",
            "-n",
            &limit,
            &sha,
            "--",
        ];
        let path;
        if let Some(p) = input["path"].as_str().filter(|p| !p.trim().is_empty()) {
            path = inside(p)?;
            args.push(&path);
        }
        let out = git(&repo, &args)?;
        let (text, truncated) = bounded(out, "ask for fewer commits");
        Ok(json!({
            "rev": &sha[..12],
            "truncated": truncated,
            "commits": text.trim_end(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use habitat_core::grants::{Grants, Permission};
    use habitat_core::history::History;
    use habitat_core::{Goal, Limits};

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A repository with two commits on main and a branch with a third; the
    /// working tree is left on main with an uncommitted change.
    fn repo(dir: &Path) -> (String, String) {
        sh(dir, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "fn one() {}\nfn two() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        sh(dir, &["add", "."]);
        sh(dir, &["commit", "-q", "-m", "first"]);
        let first = sh(dir, &["rev-parse", "HEAD"]);
        sh(dir, &["switch", "-q", "-c", "feature"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            "fn one() {}\nfn two() {}\nfn three() {}\n",
        )
        .unwrap();
        sh(dir, &["commit", "-q", "-am", "add three"]);
        let feature = sh(dir, &["rev-parse", "HEAD"]);
        sh(dir, &["switch", "-q", "main"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            "fn changed_but_not_committed() {}\n",
        )
        .unwrap();
        (first, feature)
    }

    fn access(home: &Path, folders: &[&Path]) -> HostAccess {
        let root = home.join("agents");
        let mut history = History::create(
            &root,
            "reviewer",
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
        let grants_path = home.join("grants.json");
        let mut grants = Grants::open(&grants_path).unwrap();
        let permissions: Vec<Permission> = folders
            .iter()
            .map(|f| Permission::folder(f, false).unwrap())
            .collect();
        grants.grant(&mut history, &permissions, "host").unwrap();
        HostAccess {
            agent_id: history.manifest().unwrap().agent_id.0,
            grants_path,
        }
    }

    fn ctx() -> StepContext {
        StepContext {
            step: 1,
            idempotency_key: "k".into(),
            resumed: false,
        }
    }

    fn call(tools: &[Box<dyn Tool>], name: &str, input: Value) -> Result<Value, String> {
        tools
            .iter()
            .find(|t| t.spec().name == name)
            .unwrap()
            .call(&ctx(), &input)
    }

    #[test]
    fn it_reads_searches_lists_and_compares_commits_without_checking_out() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = repo(dir.path());
        let tools = tools(&access(home.path(), &[dir.path()]));
        assert_eq!(tools.len(), 5);

        let read = call(
            &tools,
            "repo.read",
            json!({"path": "src/lib.rs", "rev": "feature"}),
        )
        .unwrap();
        assert_eq!(
            read["content"],
            "1: fn one() {}\n2: fn two() {}\n3: fn three() {}"
        );
        assert_eq!(read["lines"], "1-3 of 3");
        let range = call(
            &tools,
            "repo.read",
            json!({"path": "./src/lib.rs", "rev": "feature", "start_line": 2, "end_line": 2}),
        )
        .unwrap();
        assert_eq!(range["content"], "2: fn two() {}");
        assert_eq!(range["more"], true);

        let grep = call(
            &tools,
            "repo.grep",
            json!({"pattern": "fn t[a-z]+", "rev": "feature"}),
        )
        .unwrap();
        assert_eq!(grep["matches"], 2);
        assert_eq!(
            grep["results"],
            "src/lib.rs:2:fn two() {}\nsrc/lib.rs:3:fn three() {}"
        );
        let none = call(
            &tools,
            "repo.grep",
            json!({"pattern": "nowhere", "rev": "feature"}),
        )
        .unwrap();
        assert_eq!(none["results"], "No matches.");

        let ls = call(&tools, "repo.ls", json!({})).unwrap();
        assert_eq!(ls["entries"], "README.md\nsrc/");
        let ls = call(
            &tools,
            "repo.ls",
            json!({"path": "src", "rev": &first[..8]}),
        )
        .unwrap();
        assert_eq!(ls["entries"], "src/lib.rs");

        let diff = call(
            &tools,
            "repo.diff",
            json!({"base": "main", "head": "feature"}),
        )
        .unwrap();
        let text = diff["diff"].as_str().unwrap();
        assert!(text.contains("+fn three() {}"), "{text}");
        assert!(
            !text.contains("changed_but_not_committed"),
            "only commits, not the working tree"
        );
        let files = call(
            &tools,
            "repo.diff",
            json!({"base": "main", "head": "feature", "files_only": true}),
        )
        .unwrap();
        assert_eq!(files["diff"], "src/lib.rs (+1 -0)");

        let log = call(&tools, "repo.log", json!({"rev": "feature", "path": "src"})).unwrap();
        let commits = log["commits"].as_str().unwrap();
        assert!(
            commits.contains("add three") && commits.contains("first"),
            "{commits}"
        );

        assert_eq!(
            sh(dir.path(), &["branch", "--show-current"]),
            "main",
            "nothing was checked out"
        );
        assert!(
            std::fs::read_to_string(dir.path().join("src/lib.rs"))
                .unwrap()
                .contains("changed_but_not_committed"),
            "the working tree is untouched"
        );
    }

    #[test]
    fn mistakes_are_explained_and_nothing_outside_the_repository_is_read() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        let tools = tools(&access(home.path(), &[dir.path()]));
        let err = |name: &str, input: Value| call(&tools, name, input).unwrap_err();

        assert!(err("repo.read", json!({"path": "../etc/passwd"})).contains("`..` is not allowed"));
        assert!(err("repo.read", json!({"path": "/etc/passwd"})).contains("inside the repository"));
        assert!(err("repo.read", json!({"path": "C:\\x"})).contains("inside the repository"));
        assert!(err("repo.read", json!({"path": "missing.rs"})).contains("does not exist"));
        assert!(err("repo.read", json!({"path": "src"})).contains("use repo.ls"));
        assert!(
            err("repo.read", json!({"path": "src/lib.rs", "rev": "nope"}))
                .contains("no commit `nope`")
        );
        assert!(
            err(
                "repo.grep",
                json!({"pattern": "x", "rev": "--output=/tmp/x"})
            )
            .contains("not a commit")
        );
        assert!(err("repo.ls", json!({"path": "README.md"})).contains("not a folder"));
    }

    #[test]
    fn only_granted_repositories_are_read() {
        let home = tempfile::tempdir().unwrap();
        let granted = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        repo(granted.path());
        repo(other.path());
        let plain = tempfile::tempdir().unwrap();

        // A folder that is not a repository gives no repo tools.
        assert!(tools(&access(home.path(), &[plain.path()])).is_empty());

        let home = tempfile::tempdir().unwrap();
        let tools = tools(&access(home.path(), &[granted.path()]));
        let refused = call(
            &tools,
            "repo.read",
            json!({"path": "README.md", "repo": other.path().display().to_string()}),
        )
        .unwrap_err();
        assert!(refused.contains("not allowed"), "{refused}");
        let named = call(
            &tools,
            "repo.read",
            json!({"path": "README.md", "repo": granted.path().join("src").display().to_string()}),
        )
        .unwrap();
        assert_eq!(named["content"], "1: hello");
    }
}
