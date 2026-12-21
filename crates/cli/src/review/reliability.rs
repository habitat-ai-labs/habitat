use super::{
    AgentReport, Candidate, Finding, Role, Summary, Verdict, git, read_findings, read_verdicts,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::ExitCode;

#[derive(PartialEq, Eq)]
pub(super) enum Status {
    Complete,
    Partial,
    Failed,
}

impl Status {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }

    pub(super) fn exit_code(&self) -> ExitCode {
        match self {
            Self::Complete => ExitCode::SUCCESS,
            Self::Partial => ExitCode::from(3),
            Self::Failed => ExitCode::FAILURE,
        }
    }
}

impl AgentReport {
    pub(super) fn completed(&self) -> bool {
        self.outcome == "Goal met"
    }
}

impl Role {
    pub(super) fn unfunded(&self) -> AgentReport {
        AgentReport {
            name: self.name.clone(),
            role: self.role.clone(),
            mind: self.mind.clone(),
            outcome: "skipped: no budget left".into(),
            summary: None,
            spent_usd: 0.0,
            seconds: 0,
        }
    }
}

impl Summary {
    pub(super) fn coverage(&self) -> (usize, usize) {
        let reviewers = self
            .agents
            .iter()
            .filter(|a| !matches!(a.role.as_str(), "verifier" | "fixer" | "regression"));
        (
            reviewers.clone().filter(|a| a.completed()).count(),
            reviewers.count(),
        )
    }

    pub(super) fn status(&self) -> Status {
        if self.coverage().0 == 0 && self.candidates.is_empty() {
            Status::Failed
        } else if self.agents.iter().any(|a| !a.completed())
            || self
                .regressions
                .iter()
                .any(super::regression::Case::incomplete)
            || self.unit.as_ref().is_some_and(|e| e.incomplete())
        {
            Status::Partial
        } else {
            Status::Complete
        }
    }
}

// A reviewer may cite an unchanged caller. Resolve against the immutable
// head tree, never the working directory. Reject the whole invalid export.
pub(super) fn checked_findings(
    text: &str,
    repo: &Path,
    head: &str,
    lengths: &mut HashMap<String, u64>,
) -> Result<Vec<Finding>, String> {
    let findings = read_findings(text)?;
    for (i, f) in findings.iter().enumerate() {
        if f.line_start == 0
            || f.line_start > f.line_end
            || f.file
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || [&f.rule, &f.title, &f.what, &f.why]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return Err(format!(
                "finding {} has an invalid range, path or empty text",
                i + 1
            ));
        }
        let count = match lengths.get(&f.file) {
            Some(n) => *n,
            None => {
                let blob = git(repo, &["cat-file", "blob", &format!("{head}:{}", f.file)])
                    .map_err(|_| format!("finding {} references a missing file at head", i + 1))?;
                if blob.contains('\0') {
                    return Err(format!("finding {} references a binary file", i + 1));
                }
                let n = blob.lines().count() as u64;
                lengths.insert(f.file.clone(), n);
                n
            }
        };
        if f.line_end > count {
            return Err(format!(
                "finding {} ends at line {} but the file has {count} lines",
                i + 1,
                f.line_end
            ));
        }
    }
    Ok(findings)
}

pub(super) fn exact_ids<'a, 'b>(
    expected: impl Iterator<Item = &'a str>,
    actual: impl Iterator<Item = &'b str>,
) -> Result<(), String> {
    let mut pending: HashSet<_> = expected.collect();
    for id in actual {
        if !pending.remove(id) {
            return Err("unknown or repeated finding ID".into());
        }
    }
    if !pending.is_empty() {
        return Err(format!("{} missing finding ID(s)", pending.len()));
    }
    Ok(())
}

pub(super) fn checked_verdicts(
    text: &str,
    candidates: &[Candidate],
) -> Result<Vec<Verdict>, String> {
    let list = read_verdicts(text)?;
    exact_ids(
        candidates.iter().map(|c| c.id.as_str()),
        list.iter().map(|v| v.id.as_str()),
    )?;
    for v in &list {
        if v.reason.trim().is_empty() {
            return Err(format!("empty reason for {}", v.id));
        }
        if let Some(id) = &v.duplicate_of
            && (v.keep || !list.iter().any(|other| other.keep && other.id == *id))
        {
            return Err(format!("invalid duplicate reference for {}", v.id));
        }
    }
    Ok(list)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_id_must_occur_once_across_fixes_and_skips() {
        for actual in [vec!["F1"], vec!["F1", "F1"], vec!["F1", "F3"]] {
            assert!(exact_ids(["F1", "F2"].into_iter(), actual.into_iter()).is_err());
        }
        assert!(exact_ids(["F1", "F2"].into_iter(), ["F2", "F1"].into_iter()).is_ok());
    }

    #[test]
    fn duplicates_must_point_to_a_kept_candidate() {
        let candidates = ["F1", "F2"].map(|id| Candidate {
            id: id.into(),
            found_by: vec![],
            finding: serde_json::from_value(json!({
                "rule":"bug","title":"test","what":"x","why":"y","severity":"high",
                "file":"x","line_start":1,"line_end":1
            }))
            .unwrap(),
        });
        let verdicts = |keep, target: &str| {
            json!({"verdicts":[
                {"id":"F1", "keep":keep,"severity":"high","reason":"test"},
                {"id":"F2", "keep":false,"severity":"high","reason":"same","duplicate_of":target}
            ]})
            .to_string()
        };
        assert!(checked_verdicts(&verdicts(true, "F1"), &candidates).is_ok());
        for (keep, target) in [(false, "F1"), (true, "F2"), (true, "F3")] {
            assert!(checked_verdicts(&verdicts(keep, target), &candidates).is_err());
        }
    }
}
