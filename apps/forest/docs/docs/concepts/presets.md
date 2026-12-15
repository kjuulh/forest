# Presets

A preset gives every project with certain tags the same triggers, release pipelines and policies. An organisation defines its standard ways of shipping once, for example "data services go to `data-dev`, then `data-prod`". A project picks one by tagging itself in `forest.cue`, and can still change any part of it for itself.

In the API, the CLI and the Terraform provider, a preset is an **organisation rule set** (`forest_org_rule_set`).

## Choosing a preset

A preset's selector names the tags a project must carry, all of them. A project declares its tags in `forest.cue`:

```cue
project: sdk.#ForestProject & {
	name:         "canopy-slack-ingest"
	organisation: "understory"
	metadata: tags: ["data-service"]
}
```

`forest release annotate` sends the project's metadata before it records the release, so a new tag takes effect on that release's triggers (forest CLI since v0.3.20). `forest publish` sends it too. Removing the tag removes the preset's resources from the project on the next sync.

A selector can also include or exclude projects by name, match a name pattern or match other metadata. Tags are the usual way in, because the project owns the choice.

On forest-server releases after v0.3.24, a project update saves the fields and their preset changes together. If Forest cannot validate or apply the presets, the previous fields and resources stay in place. `forest release annotate` logs a metadata sync failure and continues with the registered configuration. Older servers could leave a partially applied change after the same warning.

## What a project gets

For each matching project, Forest creates the preset's triggers, pipelines and policies as ordinary project resources with the preset's names. They show up in `forest project trigger list` and the UI like any other. When the preset changes, Forest updates every project's copy.

## Overriding a preset

A project changes a preset's resource by editing it, for example `forest project trigger update` or the UI. The edit makes that resource the project's own: Forest stops updating it from the preset, and the project's other preset resources keep following.

| You want to | Do this |
|---|---|
| Change one trigger, pipeline or policy for one project | Edit it. It becomes the project's override. |
| Turn one off for one project | Disable it. A disabled override stays disabled. |
| Go back to the preset's version | Delete the project's copy. Forest recreates it from the preset straight away. |
| Leave the preset entirely | Remove the tag from `forest.cue`. |

A resource the project created itself before it took the tag is already an override: the preset never replaces a resource that it didn't create.

Deleting a preset resource that you have not edited recreates it at once, because the project still carries the tag. Disable it instead, or remove the tag.
