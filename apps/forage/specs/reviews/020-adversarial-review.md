# 020 - Adversarial review: approval DM subscription

Independent read-only reviews of PR #428. Copied from the workspace notes on 2026-12-08.

## Review: PR #428, commit 027158b8 (forage: follow approvals on a durable subscription)

**Verdict: APPROVE WITH NITS**

Nothing in this PR can send anything to anyone. The only handler is `LoggedApprovals`, which logs.
With `FORAGE_APPROVAL_DM_USERS` empty, the ingester is never added (`main.rs:506`, `(true, _) => {}`),
so nothing runs at all. The `integration_events.rs` refactor behaves the same as before. I read it
line by line against `027158b8^`:
- The subscription is still created at 0, and `from_latest: false` is the proto default.
- Create and repair send the same requests, and repair keeps the cursor.
- Every event is still acknowledged, including events of other resource types.
- On a handler error the stream ends without an ack, as before.
- `STABLE_STREAM` (60 s) equals the old `RECONCILE_INTERVAL` (60 s). The backoff still resets
  after a run of more than 60 s, doubles, caps at 60 s, and also sleeps after a clean end.

The only differences are log message text (see N4). The generated forage-grpc code matches
`apps/forest/interface/proto`. `apps/forage/interface/proto` is a symlink to it. I checked
`from_latest = 6`, `author_user_id = 16`, `author_attribution = 17`, and the four
ApprovalService client methods.

### Findings (ranked)

#### 1. (Medium; must be settled before the DM PR) One failing event blocks the org's stream, with no cap
`durable_subscription.rs:127` (`handle(event).await?`) and `approval_events.rs:57`.

Any `Err` from triage or the handler ends the stream without an ack. `run_reconnecting` then
redelivers the same event every ≤60 s, forever. Every later approval event in that org waits
behind it.

- **In this PR the risk is low.** `LoggedApprovals` never errors. Forest's `GetApproval` maps a
  malformed or unknown id to `NotFound`, which becomes `Ok(None)`, so the event is skipped. Its
  other errors are global, not per event: Internal on a DB fault, PermissionDenied or
  Unauthenticated for the service account, or Unimplemented if Forest is old. Retrying is right
  for those. An approval can't be requested before it exists: the org event is written in the
  same transaction as the `approvals` row (`services/approvals.rs` reads the row before inserting
  into `org_events`). So a `requested` event can't race to `Gone`.
- **In the DM PR it becomes real.** Take one permanent Slack error (`user_not_found`,
  `account_inactive`, `channel_not_found`, `cannot_dm_bot`, `invalid_auth` after an uninstall).
  If it comes back as `Err` from `handler.requested`/`resolved`, approval DMs stop for the whole
  organisation. Once the stall passes 24 h, every queued `requested` event triages to `Stale`
  and is silently lost.
- **Fix:** write the error classification into the `ApprovalHandler` contract now. `Err` only
  for transient failures (Forest unavailable, Slack 5xx/429/transport). Permanent failures are
  logged and return `Ok`. Optionally, count redeliveries per sequence in memory and skip with an
  error log after N attempts. Add a spec line (R2.3) saying a permanently failing event must
  not block the stream.

#### 2. (Medium; design) The allow-list is parsed and then dropped, so the gate is "run or not" only
`main.rs:502-516`. `dm_users` is used only for `is_empty()` and `len()`. It never reaches
`ApprovalIngester`, `handle_event`, or the handler.

Kasper's gate holds today only because nothing sends. The DM PR has to remember to thread the
set through and filter on `author_user_id`. That is the one rule that keeps a DM away from
everyone else, and right now it lives nowhere in tested code.

**Fix (cheap, recommended in this PR):**
1. Pass `Arc<HashSet<String>>` into `ApprovalIngester` and from there into `triage` (or
   `handle_event`).
2. Add `Skip::NotAllowListed` (author empty or not listed) in pure `forage-core` triage, applied
   to `requested`. For `resolved`, either apply it too or rely on R4.4's recorded deliveries.
3. Unit-test it there.

The DM PR then can't skip the gate, and R4.1 is enforced by the pure core.

When the list is non-empty (staging), the ingester follows every Slack organisation and calls
`GetApproval` for every approval event, whatever its author. That is fine, but worth one
sentence in the spec.

#### 3. (Low-Medium) More than one replica: every replica processes every event
Forest's `subscribe_durable` (`forest-server/src/grpc/events.rs:191-254`) has no lease or
consumer exclusivity. Each connection streams from the stored cursor. `acknowledge` is
`GREATEST(cursor, $3)` (`services/event_subscription.rs:210`), so nothing is lost or regressed.
But N Forage replicas run triage and the handler N times per event. Spec 017 confirms Forage
runs several replicas.

- Today the cost is only duplicate logs and GetApproval calls.
- In the DM PR, two replicas will race to DM the same author. R4.3 (list, send, record, then
  delete the loser's message) is the only thing preventing a double DM, and the loser's message
  is briefly visible.
- `forage-integrations` has always had the same behaviour; its deliveries dedupe through the
  enqueue path.
- Creation also races. Both replicas see `None`, one gets `AlreadyExists`, then backs off 1 s and
  retries. That is harmless.

**Fix:** state the multi-replica behaviour in spec 020 R2.3 ("every replica consumes; the handler
must be idempotent across replicas, not just across redelivery"). Have the DM PR test the
concurrent-record path. A cheaper alternative is to serialise per approval, as 017 R5.3 does
with a claim, so only one replica sends.

#### 4. (Low) Behaviour if Forest #427 is not deployed first
`durable_subscription.rs:80`. An older Forest drops the unknown proto3 field `from_latest`
silently, so `forage-approvals` is created at cursor 0 and replays all approval history. Triage
contains the damage: only approvals still `open` and requested <24 h ago pass, then only for
allow-listed users, and prod is off. `author_user_id` would also come back empty, which tells
nobody.

**Fix (optional):** check the `CreateEventSubscriptionResponse` subscription's cursor (>0 when
the org has events) and log an error if `from_latest` was ignored. At minimum, keep "Needs
Forest #427 deployed first" in the PR description and spec header.

#### 5. (Low) Spec claims that don't match the code
`specs/features/020-approval-dms.md`:
- **R1.3** says that without the integration store approval DMs "stay off with a warning". In
  the code, the whole block sits inside `if let Some(ref store) = integration_store`
  (`main.rs:481`), so there is no warning. A non-UUID entry also does *not* fail startup when
  there is no integration store, which contradicts R1.2. Either move the parse and validation
  above the `if let` and add the warning, or reword R1.2/R1.3.
- **Tests section** says "Subscription ownership **and repair** (R2.1, R2.2) ... have unit
  tests". Only `is_ours` is tested. `ensure`, meaning repair and create with `from_latest`, has
  no test. Reword, or add a fake `EventSubscriptionService` test.
- **R3.3** "an approval of another organisation [is] ignored": true only because `GetApproval`
  is scoped by the subscription's organisation. That is tested with the fake. Fine, but triage
  never checks `approval.organisation == organisation`. One `if` would make it defensive
  rather than resting on trust in Forest (nit).

#### 6. (Low) Missing tests
- **Pin `from_latest` on both subscriptions:** `INTEGRATION_SUBSCRIPTION.from_latest == false`
  and `APPROVAL_DURABLE_SUBSCRIPTION.from_latest == true`. The refactor shares code. Flipping
  the integration flag would silently drop every sink event emitted before the subscription
  existed, which spec 018 requires to be replayed. Two asserts.
- **`handle_event` with a handler that returns `Err`:** the error must propagate, since that is
  the redelivery contract. Only the source-down path is tested.
- **Resolution whose approval is gone:** `Skipped(Gone)` for `closed`/`approved`. Only
  `requested` is covered.
- **`is_ours` for approvals:** no case for `status = "paused"` or a wrong `resource_types`.
  The integration test covers the shared function, so this is a nit.
- **Freshness boundary:** exactly 24 h counts as fresh because the check is `<=`. A
  future-dated `requested_at` under clock skew also counts as fresh; that's acceptable but
  untested.

### Nits
- **N1. `approval_events.rs:56`:** `NotFound` is also what Forest returns for "organisation not
  found", so a renamed or deleted org turns into `Gone` per event. Harmless, because `ensure()`
  fails first in that case.
- **N2. `approval_events.rs` reconcile:** `handle.abort()` when an org's Slack integration is
  disabled can land between the handler's success and the ack, so the event is redelivered
  later. That is at-least-once, already covered by "handler must tolerate seeing one twice". If
  Slack is re-enabled weeks later, the subscription resumes from its old cursor and replays the
  backlog. Triage handles it: requests become stale, and resolutions edit only recorded DMs.
  Each resolution costs one `ListApprovalNotifications` call in the DM PR.
- **N3. `LoggedApprovals` and skipped events** log at `info` once per event per replica. That is
  fine at approval volumes.
- **N4. Changed log messages:**
  - "integration event stream failed, reconnecting" is now "durable subscription failed,
    reconnecting" (with a `subscription` field).
  - "consuming integration events" is now "consuming durable subscription".
  - The created/repaired messages are now generic.

  I found no Dash0 check rules or docs in the workspace that match the old text. If any
  dashboard or log query filters on it, update it.
- **N5.** `forage/CLAUDE.md` asks for the VSDD Phase 3 review to be saved under
  `specs/reviews/`. None was added in this PR.

### Commit 3382298c

**Verdict: APPROVE WITH NITS**

The two Medium findings are fixed in code and spec. Nothing can send yet: the only handler is
still `LoggedApprovals`. The allow-list is now enforced in pure `forage-core` triage, so the DM
PR can't bypass it.

#### How each earlier finding was handled
- **#1 (a failing event blocks the org).** Handled by contract. The `ApprovalHandler` doc
  (`approvals.rs:37-40`) and spec R2.3 now say `Err` only for failures a retry can fix. The
  optional redelivery cap was not added. That's a reasonable deferral. The DM PR must classify
  Slack errors to match.
- **#2 (allow-list dropped).** Fixed. `Arc<HashSet<String>>` goes from `main.rs:522` through
  `ApprovalIngester`, `OrgApprovals` and `handle_event` into `triage`. `Skip::NotAllowed` is
  checked after Gone, NoLongerOpen and Stale, and only on `requested` (`approvals.rs:95`). An
  empty author never matches, because `parse_dm_users` drops empty entries. Tests cover an
  unlisted author, an empty author and an empty set (`approvals_tests.rs:174`).
- **#3 (multi-replica).** Spec R2.4 added, pointing at R4.3. The concurrent-record test belongs
  to the DM PR.
- **#4 (an older Forest ignores `from_latest`).** Not addressed in code or spec. The spec header
  still doesn't say that Forest #427 must be deployed first. It is optional, so I accept the
  deferral, but keep the note in the PR description.
- **#5 (spec drift).**
  - R1.2 and R1.3 now match the code. The parse sits above the `if let`, and the store-missing
    warning was added.
  - The Tests section was reworded honestly: repair and the stream loop are "not unit tested".
  - The defensive org check for R3.3 was not added. It was a nit, so fine.
- **#6 (missing tests).**
  - Added: both `from_latest` values are pinned, plus the handler-`Err` case, `Gone` on
    resolution, and the 24 h boundary.
  - Still missing: the `is_ours` paused and wrong-`resource_types` cases (see N-a below).
- **N5 (VSDD review in `specs/reviews/`).** Still not added.

#### Resolutions are not allow-listed: safe
`triage` returns `Resolved(approval)` for any author (`approvals.rs:84`). That's correct as
specced. R3.2 and R4.4 limit a resolution to `chat.update` on deliveries already recorded in
Forest (`ListApprovalNotifications`). A delivery can only exist after a `requested` event that
passed the allow-list. A user removed from the list still gets their earlier DM updated, which is
the right outcome. The cost is one `ListApprovalNotifications` per resolution per replica. The
safety now rests on the DM PR's `resolved` handler never *sending* a new message, only editing.
That should be an explicit test there: "resolved with no recorded delivery sends nothing".

#### main.rs startup (`main.rs:481-525`)
- **Malformed list fails startup whatever else is configured.** Correct. `parse_dm_users` runs
  before the `if let Some(ref store)`. An unset or empty variable becomes `""`, which parses to
  an empty set.
- **List set but no store:** one warning, and the ingester isn't added. **List set, store present,
  no service key:** the existing warning. **Both missing:** only the store warning shows, so the
  operator fixes one problem, restarts, and then sees the next warning. That's acceptable.
- `dm_users.clone()` at `:522` is a needless clone, since `dm_users` isn't used afterwards. Trivial.

#### Findings (ranked)

**1. (Low) The store warning names an internal concept, not the env var.** At `main.rs:486`,
"the integration store is not" is set. The store exists only when `DATABASE_URL` is set
(`main.rs:256`, `:340`). The neighbouring warnings name env vars ("DATABASE_URL is not",
"FOREST_SERVICE_ACCOUNT_API_KEY is not"). **Fix:** "FORAGE_APPROVAL_DM_USERS is set but
DATABASE_URL is not — approval DMs need the integration store and stay off".

**2. (Low) The allow-list match is an exact string compare against Forest's `author_user_id`.**
`parse_dm_users` normalises entries to lower-case hyphenated UUIDs. Triage compares the raw
`approval.author_user_id` (`approvals.rs:95`). Forest builds it from the server-written
`forest.author.user_id` metadata or `source_user_id` (`grpc/approvals.rs:49`), so today it's
canonical. If it ever isn't, triage fails closed: no DM is sent and the logged reason is only
`NotAllowed`. That is safe, but a staging tester would see silence. **Fix (optional):** normalise
the author with `Uuid::parse_str` before the lookup, or log the author on the `NotAllowed` skip.

**3. (Low) The test for a failing handler doesn't prove "unacknowledged".**
`a_failing_handler_leaves_the_event_unacknowledged` (`approval_events_tests.rs:217`) only asserts
that `handle_event` returns `Err`. The ack lives in `durable_subscription.rs` (`handle(event).await?`
before the ack), which no unit test covers. The name over-claims, but the propagation is the part
this file owns. **Fix:** rename it to `..._fails_the_event`, or leave it.

**N-a.** The commit message says "the approval subscription's ownership cases" are tested. Only
the wrong-`actions` negative case was added. `status = "paused"` and wrong `resource_types` are
still untested for approvals; they're covered for the integration subscription through the
shared `is_ours`.

**N-b.** `NotAllowed` is checked after `Stale`, so a stale request from an unlisted author logs
as `Stale`. That's harmless. `GetApproval` must run first in any case, because the author comes
from the approval.
