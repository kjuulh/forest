# Integration Events

Since v0.3.20, Forest tells other tools what it did through **integration events**: versioned records of outcomes that Forest is sure about. The first is "this release rolled a workload out". An organisation connects tools to those events with **event sink integrations**, each translating an event into the tool's payload with a small Rhai script. The first use is a deployment marker on Dash0 dashboards.

## Why not the release notifications?

Slack and webhook notifications are for people. They also report plan runs and no-op applies as successes, and a notification can be lost if Forest restarts at the wrong moment. Integration events are stricter:

- **Only real rollouts.** Before a Terraform deploy applies, Forest reads the plan and classifies it. A `rollout` creates or updates a workload resource (an ECS service or task definition, a Lambda function, a Kubernetes workload, a Helm release) beyond its tags. A plan stage, an apply that changes nothing, a tag-only change and an infrastructure-only change produce no deployment event.
- **Written with the outcome.** The event is stored in the same transaction that marks the release succeeded or failed, so they cannot disagree. If writing the event fails, the release is still recorded; an integration can never block a deploy.
- **One per release and outcome.** A redeploy of the same image is a new release and gets a new event.

## Events, sinks and mappings

```text
release rolls out ──► integration event ──► per-org event sink integration ──► Dash0
                      (forest-server)        filter → Rhai mapping → sink
```

- **Event.** The JSON document described in [Integration events reference](../reference/integration-events.md#event-schema). It carries the project, environment, destination, release, version, commit and what changed.
- **Sink.** An endpoint and how to send a credential, defined by the Forest operator and offered to specific organisations. Organisations cannot point Forest at arbitrary URLs.
- **Integration.** An organisation's choice of sink, with a **credential** (one of the organisation's own secrets), filters (projects, environments, event types) and a **mapping**: a Rhai script that turns the event into the sink's payload. Scripts run sandboxed, with no network, files or credentials, and must finish within 50 ms. After v0.3.21 forest-server stores these definitions, so they can be managed with Terraform; Forage delivers them and shows their deliveries ([decision](https://github.com/understory-io/forest/blob/main/docs/decisions/event-sinks-in-forest.md)).

## Delivery

Delivery is **at least once**. Forage records one delivery per integration and event before it acknowledges the event, then sends it, retrying temporary failures for up to 24 hours. A sink that is down never affects a deploy or another sink. In rare cases, such as a timeout after the sink accepted the request, a marker can arrive twice.

Each integration's page lists its recent deliveries with status, attempts and the last error, and failed ones can be resent.

## Credentials

An integration names one of its organisation's [secrets](organisation-secrets.md), never a value. When it sends, Forage asks Forest for that value as Forest's own service account, for that organisation only. Forest records every such use. The value is never stored by Forage, shown in the UI or passed to a mapping script.

## Next

- [Send deployment events to Dash0](../guides/integration-event-sinks.md)
- [Integration events reference](../reference/integration-events.md)
