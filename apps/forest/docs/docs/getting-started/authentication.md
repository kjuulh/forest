# Authentication

Forest stores authentication per named server context. Keep development,
staging, and production in separate contexts:

```bash
forest context create team \
  --server https://api.forest.example.com \
  --use
forest context active
```

## Browser device login

The preferred human login is the device flow:

```bash
forest auth login --web
forest auth status
```

The CLI prints an approval URL and, on an interactive terminal, a QR code. Use
`--no-qr` when block characters are unsuitable for the terminal or logs.

## Password login

Use the legacy password flow only where the server requires it:

```bash
forest auth login --password --email engineer@example.com
```

Scripts may provide the password through the supported `FOREST_PASSWORD`
mechanism rather than placing it in command arguments. Prefer tokens for
non-interactive use.

## Registration

If the selected server allows self-registration:

```bash
forest auth register
```

Registration policy, email verification, and allowed domains are controlled by
the server operator.

## Personal access tokens

The current CLI exposes personal access tokens:

```bash
forest auth token create \
  --name ci-component-publisher \
  --expires-in 2592000
forest auth token list
```

The create command writes the raw token once. Store it directly in the CI
provider's secret store and use it as `FOREST_TOKEN`:

```bash
export FOREST_TOKEN="<token>"
export FOREST_SERVER="https://api.forest.example.com"
forest publish --dry-run
forest publish
```

For trusted internal development only, create tokens from a dedicated
least-privileged account, give them an expiry, keep separate tokens per
repository, and revoke them when a workflow is retired:

```bash
forest auth token delete <token-id>
```

Do not share one employee's non-expiring token across an organisation. Do not
onboard external design-partner CI on personal tokens.

## Current identity limitations

Forest does **not** currently expose an organisation machine-identity command.
Older documentation describing `forest organisation app create` is incorrect.
Scoped, expiring workload identities are required before external CI access.

`FOREST_SERVICE_ACCOUNT_API_KEY` is an internal server credential with
cross-organisation behaviour. It is not a customer CI token and must not be
distributed to repositories or developer machines.

Token scope enforcement, rotation, last-used visibility, and cross-tenant
authorization remain part of the
[security readiness work](../product/security-and-sandboxing.md).

## Logout

```bash
forest auth logout
```

Logout removes the current context's local session. Revoke personal tokens
separately; logging out does not invalidate tokens already copied to CI.

## Register

If your Forest server supports self-registration:

```bash
forest auth register
```

## Personal Access Tokens

For scripting and CI/CD, create a personal access token:

```bash
forest auth token create
```

Use the token via the `Authorization: Bearer <token>` header or by setting it in your environment.

## Short-lived assertions

```bash
forest auth assertion --audience canopy-ops.connect.ops
```

Prints a JWT naming you, for one audience, and nothing else on stdout. Use it where a service needs to know who you are without holding a long-lived credential of yours.

- It is signed with Ed25519. The public key is published at `<web url>/.well-known/jwks.json` (`jwks_uri` in `/.well-known/openid-configuration`), so the service verifies it without calling forest.
- Claims: `iss` (the web URL), `sub` (your user id, or the app id), `aud`, `iat`, `nbf`, `exp`, `jti`, `actor_type`, `preferred_username`, `email` and `orgs` (your organisations).
- It lives 120 seconds by default; `--ttl` asks for 30 to 300.
- Forest issues it to a signed-in session (`forest auth login`) and to an app token for automation. An app may mint only if it was created with the `assertions:issue` permission; only an organisation admin, from a signed-in session, can create such an app or its tokens, and those tokens must expire within 90 days. Minting re-checks both: a token without such an expiry, or for an app whose creator is no longer an organisation admin, is refused. Its assertion has `sub` = the app id, `actor_type` = `app`, `preferred_username` = `app:<name>`, `orgs` = the app's organisation and no `email`. Personal access tokens, scoped OAuth tokens and service accounts are refused. Forest issues only for audiences that start with an allowed prefix (`canopy-ops.` by default). Prefixes must end in `.`, `:` or `/`.
- `nbf` equals `iat`, so verifiers should allow a little clock skew. The JWK Set holds one key and is cached for 5 minutes, so rotating the key refuses assertions issued before the rotation and, until caches refresh, new ones too.

The server signs with `FOREST_ASSERTION_SIGNING_KEY` (base64, at least 32 bytes), or a key derived from `ACCESS_TOKEN_SECRET_KEY` when that is unset. `FOREST_ASSERTION_ISSUER` overrides the issuer (default `FOREST_WEB_APP_URL`) and `FOREST_ASSERTION_AUDIENCE_PREFIXES` the allowed prefixes.

## Authentication Methods

Forest supports three types of identities:

| Identity | Use Case | How It Works |
|----------|----------|-------------|
| **User** | Human operators | JWT from `forest auth login` |
| **OAuth app** | Services and CI calling as themselves | Client-credentials token, scoped to the app's organisation and its granted scopes |
| **Service Account** | Infrastructure services | Single API key, cross-org access for internal tooling |

### OAuth apps

An organisation's OAuth app with the `client_credentials` grant calls Forest as itself, not as a person:

```bash
forest organisation oauth-app create --org my-org --name "ci-publisher" \
  --redirect-uri https://example.invalid/unused \
  --grant-type client_credentials --scope components:publish
```

Its tokens are short-lived, limited to the app's organisation, and limited to the scopes granted. `components:publish` covers publishing and reading the registry, not releasing. `releases:read` (forest-server after v0.3.18) reads the organisation's projects, releases, destinations, destination states, release intents, environments, release pipelines and external approval state. It cannot release, approve, create or change anything, and it does not reach plan output or secret destination metadata. A CI job passes the token as `FOREST_TOKEN`. For anything else CI does, a personal access token (`forest auth token create`) carries its creator's permissions.

### Service Accounts

Service accounts use a server-configured API key (`FOREST_SERVICE_ACCOUNT_API_KEY` environment variable) and bypass organisation checks. These are for internal infrastructure services that need cross-org access.
