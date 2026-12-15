import itertools
import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace


ROOT = Path(__file__).resolve().parents[1]
DIGEST = "sha256:" + "a" * 64
RUNTIME = "sha256:" + "b" * 64
IMAGE = "ghcr.io/understory-io/forest"


def workflow(name):
    return json.loads(subprocess.check_output([
        "ruby", "-ryaml", "-rjson", "-e", 'puts JSON.generate(YAML.safe_load_file(ARGV[0], aliases: true))',
        ROOT / ".github/workflows" / name,
    ], text=True))["jobs"]


def step(job, name):
    return next(s for s in job["steps"] if s.get("name") == name)


def enabled(expression, **names):
    source = expression.removeprefix("${{").removesuffix("}}").strip()
    source = re.sub(r"!(?!=)", "not ", source).replace("&&", " and ").replace("||", " or ")
    return eval(source.strip(), {"__builtins__": {}}, {
        "cancelled": lambda: False,
        "contains": lambda items, item: item in items,
        "fromJSON": json.loads,
        **names,
    })


def bash(script, env):
    return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", script], env=env,
                          capture_output=True, text=True, timeout=10)


class ForestWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ci = workflow("ci.yaml")
        cls.deploy = workflow("deploy-ecs.yml")["deploy"]

    def test_sqlx_requires_success_to_merge_or_deploy_when_forest_is_selected(self):
        merge = self.ci["build-ok"]
        deploy = self.ci["resolve-images"]
        success = SimpleNamespace(result="success")
        gh = SimpleNamespace(repository="understory-io/forest", event_name="push", ref="refs/heads/main")
        merge_gate = step(merge, "Assert that every build which ran, passed")["run"]

        class Needs(dict):
            __getattr__ = dict.__getitem__

        for selected, result, allowed in [
            ("true", "success", True),
            ("true", "failure", False),
            ("true", "cancelled", False),
            ("true", "skipped", False),
            ("false", "skipped", True),
        ]:
            with self.subTest(selected=selected, result=result):
                needs = Needs({
                    "changes": SimpleNamespace(result="success", outputs=SimpleNamespace(forest=selected)),
                    "build-and-push": success, "forage-tests": success, "forest-tests": success,
                    "forest-sqlx": SimpleNamespace(result=result),
                })
                verdict = bash(merge_gate, {
                    **os.environ, "CHANGES": "success", "BUILDS": "success", "FORAGE_TESTS": "success",
                    "FOREST_TESTS": "success", "DOCS": "success", "FOREST_SELECTED": selected,
                    "FOREST_SQLX": result,
                })
                self.assertEqual(verdict.returncode == 0, allowed, verdict.stdout + verdict.stderr)
                self.assertEqual(enabled(deploy["if"], github=gh, needs=needs), allowed)

    def test_only_a_set_stop_halts_forest_prod_before_aws(self):
        hold = step(self.deploy, "Refuse a prod forest deploy while prod is on hold")
        for environment, service, value in itertools.product(
            ("dev", "prod"), ("forest", "forage"), (None, "", "operator requested pause"),
        ):
            with self.subTest(environment=environment, service=service, value=value):
                inputs = SimpleNamespace(environment=environment, service=service, image=IMAGE)
                env = {k: v for k, v in os.environ.items() if k != "HOLD"}
                if value is not None:
                    env["HOLD"] = value
                for action in self.deploy["steps"]:
                    if action is hold and enabled(hold["if"], inputs=inputs):
                        result = bash(hold["run"], env)
                        if result.returncode:
                            self.assertEqual((environment, service, value), ("prod", "forest", "operator requested pause"))
                            self.assertIn(value, result.stdout)
                            break
                    if action.get("name") == "Configure AWS credentials":
                        self.assertFalse(environment == "prod" and service == "forest" and value)
                        break
                else:
                    self.fail("No hold decision or AWS credential step was reached")

    def test_missing_strict_forest_proof_does_not_disable_forage_prod(self):
        verify = step(self.deploy, "Verify exact Forest dev digest and HTTP readiness")
        gate = step(self.deploy, "Wait for idle Forest prod before changing service")
        self.assertTrue(verify["continue-on-error"])
        state = SimpleNamespace(resolve_images=SimpleNamespace(result="success"),
                                verify_dev=SimpleNamespace(result="success"))
        expression = self.ci["deploy-prod"]["if"].replace("resolve-images", "resolve_images").replace("verify-dev", "verify_dev")
        self.assertTrue(enabled(expression, needs=state))
        for service in ("forest", "forage"):
            context = {"inputs": SimpleNamespace(environment="prod", service=service),
                       "steps": SimpleNamespace(guard=SimpleNamespace(outputs=SimpleNamespace(deploy="true")))}
            if enabled(gate["if"], **context):
                self.assertEqual(service, "forest")
                self.assertEqual(bash(gate["run"], dict(os.environ, IMAGE=IMAGE, DEV_IMAGE="")).returncode, 1)
            else:
                self.assertEqual(service, "forage")

    def test_mutable_branch_tag_cannot_override_the_builds_recorded_digest(self):
        build = self.ci["build-and-push"]
        record = step(build, "Record the pushed Forest digest")
        upload = step(build, "Publish Forest digest within this workflow run")["with"]
        download = step(self.ci["resolve-images"], "Read the Forest digest produced by this run")["with"]
        resolve = step(self.ci["resolve-images"], "Resolve each image this run built to a digest, once for both environments")["run"]
        self.assertEqual(record["env"]["DIGEST"], "${{ steps.image.outputs.digest }}")
        self.assertEqual(upload["name"], download["name"])
        self.assertNotIn("run-id", download)
        self.assertTrue(upload["overwrite"])
        script = resolve.replace("${{ github.repository_owner }}", "understory-io")
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            docker = root / "docker"
            docker.write_text('#!/bin/bash\nif [[ "$4" == --raw ]]; then\n'
                              '  if [[ "$5" == */forage@* ]]; then echo "$FORAGE_MANIFEST"; else echo "{}"; fi\n'
                              'else echo "$4" >> "$TAG_LOOKUPS"; echo "$BRANCH_DIGEST"; fi\n')
            docker.chmod(0o700)
            outputs = root / "outputs"
            tag_lookups = root / "tag-lookups"
            env = dict(os.environ, GITHUB_REF="refs/heads/ci-1", GITHUB_RUN_ID="1",
                       GITHUB_OUTPUT=str(outputs), BUILT_FOREST="true", BUILT_FORAGE="false", DIGEST=DIGEST,
                       RUNNER_TEMP=str(root), FOREST_DIGEST_FILE=str(root / "forest-image-digest"),
                       PATH=f"{root}:{os.environ['PATH']}", TAG_LOOKUPS=str(tag_lookups), BRANCH_DIGEST=RUNTIME)
            result = bash(record["run"], env)
            self.assertEqual(result.returncode, 0, result.stderr)
            # A downstream retry must still consume the producing step's bytes,
            # even if a branch named ci-1 owns a tag with an unrelated digest.
            run = subprocess.run(["bash", "-e", "-c", script], cwd=ROOT, env=dict(env, GITHUB_RUN_ATTEMPT="2"),
                                 capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn(f"forest={IMAGE}@{DIGEST}", outputs.read_text().splitlines())
            self.assertFalse(tag_lookups.exists())

            outputs.unlink()
            forage_manifest = json.dumps({"manifests": [
                {"platform": {"os": "linux", "architecture": "amd64"}, "digest": DIGEST},
                {"platform": {"os": "linux", "architecture": "arm64"}, "digest": RUNTIME},
            ]})
            run = bash(script, dict(env, BUILT_FORAGE="true", FORAGE_MANIFEST=forage_manifest))
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn(f"forage=ghcr.io/understory-io/forage@{RUNTIME}", outputs.read_text().splitlines())
            self.assertIn(f"forage_runtime={DIGEST}", outputs.read_text().splitlines())

            outputs.unlink()
            run = bash(script, dict(env, BUILT_FORAGE="true", FORAGE_MANIFEST='{"manifests":[]}'))
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn(f"forage=ghcr.io/understory-io/forage@{RUNTIME}", outputs.read_text().splitlines())
            self.assertNotIn("forage_runtime=", outputs.read_text())

    def test_shared_dev_waiter_accepts_empty_retired_deployments_only_on_candidate(self):
        wait = step(self.deploy, "Wait for the deployment")["run"]
        svc = {"deployments": [
            {"status": "PRIMARY", "id": "new", "rolloutState": "IN_PROGRESS", "taskDefinition": "rev",
             "runningCount": 1, "desiredCount": 1, "pendingCount": 0},
            {"status": "DRAINING", "id": "retired", "runningCount": 0, "pendingCount": 0},
        ], "runningCount": 1, "desiredCount": 1, "pendingCount": 0}
        task = {"startedBy": "new", "taskDefinitionArn": "rev", "lastStatus": "RUNNING", "healthStatus": "HEALTHY",
                "containers": [{"name": "forest", "lastStatus": "RUNNING", "imageDigest": RUNTIME}]}
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            aws = root / "aws"
            aws.write_text('#!/bin/bash\ncase "$2" in\n describe-services) echo "$SVC";;\n'
                           ' list-tasks) echo \'["task"]\';;\n describe-tasks) echo "$TASKS";;\n *) exit 99;;\nesac\n')
            aws.chmod(0o700)
            sleep = root / "sleep"
            sleep.write_text("#!/bin/bash\nexit 88\n")
            sleep.chmod(0o700)
            env = dict(os.environ, AWS_REGION="test", ECS_CLUSTER="test", ENVIRONMENT="dev", REVISION="rev",
                       RUNTIME=RUNTIME, SVC=json.dumps(svc), PATH=f"{root}:{os.environ['PATH']}")

            def describe(task):
                return json.dumps({"tasks": [task], "failures": []})

            for service in ("forest", "forage"):
                with self.subTest(service=service):
                    container = dict(task["containers"][0], name=service)
                    candidate = dict(task, containers=[container])
                    config = dict(env, SERVICE=service, IMAGE=f"ghcr.io/understory-io/{service}@{DIGEST}",
                                  TASKS=describe(candidate))
                    healthy = bash(wait, config)
                    self.assertEqual(healthy.returncode, 0, healthy.stderr)
                    self.assertIn("remaining ECS deployments are empty", healthy.stdout)
                    for reason, override in {
                        "wrong revision": {"REVISION": "other-rev"},
                        "wrong runtime": {"TASKS": describe(dict(candidate, containers=[dict(container, imageDigest="wrong")]))},
                        "unhealthy candidate": {"TASKS": describe(dict(candidate, healthStatus="UNHEALTHY"))},
                        "unknown runtime": {"RUNTIME": ""},
                        "retired deployment still pending": {"SVC": json.dumps(dict(svc, deployments=[
                            svc["deployments"][0], dict(svc["deployments"][1], pendingCount=1),
                        ]))},
                    }.items():
                        with self.subTest(reason=reason):
                            waiting = bash(wait, dict(config, **override))
                            self.assertEqual(waiting.returncode, 88, waiting.stderr)
                    if service == "forage":
                        prod = bash(wait, dict(config, ENVIRONMENT="prod"))
                        self.assertEqual(prod.returncode, 88, prod.stderr)
