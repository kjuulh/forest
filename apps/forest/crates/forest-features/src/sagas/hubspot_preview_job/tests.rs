use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use super::*;
use forest_hubspot_pr_source::SourceUnavailable;
use hubspot_state::fixtures::{advance_state, assert_no_side_effects, pilot_state};

const REVISION: Revision = Revision {
    base: [3; 20],
    head: [4; 20],
    candidate: [5; 20],
};
const STATE: &str = "{\"version\":4,\"serial\":1}\n";
const SUMMARY: &[u8] = br#"{"counts":{"imported":0,"added":0,"changed":1,"destroyed":0,"replaced":0},"changes":[{"action":"update","importing":false,"address":"resource#eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}],"omitted_changes":0}"#;

#[derive(Default)]
struct GitHub {
    moved: AtomicBool,
}

#[async_trait::async_trait]
impl Source for GitHub {
    async fn read(&self, revision: Revision) -> Result<Option<Root>, SourceUnavailable> {
        Ok(self.is_current(revision).await?.then(|| {
            hubspot::ROOT_FILES
                .into_iter()
                .map(|name| (name, name.to_owned()))
                .collect()
        }))
    }

    async fn is_current(&self, revision: Revision) -> Result<bool, SourceUnavailable> {
        Ok(!self.moved.load(SeqCst) && revision == REVISION)
    }
}

#[derive(Default)]
struct ReaderFixture {
    revoked: AtomicBool,
    reads: AtomicUsize,
}

#[async_trait::async_trait]
impl Reader for ReaderFixture {
    async fn read(&self, _: Uuid) -> Result<Zeroizing<String>, Error> {
        self.check().await?;
        self.reads.fetch_add(1, SeqCst);
        Ok(Zeroizing::new("test-reader-only".into()))
    }

    async fn check(&self) -> Result<(), Error> {
        if self.revoked.load(SeqCst) {
            return Err(Error::ReaderUnavailable);
        }
        Ok(())
    }
}

async fn setup(pool: &PgPool, org: &str) -> (Admission, Request, Arc<GitHub>, Arc<ReaderFixture>) {
    let state = pilot_state(pool, org, STATE).await;
    let source = Arc::new(GitHub::default());
    let reader = Arc::new(ReaderFixture::default());
    let approval = Approval {
        revision: REVISION,
        state: state.clone(),
        engine_sha256: [12; 32],
        address_key: Zeroizing::new([2; 32]),
    };
    let admission = Admission::new(approval, pool.clone(), source.clone(), reader.clone());
    let request = Request {
        installation: INSTALLATION,
        repository: REPOSITORY,
        number: PR,
        revision: REVISION,
        state,
    };
    (admission, request, source, reader)
}

fn stopped(cap: &Capability) -> StopReceipt {
    StopReceipt {
        job_id: cap.job_id,
        success: true,
    }
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn only_the_bound_worker_can_fetch_once_and_return_one_public_summary(pool: PgPool) {
    let (mut admit, req, _, reader) = setup(&pool, "understory").await;
    let version = req.state.version;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    let wrong_key = Capability {
        job_id: cap.job_id,
        key: Zeroizing::new([0; 32]),
    };
    let wrong_job = Capability {
        job_id: Uuid::now_v7(),
        key: cap.key.clone(),
    };
    for wrong in [wrong_job, wrong_key] {
        assert_eq!(worker.fetch(&wrong).await.err(), Some(Error::Unauthorized));
        assert_eq!(
            worker.complete(&wrong, SUMMARY).await,
            Err(Error::Unauthorized)
        );
    }
    assert_eq!(worker.complete(&cap, SUMMARY).await, Err(Error::WrongStep));
    assert_eq!(reader.reads.load(SeqCst), 0);
    let (a, b) = tokio::join!(worker.fetch(&cap), worker.fetch(&cap));
    let inputs = match (a, b) {
        (Ok(inputs), Err(Error::WrongStep)) | (Err(Error::WrongStep), Ok(inputs)) => inputs,
        _ => panic!("expected one successful fetch"),
    };
    assert_eq!(inputs.snapshot.as_bytes(), STATE.as_bytes());
    assert_eq!(inputs.credential.as_str(), "test-reader-only");
    assert_eq!(inputs.attestation().credential_version, 1);
    assert_eq!(reader.reads.load(SeqCst), 1);
    assert_eq!(worker.complete(&cap, SUMMARY).await, Ok(()));
    assert_eq!(worker.complete(&cap, SUMMARY).await, Err(Error::WrongStep));
    let result = controller.finish(stopped(&cap)).await.unwrap();
    assert_eq!(result.counts().changed, 1);
    assert_no_side_effects(&pool, version).await;
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn exact_allowlist_does_not_authorize_another_repository_revision_or_tenant(pool: PgPool) {
    let (mut admit, mut req, _, reader) = setup(&pool, "other").await;
    req.repository += 1;
    assert_eq!(admit.admit(req).await.err(), Some(Error::NotApproved));
    let approved = admit.approval.as_ref().unwrap();
    let request = |revision, version| Request {
        installation: INSTALLATION,
        repository: REPOSITORY,
        number: PR,
        revision,
        state: Pin {
            version,
            ..approved.state
        },
    };
    let wrong_revision = request(
        Revision {
            candidate: [9; 20],
            ..REVISION
        },
        approved.state.version,
    );
    let wrong_version = request(REVISION, approved.state.version + 1);
    let foreign_tenant = request(REVISION, approved.state.version);
    assert_eq!(
        admit.admit(wrong_revision).await.err(),
        Some(Error::NotApproved)
    );
    assert_eq!(
        admit.admit(wrong_version).await.err(),
        Some(Error::NotApproved)
    );
    assert_eq!(
        admit.admit(foreign_tenant).await.err(),
        Some(Error::StaleState)
    );
    assert_eq!(reader.reads.load(SeqCst), 0);
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn moved_source_is_never_delivered(pool: PgPool) {
    let (mut admit, req, source, reader) = setup(&pool, "understory").await;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    source.moved.store(true, SeqCst);
    assert_eq!(worker.fetch(&cap).await.err(), Some(Error::StaleSource));
    source.moved.store(false, SeqCst);
    assert_eq!(worker.fetch(&cap).await.err(), Some(Error::WrongStep));
    assert_eq!(reader.reads.load(SeqCst), 0);
    assert_eq!(
        controller.finish(stopped(&cap)).await.err(),
        Some(Error::WrongStep)
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_new_state_head_rejects_completion_even_with_byte_identical_state(pool: PgPool) {
    let (mut admit, req, _, _) = setup(&pool, "understory").await;
    let project = req.state.project_id;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    worker.fetch(&cap).await.unwrap();
    advance_state(&pool, project, STATE).await;
    assert_eq!(worker.complete(&cap, SUMMARY).await, Err(Error::StaleState));
    assert_eq!(
        controller.finish(stopped(&cap)).await.err(),
        Some(Error::WrongStep)
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_worker_submission_is_not_authority_to_publish_after_a_pr_move(pool: PgPool) {
    let (mut admit, req, source, _) = setup(&pool, "understory").await;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    worker.fetch(&cap).await.unwrap();
    worker.complete(&cap, SUMMARY).await.unwrap();
    source.moved.store(true, SeqCst);
    assert_eq!(
        controller.finish(stopped(&cap)).await.err(),
        Some(Error::StaleSource)
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn malformed_completion_consumes_the_attempt_without_exposing_worker_text(pool: PgPool) {
    let (mut admit, req, _, _) = setup(&pool, "understory").await;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    worker.fetch(&cap).await.unwrap();
    assert_eq!(
        worker
            .complete(&cap, br#"{"diagnostic":"private worker text"}"#)
            .await,
        Err(Error::InvalidSummary)
    );
    assert_eq!(worker.complete(&cap, SUMMARY).await, Err(Error::WrongStep));
    assert_eq!(
        controller.finish(stopped(&cap)).await.err(),
        Some(Error::WrongStep)
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_stop_for_another_task_cannot_release_the_worker_summary(pool: PgPool) {
    let (mut admit, req, _, _) = setup(&pool, "understory").await;
    let (controller, worker, cap) = admit.admit(req).await.unwrap();
    worker.fetch(&cap).await.unwrap();
    worker.complete(&cap, SUMMARY).await.unwrap();
    let other_task = StopReceipt {
        job_id: Uuid::now_v7(),
        success: true,
    };
    assert_eq!(
        controller.finish(other_task).await.err(),
        Some(Error::UnconfirmedStop)
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn an_expired_capability_cannot_fetch_or_complete(pool: PgPool) {
    let (mut admit, req, _, reader) = setup(&pool, "understory").await;
    let (controller, mut worker, cap) = admit.admit(req).await.unwrap();
    drop(controller);
    Arc::get_mut(&mut worker.0).unwrap().deadline = Instant::now();
    assert_eq!(worker.fetch(&cap).await.err(), Some(Error::Expired));
    assert_eq!(worker.complete(&cap, SUMMARY).await, Err(Error::Expired));
    assert_eq!(reader.reads.load(SeqCst), 0);
}
