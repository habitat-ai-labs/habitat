//! Durable review progress. A checkpoint describes exactly one successful diff.
use super::{git, github::Pull};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_digest: Option<String>,
    #[serde(default)]
    pub incomplete_runs: u32,
    #[serde(default)]
    usage: Usage,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    receipts: std::collections::BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    base: String,
    head: String,
    since: String,
    settings: String,
}

pub(super) struct Store {
    path: PathBuf,
    pub remote: Option<super::actions::Remote>,
    _lock: File,
    pub state: State,
}

impl Store {
    pub fn open(root: &Path, pr: &Pull, ci: Option<&Path>) -> Result<Self> {
        let folder = root
            .parent()
            .ok_or("no Habitat home")?
            .join("reviews")
            .join(pr.repository().to_ascii_lowercase());
        fs::create_dir_all(&folder)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(folder.join("review.lock"))?;
        lock.try_lock()
            .map_err(|e| format!("cannot lock review state for this repository: {e}"))?;
        let path = folder.join(format!("{}.json", pr.number));
        if let Some(repo) = ci {
            let (remote, state) = super::actions::Remote::load(repo, pr)?;
            return Ok(Self {
                path,
                _lock: lock,
                state,
                remote: Some(remote),
            });
        }
        let state = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path,
            remote: None,
            _lock: lock,
            state,
        })
    }

    pub fn save(&mut self) -> Result<()> {
        if let Some(remote) = &mut self.remote {
            return remote.save(&self.state);
        }
        let tmp = self.path.with_extension("tmp");
        let mut file = File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(&self.state)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, &self.path)?;
        Ok(())
    }
}

impl State {
    pub fn reviewed(&self, pr: &Pull, settings: &str) -> bool {
        self.checkpoint
            .as_ref()
            .is_some_and(|c| c.head == pr.head && c.base == pr.base && c.settings == settings)
    }

    pub fn start(&self, repo: &Path, pr: &Pull, settings: &str, merge_base: &str) -> String {
        let Some(c) = &self.checkpoint else {
            return merge_base.to_owned();
        };
        if c.base != pr.base || c.settings != settings {
            return merge_base.to_owned();
        }
        // A preview followed by --post must resume the very same diff.
        let prior = if c.head == pr.head { &c.since } else { &c.head };
        if prior.len() == 40
            && prior.bytes().all(|b| b.is_ascii_hexdigit())
            && git(repo, &["merge-base", "--is-ancestor", merge_base, prior]).is_ok()
            && git(repo, &["merge-base", "--is-ancestor", prior, &pr.head]).is_ok()
        {
            return prior.clone();
        }
        merge_base.to_owned()
    }

    pub fn advance(&mut self, pr: &Pull, since: String, settings: String) {
        self.checkpoint = Some(Checkpoint {
            base: pr.base.clone(),
            head: pr.head.clone(),
            since,
            settings,
        });
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limits {
    per_review_usd: Option<f64>,
    per_pr_usd: Option<f64>,
    per_author_daily_usd: Option<f64>,
    per_repo_daily_usd: Option<f64>,
}

impl Limits {
    pub fn budget(&self, requested: f64) -> Result<f64> {
        for value in [
            Some(requested),
            self.per_review_usd,
            self.per_pr_usd,
            self.per_author_daily_usd,
            self.per_repo_daily_usd,
        ]
        .into_iter()
        .flatten()
        {
            if !value.is_finite() || !(0.000001..=1_000_000.0).contains(&value) {
                return Err(
                    "review budgets and limits must be between 0.000001 and 1000000 USD".into(),
                );
            }
        }
        Ok(requested.min(self.per_review_usd.unwrap_or(requested)))
    }
    pub fn cumulative(&self) -> bool {
        self.per_pr_usd.is_some()
            || self.per_repo_daily_usd.is_some()
            || self.per_author_daily_usd.is_some()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Usage {
    author: u64,
    day: String,
    today: u64,
    lifetime: u64,
}

#[derive(Default)]
pub(super) struct Daily {
    repo: u64,
    author: u64,
}

impl Daily {
    fn include(&mut self, usage: &Usage, day: &str, author: u64) {
        if usage.day == day {
            self.repo = self.repo.saturating_add(usage.today);
            if usage.author == author {
                self.author = self.author.saturating_add(usage.today);
            }
        }
    }
}

fn micros(value: f64) -> u64 {
    (value * 1_000_000.0).round() as u64
}

pub(super) struct Reservation {
    previous: u64,
    held: u64,
}

impl State {
    fn reserve(
        &mut self,
        limits: &Limits,
        other: &Daily,
        author: u64,
        day: &str,
        requested: f64,
        previous: u64,
    ) -> Result<Reservation> {
        let held = micros(requested).saturating_sub(previous);
        let usage = &mut self.usage;
        if usage.author != 0 && usage.author != author {
            return Err("PR author changed in stored usage".into());
        }
        let today = if usage.day == day { usage.today } else { 0 };
        for (key, limit, used) in [
            ("per_pr_usd", limits.per_pr_usd, usage.lifetime),
            (
                "per_repo_daily_usd",
                limits.per_repo_daily_usd,
                other.repo.saturating_add(today),
            ),
            (
                "per_author_daily_usd",
                limits.per_author_daily_usd,
                other.author.saturating_add(today),
            ),
        ] {
            if let Some(cap) = limit
                && held > micros(cap).saturating_sub(used)
            {
                return Err(format!("review budget cap {key} ({cap} USD) would be exceeded; lower --budget or wait for a reset").into());
            }
        }
        usage.author = author;
        usage.day = day.to_owned();
        usage.today = today.saturating_add(held);
        usage.lifetime = usage.lifetime.saturating_add(held);
        Ok(Reservation { previous, held })
    }

    fn settle(&mut self, reservation: Reservation, spent: f64) {
        let actual = micros(spent).saturating_sub(reservation.previous);
        for value in [&mut self.usage.today, &mut self.usage.lifetime] {
            *value = value
                .saturating_sub(reservation.held)
                .saturating_add(actual);
        }
    }
}

impl Store {
    fn others(&self, day: &str, author: u64) -> Result<Daily> {
        let mut other = Daily::default();
        if let Some(remote) = &self.remote {
            for state in remote.others(day)? {
                other.include(&state.usage, day, author);
            }
            return Ok(other);
        }
        for item in fs::read_dir(self.path.parent().unwrap())? {
            let path = item?.path();
            if path != self.path && path.extension().is_some_and(|e| e == "json") {
                let state: State = serde_json::from_slice(&fs::read(path)?)?;
                other.include(&state.usage, day, author);
            }
        }
        Ok(other)
    }

    pub fn reserve(
        &mut self,
        limits: &Limits,
        pr: &Pull,
        total: f64,
        name: &str,
        cached: bool,
    ) -> Result<Reservation> {
        let day = time::OffsetDateTime::now_utc().date().to_string();
        let author = pr
            .author
            .ok_or("missing GitHub PR author ID for budget tracking")?;
        let other = self.others(&day, author)?;
        let previous = if cached {
            self.state.receipts.get(name).copied().unwrap_or_default()
        } else {
            0
        };
        let ticket = self
            .state
            .reserve(limits, &other, author, &day, total, previous)?;
        self.save()?;
        Ok(ticket)
    }

    pub fn settle(
        &mut self,
        ticket: Reservation,
        name: &str,
        spent: f64,
        complete: bool,
    ) -> Result<()> {
        self.state.settle(ticket, spent);
        // Finished agents replay without calling a model. Partial runs may still spend.
        let paid = if complete { u64::MAX } else { micros(spent) };
        if self.remote.is_none() {
            self.state.receipts.insert(name.to_owned(), paid);
        } else if let Some(remote) = &mut self.remote {
            remote.message = format!(
                "Habitat finished processing ({spent:.4} USD). Report publication pending."
            );
        }
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservations_cover_parallel_costs_and_reset_only_daily_usage() {
        let limits = Limits {
            per_pr_usd: Some(1.0),
            per_author_daily_usd: Some(0.8),
            per_repo_daily_usd: Some(1.2),
            per_review_usd: Some(0.6),
        };
        assert_eq!(limits.budget(2.0).unwrap(), 0.6);
        assert!(limits.budget(f64::NAN).is_err());
        let mut state = State::default();
        let other = Daily::default();
        let ticket = state.reserve(&limits, &other, 1, "today", 0.6, 0).unwrap();
        assert!(state.reserve(&limits, &other, 1, "today", 0.3, 0).is_err());
        state.settle(ticket, 0.25);
        let mut same = Daily::default();
        same.include(&state.usage, "today", 1);
        let mut different = Daily::default();
        different.include(&state.usage, "today", 2);
        let mut next = State::default();
        assert!(next.reserve(&limits, &same, 1, "today", 0.6, 0).is_err());
        assert!(
            next.reserve(&limits, &different, 2, "today", 0.6, 0)
                .is_ok()
        );
        assert!(
            state
                .reserve(
                    &limits,
                    &Daily {
                        author: 0,
                        repo: 1_100_000
                    },
                    1,
                    "today",
                    0.2,
                    0
                )
                .is_err()
        );
        assert!(
            state
                .reserve(&limits, &other, 1, "tomorrow", 0.6, 0)
                .is_ok()
        );
        assert!(state.reserve(&limits, &other, 1, "later", 0.16, 0).is_err());
        assert!(
            state
                .reserve(&limits, &other, 1, "later", 0.6, u64::MAX)
                .is_ok()
        );
    }
}
