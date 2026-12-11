---
type: Decision
title: Release intent reads select exact attempts
description: Forest finds one release attempt by UUID or unique prefix and pages all attempts for an artifact without loading project history.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/interface/proto/forest/v1/release_intents.proto
tags: [releases, api, persistence]
status: stable
generated: { by: omp/openai-codex-gpt-6.2-sol, at: 2026-12-11T00:00:00Z }
---

A release slug names an artifact, not an attempt. A project can release the
same artifact more than once. Reading project history to find an attempt made
exact requests get slower as unrelated attempts accumulated. It also missed
UUIDs older than the organisation's 50-row legacy history window.

Serve exact and paginated authoritative queries from `ReleaseIntentService`.
Authenticate through the existing Forest RPC listener. Resolve the organisation
from current membership before reading intent facts; a foreign intent is
indistinguishable from an absent intent. When two intents share a prefix,
refuse the prefix instead of choosing one. Page summaries on `(created, id)`;
tokens bind the authorised scope and filter and do not provide a snapshot.

Keep `GetReleaseIntentStates` and its current bounds for installed clients.
The new endpoints do not change release decisions or replace logs, plan output
or live progress. Projection-backed reads are not part of this decision.

The four seek indexes build concurrently, one per forward migration. A
cancelled build can leave an invalid index with no migration recorded.
Inspect `pg_index.indisvalid` and the migration ledger before retrying.
Do not silently skip an invalid index: remove it with `DROP INDEX
CONCURRENTLY` only if that migration has not been recorded, then rerun the
migration under the normal deployment procedure.
