//! Immutable, public snapshots for GitHub's image proxy. Only the enrolled
//! destination, stage indicators and counts cross the image boundary.

mod svg;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::*;

type Mac256 = Hmac<Sha256>;

pub(super) struct Images {
    key: Mac256,
    destination: &'static str,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Node {
    Queued,
    Running,
    Waiting,
    Done,
    Stopped,
    Failed,
}

#[derive(Serialize, Deserialize)]
struct Row<'a> {
    destination: &'a str,
    plan: Node,
    rollout: Option<[Node; 2]>,
    counts: Option<[usize; 5]>,
}

impl ForestOrigin {
    /// Use a domain-separated key, never a GitHub signature. Only enabled
    /// for the operator-approved single-destination preview + release route.
    pub fn with_pipeline_images(mut self, secret: &[u8], destination: &'static str) -> Self {
        if !secret.is_empty()
            && (1..=48).contains(&destination.len())
            && destination
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            let mut derive = Mac256::new_from_slice(secret).expect("HMAC key");
            derive.update(b"forest/github-pr/pipeline-image/v1");
            self.images = Some(Images {
                key: Mac256::new_from_slice(&derive.finalize().into_bytes()).expect("HMAC key"),
                destination,
            });
        }
        self
    }

    pub fn pipeline_svg(&self, image: &str) -> Option<String> {
        let images = self.images.as_ref()?;
        if image.len() > 1024 {
            return None;
        }
        let (payload, signature) = image.strip_suffix(".svg")?.rsplit_once('.')?;
        let mut mac = images.key.clone();
        mac.update(payload.as_bytes());
        mac.verify_slice(&B64.decode(signature).ok()?).ok()?;
        let (_, encoded) = payload.split_once('.')?;
        let bytes = B64.decode(encoded).ok()?;
        let row: Row<'_> = serde_json::from_slice(&bytes).ok()?;
        (row.destination == images.destination).then(|| svg::render(&row))
    }

    pub(super) fn pipeline_image(
        &self,
        target: &PrTarget,
        rollout: &Rollout<'_>,
        title: &str,
    ) -> Option<String> {
        let images = self.images.as_ref()?;
        let (plan, deploy, plans, run) = match rollout {
            Rollout::Open { state, plans } => {
                let node = match state {
                    PreviewState::Ready => Node::Done,
                    PreviewState::Pending => Node::Running,
                    PreviewState::Failed => Node::Failed,
                    PreviewState::Stale | PreviewState::Unavailable => Node::Stopped,
                };
                (node, None, *plans, plans.first()?.release.0)
            }
            Rollout::Merged {
                state,
                step,
                stages,
                plans,
                merge_sha,
                ..
            } => {
                let approved = stages
                    .iter()
                    .any(|s| matches!(s.activity, StageActivity::Approved));
                let [plan, approval, deploy] = nodes(*state, *step, approved);
                let run = stages.first().map_or(merge_sha.as_str(), |s| s.intent.0);
                (plan, Some([approval, deploy]), *plans, run)
            }
            Rollout::ClosedUnmerged => return None,
        };
        let counts = match plans {
            [] => None,
            [p] if p.scope.destination.0 == images.destination => match p.plan {
                PlanView::Ready(summary) => {
                    let c = summary.counts();
                    Some([c.added, c.changed, c.destroyed, c.replaced, c.imported])
                }
                _ => None,
            },
            _ => return None,
        };
        let row = Row {
            destination: images.destination,
            plan,
            rollout: deploy,
            counts,
        };
        // Opaque version changes even for visually similar phases (e.g.
        // deploying → finalizing). Do not put run IDs or revisions in URLs.
        let mut version = images.key.clone();
        version.update(b"version\0");
        version.update(target.external_id().as_bytes());
        version.update(run.as_bytes());
        version.update(title.as_bytes());
        let version = B64.encode(&version.finalize().into_bytes()[..16]);
        let data = B64.encode(serde_json::to_vec(&row).ok()?);
        let payload = format!("{version}.{data}");
        let mut mac = images.key.clone();
        mac.update(payload.as_bytes());
        let signature = B64.encode(mac.finalize().into_bytes());
        Some(format!(
            "![Forest pipeline]({}/github/rollout/v1/{payload}.{signature}.svg)\n\n",
            self.url
        ))
    }
}

fn nodes(state: MergeState, step: PipelineStep, approved: bool) -> [Node; 3] {
    use MergeState::*;
    use Node::{Done, Queued, Running, Stopped, Waiting};
    match state {
        AwaitingRelease | NoRollout => [Queued; 3],
        Planning => [Running, Queued, Queued],
        WaitingForApproval => [Done, Waiting, Queued],
        Approved => [Done, Done, Queued],
        Applying | Finalizing => [Done, Done, Running],
        Succeeded => [Done; 3],
        Rejected => [Done, Node::Failed, Queued],
        Stale => [Stopped, Queued, Queued],
        Failed | Superseded | Cancelled => {
            let end = if state == Failed {
                Node::Failed
            } else {
                Stopped
            };
            match step {
                PipelineStep::Plan => [end, Queued, Queued],
                PipelineStep::Approval => [Done, end, Queued],
                PipelineStep::Deploy => [Done, if approved { Done } else { Queued }, end],
            }
        }
    }
}
