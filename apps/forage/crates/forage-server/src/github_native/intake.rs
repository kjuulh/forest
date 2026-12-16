use std::convert::Infallible;
use std::num::NonZeroU64;

use forage_core::integrations::github_pr::{CommitSha, RepositoryTarget};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "lane", rename_all = "snake_case")]
pub(super) enum Intent {
    Push { sha: String },
    Preview { number: NonZeroU64, head: String },
}

/// The signed body's `sender`: who caused the delivery, not who wrote the commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Actor {
    pub login: String,
    pub id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Observation {
    pub installation: i64,
    pub repository: u64,
    pub owner: u64,
    pub name: String,
    pub branch: String,
    pub intent: Intent,
    // Absent from receipts stored before these fields existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forage-github-native-intake")]
pub(super) enum Event {
    Received {
        observation: Observation,
        organisation: String,
        integration: String,
        routes: Vec<String>,
    },
}

/// One event per signed body; redelivery needs neither a snapshot nor a new event.
#[derive(Default)]
pub(super) struct Receipt(bool);

impl mire::Aggregate for Receipt {
    type Event = Event;

    fn stream_category() -> &'static str {
        "forage-github-native-intake"
    }

    fn apply(&mut self, _: &Event) {
        self.0 = true;
    }
}

impl mire::Command for Event {
    type Aggregate = Receipt;
    type Error = Infallible;
    type Events = Option<Event>;

    fn handle(self, state: &Receipt) -> Result<Option<Event>, Infallible> {
        Ok((!state.0).then_some(self))
    }
}

/// The HTTP handler authenticates the unmodified bytes first. The signature
/// does not cover the delivery header, so use the signed body for replay identity.
pub(super) fn verified(
    event: &str,
    delivery: &str,
    bytes: &[u8],
) -> Result<Option<(String, Observation)>, ()> {
    if !matches!(event, "push" | "pull_request") {
        return Ok(None);
    }
    let body: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    let repo = &body["repository"];
    let Some(installation) = body["installation"]["id"].as_i64().filter(|id| *id > 0) else {
        return Ok(None);
    };
    let Some(repository) = repo["id"].as_u64().filter(|id| *id > 0) else {
        return Ok(None);
    };
    let Some(owner) = repo["owner"]["id"].as_u64().filter(|id| *id > 0) else {
        return Ok(None);
    };
    let Some(name) = repo["full_name"].as_str() else {
        return Ok(None);
    };
    if repository_target(installation, repository, name).is_none() {
        return Ok(None);
    }
    let pr = &body["pull_request"];
    let before = (event == "push")
        .then(|| sha(&body["before"]).ok())
        .flatten();
    let (branch, intent) = match event {
        "push"
            if body["deleted"].as_bool() == Some(false)
                && body["forced"].as_bool() == Some(false) =>
        {
            let Some(branch) = body["ref"]
                .as_str()
                .and_then(|v| v.strip_prefix("refs/heads/"))
            else {
                return Ok(None);
            };
            (
                branch,
                Intent::Push {
                    sha: sha(&body["after"])?,
                },
            )
        }
        "pull_request"
            if matches!(
                body["action"].as_str(),
                Some("opened" | "reopened" | "synchronize" | "edited" | "ready_for_review")
            ) && pr["state"].as_str() == Some("open")
                && pr["head"]["repo"]["id"].as_u64() == Some(repository)
                && pr["base"]["repo"]["id"].as_u64() == Some(repository) =>
        {
            let number = body["number"]
                .as_u64()
                .and_then(NonZeroU64::new)
                .ok_or(())?;
            if pr["number"].as_u64() != Some(number.get()) {
                return Err(());
            }
            (
                pr["base"]["ref"].as_str().ok_or(())?,
                Intent::Preview {
                    number,
                    head: sha(&pr["head"]["sha"])?,
                },
            )
        }
        _ => return Ok(None),
    };
    if !valid_branch(branch) {
        return Ok(None);
    }
    Uuid::try_parse(delivery)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or(())?;
    Ok(Some((
        format!("{installation}/{:x}", Sha256::digest(bytes)),
        Observation {
            installation,
            repository,
            owner,
            name: name.into(),
            branch: branch.into(),
            intent,
            actor: actor(&body["sender"]),
            before,
        },
    )))
}

pub(super) fn repository_target(
    installation: i64,
    id: u64,
    name: &str,
) -> Option<RepositoryTarget> {
    let (owner, repo) = name.split_once('/')?;
    RepositoryTarget::new(installation.try_into().ok()?, id, owner.into(), repo.into()).ok()
}

pub(super) fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 1024
        && !branch.chars().any(|c| c.is_control() || c.is_whitespace())
        && branch.split('/').all(|segment| {
            !segment.is_empty() && !segment.starts_with('.') && !segment.ends_with(".lock")
        })
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.contains(['~', '^', ':', '?', '*', '[', '\\'])
}

fn actor(sender: &serde_json::Value) -> Option<Actor> {
    let login = sender["login"]
        .as_str()
        .filter(|login| valid_login(login))?;
    let id = sender["id"].as_u64().filter(|id| *id > 0)?;
    Some(Actor {
        login: login.into(),
        id,
    })
}

/// Bot logins end in `[bot]`.
pub(super) fn valid_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'[' | b']'))
}

fn sha(value: &serde_json::Value) -> Result<String, ()> {
    let text = value.as_str().ok_or(())?;
    let sha = CommitSha::parse(text).map_err(|_| ())?;
    if text != sha.as_str() || text.bytes().all(|b| b == b'0') {
        return Err(());
    }
    Ok(text.into())
}
