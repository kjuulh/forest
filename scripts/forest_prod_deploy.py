"""Run inside the Forest ECS deployment lock, after account verification."""

import argparse
import json
import os
import re
import subprocess
import time
from pathlib import Path


POLL_SECONDS = 15
WAIT_SECONDS = 25 * 60
DEV_READY = "https://registry.api.forest.development.understory.sh/health/ready"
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


def converged(svc, deployment):
    desired = svc["desiredCount"]
    # ECS can retain an empty DRAINING deployment and report IN_PROGRESS
    # indefinitely. A retired deployment with any work still prevents success.
    return (deployment["rolloutState"] in ("COMPLETED", "IN_PROGRESS") and desired > 0
            and svc["runningCount"] == deployment["runningCount"] == desired
            and svc["pendingCount"] == deployment["pendingCount"] == 0
            and all(d["id"] == deployment["id"] or (d["runningCount"] == d["pendingCount"] == 0)
                    for d in svc["deployments"]))


def batches(items, size):
    for i in range(0, len(items), size):
        yield items[i:i + size]


def running_arns():
    return aws("list-tasks", "--cluster", os.environ["ECS_CLUSTER"], "--service-name", "forest",
               "--desired-status", "RUNNING")["taskArns"]


def running_tasks(svc, deployment):
    arns = running_arns()
    if len(set(arns)) != len(arns) or len(arns) != svc["desiredCount"]:
        return []
    tasks = []
    for batch in batches(arns, 100):
        response = aws("describe-tasks", "--cluster", os.environ["ECS_CLUSTER"], "--tasks", *batch)
        reported = response["tasks"]
        if (response["failures"] or len(reported) != len(batch)
                or {t["taskArn"] for t in reported} != set(batch)):
            return []
        tasks.extend(reported)
    if not all(t["lastStatus"] == "RUNNING" and t["startedBy"] == deployment["id"]
               and t["taskDefinitionArn"] == deployment["taskDefinition"] for t in tasks):
        return []
    return tasks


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


def unprotected(tasks):
    for batch in batches([t["taskArn"] for t in tasks], 10):
        response = aws("get-task-protection", "--cluster", os.environ["ECS_CLUSTER"], "--tasks", *batch)
        states = response["protectedTasks"]
        if (response["failures"] or len(states) != len(batch)
                or {t["taskArn"] for t in states} != set(batch)
                or any(t["protectionEnabled"] is not False for t in states)):
            return False
    return True


def until(label, probe, interval=POLL_SECONDS):
    deadline = time.monotonic() + WAIT_SECONDS
    while True:
        result = probe()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise DeployError(f"Timed out waiting for {label}")
        if result:
            return result
        print(f"Waiting for {label}", flush=True)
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


def verify(revision, image_digest, runtime, url, deployment_id=None):
    successes = 0
    streak_id = None

    def probe():
        nonlocal successes, streak_id
        svc = service()
        deployment = primary(svc)
        candidate = deployment["taskDefinition"] == revision
        if deployment_id is not None and deployment["id"] != deployment_id:
            candidate = False
        if candidate and deployment["rolloutState"] == "FAILED":
            raise DeployError(f"ECS reported a failed deployment of {revision}")
        if streak_id != deployment["id"]:
            streak_id = deployment["id"]
            successes = 0
        tasks = running_tasks(svc, deployment) if candidate and converged(svc, deployment) else []
        healthy = (bool(tasks) and runtime_digest(tasks) in (image_digest, runtime)
                   and all(t["healthStatus"] == "HEALTHY" for t in tasks))
        successes = successes + 1 if healthy and ready(url) else 0
        return successes >= 3

    until(f"readiness at {url} on {revision}", probe, interval=5)


def idle_snapshot():
    svc = service()
    deployment = primary(svc)
    tasks = running_tasks(svc, deployment) if converged(svc, deployment) else []
    if not tasks or not all(t["healthStatus"] == "HEALTHY" for t in tasks) or not unprotected(tasks):
        return None
    digest = runtime_digest(tasks)
    latest = service()
    latest_primary = primary(latest)
    arns = running_arns()
    if (digest and latest_primary["id"] == deployment["id"]
            and latest_primary["taskDefinition"] == deployment["taskDefinition"]
            and converged(latest, latest_primary) and latest["desiredCount"] == len(tasks) == len(arns)
            and set(arns) == {t["taskArn"] for t in tasks}):
        return deployment["taskDefinition"], deployment["id"], digest
    return None


def fresh():
    sha = os.environ["GITHUB_SHA"]
    subprocess.run(["git", "fetch", "--quiet", "origin", "main"], check=True, timeout=30)
    subprocess.run(["git", "merge-base", "--is-ancestor", sha, "origin/main"], check=True, timeout=10)
    newer = subprocess.check_output([
        "git", "rev-list", "--full-history", "-1", f"{sha}..origin/main", "--", "apps/forest",
        "apps/terraform-provider-forest", ".github/workflows/ci.yaml",
        ".github/workflows/deploy-ecs.yml", "scripts/forest_prod_deploy.py",
    ], text=True, timeout=20)
    return not newer.strip()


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
        previous, deployment_id, digest = until("idle Forest prod (all running tasks unprotected)", idle_snapshot)
        if not pinned_image(forest_container(previous)["image"]):
            raise DeployError("Previous Forest task definition has a mutable image; cannot guarantee rollback")
    finally:
        log_summary([f"### Forest prod idle wait: {time.monotonic() - start:.0f} seconds"])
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
        if idle_snapshot() != (previous, previous_id, previous_digest):
            raise DeployError("Forest prod changed or became busy after preflight; no deployment sent")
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
    for mode in ("verify-dev", "promote"):
        command = subcommands.add_parser(mode)
        for arg in ("revision", "image", "runtime"):
            command.add_argument(arg)
        if mode == "promote":
            for arg in ("previous", "previous_id", "previous_digest"):
                command.add_argument(arg)
    args = parser.parse_args()
    if args.mode == "preflight":
        preflight()
    elif args.mode == "verify-dev":
        if (not pinned_image(args.image) or forest_container(args.revision)["image"] != args.image
                or not DIGEST.fullmatch(args.runtime)):
            raise DeployError("Dev task definition does not pin the candidate image")
        verify(args.revision, args.image.split("@")[1], args.runtime, DEV_READY)
    else:
        promote(args.revision, args.image, args.runtime, args.previous, args.previous_id, args.previous_digest)


if __name__ == "__main__":
    try:
        main()
    except PROBE_ERRORS as error:
        raise SystemExit(f"Forest ECS: {error}") from error
