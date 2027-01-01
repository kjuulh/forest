# Flux v2 Destination Setup

The `forest/flux@1` destination type deploys to Kubernetes clusters via [Flux v2](https://fluxcd.io/) GitOps. Forest commits rendered manifests to a Git repository that Flux watches, then optionally triggers immediate reconciliation via a webhook.

## How It Works

1. `forest release create` renders deployment manifests from component templates
2. The manifests are committed and pushed to a GitOps repository
3. Flux detects the change and applies the manifests to the cluster
4. Optionally, a webhook triggers Flux to reconcile immediately (instead of waiting for the poll interval)

## Prerequisites

- A Kubernetes cluster with [Flux v2](https://fluxcd.io/) installed
- A Git repository for GitOps manifests
- The `notification-controller` component (included in default Flux installation)

## Step 1: Create the Destination

```bash
forest destination create \
  --organisation my-org \
  --name flux-dev/home/001 \
  --environment dev \
  --type "forest/flux@1"
```

## Step 2: Configure Destination Metadata

The Flux destination requires metadata for Git access and cluster identification:

```bash
forest destination update --name "flux-dev/home/001" \
  --metadata "cluster_name=my-cluster" \
  --metadata "namespace=dev" \
  --metadata "git_url=https://git.example.com/org/flux-manifests.git" \
  --metadata "git_username=bot" \
  --metadata-from-env "git_token=GIT_TOKEN" \
  --metadata "git_author_name=forest" \
  --metadata "git_author_email=forest@example.com" \
  --metadata "environment=dev"
```

`git_token` is read from the `GIT_TOKEN` environment variable
(`--metadata-from-env`, after v0.3.21), so the token stays out of the process
list and shell history. On an older CLI pass `--metadata "git_token=…"`.

### Required Metadata

| Key | Description |
|-----|-------------|
| `cluster_name` | Logical name for the target cluster |
| `namespace` | Kubernetes namespace for deployed resources |
| `git_url` | HTTPS or SSH URL of the GitOps repository |
| `environment` | Environment name (matches `env` in `forest.cue`) |

### Git Authentication (pick one)

| Key | Description |
|-----|-------------|
| `git_username` + `git_token` | HTTPS authentication. Since v0.3.20 `git_token` can be a reference, `secret://<org>/<name>` ([organisation secrets](organisation-secrets.md)). Since v0.3.21 the runner sends it to git as an `Authorization` header through `GIT_CONFIG_*` environment variables, with `http.followRedirects=initial`. It is no longer put into the clone URL, so it stays out of `.git/config`, process arguments and git's error output. Runners need git 2.31 or newer |
| `git_ssh_key_path` | Path to SSH private key |

### Optional Metadata

| Key | Description | Default |
|-----|-------------|---------|
| `git_branch` | Branch to commit to | `main` |
| `git_author_name` | Git commit author name | `forest-release` |
| `git_author_email` | Git commit author email | `forest@release.local` |
| `reconcile_url` | Flux Receiver webhook URL for immediate reconciliation. Withheld from `destination list` — the URL embeds the Receiver's webhook path, which acts as a bearer token | _(none — flux polls)_ |
| `webhook_secret` | HMAC secret for Flux Alert notifications back to forest | _(none)_ |
| `forest_webhook_url` | Forest webhook URL for Flux notifications | _(none)_ |
| `flux_git_repository_name` | Name of the Flux GitRepository CR | `flux-system` |

## Step 3: Set Up Immediate Reconciliation (Recommended)

By default, Flux polls the Git repository on an interval (typically 5 minutes). For faster deployments, configure a Flux Receiver webhook so forest can trigger reconciliation immediately after pushing manifests.

### Deploy the Flux Receiver

Add a Receiver to your cluster infrastructure. If you use the forest infrastructure component:

```cue
// forest.cue
config: {
    flux_receiver: {
        enabled: true
        token: "your-webhook-secret-token"
    }
}
```

Or deploy manually:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: forest-receiver-token
  namespace: flux-system
stringData:
  token: your-webhook-secret-token
---
apiVersion: notification.toolkit.fluxcd.io/v1
kind: Receiver
metadata:
  name: forest
  namespace: flux-system
spec:
  type: generic
  secretRef:
    name: forest-receiver-token
  resources:
    - kind: GitRepository
      name: flux-system
      namespace: flux-system
```

### Get the Receiver Webhook URL

After the Receiver is created, get its webhook path:

```bash
kubectl -n flux-system get receiver forest \
  -o jsonpath='{.status.webhookPath}'
```

This returns a path like `/hook/8e8cf5f4afb33f39...`. The full URL is:

```
http://webhook-receiver.flux-system<webhook-path>
```

### Configure the Destination

Add the `reconcile_url` to your destination metadata. `--metadata` only adds and
overwrites the keys you name, so the rest of the destination's configuration is
left alone:

```bash
forest destination update --name "flux-dev/home/001" \
  --metadata "reconcile_url=http://webhook-receiver.flux-system/hook/8e8cf5f4..."
```

:::warning

`--replace-metadata` makes `--metadata` the destination's *entire* metadata and
deletes every key you did not name. You almost never want it here.

:::

The value is treated as a credential from this point on: `destination list`
shows it as `••••••••`, and reading it back takes an explicit
`forest destination reveal --org <org> --name <dest> --key reconcile_url`.

Now `forest release create` will trigger immediate reconciliation after pushing manifests. Deployments apply within seconds instead of waiting for the poll interval.

## Step 4: Use in Projects

Reference the destination in your `forest.cue`:

```cue
kjuulh: service: {
    env: {
        dev: {
            destinations: [
                {destination: "flux-dev.*", type: "forest/flux@1"},
            ]
            config: {}
        }
    }

    config: {
        name:  "my-service"
        image: "registry.example.com/my-service"
        tag:   "latest"
        // ...
    }
}
```

## Releasing

```bash
# Release with default tag from forest.cue
forest release create --env dev

# Override the image tag from CI
forest release create --env dev --set my-org/service.tag=abc123
```

The Flux destination handler will:

1. Render manifests from component templates using your config
2. Invoke component deployment hooks (sealed secrets, forage resources, etc.)
3. Commit all manifests to the GitOps repository
4. Trigger Flux reconciliation via the webhook (if `reconcile_url` is configured)
5. Stream release status back to the CLI

The webhook call retries transport errors and 5xx responses with jittered
exponential backoff for up to 30 seconds, and honours a 429's `Retry-After`
when it fits in that budget. Any other 4xx is not retried: a 404 means the
hook path matches no Receiver. A failed webhook never fails the release, since
the commit is already in the GitOps repository and Flux applies it on its next
poll. It is recorded as the release signal `reconcile` on the destination:
`HEALTHY` when the Receiver accepted the request, `DEGRADED` with the reason
when it did not. `forest release show` prints it under the destination, and a
release with no `reconcile_url` records no signal. Log lines show the
Receiver's host only; the hook path, which is the token, is never logged.

## Repository Layout

Forest organizes the GitOps repository automatically:

```
releases/
  dev/
    flux-dev/home/001/
      clank-forage-dev/
        dev/
          rawpotion-forest/
            10-namespace.yaml
            20-sealed-secrets.yaml
            25-forage-postgresql.yaml
            25-forage-nats.yaml
            25-forage-s3.yaml
            30-deployment.yaml
            40-ingress.yaml
            kustomization.yaml
            .forest/
              release.yaml
clusters/
  dev/
    flux-dev/home/001/
      clank-forage-dev/
        dev/
          rawpotion-forest.yaml    # Flux Kustomization CR
          kustomization.yaml       # Plain kustomize resources list
```

## Troubleshooting

### Release succeeds but manifests don't apply

Look at the destination's `reconcile` signal:

```bash
forest release show <slug>
#   ✓ [prod] flux-prod [SUCCEEDED]
#     ⚠ reconcile [DEGRADED] reconcile webhook failed after 5 attempt(s): could not connect: ...
```

`DEGRADED` means forest pushed the release but could not reach the Receiver,
so Flux applies it on its next poll. The reason says whether the host did not
resolve, refused the connection, failed the TLS handshake, or answered with an
error status. The Receiver's URL must be reachable from wherever forest-server
runs, which is not necessarily where your laptop can reach.

No `reconcile` line at all means no reconciliation was requested. Check if
`reconcile_url` is configured:

```bash
forest destination list --organisation my-org
```

If not configured, flux waits for its poll interval. Either configure the webhook or manually trigger:

```bash
flux reconcile source git flux-system
flux reconcile kustomization <project-name>
```

### Flux Kustomization stuck in "Reconciliation in progress"

This can happen if `wait: true` is set on the Kustomization CR and the deployment is unhealthy. Forest now generates Kustomizations with `wait: false` to prevent this deadlock. If you have an old Kustomization, patch it:

```bash
kubectl -n flux-system patch kustomization <name> \
  --type=merge -p '{"spec":{"wait":false}}'
```

### Webhook returns 404

Verify the Receiver is ready and the path matches:

```bash
kubectl -n flux-system get receiver forest
```

The `STATUS` column should show the webhook path. Ensure the `reconcile_url` in the destination metadata matches exactly.
