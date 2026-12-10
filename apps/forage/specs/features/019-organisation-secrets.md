# 019 - Organisation secrets

**Status**: in progress on `feat/integration-events`; not deployed.
**Depends on**: forest-server `SecretService` (`apps/forest/interface/proto/forest/v1/secrets.proto`).

## Problem

Integrations need credentials (a Dash0 ingest token first), and today the only
place for them is operator configuration or integration config that Forage
stores XOR-obfuscated. **An organisation admin stores a secret once in Forest,
like a GitHub Actions secret: write-only, encrypted by Forest, used by name.**
Nobody, admins included, can read a value back through Forage.

## Behaviour

### 1. Secrets page (`/orgs/{org}/settings/secrets`)
- R1.1 Listed in the organisation settings navigation as "Secrets".
- R1.2 Members see the list: name, version, last updated and by whom. Never a value.
- R1.3 Organisation admins also see a "New secret" form (name, value) and, per secret,
  a "Replace value" form and a Delete button (with `data-confirm`).
- R1.4 Forage calls Forest with the signed-in user's own token, so Forest enforces
  admin on writes; Forage checks admin first only to render a clear page.
- R1.5 Value inputs are `type="password"`, `autocomplete="off"`, and never prefilled.

### 2. Validation
- R2.1 Names are 1-128 characters of `A-Z a-z 0-9 - _ .`; values are 1 byte to 64 KiB.
  Invalid input re-renders the page with the error and an empty value field.
- R2.2 Every write checks the session CSRF token.
- R2.3 Forest refusals (permission, invalid argument) show as page errors; other failures
  show the generic error page with an error id.

### 3. Handling values
- R3.1 A submitted value is never logged, traced, echoed into a rendered page or stored by
  Forage. Request tracing records method and path only.
- R3.2 The form type holding a value does not implement `Debug`.

## Non-goals
Reading values back, per-project scoping, value-rotation reminders and the audit view; Forest
records the audit events (see forest-server).
