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

   Use `tofu`, not `terraform`. If OpenTofu rewrites an explicitly qualified HashiCorp provider
   address on every init, remove the registry hostname from the root's source declaration
   (for example, change `registry.terraform.io/hashicorp/aws` to `hashicorp/aws`) before
   regenerating the lock.
3. Commit `.terraform.lock.hcl`.
4. Release to a dev destination and read the log. Without a line starting
   `forest: warning:` about the lock file and with a successful deploy, the destination can
   require it once the other projects releasing there pass the same check.

Don't lock a root that uses the `understory-io/forest` provider bundled with forest-server: each
server build ships its own binary, and a lock from another build refuses it.

## Check an existing root locally

Use a CLI with `--native` in `forest release prepare --help` (after v0.3.22). Start with a reviewed [native root](../reference/configuration-files.md#native-opentofu-root) on the intended branch. Confirm the full SHA before running:

```sh
# For a shared project select the exact environment, here dev.
preview=$(forest release prepare --native "$(git rev-parse HEAD)" -e dev)
root="$preview/$(jq -er .root "$preview/manifest.json")"
```

Compare the manifest and lock against the reviewed source. Check paths used by `file()` and `templatefile()`; add missing assets to `config.terraform.include` in that environment. If the branch is still used for recovery, supply `--adoption DIRECTORY` with a separate reviewed pair of files instead of changing its backend. When `restore_backend_override.tf` contains only the local backend, put only the empty HTTP backend in `forest_override.tf`. Verify that separate version and lifecycle overrides, including those in modules, are still in the manifest.

Check `filename` and `filebase64sha256()` too. For a small [ZIP input](../reference/configuration-files.md#native-opentofu-root), list its exact path in `include`. Compare the staged file's size and SHA-256 to the reviewed Git blob. Do not regenerate or extract the archive.

For example, list each shell script read by `templatefile()` or `file()` in the environment. Leave `.tftpl` files out of the list; they are already selected. Review what the target system does with the script contents even though Forest does not execute them during preparation.

```cue
config: terraform: {
    root: "."
    include: [
        "templates/fleet-userdata.sh",
        "templates/nats-ecs-userdata.sh",
        "templates/vercel-proxy-userdata.sh",
        "scripts/security-txt-expiry.sh",
    ]
}
```

Run `tofu init -backend=false -input=false -lockfile=readonly` and `tofu validate` in the printed tree's root **only with networking disabled** and approved providers and modules already available offline. Disabling the backend does not prevent downloads. Keep credentials and state out. Check that the lock bytes did not change. Remove the preview directory afterwards. Do not use the release steps below for this local preview.

For a hosted validation-only check without state, annotate a reviewed package normally and run `forest release <slug> --validate-only -d <destination>`. It runs backendless `init` and `validate` synchronously in the handling server worker with the destination's pinned engine, provider setup and normal proxy/network settings; it does not queue a release job, read or write state, plan or apply, or wait for health. Native ZIP envelopes are decoded for validation staging, but the worker does not verify an independent raw ZIP pin; verify the manifest and raw hashes before upload. Older servers reject the request before creating a release.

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

If init fails or warns about the lock, use the matching fix:

| Message | Fix |
|---|---|
| `this terraform root has no .terraform.lock.hcl, and destination '…' requires one` | commit a lock as above |
| `the committed .terraform.lock.hcl lists other providers than this root uses` | make sure the lock covers the providers used by the root and its modules, then regenerate it as above |
| `Provider dependency changes detected` during `terraform init with the approved plan's lock file` | check for a provider address OpenTofu rewrites on every init; fix the source as above, commit the regenerated lock and release again for a new plan |

`warn`, or no value, lets planning proceed for the missing or mismatched committed locks described
above. It does not relax read-only init when deploying an approved plan with a saved lock.
A checksum error means the package differs from the one locked. Find out why before changing
the lock.
