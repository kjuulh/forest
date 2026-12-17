import itertools
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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


def bash(script, env, cwd=None):
    return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", script], env=env,
                          cwd=cwd, capture_output=True, text=True, timeout=10)


class ForestWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ci = workflow("ci.yaml")
        cls.deploy = workflow("deploy-ecs.yml")["deploy"]

    def test_both_readiness_streaks_overlap_and_either_can_block_prod(self):
        script = step(self.ci["verify-dev"], "forage and forest answer ready three times in a row")["run"]
        for failed in (None, "/forage", "/forest"):
            with self.subTest(failed=failed):
                first_requests = threading.Barrier(2, timeout=3)
                counts = {"/forage": 0, "/forest": 0}

                class Handler(BaseHTTPRequestHandler):
                    def do_GET(self):
                        counts[self.path] += 1
                        attempt = counts[self.path]
                        if attempt == 1:
                            first_requests.wait()
                        # A truncated 200 after two successes must reset the streak.
                        self.send_response(503 if self.path == failed else 200)
                        if attempt == 3:
                            self.send_header("Content-Length", "1")
                        self.end_headers()

                    def log_message(self, *_):
                        pass

                with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
                    worker = threading.Thread(target=server.serve_forever)
                    worker.start()
                    origin = f"http://127.0.0.1:{server.server_port}"
                    local = script.replace("https://forest.development.understory.sh/health/ready", origin + "/forage")
                    local = local.replace("https://registry.api.forest.development.understory.sh/health/ready", origin + "/forest")
                    try:
                        result = bash("sleep() { :; }\n" + local, dict(os.environ, NO_PROXY="127.0.0.1"))
                    finally:
                        server.shutdown()
                        worker.join()

                self.assertFalse(first_requests.broken, "the initial probes must overlap")
                self.assertEqual(result.returncode, int(failed is not None), result.stdout + result.stderr)
                for path, count in counts.items():
                    self.assertEqual(count, 24 if path == failed else 6)
                if failed:
                    self.assertIn(origin + failed + " never answered 200 three times in a row", result.stdout)

    def test_only_newer_main_changes_to_guard_paths_remove_app_builds(self):
        changes = self.ci["changes"]
        check = step(changes, "Check whether newer main work replaces this push")["run"]
        matrix = step(changes, "Build the matrix")["run"]

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            upstream = root / "upstream"
            runner = root / "runner"
            outputs = root / "outputs"
            runs = root / "runs.json"
            gh = root / "gh"
            gh.write_text("""#!/bin/bash
set -euo pipefail
case "$2" in
  */workflows/*) jq -r "$4" "$FIXTURE_RUNS" ;;
  */check-suites/*) jq -r --arg suite "${2##*/}" ".suites[\\$suite] | $4" "$FIXTURE_RUNS" ;;
  */actions/runs/*) path=${2#*/actions/runs/}; jq -c --arg run "${path%%/*}" '.jobs[$run]' "$FIXTURE_RUNS" ;;
  *) exit 1 ;;
esac
""")
            gh.chmod(0o755)
            responses = {"workflow_runs": [], "suites": {}, "jobs": {}}

            def push(before, after, *, status="queued", conclusion=None, jobs=()):
                suite = str(len(responses["suites"]) + 1)
                responses["workflow_runs"].insert(0, {
                    "head_sha": after, "check_suite_id": suite, "id": suite, "run_attempt": 1,
                    "status": status, "conclusion": conclusion,
                })
                responses["suites"][suite] = {"before": before, "after": after}
                responses["jobs"][suite] = [
                    {"name": name, "status": job_status, "conclusion": result}
                    for name, job_status, result in jobs
                ]

            def git(*args, cwd=upstream):
                return subprocess.check_output(["git", *args], cwd=cwd, text=True).strip()

            upstream.mkdir()
            git("init", "--quiet", "-b", "main")
            git("config", "user.name", "CI fixture")
            git("config", "user.email", "fixture@example.test")

            def commit(path, contents):
                target = upstream / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(contents)
                git("add", path)
                git("commit", "--quiet", "-m", path)
                return git("rev-parse", "HEAD")

            commit("apps/forage/input", "old")
            oldest = commit("apps/forest/input", "old")
            git("clone", "--quiet", "--depth=1", upstream.as_uri(), str(runner), cwd=root)
            (runner / "scripts").mkdir()
            policy = "scripts/forest_ci_paths.py"
            shutil.copyfile(ROOT / policy, runner / policy)

            def assert_builds(sha, expected, *, lookup_ok=True, filter_outcome="success"):
                runs.write_text(json.dumps(responses))
                env = {
                    **os.environ, "GITHUB_SHA": sha, "GITHUB_OUTPUT": str(outputs),
                    "GITHUB_REPOSITORY": "example/forest", "FIXTURE_RUNS": str(runs),
                    "PATH": f"{root}:{os.environ['PATH']}", "FOREST": "true", "FORAGE": "true",
                }
                outputs.write_text("")
                result = bash(check, env, cwd=runner)
                self.assertEqual(result.returncode == 0, lookup_ok, result.stderr)
                superseded = dict(line.split("=", 1) for line in outputs.read_text().splitlines())
                outputs.write_text("")
                result = bash(matrix, {
                    **env, "OWNER": "owner", "FOREST": "true", "FORAGE": "true",
                    "TERRAFORM_PROVIDER": "true", "FILTER": filter_outcome,
                    "SUPERSESSION": "success" if lookup_ok else "failure",
                    "FOREST_SUPERSEDED": superseded.get("forest", ""),
                    "FORAGE_SUPERSEDED": superseded.get("forage", ""),
                }, cwd=runner)
                self.assertEqual(result.returncode, 0, result.stderr)
                selected = dict(line.split("=", 1) for line in outputs.read_text().splitlines())
                self.assertEqual([entry["app"] for entry in json.loads(selected["matrix"])["include"]], expected)
                for app in ("forest", "forage"):
                    self.assertEqual(selected[app], str(app in expected).lower())
                self.assertEqual(selected["any"], str(bool(expected)).lower())
                self.assertEqual(selected["terraform_provider"], "true")

            both = ["forest", "forage"]
            assert_builds(oldest, both)
            docs = commit("apps/forest/docs/guide.md", "new")
            plugin = commit("apps/forest/plugin/examples/Cargo.toml", "new")
            push(oldest, plugin, jobs=[("build and push forest", "queued", None)])
            assert_builds(oldest, both)
            self.assertEqual(git("rev-parse", "FETCH_HEAD", cwd=runner), plugin)
            self.assertEqual(subprocess.check_output(
                ["python3", policy, "newer-forest", oldest, plugin], cwd=runner, text=True,
            ).strip(), "")
            git("checkout", "--quiet", "--detach", plugin, cwd=runner)
            event = root / "event.json"
            event.write_text(json.dumps({"before": oldest}))
            filter_env = {
                **os.environ, "GITHUB_EVENT_NAME": "push", "GITHUB_EVENT_PATH": str(event),
                "GITHUB_OUTPUT": str(outputs),
            }
            outputs.write_text("")
            subprocess.run(
                ["python3", policy, "classify", "forest", "forage", "terraform_provider", "forest_cli", "forest_cache"],
                env=filter_env, cwd=runner, check=True,
            )
            self.assertEqual(outputs.read_text().splitlines(), [
                "forest=false", "forage=false", "terraform_provider=false", "forest_cli=false", "forest_cache=false",
            ])
            manifest = commit("apps/forest/crates/forest-server/Cargo.toml", "new")
            git("fetch", "--quiet", "origin", "main", cwd=runner)
            git("checkout", "--quiet", "--detach", manifest, cwd=runner)
            outputs.write_text("")
            subprocess.run(
                ["python3", policy, "classify", "forest", "forest_cli", "forest_cache"],
                env={**filter_env, "GITHUB_EVENT_NAME": "pull_request"}, cwd=runner, check=True,
            )
            self.assertEqual(outputs.read_text().splitlines(), ["forest=true", "forest_cli=true", "forest_cache=true"])
            self.assertEqual(subprocess.check_output(
                ["python3", policy, "newer-forest", docs, manifest], cwd=runner, text=True,
            ).strip(), manifest)
            provider = commit("apps/terraform-provider-forest/input", "new")
            assert_builds(oldest, both)  # No CI run for this push.
            push(plugin, provider, status="completed", conclusion="skipped")
            assert_builds(oldest, both)
            push(plugin, provider, status="completed", conclusion="success",
                 jobs=[("build and push", "completed", "skipped")])
            assert_builds(oldest, both)
            push(plugin, provider)
            assert_builds(oldest, both)  # Queued workflow has not selected Forest.
            push(plugin, provider, jobs=[("build and push forest", "queued", None)])
            assert_builds(oldest, ["forage"])
            forage = commit("apps/forage/input", "new")
            push(provider, forage, jobs=[("build and push forage", "in_progress", None)])
            assert_builds(oldest, [])
            assert_builds(oldest, both, filter_outcome="failure")
            assert_builds(forage, both)
            forage_revert = commit("apps/forage/input", "old")
            assert_builds(oldest, ["forage"])  # The late Forage guard would allow it again.
            ci_change = commit(".github/workflows/ci.yaml", "new")
            push(forage_revert, ci_change, status="completed", conclusion="success", jobs=[
                ("build and push forest", "completed", "success"),
                ("build and push forage", "completed", "success"),
            ])
            assert_builds(forage, [])
            commit("apps/forest/input", "changed")
            reverted = commit("apps/forest/input", "old")
            push(ci_change, reverted, jobs=[("build and push forest", "queued", None)])
            assert_builds(ci_change, both)

            # A different history (e.g. a force push), or an unavailable
            # remote, cannot replace any app selected for this run.
            git("switch", "--quiet", "--orphan", "rewritten")
            commit("apps/forest/input", "rewritten")
            git("branch", "-f", "main", "HEAD")
            assert_builds(reverted, both, lookup_ok=False)
            git("remote", "set-url", "origin", str(root / "missing"), cwd=runner)
            assert_builds(reverted, both, lookup_ok=False)

    def test_supersession_is_only_considered_for_main_pushes_with_selected_apps(self):
        check = step(self.ci["changes"], "Check whether newer main work replaces this push")
        for event, ref, outcome, selected, expected in [
            ("push", "refs/heads/main", "success", "true", True),
            ("push", "refs/heads/main", "success", "false", False),
            ("push", "refs/heads/main", "failure", "true", False),
            ("push", "refs/heads/topic", "success", "true", False),
            ("pull_request", "refs/pull/1/merge", "success", "true", False),
            ("workflow_dispatch", "refs/heads/main", "success", "true", False),
        ]:
            with self.subTest(event=event, ref=ref, outcome=outcome, selected=selected):
                github = SimpleNamespace(event_name=event, ref=ref)
                steps = SimpleNamespace(filter=SimpleNamespace(
                    outcome=outcome, outputs=SimpleNamespace(forest="false", forage=selected),
                ))
                self.assertEqual(enabled(check["if"], github=github, steps=steps), expected)

    def test_forest_checks_must_pass_to_merge_or_deploy_when_selected(self):
        merge = self.ci["build-ok"]
        deploy = self.ci["resolve-images"]
        success = SimpleNamespace(result="success")
        gh = SimpleNamespace(repository="understory-io/forest", event_name="push", ref="refs/heads/main")
        merge_gate = step(merge, "Assert that every build which ran, passed")["run"]

        class Needs(dict):
            __getattr__ = dict.__getitem__

        forest_jobs = {
            "forest-tests": "FOREST_TESTS",
            "forest-sqlx": "FOREST_SQLX",
        }
        scenarios = [
            ("true", "true", {}, True),
            ("false", "true", dict.fromkeys(forest_jobs, "skipped"), True),
            ("false", "false", dict.fromkeys(forest_jobs, "skipped"), True),
            ("", "true", dict.fromkeys(forest_jobs, "skipped"), False),
        ]
        for job, result in itertools.product(forest_jobs, ("failure", "cancelled", "skipped", "")):
            scenarios.append(("true", "true", {job: result}, False))

        for selected, any_app, overrides, allowed in scenarios:
            with self.subTest(selected=selected, any_app=any_app, overrides=overrides):
                results = {job: overrides.get(job, "success") for job in forest_jobs}
                needs = Needs({
                    "changes": SimpleNamespace(result="success", outputs=SimpleNamespace(
                        forest=selected, any=any_app,
                    )),
                    "build-and-push": success, "forage-tests": success,
                    **{job: SimpleNamespace(result=result) for job, result in results.items()},
                })
                verdict = bash(merge_gate, {
                    **os.environ, "CHANGES": "success", "BUILDS": "success", "FORAGE_TESTS": "success",
                    "DOCS": "success", "FOREST_SELECTED": selected,
                    **{var: results[job] for job, var in forest_jobs.items()},
                })
                self.assertEqual(verdict.returncode == 0, allowed, verdict.stdout + verdict.stderr)
                self.assertEqual(enabled(deploy["if"], github=gh, needs=needs), allowed and any_app == "true")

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

    def test_registration_pins_the_image_on_the_terraform_base_without_falling_back(self):
        register = step(self.deploy, "Register a task definition pinned to that digest")["run"]
        for service, order in (("forest", "14.1"), ("forage", "")):
            with self.subTest(service=service), tempfile.TemporaryDirectory() as temp_dir:
                root = Path(temp_dir)
                aws = root / "aws"
                aws.write_text(
                    '#!/bin/bash\nset -eu\ncase "$2" in\n'
                    ' describe-task-definition) test "$4" = "$SERVICE-base"; cat base.json;;\n'
                    ' register-task-definition) cp "${4#file://}" registered.json; echo candidate;;\n'
                    ' *) exit 99;;\nesac\n'
                )
                aws.chmod(0o700)
                image = f"ghcr.io/understory-io/{service}@{DIGEST}"
                env = dict(os.environ, AWS_REGION="test", GITHUB_OUTPUT=str(root / "outputs"),
                           PATH=f"{root}:{os.environ['PATH']}", PROMOTION_ORDER=order,
                           SERVICE=service, IMAGE=image)
                result = bash(register, env, cwd=root)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((root / "registered.json").exists())
                app = {
                    "name": service, "image": "bootstrap", "dockerLabels": {"owner": "terraform"},
                    "environment": [{"name": "S3_BUCKET", "value": "blobs"}],
                    "secrets": [{"name": "S3_SECRET_KEY", "valueFrom": "/forest/secrets/blob"}],
                    "mountPoints": [{"sourceVolume": "tools", "containerPath": "/usr/local/tools"}],
                }
                sidecar = {"name": "observer", "image": "observer:configured", "essential": True}
                base = {
                    "family": f"{service}-base", "cpu": "1024", "taskRoleArn": "task-role",
                    "volumes": [{"name": "tools"}], "containerDefinitions": [app, sidecar],
                }
                (root / "base.json").write_text(json.dumps(dict(base, taskDefinitionArn="base-arn", revision=42)))
                result = bash(register, env, cwd=root)
                self.assertEqual(result.returncode, 0, result.stderr)
                labels = dict(app["dockerLabels"])
                if order:
                    labels["io.understory.forest-promotion"] = order
                expected = dict(base, family=service, containerDefinitions=[dict(app, image=image, dockerLabels=labels), sidecar])
                self.assertEqual(json.loads((root / "registered.json").read_text()), expected)

    def test_missing_strict_forest_proof_does_not_disable_forage_prod(self):
        verify = next(s for s in self.deploy["steps"] if s.get("id") == "forest_dev")
        gate = step(self.deploy, "Record the current Forest prod revision")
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

    def test_waiter_accepts_empty_retired_deployments_only_on_exact_candidate(self):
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
            env = dict(os.environ, AWS_REGION="test", ECS_CLUSTER="test", REVISION="rev",
                       RUNTIME=RUNTIME, SVC=json.dumps(svc), PATH=f"{root}:{os.environ['PATH']}")

            def describe(task):
                return json.dumps({"tasks": [task], "failures": []})

            for environment, service in (("dev", "forest"), ("dev", "forage"), ("prod", "forage")):
                with self.subTest(environment=environment, service=service):
                    container = dict(task["containers"][0], name=service)
                    candidate = dict(task, containers=[container])
                    config = dict(env, SERVICE=service, IMAGE=f"ghcr.io/understory-io/{service}@{DIGEST}",
                                  ENVIRONMENT=environment, TASKS=describe(candidate))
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
                    converged = dict(svc, deployments=svc["deployments"][:1])
                    stable = bash(wait, dict(config, RUNTIME="", SVC=json.dumps(converged)))
                    self.assertEqual(stable.returncode, 0, stable.stderr)
                    self.assertIn(f"{service} is stable on new", stable.stdout)

                    failed = dict(converged, deployments=[dict(converged["deployments"][0], rolloutState="FAILED")])
                    rejected = bash(wait, dict(config, SVC=json.dumps(failed)))
                    self.assertEqual(rejected.returncode, 1, rejected.stderr)
                    self.assertIn("deployment new failed", rejected.stdout)
