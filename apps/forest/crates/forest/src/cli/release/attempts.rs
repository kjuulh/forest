use std::{fmt, io::IsTerminal};

use anyhow::Context;
use chrono::{DateTime, Utc};
use forest_release_intents_proto::forest::v1 as wire;
use serde::Serialize;
use uuid::Uuid;

use crate::{cli::output::OutputFormat, grpc::GrpcClientState, state::State};

#[derive(Serialize)]
struct Attempt {
    intent_id: Uuid,
    organisation: String,
    project: String,
    slug: Option<String>,
    created_at: DateTime<Utc>,
    status: String,
}

impl fmt::Display for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}  {}/{}  {}  {}  {}",
            self.intent_id,
            self.organisation,
            self.project,
            self.created_at.to_rfc3339(),
            self.slug.as_deref().unwrap_or("-"),
            self.status
        )
    }
}

#[derive(Serialize)]
struct Page {
    attempts: Vec<Attempt>,
    next_page_token: String,
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    organisation: Option<&'a str>,
    project: Option<&'a str>,
    slug: Option<&'a str>,
    strong: bool,
}

async fn page(state: &State, scope: Scope<'_>, page_size: u8, token: &str) -> anyhow::Result<Page> {
    let grpc = state.grpc_client();
    if let Some(response) = grpc
        .list_release_intents(wire::ListReleaseIntentsRequest {
            organisation: scope.organisation.map(str::to_owned),
            project: scope.project.map(str::to_owned),
            filter: scope
                .slug
                .map(|slug| wire::list_release_intents_request::Filter::Slug(slug.into())),
            page_size: page_size.into(),
            page_token: token.into(),
            strong: scope.strong,
            ..Default::default()
        })
        .await?
    {
        let attempts = response
            .intents
            .into_iter()
            .map(|intent| {
                let project = intent
                    .project
                    .into_option()
                    .context("missing release project")?;
                let at = intent
                    .created_at
                    .into_option()
                    .context("missing release creation time")?;
                Ok::<_, anyhow::Error>(Attempt {
                    intent_id: intent.id.parse()?,
                    organisation: project.organisation,
                    project: project.project,
                    slug: intent.slug,
                    created_at: DateTime::from_timestamp(at.seconds, at.nanos.try_into()?)
                        .context("invalid release creation time")?,
                    status: intent.status,
                })
            })
            .collect::<Result<_, _>>()?;
        return Ok(Page {
            attempts,
            next_page_token: response.next_page_token,
        });
    }

    let (organisation, project, artifact) = match scope.slug {
        Some(slug) => {
            let (annotation, project) = grpc
                .get_release_annotation_with_project_by_slug(slug)
                .await
                .with_context(|| format!("could not resolve release slug '{slug}'"))?;
            anyhow::ensure!(
                scope.organisation.is_none_or(|o| o == project.organisation)
                    && scope.project.is_none_or(|p| p == project.project),
                "release slug not found in the selected scope"
            );
            (
                project.organisation,
                Some(project.project),
                Some(annotation.artifact_id.to_string()),
            )
        }
        None => (
            scope
                .organisation
                .context("organisation is required")?
                .to_owned(),
            scope.project.map(str::to_owned),
            None,
        ),
    };
    let legacy = grpc
        .get_release_intent_states(&organisation, project.as_deref(), true)
        .await
        .context("list release intents on the older server")?;
    let mut attempts = legacy
        .release_intents
        .into_iter()
        .filter(|intent| {
            artifact
                .as_ref()
                .is_none_or(|artifact| intent.artifact_id == *artifact)
        })
        .map(|i| {
            Ok::<_, anyhow::Error>(Attempt {
                intent_id: i.release_intent_id.parse()?,
                organisation: organisation.clone(),
                project: i.project,
                slug: scope.slug.map(str::to_owned),
                created_at: i.created_at.parse()?,
                status: String::new(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    attempts.sort_unstable_by_key(|i| std::cmp::Reverse((i.created_at, i.intent_id)));
    let start = if token.is_empty() {
        0
    } else {
        let id: Uuid = token
            .strip_prefix("legacy:")
            .context("page token does not apply to this older server; start again")?
            .parse()
            .context("invalid older-server page token")?;
        attempts
            .iter()
            .position(|i| i.intent_id == id)
            .context("page token is not in this release history; start again")?
            + 1
    };
    let mut attempts = attempts.into_iter().skip(start);
    let page: Vec<_> = attempts.by_ref().take(page_size.into()).collect();
    let next_page_token = if attempts.next().is_some() {
        format!(
            "legacy:{}",
            page.last().expect("nonzero page size").intent_id
        )
    } else {
        String::new()
    };
    Ok(Page {
        attempts: page,
        next_page_token,
    })
}

pub(super) async fn show_list(
    state: &State,
    organisation: Option<&str>,
    project: Option<&str>,
    slug: Option<&str>,
    page_size: u8,
    token: &str,
) -> anyhow::Result<()> {
    let page = page(
        state,
        Scope {
            organisation,
            project,
            slug,
            strong: false,
        },
        page_size,
        token,
    )
    .await?;
    anyhow::ensure!(!page.attempts.is_empty(), "no release intents found");
    if matches!(state.config.format, OutputFormat::Json) {
        println!("{}", serde_json::to_string_pretty(&page)?);
    } else {
        for attempt in &page.attempts {
            println!("{attempt}");
        }
        if !page.next_page_token.is_empty() {
            eprintln!(
                "next page: pass --page-token {} with the same target",
                page.next_page_token
            );
        }
    }
    Ok(())
}

pub(super) async fn pick(
    state: &State,
    organisation: Option<&str>,
    project: Option<&str>,
    slug: Option<&str>,
    auto_select_unique: bool,
) -> anyhow::Result<(Uuid, String, String)> {
    let scope = Scope {
        organisation,
        project,
        slug,
        strong: true,
    };
    let mut token = String::new();
    loop {
        let Page {
            mut attempts,
            next_page_token,
        } = page(state, scope, 50, &token).await?;
        anyhow::ensure!(!attempts.is_empty(), "no release intents found");
        let selected = if auto_select_unique
            && attempts.len() == 1
            && next_page_token.is_empty()
            && token.is_empty()
        {
            attempts.pop().unwrap()
        } else {
            anyhow::ensure!(
                std::io::stdin().is_terminal(),
                "choose a release attempt by passing its full intent UUID"
            );
            let mut labels: Vec<_> = attempts.iter().map(ToString::to_string).collect();
            if !next_page_token.is_empty() {
                labels.push("Next page".into());
            }
            let choice = inquire::Select::new("Choose a release attempt:", labels)
                .raw_prompt()?
                .index;
            if choice == attempts.len() {
                token = next_page_token;
                continue;
            }
            attempts.swap_remove(choice)
        };
        return Ok((selected.intent_id, selected.organisation, selected.project));
    }
}
