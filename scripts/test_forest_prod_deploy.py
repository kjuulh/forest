import base64
import gzip
import json
import os
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from uuid import NAMESPACE_URL, uuid5

import forest_prod_deploy as deploy


DIGEST = "sha256:" + "a" * 64
RUNTIME = "sha256:" + "b" * 64
PREVIOUS_DIGEST = "sha256:" + "c" * 64
REPO = "ghcr.io/understory-io/forest@"
OLD, NEW = "old-revision", "new-revision"
OLD_ID, NEW_ID = "old-deployment", "new-deployment"
TASK = "task-1"


def state(revision, deployment, rollout="COMPLETED"):
    return {
        "taskDefinition": revision, "desiredCount": 1, "runningCount": 1, "pendingCount": 0,
        "deployments": [{"id": deployment, "status": "PRIMARY", "rolloutState": rollout,
                         "taskDefinition": revision, "runningCount": 1, "pendingCount": 0}],
    }


def task(digest=RUNTIME):
    return {"taskArn": TASK, "healthStatus": "HEALTHY", "containers": [
        {"name": "forest", "lastStatus": "RUNNING", "imageDigest": digest},
    ]}


def promote():
    deploy.promote(NEW, REPO + DIGEST, RUNTIME, OLD, OLD_ID, PREVIOUS_DIGEST)


# Expired synthetic documents. These exercise the mount, never grant server access.
AWS_COMMIT = "01a7aeae8b333c9a1e1ba22f74cdb89fb2b9832c"
IAM_COMMIT = "37cf68f2d0d94ac06d1ec67882d6627abe80e1d2"
END = "2024-01-01T01:00:00Z"


def digest(text):
    return sha256(text.encode()).hexdigest()


def documents(route, commit, *, review=None, preview=None, clearance=None):
    binding = {k: route[k] for k in ("organisation", "project_id", "destination_id",
                                     "destination", "environment")}
    binding.update(artifact=str(uuid5(NAMESPACE_URL, route["repository"])), git_sha=commit,
                   versions={f"forest-iac-{route['destination']}-plan": 1})
    evidence = dict(binding, reviewed_at="2024-01-01T00:00:00Z", expires_at=END)
    evidence.update(review or {})
    reader = json.dumps(evidence) + "\n"
    approval = dict(binding, reader_review_sha256=digest(reader),
                    files={".terraform.lock.hcl": digest("lock"), "forest/config.json": digest("{}")})
    receipt = dict(versions=binding["versions"], issued_at="2024-01-01T00:05:00Z",
                   expires_at=END, reader_review_sha256=digest(reader))
    if route["destination"] == "data-dev":
        approval["modules"] = [{"repository": "example/modules"}]
        receipt["offline_mirror_exception"] = dict(decision="#476", artifact=binding["artifact"],
                                                   git_sha=commit, reason="fixture", expires_at=END)
    approval.update(preview or {})
    policy = json.dumps(approval, indent=2)
    receipt["approval_sha256"] = digest(policy)
    receipt.update(clearance or {})
    return {"previews": policy, "reader-reviews": reader, "clearances": json.dumps(receipt) + "\n"}


def envelope(docs, cutoff=1704070800):
    return f"{cutoff}:" + base64.b64encode(gzip.compress(json.dumps(docs).encode())).decode()


class NativeReaderTests(unittest.TestCase):
    def setUp(self):
        self.server = {
            "name": "forest", "image": REPO + DIGEST, "repositoryCredentials": {"credentialsParameter": "ghcr"},
            "environment": [{"name": "S3_BUCKET", "value": "understory-forest-blobs-production"}],
            "secrets": [{"name": k, "valueFrom": k} for k in ("S3_ACCESS_KEY", "S3_SECRET_KEY", "DATABASE_URL")],
            "dependsOn": [{"containerName": "otel", "condition": "START"}],
        }
        self.task = {"family": "forest", "containerDefinitions": [self.server, {"name": "otel"}]}

    def install_routes(self, mode="bootstrap", *, reject=False, **controls):
        root = Path(self.enterContext(TemporaryDirectory()))
        definition = root / "task.json"
        definition.write_text(json.dumps(self.task))
        subprocess.run(
            [sys.executable, deploy.__file__, "install-reader", definition], check=True, timeout=5,
            env={"NATIVE_WORKER": mode, **controls},
        )
        self.task = json.loads(definition.read_text())
        init, = [c for c in self.task["containerDefinitions"] if c["name"] == deploy.READER]
        for mount in init["mountPoints"]:
            (root / Path(mount["containerPath"]).name).mkdir()
        # Run the production route installer with a fixed clock; never call fetch_mirrors.
        installer = Path(deploy.__file__).resolve().parents[1] / "apps/forest/install-native-reader"
        result = subprocess.run(
            ["bash", "-c", 'source "$1"; unset EPOCHSECONDS; EPOCHSECONDS=1704068100; install_routes',
             "test-reader", installer], cwd=root, capture_output=True, text=True, timeout=5,
            env={e["name"]: e["value"] for e in init["environment"]},
        )
        if reject:
            self.assertNotEqual(result.returncode, 0)
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        catalog = json.loads((root / "routes/catalog.json").read_text())
        return root, {route["destination"]: route for route in catalog}

    def test_bootstrap_reserves_all_three_and_downgrade_removes_bootstrap_authority(self):
        _, catalog = self.install_routes()
        self.assertEqual(catalog, {"data-dev": deploy.DATA_DEV, "aws": deploy.AWS, "iam-core": deploy.IAM_CORE})
        aws = envelope(documents(deploy.AWS, AWS_COMMIT))
        self.install_routes(AWS_CLEARANCE=aws)
        _, catalog = self.install_routes("data-dev", AWS_CLEARANCE=aws)
        self.assertEqual(catalog, {"data-dev": deploy.DATA_DEV})
        self.assertNotIn(aws, json.dumps(self.task))

    def test_intake_receipts_and_unmodified_documents_stay_with_their_own_routes(self):
        data = documents(deploy.DATA_DEV, "d" * 40)
        aws = documents(deploy.AWS, AWS_COMMIT)
        iam = documents(deploy.IAM_CORE, IAM_COMMIT)
        root, catalog = self.install_routes(DATA_DEV_CLEARANCE=envelope(data), AWS_CLEARANCE=envelope(aws),
                                            IAM_CORE_CLEARANCE=envelope(iam))
        for name, docs in (("data-dev", data), ("aws", aws), ("iam-core", iam)):
            route = catalog[name]
            preview = json.loads(docs["previews"])
            self.assertEqual(route["approved"], {
                "artifact_id": preview["artifact"], "commit": preview["git_sha"], "files": preview["files"],
                "intake_sha256": digest(docs["clearances"]),
            })
            for directory, text in docs.items():
                self.assertEqual((root / directory / f"{route['destination_id']}.json").read_bytes(), text.encode())

    def test_expiring_envelope_leaves_only_its_destination_reserved(self):
        root, catalog = self.install_routes(
            AWS_CLEARANCE=envelope(documents(deploy.AWS, AWS_COMMIT), cutoff=1704068220),
            IAM_CORE_CLEARANCE=envelope(documents(deploy.IAM_CORE, IAM_COMMIT)),
        )
        self.assertEqual(catalog["aws"], deploy.AWS)
        self.assertEqual(catalog["iam-core"]["approved"]["commit"], IAM_COMMIT)
        self.assertFalse((root / "clearances" / f"{deploy.AWS['destination_id']}.json").exists())

    def test_rejects_mixed_or_rehashed_foreign_evidence_and_unbounded_windows(self):
        for changes in (
            {"review": {"artifact": deploy.IAM_CORE["project_id"]}},
            {"review": {"environment": "iam-core"}},
            {"preview": {"reader_review_sha256": "a" * 64}},
            {"preview": {"modules": []}},
            {"clearance": {"offline_mirror_exception": {"decision": "#476", "expires_at": END}}},
            {"clearance": {"reader_review_sha256": "b" * 64}},
            {"clearance": {"versions": {"forest-iac-aws-plan": 2}}},
            {"clearance": {"issued_at": "2024-01-01T00:30:00Z"}},
            {"clearance": {"expires_at": "2024-01-01T00:59:59Z"}},
            {"review": {"expires_at": "2024-01-01T00:59:59Z"}},
            {"review": {"reviewed_at": "2023-12-30T00:00:00Z"}},
        ):
            with self.subTest(changes=changes):
                self.install_routes(reject=True, AWS_CLEARANCE=envelope(documents(deploy.AWS, AWS_COMMIT, **changes)))
        docs = documents(deploy.AWS, AWS_COMMIT)
        docs["previews"] += "\n"
        self.install_routes(reject=True, AWS_CLEARANCE=envelope(docs))
        self.install_routes(reject=True, AWS_CLEARANCE=envelope(documents(deploy.IAM_CORE, IAM_COMMIT)))
        self.install_routes(reject=True, IAM_CORE_CLEARANCE=envelope(documents(deploy.IAM_CORE, AWS_COMMIT)))
        self.install_routes(reject=True, AWS_CLEARANCE=envelope(documents(deploy.AWS, IAM_COMMIT)))

    def test_evidence_shares_one_task_budget(self):
        large = "1704070800:" + "A" * 12288
        with self.assertRaisesRegex(deploy.DeployError, "combined"):
            deploy.install_reader(self.task, "bootstrap", "", aws_clearance=large, iam_core_clearance=large)

    def test_next_promotion_replaces_only_the_installer_and_removes_old_authority(self):
        deploy.install_reader(self.task, "data-dev", "1800000000:YWJj")
        self.server["image"] = REPO + RUNTIME
        deploy.install_reader(self.task, "data-dev", "")
        server, otel, init = self.task["containerDefinitions"]
        self.assertEqual(otel, {"name": "otel"})
        self.assertEqual(init["image"], server["image"])
        self.assertFalse(init["essential"])
        self.assertEqual(server["dependsOn"], [{"containerName": "otel", "condition": "START"},
                                                {"containerName": init["name"], "condition": "SUCCESS"}])
        self.assertEqual([s["name"] for s in init["secrets"]], ["S3_ACCESS_KEY", "S3_SECRET_KEY"])
        env = {e["name"]: e["value"] for e in init["environment"]}
        self.assertEqual(env["DATA_DEV_CLEARANCE"], "")
        self.assertNotIn("approved", env["RESERVED_ROUTES"])
        self.assertTrue(all(m["readOnly"] for m in server["mountPoints"]))
        self.assertEqual({m["sourceVolume"] for m in server["mountPoints"]},
                         {m["sourceVolume"] for m in init["mountPoints"] if not m["readOnly"]})
        self.assertNotIn(deploy.ROOT, [m["containerPath"] for m in server["mountPoints"]])

    def test_unconfigured_prod_needs_no_store_and_removes_prior_reader(self):
        clean = {"family": "forest", "containerDefinitions": [{"name": "forest"}]}
        deploy.install_reader(clean, "", "")
        self.assertEqual(clean, {"family": "forest", "containerDefinitions": [{"name": "forest"}]})
        deploy.install_reader(self.task, "data-dev", "")
        deploy.install_reader(self.task, "", "expired")
        self.assertEqual([c["name"] for c in self.task["containerDefinitions"]], ["forest", "otel"])
        self.assertEqual(self.task["volumes"], [])
        self.assertEqual(self.server["mountPoints"], [])
        self.assertEqual(self.server["dependsOn"], [{"containerName": "otel", "condition": "START"}])
        self.assertEqual([e["name"] for e in self.server["environment"]], ["S3_BUCKET"])

    def test_preserves_an_existing_operator_catalog_by_rejecting_the_deploy(self):
        self.server["environment"].append({"name": "FOREST_NATIVE_ROUTES", "value": "/operators/catalog"})
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "data-dev", "")

    def test_refuses_unpinned_control_and_ambient_store(self):
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "data-dev", "latest")
        self.server["secrets"].pop(0)
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "data-dev", "")


class ForestPromotionTests(unittest.TestCase):
    def setUp(self):
        for context in (
            patch.dict(os.environ, {"ECS_CLUSTER": "test", "GITHUB_STEP_SUMMARY": "",
                                    "GITHUB_RUN_NUMBER": "12", "GITHUB_RUN_ATTEMPT": "1"}),
            patch.object(deploy.time, "sleep"),
            redirect_stdout(StringIO()),
        ):
            self.enterContext(context)

    def test_idle_wait_times_out_when_any_running_task_is_protected(self):
        with patch.object(deploy, "service", return_value=state(OLD, OLD_ID)), \
                patch.object(deploy, "running_tasks", return_value=[task(PREVIOUS_DIGEST)]), \
                patch.object(deploy, "aws", return_value={"failures": [], "protectedTasks": [
                    {"taskArn": TASK, "protectionEnabled": True},
                ]}), patch.object(deploy, "WAIT_SECONDS", 0):
            with self.assertRaisesRegex(deploy.DeployError, "Timed out waiting for idle Forest prod"):
                deploy.preflight()

    def test_idle_rejects_replaced_tasks_and_duplicate_protection(self):
        off = {"taskArn": TASK, "protectionEnabled": False}
        with patch.object(deploy, "service", return_value=state(OLD, OLD_ID)), \
                patch.object(deploy, "running_tasks", return_value=[task(PREVIOUS_DIGEST)]), \
                patch.object(deploy, "running_arns", return_value=["replacement-task"]), \
                patch.object(deploy, "aws", return_value={"failures": [], "protectedTasks": [off]}):
            self.assertIsNone(deploy.idle_snapshot())
        with patch.object(deploy, "aws", return_value={"failures": [], "protectedTasks": [off, off]}):
            self.assertFalse(deploy.unprotected([task()]))

    def test_idle_allows_an_empty_retired_deployment(self):
        svc = state(OLD, OLD_ID, "IN_PROGRESS")
        svc["deployments"].append({"id": "retired", "status": "DRAINING", "runningCount": 0, "pendingCount": 0})
        with patch.object(deploy, "service", return_value=svc), \
                patch.object(deploy, "running_tasks", return_value=[task(PREVIOUS_DIGEST)]), \
                patch.object(deploy, "running_arns", return_value=[TASK]), \
                patch.object(deploy, "unprotected", return_value=True):
            self.assertEqual(deploy.idle_snapshot(), (OLD, OLD_ID, PREVIOUS_DIGEST))

    def test_wrong_dev_revision_or_runtime_digest_cannot_satisfy_readiness(self):
        for svc, tasks in [(state(OLD, OLD_ID), [task()]), (state(NEW, NEW_ID), [task(PREVIOUS_DIGEST)])]:
            with self.subTest(svc=svc), patch.object(deploy, "service", return_value=svc), \
                    patch.object(deploy, "running_tasks", return_value=tasks), \
                    patch.object(deploy, "ready") as ready, patch.object(deploy, "WAIT_SECONDS", 0):
                with self.assertRaisesRegex(deploy.DeployError, "Timed out waiting for readiness"):
                    deploy.verify(NEW, DIGEST, RUNTIME, deploy.DEV_READY)
                ready.assert_not_called()

    def test_healthy_candidate_requires_three_consecutive_readiness_probes(self):
        with patch.object(deploy, "service", return_value=state(NEW, NEW_ID)), \
                patch.object(deploy, "running_tasks", return_value=[task()]), \
                patch.object(deploy, "ready", side_effect=[True, False, True, True, True]) as ready:
            deploy.verify(NEW, DIGEST, RUNTIME, deploy.PROD_READY, NEW_ID)
            self.assertEqual(ready.call_count, 5)

    def promotion(self, previous_order=None, previous_image=REPO + PREVIOUS_DIGEST):
        def container(revision):
            if revision == NEW:
                return {"image": REPO + DIGEST, "dockerLabels": {deploy.RUN_ORDER: "12.1"}}
            return {"image": previous_image, "dockerLabels": {deploy.RUN_ORDER: previous_order} if previous_order else {}}

        self.enterContext(patch.object(deploy, "forest_container", side_effect=container))
        self.enterContext(patch.object(deploy, "idle_snapshot", return_value=(OLD, OLD_ID, PREVIOUS_DIGEST)))
        self.enterContext(patch.object(deploy, "fresh", return_value=True))
        return self.enterContext(patch.object(deploy, "update", side_effect=[NEW_ID, OLD_ID]))

    def test_healthy_candidate_promotes_the_requested_revision(self):
        update = self.promotion()
        with patch.object(deploy, "service", return_value=state(NEW, NEW_ID)), \
                patch.object(deploy, "running_tasks", return_value=[task()]), \
                patch.object(deploy, "ready", return_value=True):
            promote()
        update.assert_called_once_with(NEW)

    def test_http_failure_rolls_back_owned_revision_and_reports_deploy_failed(self):
        update = self.promotion()
        with patch.object(deploy, "service", side_effect=[state(NEW, NEW_ID)] * 2 + [state(OLD, OLD_ID)] * 3), \
                patch.object(deploy, "running_tasks", side_effect=[[task()]] + [[task(PREVIOUS_DIGEST)]] * 3), \
                patch.object(deploy, "ready", side_effect=[False, True, True, True]), \
                patch.object(deploy.time, "monotonic", side_effect=[0, 1501, 1502, 1503, 1504, 1505]):
            with self.assertRaisesRegex(deploy.DeployError, "previous revision verified healthy"):
                promote()
        self.assertEqual([x.args for x in update.call_args_list], [(NEW,), (OLD,)])

    def test_same_revision_redeployed_by_another_owner_is_not_rolled_back(self):
        update = self.promotion()
        with patch.object(deploy, "service", return_value=state(NEW, "external-deployment")), \
                patch.object(deploy, "WAIT_SECONDS", 0):
            with self.assertRaisesRegex(deploy.DeployError, "Unowned PRIMARY deployment"):
                promote()
        update.assert_called_once_with(NEW)

    def test_ambiguous_update_never_triggers_an_unfenced_rollback(self):
        update = self.promotion()
        update.side_effect = subprocess.TimeoutExpired("aws", 30)
        with self.assertRaisesRegex(deploy.DeployError, "did not confirm a deployment ID"):
            promote()
        update.assert_called_once_with(NEW)

    def test_failed_rollback_is_not_reported_as_recovered(self):
        update = self.promotion()
        with patch.object(deploy, "service", side_effect=[state(NEW, NEW_ID, "FAILED"), state(NEW, NEW_ID),
                                                         state(OLD, OLD_ID, "FAILED")]):
            with self.assertRaisesRegex(deploy.DeployError, "rollback not verified"):
                promote()
        self.assertEqual([x.args for x in update.call_args_list], [(NEW,), (OLD,)])

    def test_newer_same_commit_promotion_prevents_old_update(self):
        update = self.promotion(previous_order="13.1")
        promote()
        update.assert_not_called()

    def test_mutable_previous_image_prevents_update(self):
        update = self.promotion(previous_image="ghcr.io/understory-io/forest:main")
        with self.assertRaisesRegex(deploy.DeployError, "not pinned and verified"):
            promote()
        update.assert_not_called()
