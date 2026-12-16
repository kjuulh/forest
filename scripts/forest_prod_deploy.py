"""Run inside the Forest ECS deployment lock, after account verification."""

import argparse
import json
import os
import posixpath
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
    containers = [c for c in definition["containerDefinitions"] if c["name"] == "forest"]
    if definition["taskDefinitionArn"] != revision or len(containers) != 1:
        raise DeployError(f"Could not verify the Forest image for {revision}")
    return containers[0]


def pinned_image(image):
    return re.fullmatch(r"ghcr\.io/understory-io/forest@sha256:[a-f0-9]{64}", image) is not None


def ready(url):
    result = subprocess.run(
        ["curl", "--silent", "--output", "/dev/null", "--write-out", "%{http_code}",
         "--max-time", "10", url], capture_output=True, text=True, timeout=12,
    )
    return result.returncode == 0 and result.stdout == "200"


# Reservations have no release authority. A time-limited operator envelope can
# add an intake receipt or a bootstrap proposal to its own route, not choose a different target.
DATA_DEV = {
    "organisation": "understory", "project": "infrastructure-data",
    "project_id": "948669f1-de1a-4ace-ad32-7a91284a3101",
    "repository": "https://github.com/understory-io/infrastructure-data",
    "git_ref": "refs/heads/data-dev",
    "environment": "data-dev", "environment_id": "f398de0a-ccab-4089-82b4-2d5914b3d18c",
    "destination": "data-dev", "destination_id": "01a27951-c4ab-7db2-aaa4-f3d5d8fec74f",
    "pipeline_id": "457b8285-c16b-4fee-b9a7-ac15ed5f0712",
}
AWS = {
    "organisation": "understory", "project": "infrastructure-aws",
    "project_id": "126141eb-3cdf-4ce0-98b2-850a97c94311",
    "repository": "https://github.com/understory-io/infrastructure-aws",
    "git_ref": "refs/heads/main",
    "environment": "aws", "environment_id": "4e98c671-10b8-478a-94f6-2de191120181",
    "destination": "aws", "destination_id": "01a27b17-c383-7e03-8eeb-de98ac78f5b0",
    "pipeline_id": "43694cd2-a5a6-4674-a42e-143fa04597af",
}
IAM_CORE = {
    "organisation": "understory", "project": "infrastructure-iam-core",
    "project_id": "e1b04dc8-4cb9-454c-8919-0e25824cfee8",
    "repository": "https://github.com/understory-io/infrastructure-iam-core",
    "git_ref": "refs/heads/main",
    "environment": "iam-core", "environment_id": "80ef44bd-a697-4560-9301-17ea08a35d56",
    "destination": "iam-core", "destination_id": "01a27b17-c383-7e03-8eeb-de8e581bb555",
    "pipeline_id": "c7e17ad3-452e-4193-aabd-fec1b2b1160d",
}

PLATFORM = ("infrastructure-platform", "7b0e8eb8-930b-4628-83e7-9d35824f5fec")
CORE = ("infrastructure-core", "78682c1a-f006-43c4-94e3-aefb49e1e865")
FINANCE = ("infrastructure-finance", "d79467b6-d74b-405b-8a2f-ff1e8610b132")
DEV = ("dev", "4b2f8ef0-a9ae-4d71-9b72-10ac2befe857")
PROD = ("prod", "95ad1687-0a7b-47e0-9301-d78df5d637f2")
FINANCE_ENV = ("finance", "58a01cc5-556b-4196-8629-49d718a67286")
STRIPE = ("infrastructure-stripe", "8c30e306-a76b-49ef-9508-70ca97db2a9b")


def native_route(project, environment, destination, destination_id, pipeline_id, *, branch=None):
    project, project_id = project
    environment, environment_id = environment
    return {
        "organisation": "understory", "project": project, "project_id": project_id,
        "repository": f"https://github.com/understory-io/{project}",
        "git_ref": f"refs/heads/{branch or environment}",
        "environment": environment, "environment_id": environment_id,
        "destination": destination, "destination_id": destination_id, "pipeline_id": pipeline_id,
    }


NATIVE_ROUTES = (
    native_route(FINANCE, FINANCE_ENV, "finance", "01a27951-c4ae-7900-9edf-006ad606e41f",
                 "80ea45fa-6676-4415-af59-338377f2810b", branch="main"),
    native_route(PLATFORM, DEV, "platform-dev", "01a27951-c4a8-79b2-b997-98707bb400d1",
                 "a99abce3-5c93-4a28-8f40-ea8d25aada32"),
    native_route(PLATFORM, PROD, "platform-prod", "01a27951-c4a9-7982-8253-26c8229cdb0a",
                 "979dc457-b39c-46ce-b668-f1c1f0f03c35"),
    native_route(CORE, DEV, "core-dev", "01a27b13-c0df-7b40-b71d-b76133a3651f",
                 "b325fc05-970e-4ac1-912b-c9e5c987323a"),
    native_route(CORE, PROD, "core-prod", "01a27b1c-9023-7532-b4f8-7691637baca1",
                 "aba88196-21b4-4940-82d0-9004c728bced"),
)
STRIPE_ROUTES = (
    native_route(STRIPE, ("stripe-dev", "ddb4166b-08db-4b7e-bb7e-7398abef378e"), "stripe-dev",
                 "01a27b35-4e63-76b3-9f59-0c2c8a7186a5", "fcc05875-3420-4b4b-af4c-788f73afae67", branch="dev"),
    native_route(STRIPE, ("stripe-prod", "e3fe195a-5c51-450e-950a-3142fd685df5"), "stripe-prod",
                 "01a27b35-4e61-7240-ad0c-6ba0156594d2", "b53d14c0-503c-4319-82fa-6a763f792dc0", branch="prod"),
)
READER = "forest-native-init"
INSTALL = ["/usr/bin/timeout", "--kill-after=3", "100", "/usr/local/bin/install-native-reader"]
INSTALL_COMBINED = [*INSTALL[:2], "115", INSTALL[-1]]
ROOT = "/usr/local/share/forest"
MOUNTS = ("providers", "git-modules", "routes", "previews", "reader-reviews", "clearances")
NEW_CLEARANCES = tuple(f"{r['destination'].upper().replace('-', '_')}_CLEARANCE" for r in NATIVE_ROUTES)
STRIPE_CLEARANCES = ("STRIPE_DEV_CLEARANCE", "STRIPE_PROD_CLEARANCE")
BOOTSTRAP_MODES = ("bootstrap", "combined-routes")
NATIVE_MODES = ("native-routes", "combined-routes")


def install_reader(task, mode, clearance, native_clearances=None, *, aws_clearance="", iam_core_clearance="",
                   aws_proposal="", iam_core_proposal=""):
    if task["family"] != "forest" or mode not in ("", "data-dev", *BOOTSTRAP_MODES, *NATIVE_MODES):
        raise DeployError("Invalid Forest prod reader configuration")
    bootstrap = (("AWS", aws_clearance, aws_proposal), ("IAM_CORE", iam_core_clearance, iam_core_proposal))
    for root, intake, proposal in bootstrap:
        if proposal and (mode not in BOOTSTRAP_MODES or intake):
            raise DeployError(f"{root}_PROPOSAL requires a bootstrap reservation without {root}_CLEARANCE")
    server, = (c for c in task["containerDefinitions"] if c["name"] == "forest")
    # Start from Terraform's shape, even when the latest revision came from CI.
    remove_reader(task, server)
    if not mode:
        return
    routes = [DATA_DEV]
    controls = {"DATA_DEV_CLEARANCE": clearance}
    if mode in BOOTSTRAP_MODES:
        routes.extend((AWS, IAM_CORE))
        for root, intake, proposal in bootstrap:
            controls[f"{root}_CLEARANCE"] = intake
            if proposal:
                controls[f"{root}_PROPOSAL"] = proposal
    if mode in NATIVE_MODES:
        routes.extend(NATIVE_ROUTES)
        allowed = tuple(name for name in NEW_CLEARANCES
                        if mode == "native-routes" or name != "CORE_PROD_CLEARANCE")
        if mode == "combined-routes":
            routes.extend(STRIPE_ROUTES)
            allowed += STRIPE_CLEARANCES
        native_clearances = native_clearances or {}
        if any(name not in allowed for name in native_clearances):
            raise DeployError("Unknown or held native reader evidence binding")
        controls.update((name, native_clearances.get(name, "")) for name in allowed)
    for fields in (("destination",), ("destination_id",), ("pipeline_id",), ("repository", "git_ref")):
        if len({tuple(route[key] for key in fields) for route in routes}) != len(routes):
            raise DeployError(f"Duplicate native route binding: {', '.join(fields)}")
    # Keep the legacy evidence budgets. The combined profile shares the exact
    # rendered task limit with the server, sidecars and both evidence families.
    budget_kib = {"native-routes": 48, "combined-routes": 64}.get(mode, 24)
    if sum(map(len, controls.values())) > budget_kib * 1024:
        raise DeployError(f"Native evidence exceeds the combined {budget_kib} KiB limit")
    for name, value in controls.items():
        if value and (len(value) > 24 * 1024 or not re.fullmatch(r"[1-9][0-9]{9}:[A-Za-z0-9+/]+={0,2}", value)):
            raise DeployError(f"Invalid {name} evidence envelope")
    settings = {e["name"]: e["value"] for e in server["environment"]}
    if not pinned_image(server["image"]) or settings.get("S3_BUCKET") != "understory-forest-blobs-production":
        raise DeployError("Expected the pinned Forest image and production blob store")
    bindings = [s for s in server["secrets"] if s["name"] in ("S3_ACCESS_KEY", "S3_SECRET_KEY")]
    if len(bindings) != 2 or bindings[0]["name"] == bindings[1]["name"]:
        raise DeployError("Missing Forest blob store bindings")

    volumes = task.setdefault("volumes", [])
    mounts = server.setdefault("mountPoints", [])
    paths = {f"{ROOT}/{directory}/" for directory in MOUNTS}
    mounted = {posixpath.normpath(m["containerPath"]).rstrip("/") + "/" for m in mounts}
    names = {f"native-{d}" for d in MOUNTS}
    if (any(e["name"] == "FOREST_NATIVE_ROUTES" for e in server["environment"])
            or any(v["name"] in names for v in volumes)
            or any(path.startswith(m) or m.startswith(path) for m in mounted for path in paths)
            or any(m["sourceVolume"] in names for c in task["containerDefinitions"]
                   for m in c.get("mountPoints", []))):
        raise DeployError("Existing native worker configuration conflicts with the reader")

    init = {
        "name": READER, "image": server["image"], "essential": False,
        "repositoryCredentials": server["repositoryCredentials"],
        "entryPoint": INSTALL_COMBINED if mode in NATIVE_MODES else INSTALL,
        "user": "0:0", "startTimeout": 120,
        "readonlyRootFilesystem": True, "linuxParameters": {"capabilities": {"drop": ["ALL"]}},
        "secrets": bindings, "mountPoints": [],
        "environment": [
            {"name": "RESERVED_ROUTES", "value": json.dumps(routes, separators=(",", ":"))},
            *({"name": name, "value": value} for name, value in controls.items()),
        ],
    }
    if mode in NATIVE_MODES:
        init["environment"].append({"name": "NATIVE_WORKER", "value": mode})
    for directory in MOUNTS:
        name = f"native-{directory}"
        volumes.append({"name": name})
        mounts.append({"sourceVolume": name, "containerPath": f"{ROOT}/{directory}", "readOnly": True})
        init["mountPoints"].append({"sourceVolume": name, "containerPath": f"/native/{directory}", "readOnly": False})
    task["containerDefinitions"].append(init)
    server.setdefault("dependsOn", []).append({"containerName": READER, "condition": "SUCCESS"})
    server["environment"].append({"name": "FOREST_NATIVE_ROUTES", "value": f"{ROOT}/routes/catalog.json"})


def remove_reader(task, server):
    init = next((c for c in task["containerDefinitions"] if c["name"] == READER), None)
    if init is None:
        return
    names = {f"native-{d}" for d in MOUNTS}
    if (init.get("entryPoint") not in (INSTALL, INSTALL_COMBINED)
            or {m["sourceVolume"] for m in init["mountPoints"]} != names
            or any(v.get("efsVolumeConfiguration") or v.get("configuredAtLaunch")
                   for v in task["volumes"] if v["name"] in names)
            or [e["value"] for e in server["environment"] if e["name"] == "FOREST_NATIVE_ROUTES"]
            != [f"{ROOT}/routes/catalog.json"]):
        raise DeployError("Unrecognised native reader overlay")
    task["containerDefinitions"].remove(init)
    task["volumes"] = [v for v in task["volumes"] if v["name"] not in names]
    server["mountPoints"] = [m for m in server["mountPoints"] if m["sourceVolume"] not in names]
    server["dependsOn"] = [d for d in server["dependsOn"] if d["containerName"] != READER]
    server["environment"] = [e for e in server["environment"] if e["name"] != "FOREST_NATIVE_ROUTES"]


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
    subcommands.add_parser("install-reader").add_argument("definition", type=Path)
    for mode in ("verify-dev", "promote"):
        command = subcommands.add_parser(mode)
        for arg in ("revision", "image", "runtime"):
            command.add_argument(arg)
        if mode == "promote":
            for arg in ("previous", "previous_id", "previous_digest"):
                command.add_argument(arg)
    args = parser.parse_args()
    if args.mode == "install-reader":
        task = json.loads(args.definition.read_text())
        mode = os.environ.get("NATIVE_WORKER", "")
        options = dict(aws_proposal=os.environ.get("AWS_PROPOSAL", ""),
                       iam_core_proposal=os.environ.get("IAM_CORE_PROPOSAL", ""))
        if mode in BOOTSTRAP_MODES:
            options.update(aws_clearance=os.environ.get("AWS_CLEARANCE", ""),
                           iam_core_clearance=os.environ.get("IAM_CORE_CLEARANCE", ""))
        if mode in NATIVE_MODES:
            options["native_clearances"] = {
                name: os.environ[name] for name in (*NEW_CLEARANCES, *STRIPE_CLEARANCES)
                if os.environ.get(name)
            }
        install_reader(task, mode, os.environ.get("DATA_DEV_CLEARANCE", ""), **options)
        definition = json.dumps(task, separators=(",", ":"))
        if len(definition) > 65536:
            raise DeployError("Forest task definition exceeds the ECS 64 KiB limit")
        args.definition.write_text(definition)
    elif args.mode == "preflight":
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
