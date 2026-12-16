# Mirror private Terraform modules

Let an embedded Forest worker plan and deploy a Terraform root that uses private
modules, without giving Terraform credentials for the module repositories.

## Before you start

- Use an embedded worker fleet that supports the [module mirror](../reference/configuration-files.md#terraform-module-mirror). Upgrade every replica before opting in.
- Only mount repositories on workers whose jobs are all trusted with that source. Read-only mounts stop jobs from changing pins, not from reading files. Do not mount the bundle on a fleet executing code outside that trust boundary.
- Have the destination and project UUIDs, the environment, and independently reviewed commits for every remote module, including transitive dependencies. Keep a [committed provider lock](lock-terraform-providers.md).

## Prepare a destination bundle

Work outside the application repository, from a trusted checkout of the module
repository. For a reviewed `acme/widgets` commit, set `catalog` to your staging
folder, `destination_id` to the destination UUID, `reviewed_checkout` to the
absolute checkout path, and `commit` to the reviewed full SHA-1. Run:

```bash
mirror="$catalog/$destination_id/acme/widgets.git"
git init --bare "$mirror"
git -C "$mirror" fetch --no-tags --depth=1 "$reviewed_checkout" "$commit"
git -C "$mirror" update-ref "refs/forest/$commit" "$commit"
git -C "$mirror" fsck --full
```

Store a `bindings.json` beside the `acme` directory. For a root calling
`git::https://github.com/acme/widgets.git//modules/widget?ref=v1`, a binding
looks like this (replace the example UUID and commit):

```json
[
  {
    "project_id": "7ef13de6-f3fb-4204-a888-243325c05195",
    "environment": "dev",
    "repository": "acme/widgets",
    "pins": [
      {
        "tag": "v1",
        "subdirectory": "modules/widget",
        "commit": "11c44c7f6a0a0a2dd70db7d99df6685a12b345ab"
      }
    ]
  }
]
```

Repeat the fetch and retained ref for each approved commit. Include only the bare
repositories and `bindings.json`; do not copy checkout configuration, Git
credentials or provider packages. A public registry module also needs a pin;
use the [registry pin form](../reference/configuration-files.md#terraform-module-mirror)
with a reviewed snapshot.

## Mount and verify

1. Mount the finished catalog read-only at `/usr/local/share/forest/terraform-modules` on every eligible embedded worker using your normal deployment tooling. Do not install the native parity archive. Make the bundle readable by the Forest worker user.
2. In your destination configuration set `terraform_module_mirror = "required"`. Keep the destination's project owner and trusted source settings. Do not change the root's module source declarations.
3. Run a plan using your normal pipeline. Check that the plan reflects the expected module contents. Review a new plan before applying if you change the bundle. Keep the mirror enabled while plans are pending; reject or drain them before disabling it or rolling back to a server that ignores the setting.
