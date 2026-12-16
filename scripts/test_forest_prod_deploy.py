import base64
import gzip
import json
import os
import subprocess
import sys
import tarfile
import time
import unittest
from contextlib import redirect_stdout
from datetime import datetime, timezone
from hashlib import sha256
from io import BytesIO, StringIO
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
INSTALLER = Path(__file__).resolve().parents[1] / "apps" / "forest" / "install-native-reader"
ROUTE_COMMITS = {
    "finance": "985052f9249de3c34b6581cfd0cc2ae58ecfebd5",
    "platform-dev": "428662d57d13757d04f7cad51338595d930b1d4a",
    "platform-prod": "32873796ca0676cb53f4d811b4d4f6b7872833f0",
    "core-dev": "9a122349c05329660435822e623885a37fabc9bd",
    "core-prod": "82998d1e1a1e3427b77a06cd9105a972660a785a",
}
STRIPE_COMMITS = {
    "stripe-dev": "1de974ff59685a370cf1f4d294de2bdc7f94082f",
    "stripe-prod": "a375c729775446649248f8f548267ff3b8f36cdc",
}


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


def proposal():
    doc = {k: deploy.IAM_CORE[k] for k in ("organisation", "project_id", "destination_id",
                                          "destination", "environment")}
    targets, policies = [], {}
    for module in ("data_dev", "data_prod", "platform_dev", "platform_prod", "finance", "core_dev", "core_prod"):
        prefix = f"module.forest_native_{module}.aws_iam_role_policy"
        policy = prefix + ".plan_secret_values[0]"
        targets.extend((prefix + "_attachment.inventory", policy))
        policies[policy] = {"name": "ForestNativePlanSecretValues", "policy_sha256": digest(module),
                            "role": "ForestNative" + module.title().replace("_", "") + "Plan"}
    targets.extend(f"module.github_oidc_{name}.data.tls_certificate.this" for name in
                   ("dev", "prod", "integrations_dev", "integrations_prod", "platform_dev", "platform_prod"))
    doc.update(artifact=str(uuid5(NAMESPACE_URL, "proposal")), git_sha="b" * 40,
               files={".terraform.lock.hcl": digest("lock"), "forest/config.json": digest("{}")},
               proposal={
                   "state_version": 42, "state_sha256": digest("fixture"), "plan_version": 1, "apply_version": 1,
                   "parity_sha256": digest("parity"),
                   "parity_approval": "{}", "parity_clearance": "{}",
                   "expires_at": END, "inputs": {"region": "eu-west-1"}, "targets": targets,
                   "plan_role_arns": {"123456789012": "arn:aws:iam::123456789012:role/ForestNativeIamCorePlan"},
                   "apply_role_arns": {"123456789012": "arn:aws:iam::123456789012:role/ForestNativeIamCoreApply"},
                   "inline_policy_contracts": policies,
               })
    return doc


def document(data):
    return json.dumps(data, indent=2) + "\n"


def file_map(destination):
    return {
        path: digest(f"{destination}/{path}")
        for path in ("forest/config.json", "main.tf", ".terraform.lock.hcl")
    }


def without_files(documents):
    preview = json.loads(documents["previews"])
    del preview["files"]
    return dict(documents, previews=document(preview))


def envelope(documents, cutoff=1704070800):
    raw = json.dumps(documents) if isinstance(documents, dict) else documents
    compressed = gzip.compress(raw.encode(), mtime=0)
    return f"{cutoff}:{base64.b64encode(compressed).decode()}"


def receipt(route, commit, modules=False):
    now = int(time.time())
    cutoff = now + 3600

    def stamp(epoch):
        return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    identity = {key: route[key] for key in ("organisation", "project_id", "destination_id",
                                            "destination", "environment")}
    build = {
        "artifact": route["pipeline_id"], "git_sha": commit,
        "versions": {f"forest-iac-{route['destination']}-plan": 1},
    }
    review = document({**identity, **build, "reviewed_at": stamp(now - 60), "expires_at": stamp(cutoff)})
    preview_fields = {
        **identity, **build, "reader_review_sha256": digest(review),
        "files": file_map(route["destination"]),
        "modules": {"mirror": "fixture"} if modules else None,
    }
    preview = (document(preview_fields) if route["destination"] == "data-dev" else
               json.dumps(preview_fields, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    clearance = document({
        "approval_sha256": digest(preview), "reader_review_sha256": digest(review),
        "versions": build["versions"], "issued_at": stamp(now - 30), "expires_at": stamp(cutoff),
        "offline_mirror_exception": {
            "decision": "#476", "artifact": build["artifact"], "git_sha": commit,
            "reason": "reviewed offline source", "expires_at": stamp(cutoff),
        } if modules else None,
    })
    return {"previews": preview, "reader-reviews": review, "clearances": clearance}, cutoff


class NativeReaderTests(unittest.TestCase):
    def setUp(self):
        self.server = {
            "name": "forest", "image": REPO + DIGEST, "repositoryCredentials": {"credentialsParameter": "ghcr"},
            "environment": [{"name": "S3_BUCKET", "value": "understory-forest-blobs-production"}],
            "secrets": [{"name": k, "valueFrom": k} for k in ("S3_ACCESS_KEY", "S3_SECRET_KEY", "DATABASE_URL")],
            "dependsOn": [{"containerName": "otel", "condition": "START"}],
        }
        self.task = {"family": "forest", "containerDefinitions": [self.server, {"name": "otel"}]}

    def install_overlay(self, root, mode, **controls):
        definition = root / "task.json"
        definition.write_text(json.dumps(self.task))
        subprocess.run(
            [sys.executable, deploy.__file__, "install-reader", definition], check=True, timeout=5,
            env={"NATIVE_WORKER": mode, **controls},
        )
        self.task = json.loads(definition.read_text())
        self.server = next(c for c in self.task["containerDefinitions"] if c["name"] == "forest")
        init, = [c for c in self.task["containerDefinitions"] if c["name"] == deploy.READER]
        return init["entryPoint"], {e["name"]: e["value"] for e in init["environment"]}

    def install_routes(self, mode="bootstrap", *, reject=False, **controls):
        root = Path(self.enterContext(TemporaryDirectory()))
        entrypoint, env = self.install_overlay(root, mode, **controls)
        for directory in deploy.MOUNTS:
            (root / directory).mkdir()
        # Run the production route installer with a fixed clock; never call fetch_mirrors.
        result = subprocess.run(
            [*entrypoint[:-1], "bash", "-c", 'source "$1"; unset EPOCHSECONDS; EPOCHSECONDS=1704068100; install_routes',
             "test-reader", INSTALLER], cwd=root, capture_output=True, text=True, timeout=5, env=env,
        )
        if controls.get("IAM_CORE_PROPOSAL") or controls.get("AWS_PROPOSAL"):
            self.assertEqual((result.stdout, result.stderr), ("", ""))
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
        self.install_routes(AWS_CLEARANCE=aws, FINANCE_CLEARANCE="not an envelope")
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

    def test_proposal_approves_only_the_reserved_build_without_creating_an_intake(self):
        doc = proposal()
        control = envelope(doc)
        root, catalog = self.install_routes(IAM_CORE_PROPOSAL=control,
                                            AWS_CLEARANCE=envelope(documents(deploy.AWS, AWS_COMMIT)))
        self.assertEqual(catalog["iam-core"], dict(deploy.IAM_CORE, approved={
            "artifact_id": doc["artifact"], "commit": doc["git_sha"], "files": doc["files"],
            "proposal": doc["proposal"],
        }))
        self.assertIn("intake_sha256", catalog["aws"]["approved"])
        self.assertEqual(catalog["data-dev"], deploy.DATA_DEV)
        for directory in ("previews", "reader-reviews", "clearances"):
            self.assertFalse((root / directory / f"{doc['destination_id']}.json").exists())
        self.assertEqual(list((root / "routes").iterdir()), [root / "routes/catalog.json"])
        self.assertNotIn(control, json.dumps(self.task["containerDefinitions"][:-1]))
        _, catalog = self.install_routes()
        self.assertEqual(catalog["iam-core"], deploy.IAM_CORE)
        self.assertNotIn(control, json.dumps(self.task))

    def test_bootstrap_proposals_can_coexist_but_cannot_replace_one_another(self):
        iam = proposal()
        aws = iam | {k: deploy.AWS[k] for k in ("project_id", "destination_id", "destination", "environment")}
        aws["artifact"] = str(uuid5(NAMESPACE_URL, "aws proposal"))
        aws["proposal"] = iam["proposal"] | {
            "targets": ["aws_backup_global_settings.cross_account"], "inline_policy_contracts": {},
        }
        _, catalog = self.install_routes(AWS_PROPOSAL=envelope(aws), IAM_CORE_PROPOSAL=envelope(iam))
        for doc in (aws, iam):
            route = catalog[doc["destination"]]
            self.assertEqual(route["approved"]["artifact_id"], doc["artifact"])
            self.assertEqual(route["approved"]["proposal"], doc["proposal"])
            self.assertNotIn("intake_sha256", route["approved"])
        self.install_routes(reject=True, AWS_PROPOSAL=envelope(iam))
        self.install_routes(reject=True, IAM_CORE_PROPOSAL=envelope(aws))
        oversized = "1704070800:" + "A" * 12288
        with self.assertRaisesRegex(deploy.DeployError, "combined"):
            deploy.install_reader(self.task, "bootstrap", "", aws_proposal=oversized, iam_core_proposal=oversized)
        for mode in ("", "data-dev", "native-routes", "bootstrap"):
            with self.subTest(mode=mode), self.assertRaises(deploy.DeployError):
                deploy.install_reader(self.task, mode, "", aws_proposal=envelope(aws),
                                      aws_clearance=envelope(documents(deploy.AWS, AWS_COMMIT)))

    def test_proposal_requires_bootstrap_and_cannot_coexist_with_an_iam_intake(self):
        control = envelope(proposal())
        for mode in ("", "data-dev"):
            with self.subTest(mode=mode), self.assertRaises(deploy.DeployError):
                deploy.install_reader(self.task, mode, "", iam_core_proposal=control)
        intake = envelope(documents(deploy.IAM_CORE, IAM_COMMIT))
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "bootstrap", "", iam_core_clearance=intake, iam_core_proposal=control)
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "bootstrap", "", iam_core_proposal="malformed")

    def test_proposal_requires_exact_expiry_within_one_day_and_retires_as_a_reservation(self):
        doc = proposal()
        self.install_routes(reject=True, IAM_CORE_PROPOSAL=envelope(doc, cutoff=1704070799))
        doc["proposal"]["expires_at"] = "2024-01-02T00:15:00+00:00"
        _, catalog = self.install_routes(IAM_CORE_PROPOSAL=envelope(doc, cutoff=1704154500))
        self.assertEqual(catalog["iam-core"]["approved"]["proposal"], doc["proposal"])
        doc["proposal"]["expires_at"] = "2024-01-02T00:15:01Z"
        self.install_routes(reject=True, IAM_CORE_PROPOSAL=envelope(doc, cutoff=1704154501))
        doc["proposal"]["expires_at"] = "2024-01-01T00:17:00Z"
        _, catalog = self.install_routes(IAM_CORE_PROPOSAL=envelope(doc, cutoff=1704068220))
        self.assertEqual(catalog["iam-core"], deploy.IAM_CORE)

    def test_proposal_rejects_foreign_builds_unknown_fields_and_invalid_phase_contracts(self):
        doc = proposal()
        for change in (
            {"organisation": "other"}, {"project_id": deploy.AWS["project_id"]},
            {"destination_id": deploy.AWS["destination_id"]}, {"environment": "aws"}, {"destination": "aws"},
            {"files": {}}, {"git_sha": "main"}, {"artifact": "00000000-0000-0000-0000-000000000000"},
            {"intake_sha256": digest("intake")}, {"proposal": None},
        ):
            with self.subTest(change=change):
                self.install_routes(reject=True, IAM_CORE_PROPOSAL=envelope(doc | change))
        for change in (
            {"extra": True}, {"apply_version": 0}, {"plan_version": 1.5}, {"state_sha256": "short"},
            {"inputs": {"region": 123}}, {"plan_role_arns": {"123456789012": "arn:aws:iam::111111111111:role/X"}},
            {"inline_policy_contracts": {}}, {"targets": doc["proposal"]["targets"][:-1] + ["other"]},
            {"inputs": {"region": "x" * 131072}},
        ):
            with self.subTest(field=next(iter(change))):
                self.install_routes(reject=True, IAM_CORE_PROPOSAL=envelope(dict(doc, proposal=doc["proposal"] | change)))
        self.install_routes(reject=True, IAM_CORE_PROPOSAL="1704070800:YWJj")

    def test_evidence_shares_one_task_budget(self):
        large = "1704070800:" + "A" * 12288
        with self.assertRaisesRegex(deploy.DeployError, "combined 24 KiB"):
            deploy.install_reader(self.task, "bootstrap", "", aws_clearance=large, iam_core_clearance=large)
        with self.assertRaisesRegex(deploy.DeployError, "combined"):
            deploy.install_reader(self.task, "bootstrap", large, iam_core_proposal=large)
        native = dict.fromkeys(deploy.NEW_CLEARANCES, large)
        with self.assertRaisesRegex(deploy.DeployError, "combined 48 KiB"):
            deploy.install_reader(self.task, "native-routes", "", native)
        with self.assertRaisesRegex(deploy.DeployError, "Invalid FINANCE_CLEARANCE"):
            deploy.install_reader(self.task, "native-routes", "", {"FINANCE_CLEARANCE": large + "A" * 12288})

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

    def test_mount_cannot_shadow_the_operator_catalog(self):
        self.server["mountPoints"] = [{
            "sourceVolume": "operator", "containerPath": f"{deploy.ROOT}/routes/catalog.json", "readOnly": False,
        }]
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "native-routes", "")

    def test_refuses_unpinned_control_and_ambient_store(self):
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "data-dev", "latest")
        self.server["secrets"].pop(0)
        with self.assertRaises(deploy.DeployError):
            deploy.install_reader(self.task, "data-dev", "")

    def install_catalog(self, mode, *, data_dev="", route_files=None, wrong_pin=False,
                        tls_collision=False, wrong_tls_pin=False, reservations=None, **clearances):
        with TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            entrypoint, env = self.install_overlay(root, mode, DATA_DEV_CLEARANCE=data_dev, **clearances)
            if reservations is not None:
                env["RESERVED_ROUTES"] = json.dumps(reservations)
            for directory in deploy.MOUNTS:
                (root / directory).mkdir()
            archive = root / "fixture.tar.gz"
            with tarfile.open(archive, "w:gz") as bundle:
                for directory in ("providers", "git-modules", "route-files"):
                    entry = tarfile.TarInfo(directory)
                    entry.type = tarfile.DIRTYPE
                    entry.mode = 0o555
                    bundle.addfile(entry)
                for destination in (*ROUTE_COMMITS, *STRIPE_COMMITS):
                    files = (route_files or {}).get(destination, file_map(destination))
                    payload = document(files).encode()
                    entry = tarfile.TarInfo(f"route-files/{destination}.json")
                    entry.mode = 0o444
                    entry.size = len(payload)
                    bundle.addfile(entry, BytesIO(payload))
                if tls_collision:
                    entry = tarfile.TarInfo("providers/registry.opentofu.org/hashicorp/tls/4.4.2/linux_amd64")
                    entry.type = tarfile.DIRTYPE
                    bundle.addfile(entry)
            bootstrap = root / "bootstrap.tar.gz"
            with tarfile.open(bootstrap, "w:gz") as bundle:
                entry = tarfile.TarInfo("providers/registry.opentofu.org/hashicorp/tls/4.4.2/linux_amd64")
                entry.type = tarfile.DIRTYPE
                bundle.addfile(entry)
            pin = "0" * 64 if wrong_pin else sha256(archive.read_bytes()).hexdigest()
            tls_pin = "0" * 64 if wrong_tls_pin else sha256(bootstrap.read_bytes()).hexdigest()
            result = subprocess.run(
                [*entrypoint[:-1], "bash", "-c", """
                    source "$1"
                    archive=$2 ROUTES_PIN=$3 bootstrap=$4 tls_pin=$5
                    BOOTSTRAP_PIN=$ROUTES_PIN
                    if [[ ${NATIVE_WORKER:-} == combined-routes ]]; then
                        BOOTSTRAP_PIN=$tls_pin
                    fi
                    fetch_archive() {
                        printf '%s\\n' "$1"
                        if [[ $1 == bootstrap-tls ]]; then
                            cp "$bootstrap" "routes/$1.tgz"
                        else
                            cp "$archive" "routes/$1.tgz"
                        fi
                    }
                    check_mirrors() { :; }
                    install_reader
                """, "--", INSTALLER, archive, pin, bootstrap, tls_pin],
                cwd=root, env={"PATH": os.environ["PATH"], **env}, capture_output=True, text=True, timeout=5,
            )
            catalog_path = root / "routes" / "catalog.json"
            catalog = json.loads(catalog_path.read_text()) if catalog_path.exists() and catalog_path.stat().st_size else []
            documents = {
                (directory, path.stem): path.read_bytes().decode()
                for directory in ("previews", "reader-reviews", "clearances")
                for path in (root / directory).glob("*.json")
            }
            if result.returncode == 0 and mode == "combined-routes":
                maps = root / "routes/route-files"
                self.assertEqual({p.stem for p in maps.iterdir()}, {*ROUTE_COMMITS, *STRIPE_COMMITS})
                self.assertTrue(all(not p.stat().st_mode & 0o222 for p in maps.iterdir()))
                self.assertTrue((root / "providers/registry.opentofu.org/hashicorp/tls/4.4.2/linux_amd64").is_dir())
            elif result.returncode == 0 or wrong_pin:
                self.assertFalse((root / "routes/route-files").exists())
            return result, {r["destination"]: r for r in catalog}, documents

    def test_data_dev_mode_ignores_new_route_inputs_and_preserves_receipt_bytes(self):
        docs, cutoff = receipt(deploy.DATA_DEV, "1" * 40, modules=True)
        result, catalog, files = self.install_catalog(
            "data-dev", data_dev=envelope(docs, cutoff), FINANCE_CLEARANCE="not an envelope",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "data-dev\n")
        self.assertEqual(set(catalog), {"data-dev"})
        self.assertEqual(catalog["data-dev"]["approved"]["intake_sha256"], digest(docs["clearances"]))
        self.assertEqual(files, {(kind, deploy.DATA_DEV["destination_id"]): raw for kind, raw in docs.items()})

    def test_missing_and_expired_evidence_reserve_routes_without_fetching_the_combined_archive(self):
        legacy_docs, cutoff = receipt(deploy.DATA_DEV, "1" * 40, modules=True)
        self.install_catalog("data-dev", data_dev=envelope(legacy_docs, cutoff))
        now = int(time.time())
        result, catalog, files = self.install_catalog(
            "native-routes", CORE_PROD_CLEARANCE=f"{now - 1}:YWJj", FINANCE_CLEARANCE=f"{now + 60}:YWJj",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "data-dev\n")
        self.assertEqual(set(catalog), {"data-dev", *ROUTE_COMMITS})
        self.assertEqual(len({r["project_id"] for r in catalog.values()}), 4)
        self.assertEqual(len({r["destination_id"] for r in catalog.values()}), 6)
        self.assertFalse(any("approved" in route for route in catalog.values()))
        self.assertEqual(files, {})
        self.assertTrue(all(m["readOnly"] for m in self.server["mountPoints"]))
        deploy.install_reader(self.task, "data-dev", "")
        self.assertEqual(len(self.task["containerDefinitions"]), 3)

    def test_all_five_clearances_reconstruct_exact_approvals_from_one_archive(self):
        data_docs, data_cutoff = receipt(deploy.DATA_DEV, "1" * 40, modules=True)
        receipts = {"data-dev": data_docs}
        clearances = {}
        for route in deploy.NATIVE_ROUTES:
            name = route["destination"]
            docs, cutoff = receipt(route, ROUTE_COMMITS[name], modules=name.startswith("core-"))
            receipts[name] = docs
            clearances[f"{name.upper().replace('-', '_')}_CLEARANCE"] = envelope(without_files(docs), cutoff)
        result, catalog, files = self.install_catalog(
            "native-routes", data_dev=envelope(data_docs, data_cutoff),
            AWS_CLEARANCE="not an envelope", IAM_CORE_CLEARANCE="not an envelope", **clearances,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "combined\n")
        self.assertEqual({name for name, row in catalog.items() if "approved" in row}, set(receipts))
        for destination, docs in receipts.items():
            preview = json.loads(docs["previews"])
            row = catalog[destination]
            self.assertEqual(row["approved"], {
                "artifact_id": preview["artifact"], "commit": preview["git_sha"], "files": preview["files"],
                "intake_sha256": digest(docs["clearances"]),
            })
            for kind, raw in docs.items():
                self.assertEqual(files[kind, row["destination_id"]], raw)
        self.assertEqual(len(files), 3 * len(receipts))

    def test_the_combined_archive_must_match_its_pin_before_extraction(self):
        docs, cutoff = receipt(deploy.NATIVE_ROUTES[0], ROUTE_COMMITS["finance"])
        result, catalog, files = self.install_catalog(
            "native-routes", wrong_pin=True, FINANCE_CLEARANCE=envelope(without_files(docs), cutoff),
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("combined archive SHA-256 does not match its pin", result.stderr)
        self.assertFalse(any("approved" in route for route in catalog.values()))
        self.assertEqual(files, {})

    def test_wrong_and_modified_route_maps_cannot_match_the_approved_sha(self):
        docs, cutoff = receipt(deploy.NATIVE_ROUTES[0], ROUTE_COMMITS["finance"])
        for files in (file_map("platform-dev"), dict(file_map("finance"), **{"main.tf": "0" * 64})):
            with self.subTest(files=files):
                result, catalog, _ = self.install_catalog(
                    "native-routes", route_files={"finance": files},
                    FINANCE_CLEARANCE=envelope(without_files(docs), cutoff),
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Evidence does not bind finance", result.stderr)
                self.assertNotIn("approved", catalog["finance"])

    def test_inline_approval_files_cannot_override_or_duplicate_the_archive(self):
        docs, cutoff = receipt(deploy.NATIVE_ROUTES[0], ROUTE_COMMITS["finance"])
        for files in (None, file_map("finance")):
            with self.subTest(files=files):
                approval = dict(json.loads(docs["previews"]), files=files)
                result, catalog, _ = self.install_catalog(
                    "native-routes", FINANCE_CLEARANCE=envelope(dict(docs, previews=document(approval)), cutoff),
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("approval evidence must be one object without files", result.stderr)
                self.assertNotIn("approved", catalog["finance"])

    def test_new_route_evidence_cannot_repoint_or_extend_a_review(self):
        routes = {route["destination"]: route for route in deploy.NATIVE_ROUTES}
        finance, cutoff = receipt(routes["finance"], ROUTE_COMMITS["finance"])
        wrong_route, wrong_route_cutoff = receipt(
            dict(routes["finance"], destination_id=routes["core-dev"]["destination_id"]), ROUTE_COMMITS["finance"],
        )
        wrong_commit, wrong_cutoff = receipt(routes["finance"], "c" * 40)
        docs = without_files(finance)
        edited_preview = dict(json.loads(docs["previews"]), unreviewed=True)
        cases = {
            "other route": (without_files(wrong_route), wrong_route_cutoff),
            "different checkout with coherent documents": (without_files(wrong_commit), wrong_cutoff),
            "approval field added": (dict(docs, previews=document(edited_preview)), cutoff),
            "rewritten review bytes": (dict(docs, **{"reader-reviews": docs["reader-reviews"].rstrip()}), cutoff),
            "cutoff later than review": (docs, cutoff + 1),
            "unrecognized envelope field": (dict(docs, path="../clearances"), cutoff),
            "duplicate envelope field": (json.dumps(docs)[:-1] + ', "previews": ' + json.dumps(docs["previews"]) + "}", cutoff),
        }
        for reason, (documents, end) in cases.items():
            with self.subTest(reason=reason):
                result, catalog, _ = self.install_catalog("native-routes", FINANCE_CLEARANCE=envelope(documents, end))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(any("approved" in row for row in catalog.values()))

    def test_combined_reserves_all_routes_and_can_activate_stripe_alongside_bootstrap(self):
        expected = {r["destination"]: r for r in (
            deploy.DATA_DEV, deploy.AWS, deploy.IAM_CORE, *deploy.NATIVE_ROUTES, *deploy.STRIPE_ROUTES
        )}
        result, catalog, files = self.install_catalog("combined-routes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), ("combined", "bootstrap-tls"))
        self.assertEqual(catalog, expected)
        self.assertEqual(files, {})
        self.assertTrue(all(m["readOnly"] for m in self.server["mountPoints"]))

        data, end = receipt(deploy.DATA_DEV, "1" * 40, modules=True)
        intake, end_aws = receipt(deploy.AWS, AWS_COMMIT)
        iam = proposal()
        end_iam = int(time.time()) + 600
        iam["proposal"]["expires_at"] = datetime.fromtimestamp(end_iam, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        controls = {"AWS_CLEARANCE": envelope(intake, end_aws), "IAM_CORE_PROPOSAL": envelope(iam, end_iam)}
        commits = ROUTE_COMMITS | STRIPE_COMMITS
        for route in (*deploy.NATIVE_ROUTES, *deploy.STRIPE_ROUTES):
            name = route["destination"]
            if name == "core-prod":
                continue
            docs, cutoff = receipt(route, commits[name])
            controls[name.upper().replace("-", "_") + "_CLEARANCE"] = envelope(without_files(docs), cutoff)

        for expired in (False, True):
            with self.subTest(expired=expired):
                if expired:
                    controls["FINANCE_CLEARANCE"] = f"{int(time.time())}:YWJj"
                result, catalog, files = self.install_catalog("combined-routes", data_dev=envelope(data, end), **controls)
                self.assertEqual(result.returncode, 0, result.stderr)
                held = {"core-prod", "finance"} if expired else {"core-prod"}
                self.assertEqual({name for name, row in catalog.items() if "approved" not in row}, held)
                self.assertEqual(catalog["iam-core"]["approved"]["proposal"], iam["proposal"])
                self.assertEqual(catalog["aws"]["approved"]["commit"], AWS_COMMIT)
                for name in commits.keys() - held:
                    self.assertEqual(catalog[name]["approved"]["commit"], commits[name])
                self.assertEqual(len(files), 3 * (len(expected) - len(held) - 1))

    def test_stripe_prod_never_accepts_the_dev_clearance(self):
        dev = deploy.STRIPE_ROUTES[0]
        docs, cutoff = receipt(dev, STRIPE_COMMITS["stripe-dev"])
        control = envelope(without_files(docs), cutoff)
        result, catalog, _ = self.install_catalog("combined-routes", STRIPE_PROD_CLEARANCE=control)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(all("approved" not in row for row in catalog.values()))
        with self.assertRaisesRegex(deploy.DeployError, "held"):
            deploy.install_reader(self.task, "native-routes", "", {"STRIPE_DEV_CLEARANCE": control})

    def test_combined_refuses_held_clearance_and_colliding_routes_or_packages(self):
        for changed in (
            deploy.AWS,
            deploy.NATIVE_ROUTES[0] | {"destination_id": deploy.AWS["destination_id"]},
            deploy.NATIVE_ROUTES[0] | {"pipeline_id": deploy.AWS["pipeline_id"]},
            deploy.NATIVE_ROUTES[0] | {key: deploy.AWS[key] for key in ("repository", "git_ref")},
        ):
            with self.subTest(changed=changed):
                routes = (changed, *deploy.NATIVE_ROUTES[1:])
                with patch.object(deploy, "NATIVE_ROUTES", routes), self.assertRaisesRegex(deploy.DeployError, "Duplicate"):
                    deploy.install_reader(self.task, "combined-routes", "")
                result, _, _ = self.install_catalog("combined-routes", reservations=[deploy.AWS, *routes])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
        with self.assertRaisesRegex(deploy.DeployError, "held"):
            deploy.install_reader(self.task, "combined-routes", "", {"CORE_PROD_CLEARANCE": "1800000000:YWJj"})
        result, _, _ = self.install_catalog("combined-routes", tls_collision=True)
        self.assertNotEqual(result.returncode, 0)
        result, catalog, _ = self.install_catalog("combined-routes", wrong_tls_pin=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bootstrap-tls archive SHA-256 does not match its pin", result.stderr)
        self.assertFalse(any("approved" in route for route in catalog.values()))

    def test_combined_rejects_foreign_source_owner_and_bad_evidence(self):
        route = deploy.NATIVE_ROUTES[0]
        commit = ROUTE_COMMITS["finance"]
        wrong_owner, cutoff = receipt(route | {"project_id": deploy.CORE[1]}, commit)
        wrong_source, _ = receipt(route, "f" * 40)
        for control in (envelope(without_files(wrong_owner), cutoff),
                        envelope(without_files(wrong_source), cutoff), f"{cutoff}:YWJj"):
            result, catalog, _ = self.install_catalog("combined-routes", FINANCE_CLEARANCE=control)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(catalog["finance"], route)

    def test_combined_size_limits_do_not_truncate_bindings_or_replace_input_on_error(self):
        prefix = "1800000000:"
        largest = prefix + "A" * (24576 - len(prefix))
        with self.assertRaisesRegex(deploy.DeployError, "Invalid FINANCE_CLEARANCE"):
            deploy.install_reader(self.task, "combined-routes", "", {"FINANCE_CLEARANCE": largest + "A"})
        deploy.install_reader(self.task, "combined-routes", "", {"FINANCE_CLEARANCE": largest})
        self.assertIn(largest, json.dumps(self.task))

        root = Path(self.enterContext(TemporaryDirectory()))
        self.install_overlay(root, "combined-routes")
        definition = root / "task.json"
        size = definition.stat().st_size
        self.server["dockerLabels"] = {"padding": ""}
        extra = len(json.dumps(self.task, separators=(",", ":"))) - size
        self.server["dockerLabels"]["padding"] = "x" * (65536 - size - extra)
        self.install_overlay(root, "combined-routes")
        self.assertEqual(definition.stat().st_size, 65536)
        self.server["dockerLabels"]["padding"] += "x"
        oversized = json.dumps(self.task)
        definition.write_text(oversized)
        result = subprocess.run([sys.executable, deploy.__file__, "install-reader", definition],
                                env={"NATIVE_WORKER": "combined-routes"}, capture_output=True, text=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("64 KiB limit", result.stderr)
        self.assertEqual(definition.read_text(), oversized)

    def test_combined_worker_rejects_external_locator_and_unknown_route(self):
        for clearances in ({"FINANCE_CLEARANCE": "s3://unreviewed/package"},
                           {"DATA_PROD_CLEARANCE": "1800000000:YWJj"}):
            with self.assertRaises(deploy.DeployError):
                deploy.install_reader(self.task, "native-routes", "", clearances)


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
