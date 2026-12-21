//! The Action serializes reviews per repository. One bot-owned PR comment
//! carries the summary and a compact checkpoint across ephemeral runners.
use super::{
    github::{Pull, api},
    state::State,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PREFIX: &str = "<!-- habitat-review-state-v1 ";

#[derive(Deserialize)]
struct Comment {
    id: u64,
    body: String,
    issue_url: String,
    user: Option<User>,
}
#[derive(Deserialize)]
struct User {
    login: String,
}

impl Comment {
    fn state(&self) -> Result<Option<State>> {
        if !self
            .user
            .as_ref()
            .is_some_and(|u| u.login == "github-actions[bot]")
            || !self.body.starts_with(PREFIX)
        {
            return Ok(None);
        }
        let data = self
            .body
            .lines()
            .next()
            .unwrap_or_default()
            .strip_prefix(PREFIX)
            .and_then(|s| s.strip_suffix(" -->"))
            .ok_or("invalid Habitat Actions state marker")?;
        Ok(Some(serde_json::from_str(data)?))
    }
}

pub(super) struct Remote {
    repo: PathBuf,
    issues: String,
    number: u64,
    id: Option<u64>,
    pub message: String,
    pub manual_retry: bool,
}

impl Remote {
    pub fn load(repo: &Path, pr: &Pull) -> Result<(Self, State)> {
        let event: serde_json::Value =
            serde_json::from_slice(&fs::read(env::var("GITHUB_EVENT_PATH")?)?)?;
        let data = &event["pull_request"];
        if env::var("GITHUB_ACTIONS")? != "true"
            || env::var("GITHUB_EVENT_NAME")? != "pull_request_target"
            || !env::var("GITHUB_REPOSITORY")?.eq_ignore_ascii_case(pr.repository())
            || data["number"].as_u64() != Some(pr.number)
            || data["head"]["sha"] != pr.head
            || data["base"]["sha"] != pr.base
        {
            return Err("Actions event does not match the current PR and commits".into());
        }
        let mut remote = Self {
            repo: repo.to_owned(),
            issues: format!("repos/{}/issues", pr.repository()),
            number: pr.number,
            id: None,
            manual_retry: (event["action"] == "labeled"
                && event["label"]["name"] == "habitat-review")
                || env::var("GITHUB_RUN_ATTEMPT")
                    .ok()
                    .and_then(|n| n.parse::<u64>().ok())
                    .is_some_and(|n| n > 1),
            message: format!("Habitat is reviewing {}.", &pr.head[..8]),
        };
        let mut state = State::default();
        for comment in remote.comments(&format!("{}/comments?per_page=100", pr.number))? {
            if let Some(saved) = comment.state()? {
                if remote.id.replace(comment.id).is_some() {
                    return Err("multiple Habitat state comments for one PR".into());
                }
                state = saved;
            }
        }
        Ok((remote, state))
    }

    fn comments(&self, suffix: &str) -> Result<Vec<Comment>> {
        let pages: Vec<Vec<Comment>> = serde_json::from_value(api(
            &self.repo,
            &format!("{}/{suffix}", self.issues),
            true,
            None,
        )?)?;
        Ok(pages.into_iter().flatten().collect())
    }

    pub fn others(&self, day: &str) -> Result<Vec<State>> {
        let mut states = Vec::new();
        for c in self.comments(&format!("comments?since={day}T00:00:00Z&per_page=100"))? {
            if !c.issue_url.ends_with(&format!("/{}", self.number))
                && let Some(state) = c.state()?
            {
                states.push(state);
            }
        }
        Ok(states)
    }

    pub fn save(&mut self, state: &State) -> Result<()> {
        let data = serde_json::to_string(state)?;
        let mut body = format!("{PREFIX}{data} -->\n{}\n", self.message);
        if body.len() > 60000 {
            let mut end = 59900;
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            body.truncate(end);
            body.push_str("\n\nFull report in the workflow artifacts.");
        }
        let endpoint = match self.id {
            Some(id) => format!("{}/comments/{id}", self.issues),
            None => format!("{}/{}/comments", self.issues, self.number),
        };
        let response = api(
            &self.repo,
            &endpoint,
            false,
            Some((
                if self.id.is_some() { "PATCH" } else { "POST" },
                &json!({"body":body}),
            )),
        )?;
        if response["user"]["login"] != "github-actions[bot]" {
            return Err("use the workflow GITHUB_TOKEN for Actions state".into());
        }
        self.id = Some(
            response["id"]
                .as_u64()
                .ok_or("missing Actions comment ID")?,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_read_bot_state_and_reject_malformed_records() {
        let mut comment = Comment {
            id: 1,
            body: format!("{PREFIX}oops -->"),
            issue_url: String::new(),
            user: Some(User {
                login: "someone".into(),
            }),
        };
        assert!(comment.state().unwrap().is_none());
        comment.user = Some(User {
            login: "github-actions[bot]".into(),
        });
        assert!(comment.state().is_err());
        comment.body = format!(
            "{PREFIX}{} -->\nsummary",
            serde_json::to_string(&State::default()).unwrap()
        );
        assert!(comment.state().unwrap().is_some());
    }
}
