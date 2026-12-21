//! Reserve extensions under the parent's run lock before waking children.
use super::{History, Role, history, tree};
use habitat_core::LogEntry;
use habitat_runtime::agent::ReviewProgress;
use serde::Deserialize;
use std::{error::Error, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    strategy: String,
    pub pause_after_incomplete: Option<u32>,
    initial_per_agent_usd: f64,
    extension_usd: f64,
    reserve_verifier_usd: f64,
    reserve_fixer_usd: f64,
}

pub(super) struct Pool {
    pub initial: f64,
    extension: f64,
    ceiling: f64,
}

impl Policy {
    pub fn allocate(
        &self,
        total: f64,
        count: usize,
        verify: bool,
        fix: bool,
        generate: bool,
    ) -> Result<Pool> {
        let config = ".habitat/review/review.toml";
        if self.strategy != "adaptive" {
            return Err(format!("set budget.strategy to 'adaptive' in {config}").into());
        }
        for (key, value, minimum) in [
            (
                "initial_per_agent_usd",
                self.initial_per_agent_usd,
                0.000001,
            ),
            ("extension_usd", self.extension_usd, 0.000001),
            ("reserve_verifier_usd", self.reserve_verifier_usd, 0.0),
            ("reserve_fixer_usd", self.reserve_fixer_usd, 0.0),
        ] {
            if !value.is_finite() || value < minimum {
                return Err(format!(
                    "set budget.{key} in {config} to a finite amount of at least {minimum} USD"
                )
                .into());
            }
        }
        if self.pause_after_incomplete == Some(0) {
            return Err(format!(
                "set budget.pause_after_incomplete in {config} to a positive integer or omit it"
            )
            .into());
        }
        if count == 0 {
            return Err(format!(
                "no reviewers selected: enable at least one [[reviewers]] entry in {config}"
            )
            .into());
        }
        // Scale reserves down together when a caller requests a tiny review.
        let reserve = if verify {
            self.reserve_verifier_usd
        } else {
            0.0
        } + if fix { self.reserve_fixer_usd } else { 0.0 }
            + if generate {
                self.reserve_fixer_usd
            } else {
                0.0
            };
        let ceiling = total - reserve.min(total * 0.5);
        Ok(Pool {
            initial: self.initial_per_agent_usd.min(ceiling / count as f64),
            extension: self.extension_usd,
            ceiling,
        })
    }
}

fn reserved(records: &[history::Record], name: &str) -> f64 {
    records
        .iter()
        .map(|r| match &r.entry {
            LogEntry::Spawned {
                child, budget_usd, ..
            } if child == name => *budget_usd,
            LogEntry::ChildBudget { child, added_usd } if child == name => *added_usd,
            _ => 0.0,
        })
        .sum()
}

/// Charge the provider's last answer even when this child never finishes.
pub(super) fn account(parent: &mut History, name: &str, amount: f64) -> Result<()> {
    let added_usd = amount - reserved(&parent.records()?, name);
    if added_usd > 1e-9 {
        parent.append(LogEntry::ChildBudget {
            child: name.into(),
            added_usd,
        })?;
    }
    Ok(())
}

fn progressed(records: &[history::Record]) -> bool {
    let mut progress = ReviewProgress::default();
    let mut fresh = false;
    for r in records {
        match &r.entry {
            LogEntry::Limits { .. } => fresh = false,
            LogEntry::ToolCall { tool, result, .. } => fresh |= progress.observe(tool, result),
            _ => {}
        }
    }
    fresh && !progress.stalled()
}

impl Pool {
    pub fn extend(&self, root: &Path, parent: &mut History, roles: &[Role]) -> Result<()> {
        // Bound process restarts even for very cheap models.
        for _ in 0..4 {
            let mut pending = vec![];
            for role in roles {
                let result = tree::collect(root, parent, &role.name)?;
                account(parent, &role.name, result.spent_usd)?;
                if result.ended || result.spent_usd + 1e-9 < result.budget_usd {
                    continue;
                }
                let child = History::open(root, &role.name)?;
                if child
                    .manifest()?
                    .halt
                    .is_some_and(|h| h.reason.contains("budget"))
                    && progressed(&child.records()?)
                {
                    pending.push(role);
                }
            }
            if pending.is_empty() {
                break;
            }
            let available = self.ceiling - history::set_aside_usd(&parent.records()?);
            let grant = self.extension.min(available / pending.len() as f64);
            if grant < 0.000001 {
                break;
            }
            let mut next = vec![];
            for role in pending {
                let mut child = History::open(root, &role.name)?;
                let _guard = crate::lock_run(&child)?;
                let mut limits = child.manifest()?.limits;
                limits.budget_usd = reserved(&parent.records()?, &role.name) + grant;
                account(parent, &role.name, limits.budget_usd)?;
                child.set_limits(limits)?;
                child.recovered()?;
                println!(
                    "  {}: extended review budget by {grant:.4} USD after new evidence",
                    role.role
                );
                next.push(role);
            }
            super::launch_roles(root, parent, next, "continued reviewers")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            strategy: "adaptive".into(),
            pause_after_incomplete: None,
            initial_per_agent_usd: 0.08,
            extension_usd: 0.04,
            reserve_verifier_usd: 0.08,
            reserve_fixer_usd: 0.06,
        }
    }

    #[test]
    fn errors_identify_the_setting_and_the_required_value() {
        for (invalid, key, remedy) in [
            (
                Policy {
                    strategy: "auto".into(),
                    ..policy()
                },
                "strategy",
                "'adaptive'",
            ),
            (
                Policy {
                    initial_per_agent_usd: 0.0,
                    ..policy()
                },
                "initial_per_agent_usd",
                "0.000001",
            ),
            (
                Policy {
                    extension_usd: f64::NAN,
                    ..policy()
                },
                "extension_usd",
                "0.000001",
            ),
            (
                Policy {
                    reserve_verifier_usd: -0.1,
                    ..policy()
                },
                "reserve_verifier_usd",
                "at least 0",
            ),
            (
                Policy {
                    reserve_fixer_usd: f64::INFINITY,
                    ..policy()
                },
                "reserve_fixer_usd",
                "finite",
            ),
            (
                Policy {
                    pause_after_incomplete: Some(0),
                    ..policy()
                },
                "pause_after_incomplete",
                "positive integer",
            ),
        ] {
            let msg = invalid
                .allocate(0.5, 3, true, true, false)
                .err()
                .unwrap()
                .to_string();
            assert!(
                msg.contains(&format!("budget.{key}"))
                    && msg.contains(remedy)
                    && msg.contains("review.toml"),
                "{msg}"
            );
        }
    }

    #[test]
    fn limits_pool_and_preserves_follow_up_budget() {
        let policy = policy();
        let pool = policy.allocate(0.50, 3, true, true, false).unwrap();
        assert_eq!(pool.initial, 0.08);
        assert!((pool.ceiling - 0.36).abs() < 1e-9);
        let small = policy.allocate(0.1, 9, true, true, true).unwrap();
        assert!((small.initial * 9.0 - 0.05).abs() < 1e-9);
        assert!(policy.allocate(0.5, 0, true, true, false).is_err());
    }
}
