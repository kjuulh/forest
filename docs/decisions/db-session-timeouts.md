---
type: Decision
title: Forest's database sessions time out
description: Every pooled forest-server Postgres session starts with a 5-minute statement timeout, a 1-minute lock timeout and a 10-minute idle-in-transaction timeout, each overridable by environment; migrations run on their own connection without them.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/state.rs
tags: [postgres, operations]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-11T13:57:41Z }
---

Nothing bounded a forest-server statement, lock wait or open transaction. A transaction stuck on a lock, or left open by a stalled task, could hold rows indefinitely and log nothing. The intent coordinator evaluates with `FOR UPDATE SKIP LOCKED`, so a row held that way would not even surface as an error. While investigating the 2026-12-11 shiitake release that stayed ACTIVE for 38 minutes, this was the first suspect. That incident turned out to be a starved sweep, but the gap was real.

Every pooled session now starts with these settings:

| Variable | Postgres setting | Default |
|---|---|---|
| `DATABASE_STATEMENT_TIMEOUT` | `statement_timeout` | `5min` |
| `DATABASE_LOCK_TIMEOUT` | `lock_timeout` | `1min` |
| `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT` | `idle_in_transaction_session_timeout` | `10min` |

A value is a Postgres duration (`30s`, `2500ms`, `5min`), and `0` turns the setting off. Anything else stops the server at startup instead of being silently ignored.

Migrations run on a separate one-connection pool without these settings, so a long migration, or one waiting for locks, is not cut off. That covers sqlx's migrations, including the `-- no-transaction` `CREATE INDEX CONCURRENTLY` ones, which wait for every older transaction, and mire's event-store migration, which sets its own local `lock_timeout`. The `forest-event-migration` binary builds its own pool and is unaffected.

The settings travel in the connection's startup `options` parameter. `queries/get_release_intent.rs` already relies on that parameter for its 3-second read-only pool; it appends its own `statement_timeout`, which wins, and inherits the lock and idle-in-transaction limits. A pooler that drops or refuses `options`, such as PgBouncer without `ignore_startup_parameters`, would lose or block the settings. That pool only arrived with #440, so prod has not yet shown the parameter passes through. A refused parameter stops forest-server at startup, and CI's `dev is healthy` gate would stop the rollout before prod. After deploy, `SHOW statement_timeout` on a pooled connection confirms the settings are live. Values are whole numbers with a unit Postgres accepts (`us`, `ms`, `s`, `min`, `h`, `d`); fractions such as `1.5s` are refused.

The defaults are judgements, not measurements of every path.
- The slowest unary RPCs in the past week were WaitRelease (55s) and CheckDrift (38s).
- The streaming RPCs (Subscribe, SubscribeDurable, ListenNotifications) ran up to 67 minutes. They poll with short reads and hold no transaction.
- The terraform state backend's transactions run a few statements and commit.
- Release-job advisory locks are held by short transactions, so a wait of over a minute means a real stall.

A legitimate statement longer than five minutes would now fail with a timeout error. If one appears, raise its variable rather than removing the limit.
