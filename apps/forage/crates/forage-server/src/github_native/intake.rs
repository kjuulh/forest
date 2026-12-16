use std::num::NonZeroU64;

use forage_core::integrations::github_pr::{CommitSha, RepositoryTarget};
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Push { sha: String },
    Preview { number: NonZeroU64, head: String },
}

#[derive(Debug)]
pub(super) struct Observation {
    pub installation: i64,
    pub repository: u64,
    pub owner: u64,
    pub name: String,
    pub branch: String,
    pub intent: Intent,
    /// The signed body's sender, not the commit author.
    pub actor: Option<String>,
    pub before: Option<String>,
    pub refresh_event: Option<String>,
}

/// The HTTP handler authenticates the unmodified bytes first.
pub(super) fn verified(event: &str, bytes: &[u8]) -> Result<Option<Observation>, ()> {
    if !matches!(event, "push" | "pull_request" | "check_run" | "check_suite") {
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
    let action = body["action"].as_str();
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
                action,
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
        "check_run" | "check_suite" if action == Some("rerequested") => {
            let check = &body[event];
            let head = sha(&check["head_sha"])?;
            let mut pulls = check["pull_requests"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|pr| {
                    pr["head"]["repo"]["id"].as_u64() == Some(repository)
                        && pr["base"]["repo"]["id"].as_u64() == Some(repository)
                        && pr["head"]["sha"].as_str() == Some(head.as_str())
                });
            let (Some(pr), None) = (pulls.next(), pulls.next()) else {
                return Ok(None);
            };
            let number = pr["number"].as_u64().and_then(NonZeroU64::new).ok_or(())?;
            (
                pr["base"]["ref"].as_str().ok_or(())?,
                Intent::Preview { number, head },
            )
        }
        _ => return Ok(None),
    };
    if !valid_branch(branch) {
        return Ok(None);
    }
    Ok(Some(Observation {
        // Only the body is signed. A changed delivery header must not make
        // replaying an otherwise identical notification start a new proposal.
        refresh_event: match event {
            "pull_request" => matches!(action, Some("reopened" | "edited" | "ready_for_review")),
            "check_run" | "check_suite" => true,
            _ => false,
        }
        .then(|| format!("{:x}", Sha256::digest(bytes))),
        installation,
        repository,
        owner,
        name: name.into(),
        branch: branch.into(),
        intent,
        actor: actor(&body["sender"]),
        before,
    }))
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

fn actor(sender: &serde_json::Value) -> Option<String> {
    let login = sender["login"]
        .as_str()
        .filter(|login| valid_login(login))?;
    sender["id"].as_u64().filter(|id| *id > 0)?;
    Some(login.into())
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
