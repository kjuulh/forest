# Authentication

Forest supports multiple authentication methods depending on your use case.

## Interactive Login

For human users, authenticate via the CLI:

```bash
forest auth login
```

This opens a browser-based login flow and stores your credentials locally.

## Check Status

```bash
forest auth status
```

Shows who you are logged in as on the active context. It does not print the server: `forest context active` does. A `FOREST_TOKEN` in the environment is used instead of the stored login, and `auth status` does not see it.

## Logout

```bash
forest auth logout
```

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
