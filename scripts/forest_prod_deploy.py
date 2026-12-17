"""Run inside the Forest ECS deployment lock, after account verification."""

import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from forest_ci_paths import newer_forest_commit


POLL_SECONDS = 15
WAIT_SECONDS = 25 * 60
PROD_READY = "https://registry.api.forest.understory.sh/health/ready"
RUN_ORDER = "io.understory.forest-promotion"
DIGEST = re.compile(r"sha256:[a-f0-9]{64}")


class DeployError(RuntimeError):
    pass


PROBE_ERRORS = (DeployError, subprocess.SubprocessError, OSError, ValueError, KeyError)


def aws(*args):
    result = subprocess.run(
        ["aws", "ecs", *args, "--region", os.environ["AWS_REGION"], "--output", "json"],
        check=True, stdout=subprocess.PIPE, text=True, timeout=30,
    )
    return json.loads(result.stdout)


def service():
    result = aws("describe-services", "--cluster", os.environ["ECS_CLUSTER"], "--services", "forest")
    if result["failures"] or len(result["services"]) != 1:
        raise DeployError("ECS did not return the Forest service")
    return result["services"][0]


def primary(svc):
    deployments = [d for d in svc["deployments"] if d["status"] == "PRIMARY"]
    if len(deployments) != 1:
        raise DeployError("ECS did not report exactly one PRIMARY deployment")
    return deployments[0]


def batches(items, size):
    for i in range(0, len(items), size):
        yield items[i:i + size]


def running_arns():
    return aws("list-tasks", "--cluster", os.environ["ECS_CLUSTER"], "--service-name", "forest",
               "--desired-status", "RUNNING")["taskArns"]


def primary_tasks(svc, deployment):
    """Ignores older deployments' tasks, which drain their in-flight runs under protection."""
    desired = svc["desiredCount"]
    if not (deployment["rolloutState"] in ("COMPLETED", "IN_PROGRESS") and desired > 0
            and deployment["runningCount"] == desired and deployment["pendingCount"] == 0):
        return []
    arns = running_arns()
    if len(set(arns)) != len(arns):
        return []
    tasks = []
    for batch in batches(arns, 100):
        tasks.extend(aws("describe-tasks", "--cluster", os.environ["ECS_CLUSTER"], "--tasks", *batch)["tasks"])
    mine = [t for t in tasks if t["startedBy"] == deployment["id"]]
    if len(mine) != desired or not all(t["lastStatus"] == "RUNNING"
                                       and t["taskDefinitionArn"] == deployment["taskDefinition"]
                                       for t in mine):
        return []
    return mine


def runtime_digest(tasks):
    digests = set()
    for task in tasks:
        containers = [c for c in task["containers"] if c["name"] == "forest"]
        if len(containers) != 1 or containers[0]["lastStatus"] != "RUNNING":
            return None
        digests.add(containers[0].get("imageDigest") or "")
    if len(digests) == 1:
        digest = digests.pop()
        if DIGEST.fullmatch(digest):
            return digest
    return None


def until(label, probe, interval=POLL_SECONDS, *, log=None):
    deadline = time.monotonic() + WAIT_SECONDS
    while True:
        result = probe()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise DeployError(f"Timed out waiting for {label}")
        if result:
            return result
        print(f"Waiting for {label}", flush=True, file=log)
        time.sleep(min(interval, remaining))


def forest_container(revision):
    definition = aws("describe-task-definition", "--task-definition", revision)["taskDefinition"]
    containers = definition["containerDefinitions"]
    servers = [c for c in containers if c["name"] == "forest"]
    if definition["taskDefinitionArn"] != revision or len(servers) != 1:
        raise DeployError(f"Could not verify the Forest image for {revision}")
    server = servers[0]
    readers = [c for c in containers if c["name"] == "forest-native-init"]
    if not readers and any(row["name"] == "FOREST_NATIVE_ROUTES"
                           for row in server.get("environment", [])):
        raise DeployError("Cannot verify that the previous Forest native routes are inactive")
    # Old tasks may remain live while the new image boots. Without a clearance
    # or proposal their catalog cannot admit native work during the rollout.
    for reader in readers:
        controls = ("_CLEARANCE", "_PROPOSAL")
        if (reader.get("environmentFiles")
                or any(row["name"].endswith(controls) and row["value"]
                       for row in reader.get("environment", []))
                or any(row["name"].endswith(controls) for row in reader.get("secrets", []))):
            raise DeployError("Remove native clearances and proposals from running Forest tasks before rollout")
    return server


def pinned_image(image):
    return re.fullmatch(r"ghcr\.io/understory-io/forest@sha256:[a-f0-9]{64}", image) is not None


def ready(url):
    result = subprocess.run(
        ["curl", "--silent", "--output", "/dev/null", "--write-out", "%{http_code}",
         "--max-time", "10", url], capture_output=True, text=True, timeout=12,
    )
    return result.returncode == 0 and result.stdout == "200"


def healthy_candidate(svc, deployment, image_digest, runtime):
    tasks = primary_tasks(svc, deployment)
    return (bool(tasks) and runtime_digest(tasks) in (image_digest, runtime)
            and all(t["healthStatus"] == "HEALTHY" for t in tasks))


def dev_candidate(image_digest, runtime, *, revision=None):
    svc = service()
    deployment = primary(svc)
    if revision is not None and deployment["taskDefinition"] != revision:
        return None
    if deployment["rolloutState"] == "FAILED":
        raise DeployError(f"ECS reported a failed deployment of {deployment['taskDefinition']}")
    if (svc["runningCount"] != svc["desiredCount"] or svc["pendingCount"] != 0
            or any(d["runningCount"] or d["pendingCount"]
                   for d in svc["deployments"] if d["status"] != "PRIMARY")):
        return None
    if healthy_candidate(svc, deployment, image_digest, runtime):
        return deployment["id"]
    return None


def verify_dev(revision, image, runtime):
    if (not pinned_image(image) or forest_container(revision)["image"] != image
            or not DIGEST.fullmatch(runtime)):
        raise DeployError("Dev task definition does not pin the candidate image")
    image_digest = image.split("@")[1]
    return until(f"the exact Forest dev candidate on {revision}",
                 lambda: dev_candidate(image_digest, runtime, revision=revision), interval=5, log=sys.stderr)


def confirm_dev(image, runtime, deployment_id):
    # The ECS deployment ID binds its immutable task definition without passing
    # a task-definition ARN through GitHub's secret-filtered workflow outputs.
    if (not deployment_id or not pinned_image(image) or not DIGEST.fullmatch(runtime)
            or dev_candidate(image.split("@")[1], runtime) != deployment_id):
        raise DeployError("Forest dev no longer serves the candidate verified before the public probes")


def verify(revision, image_digest, runtime, url, deployment_id):
    successes = 0
    streak_id = None

    def probe():
        nonlocal successes, streak_id
        svc = service()
        deployment = primary(svc)
        candidate = deployment["taskDefinition"] == revision and deployment["id"] == deployment_id
        if candidate and deployment["rolloutState"] == "FAILED":
            raise DeployError(f"ECS reported a failed deployment of {revision}")
        if streak_id != deployment["id"]:
            streak_id = deployment["id"]
            successes = 0
        healthy = candidate and healthy_candidate(svc, deployment, image_digest, runtime)
        successes = successes + 1 if healthy and ready(url) else 0
        return successes >= 3

    until(f"readiness at {url} on {revision}", probe, interval=5)


def surge_room(svc):
    """A rollout needs room for a new task beside every task still draining."""
    ceiling = svc["desiredCount"] * svc["deploymentConfiguration"]["maximumPercent"] // 100
    return svc["runningCount"] + svc["pendingCount"] + svc["desiredCount"] <= ceiling


def snapshot():
    svc = service()
    deployment = primary(svc)
    tasks = primary_tasks(svc, deployment)
    if not tasks or not all(t["healthStatus"] == "HEALTHY" for t in tasks):
        return None
    digest = runtime_digest(tasks)
    latest = service()
    current = primary(latest)
    if (digest and current["id"] == deployment["id"]
            and current["taskDefinition"] == deployment["taskDefinition"]
            and current["runningCount"] == latest["desiredCount"] and current["pendingCount"] == 0
            and surge_room(latest)):
        return deployment["taskDefinition"], deployment["id"], digest
    return None


def fresh():
    sha = os.environ["GITHUB_SHA"]
    subprocess.run(["git", "fetch", "--quiet", "origin", "main"], check=True, timeout=30)
    subprocess.run(["git", "merge-base", "--is-ancestor", sha, "origin/main"], check=True, timeout=10)
    return not newer_forest_commit(sha, "origin/main")


def order(container):
    value = (container.get("dockerLabels") or {}).get(RUN_ORDER)
    if value is None:
        return (0, 0)  # Previous task definitions predate automatic promotion.
    if not re.fullmatch(r"[1-9][0-9]*\.[1-9][0-9]*", value):
        raise DeployError("Invalid Forest promotion order on task definition")
    return tuple(map(int, value.split(".")))


def update(revision):
    result = aws("update-service", "--cluster", os.environ["ECS_CLUSTER"], "--service", "forest",
                 "--task-definition", revision, "--query", "service")
    deployment = primary(result)
    if deployment["taskDefinition"] != revision or not deployment["id"]:
        raise DeployError(f"ECS did not confirm ownership of deployment for {revision}")
    return deployment["id"]


def log_summary(lines):
    text = "\n".join(lines) + "\n"
    print(text, flush=True)
    if summary_path := os.getenv("GITHUB_STEP_SUMMARY"):
        with Path(summary_path).open("a") as output:
            output.write(text)


def preflight():
    start = time.monotonic()
    try:
        previous, deployment_id, digest = until("a healthy Forest prod PRIMARY deployment with room to roll out", snapshot)
        if not pinned_image(forest_container(previous)["image"]):
            raise DeployError("Previous Forest task definition has a mutable image; cannot guarantee rollback")
    finally:
        log_summary([f"### Forest prod preflight wait: {time.monotonic() - start:.0f} seconds"])
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        output.write(f"previous={previous}\nprevious_deployment={deployment_id}\nprevious_digest={digest}\n")


def promote(candidate, image, runtime, previous, previous_id, previous_digest):
    summary = ["### Forest prod promotion", f"- Candidate: `{candidate}`", f"- Image: `{image}`",
               f"- Previous: `{previous}`"]
    try:
        candidate_container = forest_container(candidate)
        previous_container = forest_container(previous)
        if not pinned_image(image) or candidate_container["image"] != image or not DIGEST.fullmatch(runtime):
            raise DeployError("Candidate task definition does not pin the digest verified in dev")
        if not pinned_image(previous_container["image"]) or not DIGEST.fullmatch(previous_digest):
            raise DeployError("Previous Forest image is not pinned and verified for rollback")
        candidate_order = (int(os.environ["GITHUB_RUN_NUMBER"]), int(os.environ["GITHUB_RUN_ATTEMPT"]))
        if order(candidate_container) != candidate_order:
            raise DeployError("Candidate task definition does not record this workflow run")
        if not fresh() or order(previous_container) >= candidate_order:
            summary.append("- Skipped: a later main change or already promoted run superseded this candidate")
            return
        if snapshot() != (previous, previous_id, previous_digest):
            raise DeployError("Forest prod changed after preflight; no deployment sent")
        print(f"Dev-verified candidate: {image} ({candidate})", flush=True)
        deployment_id = None
        try:
            deployment_id = update(candidate)
            summary.append(f"- Candidate deployment: `{deployment_id}`")
            verify(candidate, image.split("@")[1], runtime, PROD_READY, deployment_id)
        except PROBE_ERRORS as failure:
            summary.append("- Candidate health: failed or could not be verified")
            try:
                if deployment_id is None:
                    raise DeployError("UpdateService did not confirm a deployment ID; refusing an unfenced rollback")
                current = primary(service())
                if current["taskDefinition"] == candidate and current["id"] == deployment_id:
                    restore_id = update(previous)
                elif current["taskDefinition"] == previous:
                    restore_id = current["id"]
                else:
                    raise DeployError(f"Unowned PRIMARY deployment {current['id']}; refusing to overwrite it")
                verify(previous, previous_digest, previous_digest, PROD_READY, restore_id)
            except PROBE_ERRORS as rollback:
                summary.append("- Rollback: not verified; operator action required")
                raise DeployError(f"Prod failed ({failure}); rollback not verified ({rollback})") from rollback
            summary.append("- Rollback: previous revision verified healthy")
            raise DeployError(f"Prod failed; previous revision verified healthy: {failure}") from failure
        summary.append("- Candidate health: verified; no rollback")
    finally:
        log_summary(summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="mode", required=True)
    subcommands.add_parser("preflight")
    for mode in ("verify-dev", "confirm-dev", "promote"):
        command = subcommands.add_parser(mode)
        if mode != "confirm-dev":
            command.add_argument("revision")
        for arg in ("image", "runtime"):
            command.add_argument(arg)
        if mode == "confirm-dev":
            command.add_argument("deployment_id")
        if mode == "promote":
            for arg in ("previous", "previous_id", "previous_digest"):
                command.add_argument(arg)
    args = parser.parse_args()
    if args.mode == "preflight":
        preflight()
    elif args.mode == "verify-dev":
        print(verify_dev(args.revision, args.image, args.runtime))
    elif args.mode == "confirm-dev":
        confirm_dev(args.image, args.runtime, args.deployment_id)
    else:
        promote(args.revision, args.image, args.runtime, args.previous, args.previous_id, args.previous_digest)


if __name__ == "__main__":
    try:
        main()
    except PROBE_ERRORS as error:
        raise SystemExit(f"Forest ECS: {error}") from error
