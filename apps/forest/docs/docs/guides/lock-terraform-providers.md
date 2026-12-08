# Lock Terraform providers

How to commit a `.terraform.lock.hcl` for a `forest/terraform@1` root, upgrade a provider, and
move a destination to `terraform_lock_file = "require"`.

A root without a lock file installs the newest provider versions its constraints allow, on every
plan. A committed lock pins the versions and their hashes, so a new provider release reaches a
deploy only through a change someone reviewed.

## Commit a lock file

The lock sits next to the root's `terraform` block: in a component, in
`templates/deployment/forest/terraform@1/` (and in the hook's embedded manifest list, if the
component emits its Terraform from a prepare hook).

1. Pin the providers you want exactly, for example `version = "6.75.0"` for `hashicorp/aws`.
2. From a directory holding every `.tf` file the root renders, run:

   ```sh
   tofu providers lock -platform=linux_amd64 -platform=linux_arm64 -platform=darwin_arm64
   ```

   Use `tofu`, not `terraform`: forest-server runs OpenTofu, and it rewrites a lock that names
   `registry.terraform.io` for providers it resolves from `registry.opentofu.org`.
3. Commit `.terraform.lock.hcl`.
4. Release to a dev destination and read the log. Without a line starting
   `forest: warning:` about the lock file, the destination can require it.

Don't lock a root that uses the `understory-io/forest` provider bundled with forest-server: each
server build ships its own binary, and a lock from another build refuses it.

## Upgrade a provider

1. Change the pinned version.
2. Run `tofu init -backend=false -upgrade`, then the `tofu providers lock` command above.
3. Check that the lock's diff changes only the provider you meant to.
4. Open a pull request with the provider's changelog. When Renovate opens it, review it the same
   way; nothing merges itself.

## Require the lock on a destination

Once every project releasing to a destination commits a lock that passes, set its metadata
(changing a destination affects every project on it). If you manage destinations with Terraform,
set it there; otherwise:

```sh
forest destination update -o <org> --name <destination> --metadata terraform_lock_file=require
```

From then on a release fails at `init` with one of:

| Message | Fix |
|---|---|
| `this terraform root has no .terraform.lock.hcl, and destination '…' requires one` | commit a lock as above |
| `the committed .terraform.lock.hcl lists other providers than this root uses` | regenerate the lock with `tofu providers lock` and commit it |

`warn`, or no value, reports both in the release log and lets `init` resolve providers.
A checksum error is not a lock to regenerate: it means the package differs from the one locked.
Find out why before changing the lock. The deploy stage always installs the providers recorded in
the plan stage's lock.
