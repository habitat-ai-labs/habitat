//! GitHub transport lives outside the model loop. Only an explicit --post writes.
use super::{Summary, commit, git};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
struct Revision {
    sha: String,
}

#[derive(Deserialize)]
struct Author {
    id: u64,
}

#[derive(Deserialize)]
struct Metadata {
    user: Option<Author>,
    base: Revision,
    head: Revision,
    state: String,
}

pub(super) struct Pull {
    endpoint: String,
    pub number: u64,
    pub author: Option<u64>,
    pub base: String,
    pub head: String,
}

fn slug(remote: &str) -> Result<&str> {
    let path = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| remote.strip_prefix(prefix))
    .ok_or("--pr needs a github.com origin (HTTPS or SSH)")?
    .trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.split('/').count() != 2
        || path.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err("invalid owner/repository in origin".into());
    }
    Ok(path)
}

pub(super) fn api(
    repo: &Path,
    endpoint: &str,
    pages: bool,
    post: Option<(&str, &Value)>,
) -> Result<Value> {
    let mut cmd = Command::new("gh");
    cmd.current_dir(repo)
        .args(["api", "--hostname", "github.com", endpoint])
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if pages {
        cmd.args(["--paginate", "--slurp"]);
    }
    if let Some((method, _)) = post {
        cmd.args(["-X", method, "--input", "-"])
            .stdin(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not run GitHub CLI (gh): {e}"))?;
    let write = if let Some((_, data)) = post {
        child
            .stdin
            .take()
            .ok_or("missing gh input")?
            .write_all(&serde_json::to_vec(data)?)
    } else {
        Ok(())
    };
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(format!(
            "gh api {endpoint}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    write?;
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn metadata(data: Value) -> Result<Metadata> {
    let info: Metadata = serde_json::from_value(data)?;
    for sha in [&info.base.sha, &info.head.sha] {
        if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid commit SHA from GitHub".into());
        }
    }
    Ok(info)
}

impl Pull {
    pub fn repository(&self) -> &str {
        self.endpoint
            .trim_start_matches("repos/")
            .rsplit_once("/pulls/")
            .unwrap()
            .0
    }

    pub fn resolve(repo: &Path, number: u64) -> Result<Self> {
        let remote = git(repo, &["remote", "get-url", "origin"])?;
        let endpoint = format!("repos/{}/pulls/{number}", slug(remote.trim())?);
        let info = metadata(api(repo, &endpoint, false, None)?)?;
        for sha in [&info.base.sha, &info.head.sha] {
            if commit(repo, sha).is_err() {
                git(
                    repo,
                    &[
                        "fetch",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-recurse-submodules",
                        "origin",
                        sha,
                    ],
                )
                .map_err(|e| format!("cannot fetch PR commit {sha}: {e}"))?;
                commit(repo, sha)?;
            }
        }
        println!("Reviewing {endpoint}");
        Ok(Self {
            endpoint,
            number,
            author: info.user.map(|a| a.id),
            base: info.base.sha,
            head: info.head.sha,
        })
    }

    pub fn report(
        &self,
        repo: &Path,
        since: &str,
        summary: &Summary,
        out: &Path,
        post: bool,
    ) -> Result<()> {
        let mut comments = inline(repo, since, summary)?;
        let mut payload = json!({"event":"COMMENT","commit_id":self.head,"comments":comments});
        if let Some(unit) = &summary.unit {
            payload["body"] = json!(format!(
                "**Habitat - Repository tests**\n\n{}",
                unit.description()
            ));
        }
        let preview = out.join("github-review.json");
        std::fs::write(&preview, serde_json::to_vec_pretty(&payload)?)?;
        println!(
            "GitHub preview: {} ({} eligible comments)",
            preview.display(),
            comments.len()
        );
        if !post {
            return Ok(());
        }
        if summary.status() != super::reliability::Status::Complete {
            println!("Skipping publication: review is incomplete.");
            return Ok(());
        }
        if comments.is_empty() {
            return Ok(());
        }
        let existing = api(
            repo,
            &format!("{}/comments?per_page=100", self.endpoint),
            true,
            None,
        )?;
        remove_existing(&mut comments, existing)?;
        if comments.is_empty() {
            println!("No new inline comments.");
            return Ok(());
        }
        let current = metadata(api(repo, &self.endpoint, false, None)?)?;
        self.check_current(&current)?;
        payload["comments"] = json!(comments);
        let response = api(
            repo,
            &format!("{}/reviews", self.endpoint),
            false,
            Some(("POST", &payload)),
        )?;
        println!(
            "Posted {} inline comment(s). {}",
            comments.len(),
            response["html_url"].as_str().unwrap_or("")
        );
        Ok(())
    }

    fn check_current(&self, current: &Metadata) -> Result<()> {
        if current.state != "open" || self.head != current.head.sha || self.base != current.base.sha
        {
            return Err("pull request closed or changed; run the review again".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Existing {
    path: String,
    line: Option<u64>,
    side: Option<String>,
    body: String,
}

fn remove_existing(comments: &mut Vec<Value>, pages: Value) -> Result<()> {
    let pages: Vec<Vec<Existing>> = serde_json::from_value(pages)?;
    let existing: HashSet<_> = pages
        .into_iter()
        .flatten()
        .filter_map(|c| {
            if c.side.as_deref() != Some("RIGHT") {
                return None;
            }
            Some((c.path, c.line?, identity(&c.body)))
        })
        .collect();
    comments.retain(|c| {
        !existing.contains(&(
            c["path"].as_str().unwrap_or_default().to_owned(),
            c["line"].as_u64().unwrap_or_default(),
            identity(c["body"].as_str().unwrap_or_default()),
        ))
    });
    Ok(())
}

fn identity(body: &str) -> String {
    body.lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

// Use zero-context hunks so unchanged callers stay in the report only.
fn ranges(diff: &str) -> Vec<std::ops::Range<u64>> {
    diff.lines()
        .filter_map(|line| {
            let field = line
                .strip_prefix("@@ -")?
                .split_whitespace()
                .nth(1)?
                .strip_prefix('+')?;
            let (start, count) = field.split_once(',').unwrap_or((field, "1"));
            let start = start.parse::<u64>().ok()?;
            let end = start.checked_add(count.parse().ok()?)?;
            (end > start).then_some(start..end)
        })
        .collect()
}

// Only translate an entire, checked one-line replacement. Never turn free-form
// advice or a fragment of a multi-file fix into an applicable suggestion.
fn replacement<'a>(patch: &'a str, path: &str, line: u64) -> Option<&'a str> {
    let mut lines = patch.lines();
    let header = lines.find(|l| l.starts_with("--- "))?;
    if header.trim_end() != format!("--- a/{path}")
        || lines.next()?.trim_end() != format!("+++ b/{path}")
    {
        return None;
    }
    let mut pos = lines
        .next()?
        .strip_prefix("@@ -")?
        .split([',', ' '])
        .next()?
        .parse::<u64>()
        .ok()?;
    let mut change = None;
    while let Some(row) = lines.next() {
        if row.starts_with(' ') {
            pos = pos.checked_add(1)?;
        } else if row.starts_with('-') && pos == line && change.is_none() {
            let new = lines.next()?.strip_prefix('+')?;
            if new.contains("```") || new.is_empty() {
                return None;
            }
            change = Some(new);
        } else {
            return None;
        }
    }
    change
}

fn append_verification(
    body: &mut String,
    case: Option<&super::regression::Case>,
    suggestion: Option<&str>,
) {
    if let Some(case) = case {
        body.push_str("\n\n**Regression test** - ");
        body.push_str(&case.description());
        if case.incomplete() {
            return;
        }
    }
    if let Some(new) = suggestion {
        body.push_str(&format!("\n\n```suggestion\n{new}\n```"));
    }
}

fn inline(repo: &Path, since: &str, summary: &Summary) -> Result<Vec<Value>> {
    let mut changed = HashMap::new();
    let mut comments = Vec::new();
    let mut seen = HashSet::new();
    for j in summary.shown() {
        if j.verdict.is_none() {
            continue;
        }
        let f = &j.candidate.finding;
        let hunks = match changed.entry(&f.file) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let diff = git(
                    repo,
                    &[
                        "--literal-pathspecs",
                        "diff",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--unified=0",
                        "--inter-hunk-context=0",
                        since,
                        &summary.head_sha,
                        "--",
                        &f.file,
                    ],
                )?;
                e.insert(ranges(&diff))
            }
        };
        let Some(line) = hunks.iter().find_map(|h| {
            let line = f.line_start.max(h.start);
            (line <= f.line_end && h.contains(&line)).then_some(line)
        }) else {
            continue;
        };
        let clean = |s: &str| {
            s.replace(['\r', '\n'], " ")
                .replace("```", "'''")
                .replace('@', "@\u{200b}")
        };
        let mut body = format!(
            "**Habitat - {}** {}\n\n**{}** - {}\n\n{}",
            clean(&f.rule),
            clean(&f.title),
            j.severity,
            clean(&f.what),
            clean(&f.why)
        );
        if !seen.insert((&f.file, line, identity(&body))) {
            continue;
        }
        let case = summary
            .regressions
            .iter()
            .find(|case| case.id == j.candidate.id);
        let suggestion = summary
            .fixes
            .iter()
            .find(|fix| fix.id == j.candidate.id && fix.problem.is_none())
            .and_then(|fix| fix.patch.as_deref())
            .and_then(|patch| replacement(patch, &f.file, line));
        append_verification(&mut body, case, suggestion);
        if body.len() <= 60000 {
            comments.push(json!({"path":f.file,"line":line,"side":"RIGHT","body":body}));
        }
    }
    Ok(comments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_must_identify_one_github_repository() {
        for url in [
            "https://github.com/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@github.com/a/b",
        ] {
            assert_eq!(slug(url).unwrap(), "a/b");
        }
        for url in [
            "git@other:a/b",
            "https://github.com/a/../b",
            "https://github.com/a/b?x",
            "https://github.com/a/..",
        ] {
            assert!(slug(url).is_err());
        }
    }

    #[test]
    fn new_lines_only() {
        let patch = "@@ -0,0 +1,2 @@\n+a\n+b\n@@ -6 +8,0 @@\n-old\n@@ -8 +9 @@ fn foo\n-old\n+new";
        assert_eq!(ranges(patch), vec![1..3, 9..10]);
    }

    #[test]
    fn suggestions_are_whole_single_line_replacements() {
        let patch =
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -4,3 +4,3 @@\n before\n-a\n+   b\n after\n";
        assert_eq!(replacement(patch, "x", 5), Some("   b"));
        assert_eq!(replacement(patch, "x", 4), None);
        assert_eq!(replacement(patch, "y", 5), None);
        assert_eq!(replacement(&patch.repeat(2), "x", 5), None);
        assert_eq!(replacement(&patch.replace("+   b", "+b\n+c"), "x", 5), None);
        assert_eq!(replacement(&patch.replace("+   b", "+```"), "x", 5), None);
    }

    #[test]
    fn evidence_is_scoped_to_the_individual_fix_and_keeps_comment_identity() {
        use super::super::{regression::Case, unit::Evidence};
        let title = "**Habitat - R1** Price";
        for (outcome, expected, suggest) in [
            (
                "failed_then_passed",
                "same test passed with this fix alone",
                true,
            ),
            ("failed", "No individual fix was tested", false),
            ("passed_both", "did not reproduce the bug", true),
            ("passed", "No individual fix was tested", false),
            ("failed_both", "failed both", false),
            ("regression", "failed with this fix alone", false),
            ("error", "inconclusive", false),
        ] {
            let case = Case {
                id: "F1".into(),
                source: "private source".into(),
                reason: "private reason @team".into(),
                evidence: Some(Evidence::fixture(outcome)),
            };
            let mut body = title.to_owned();
            let replacement = (!matches!(outcome, "failed" | "passed")).then_some("return 1");
            append_verification(&mut body, Some(&case), replacement);
            assert_eq!(identity(&body), identity(title));
            assert!(body.contains(expected), "{body}");
            assert_eq!(body.contains("```suggestion"), suggest, "{body}");
            assert!(!body.contains("combined") && !body.contains("private"));
        }
        let suite = Evidence::fixture("failed_then_passed");
        assert!(suite.description().contains("combined patch"));
        let mut body = title.to_owned();
        append_verification(&mut body, None, Some("return 1"));
        assert!(!body.contains("Regression test"));
        assert!(body.contains("```suggestion"));
    }

    #[test]
    fn refuse_to_post_after_a_push_or_close() {
        let pull = Pull {
            endpoint: "".into(),
            number: 1,
            author: None,
            base: "a".repeat(40),
            head: "b".repeat(40),
        };
        let mut current =
            metadata(json!({"base":{"sha":pull.base},"head":{"sha":pull.head},"state":"open"}))
                .unwrap();
        assert!(pull.check_current(&current).is_ok());
        current.state = "closed".into();
        assert!(pull.check_current(&current).is_err());
        current.state = "open".into();
        current.base.sha = "c".repeat(40);
        assert!(pull.check_current(&current).is_err());
        current.base.sha.clone_from(&pull.base);
        current.head.sha = "d".repeat(40);
        assert!(pull.check_current(&current).is_err());
    }

    #[test]
    fn keep_distinct_comments_even_on_the_same_line() {
        let first = json!({"path":"x","line":5,"side":"RIGHT","body":"Title\nreason"});
        let second = json!({"path":"x","line":5,"side":"RIGHT","body":"Another"});
        let mut comments = vec![first.clone(), second.clone()];
        remove_existing(
            &mut comments,
            json!([[{"path":"x","line":null,"side":"RIGHT","body":"Another"}],[first]]),
        )
        .unwrap();
        assert_eq!(comments, vec![second]);
    }
}
