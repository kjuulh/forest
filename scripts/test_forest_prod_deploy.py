import os
import subprocess
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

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
        "deploymentConfiguration": {"maximumPercent": 200},
        "deployments": [{"id": deployment, "status": "PRIMARY", "rolloutState": rollout,
                         "taskDefinition": revision, "runningCount": 1, "pendingCount": 0}],
    }


def task(digest=RUNTIME):
    return {"taskArn": TASK, "healthStatus": "HEALTHY", "containers": [
        {"name": "forest", "lastStatus": "RUNNING", "imageDigest": digest},
    ]}


def promote():
    deploy.promote(NEW, REPO + DIGEST, RUNTIME, OLD, OLD_ID, PREVIOUS_DIGEST)


class ForestPromotionTests(unittest.TestCase):
    def setUp(self):
        for context in (
            patch.dict(os.environ, {"ECS_CLUSTER": "test", "GITHUB_STEP_SUMMARY": "",
                                    "GITHUB_RUN_NUMBER": "12", "GITHUB_RUN_ATTEMPT": "1"}),
            patch.object(deploy.time, "sleep"),
            redirect_stdout(StringIO()),
        ):
            self.enterContext(context)

    def test_drained_legacy_revision_writes_rollback_metadata(self):
        definition = {"taskDefinitionArn": OLD, "containerDefinitions": [
            {"name": "forest", "image": REPO + PREVIOUS_DIGEST,
             "environment": [{"name": "FOREST_NATIVE_ROUTES", "value": "/catalog.json"}]},
            {"name": "forest-native-init", "environment": [
                {"name": "DATA_DEV_CLEARANCE", "value": ""},
                {"name": "RESERVED_ROUTES", "value": "unchanged"},
            ]},
        ]}
        with TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            summary = Path(directory) / "summary"
            with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(summary)}), \
                    patch.object(deploy, "snapshot", return_value=(OLD, OLD_ID, PREVIOUS_DIGEST)), \
                    patch.object(deploy, "aws", return_value={"taskDefinition": definition}):
                deploy.preflight()
            self.assertEqual(output.read_text(), f"previous={OLD}\nprevious_deployment={OLD_ID}\nprevious_digest={PREVIOUS_DIGEST}\n")
            self.assertIn("Forest prod preflight wait", summary.read_text())

    def test_live_native_authority_prevents_rollout(self):
        for reader in [
            {"environment": [{"name": "AWS_CLEARANCE", "value": "configured"}]},
            {"environment": [{"name": "AWS_PROPOSAL", "value": "configured"}]},
            {"secrets": [{"name": "AWS_PROPOSAL", "valueFrom": "configured"}]},
            {"environmentFiles": [{"value": "configured"}]},
        ]:
            with self.subTest(reader=reader):
                definition = {"taskDefinitionArn": OLD, "containerDefinitions": [
                    {"name": "forest", "image": REPO + PREVIOUS_DIGEST},
                    {"name": "forest-native-init", **reader},
                ]}
                with patch.object(deploy, "snapshot", return_value=(OLD, OLD_ID, PREVIOUS_DIGEST)), \
                        patch.object(deploy, "aws", return_value={"taskDefinition": definition}):
                    with self.assertRaisesRegex(deploy.DeployError, "Remove native clearances and proposals"):
                        deploy.preflight()

    def test_a_protected_draining_task_does_not_hold_up_the_rollout(self):
        svc = state(OLD, OLD_ID, "IN_PROGRESS")
        svc["runningCount"] = 2
        svc["deploymentConfiguration"]["maximumPercent"] = 300
        svc["deployments"].append({"id": "retired", "status": "ACTIVE", "taskDefinition": "older",
                                   "runningCount": 1, "pendingCount": 0})
        draining = {"taskArn": "draining", "startedBy": "retired", "lastStatus": "RUNNING",
                    "taskDefinitionArn": "older"}
        current = dict(task(PREVIOUS_DIGEST), startedBy=OLD_ID, lastStatus="RUNNING", taskDefinitionArn=OLD)

        def ecs(*args):
            if args[0] == "list-tasks":
                return {"taskArns": [TASK, "draining"]}
            return {"failures": [], "tasks": [current, draining]}

        with patch.object(deploy, "service", return_value=svc), patch.object(deploy, "aws", side_effect=ecs):
            self.assertEqual(deploy.snapshot(), (OLD, OLD_ID, PREVIOUS_DIGEST))
            svc["runningCount"] = 3
            self.assertIsNone(deploy.snapshot(), "two draining revisions leave no room for a third")

    def test_preflight_times_out_without_a_healthy_primary(self):
        unhealthy = dict(task(PREVIOUS_DIGEST), healthStatus="UNKNOWN")
        with patch.object(deploy, "service", return_value=state(OLD, OLD_ID)), \
                patch.object(deploy, "primary_tasks", return_value=[unhealthy]), \
                patch.object(deploy, "WAIT_SECONDS", 0):
            with self.assertRaisesRegex(deploy.DeployError, "Timed out waiting for a healthy Forest prod PRIMARY"):
                deploy.preflight()

    def test_primary_needs_every_desired_task_of_its_own(self):
        svc = state(OLD, OLD_ID)
        other = {"taskArn": TASK, "startedBy": "retired", "lastStatus": "RUNNING", "taskDefinitionArn": OLD}
        with patch.object(deploy, "aws", side_effect=[{"taskArns": [TASK]}, {"failures": [], "tasks": [other]}]):
            self.assertEqual(deploy.primary_tasks(svc, svc["deployments"][0]), [])
        svc["deployments"][0]["pendingCount"] = 1
        self.assertEqual(deploy.primary_tasks(svc, svc["deployments"][0]), [])

    def test_dev_waits_for_the_exact_candidate_without_probing_http(self):
        retiring = state(NEW, NEW_ID)
        retiring["deployments"].append({"status": "ACTIVE", "runningCount": 1, "pendingCount": 0})
        empty = state(NEW, NEW_ID)
        empty["deployments"].append({"status": "ACTIVE", "runningCount": 0, "pendingCount": 0})
        with patch.object(deploy, "forest_container", return_value={"image": REPO + DIGEST}), \
                patch.object(deploy, "service", side_effect=[state(OLD, OLD_ID), retiring, empty, empty, empty]) as svc, \
                patch.object(deploy, "primary_tasks", side_effect=[
                    [task(PREVIOUS_DIGEST)], [dict(task(), healthStatus="UNKNOWN")], [task()],
                ]), patch.object(deploy, "ready") as ready:
            self.assertEqual(deploy.verify_dev(NEW, REPO + DIGEST, RUNTIME), NEW_ID)
        self.assertEqual(svc.call_count, 5)
        ready.assert_not_called()

    def test_a_replacement_cannot_lend_its_readiness_to_the_dev_candidate(self):
        for svc in (state(NEW, NEW_ID), state(NEW, "same-revision-replacement"), state(OLD, OLD_ID)):
            with self.subTest(svc=svc), patch.object(deploy, "service", return_value=svc), \
                    patch.object(deploy, "primary_tasks", return_value=[task()]):
                if svc["deployments"][0]["id"] == NEW_ID:
                    deploy.confirm_dev(NEW, REPO + DIGEST, RUNTIME, NEW_ID)
                else:
                    with self.assertRaisesRegex(deploy.DeployError, "no longer serves the candidate"):
                        deploy.confirm_dev(NEW, REPO + DIGEST, RUNTIME, NEW_ID)

    def test_healthy_candidate_requires_three_consecutive_readiness_probes(self):
        with patch.object(deploy, "service", return_value=state(NEW, NEW_ID)), \
                patch.object(deploy, "primary_tasks", return_value=[task()]), \
                patch.object(deploy, "ready", side_effect=[True, False, True, True, True]) as ready:
            deploy.verify(NEW, DIGEST, RUNTIME, deploy.PROD_READY, NEW_ID)
            self.assertEqual(ready.call_count, 5)

    def promotion(self, previous_order=None, previous_image=REPO + PREVIOUS_DIGEST):
        def container(revision):
            if revision == NEW:
                return {"image": REPO + DIGEST, "dockerLabels": {deploy.RUN_ORDER: "12.1"}}
            return {"image": previous_image, "dockerLabels": {deploy.RUN_ORDER: previous_order} if previous_order else {}}

        self.enterContext(patch.object(deploy, "forest_container", side_effect=container))
        self.enterContext(patch.object(deploy, "snapshot", return_value=(OLD, OLD_ID, PREVIOUS_DIGEST)))
        self.enterContext(patch.object(deploy, "fresh", return_value=True))
        return self.enterContext(patch.object(deploy, "update", side_effect=[NEW_ID, OLD_ID]))

    def test_healthy_candidate_promotes_the_requested_revision(self):
        update = self.promotion()
        with patch.object(deploy, "service", return_value=state(NEW, NEW_ID)), \
                patch.object(deploy, "primary_tasks", return_value=[task()]), \
                patch.object(deploy, "ready", return_value=True):
            promote()
        update.assert_called_once_with(NEW)

    def test_http_failure_rolls_back_owned_revision_and_reports_deploy_failed(self):
        update = self.promotion()
        with patch.object(deploy, "service", side_effect=[state(NEW, NEW_ID)] * 2 + [state(OLD, OLD_ID)] * 3), \
                patch.object(deploy, "primary_tasks", side_effect=[[task()]] + [[task(PREVIOUS_DIGEST)]] * 3), \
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
