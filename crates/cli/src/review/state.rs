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
    _lock: File,
    pub state: State,
}

impl Store {
    pub fn open(root: &Path, pr: &Pull) -> Result<Self> {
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
        let state = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path,
            _lock: lock,
            state,
        })
    }

    pub fn save(&self) -> Result<()> {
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
