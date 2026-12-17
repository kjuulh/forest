"""Git path scopes for app CI, deploy guards, and CLI PR builds."""

import argparse
import json
import os
import subprocess
import sys


CI = ".github/workflows/ci.yaml"
ECS = ".github/workflows/deploy-ecs.yml"
RELEASE = ".github/workflows/release.yml"
POLICY = "scripts/forest_ci_paths.py"
PROVIDER = "apps/terraform-provider-forest"
FOREST = "apps/forest"
NON_RUNTIME = (f":(exclude){FOREST}/docs", f":(exclude){FOREST}/plugin")
MANIFESTS = f":(glob){FOREST}/**/Cargo.toml"

# Git applies exclusions after all positive pathspecs. CLI manifests are a
# separate diff: Cargo loads them even for workspace crates the CLI doesn't use.
CLI_UNUSED = tuple(f":(exclude){FOREST}/crates/{crate}" for crate in (
    "forest-build-core", "forest-domain", "forest-ecs-task", "forest-features",
    "forest-grpc-mapping", "forest-infrastructure", "forest-lifecycle",
    "forest-persistence", "forest-pipeline", "forest-plan-summary", "forest-runner",
    "forest-server",
)) + (f":(exclude){FOREST}/examples",)

FORAGE_DEPLOY = ("apps/forage", CI, ECS)
SCOPES = {
    "forest": ((FOREST, PROVIDER, CI, ECS, POLICY, "scripts/forest_prod_deploy.py", *NON_RUNTIME),),
    "forage_deploy": (FORAGE_DEPLOY,),
    "forage": ((*FORAGE_DEPLOY, f"{FOREST}/crates/forest-plan-summary",
                f"{FOREST}/crates/forest-manifest", f"{FOREST}/Cargo.toml"),),
    "terraform_provider": ((PROVIDER, f"{FOREST}/interface/proto", CI),),
    "forest_cli": ((FOREST, RELEASE, POLICY, *CLI_UNUSED, *NON_RUNTIME),
                   (MANIFESTS, *NON_RUNTIME)),
    "forest_cache": ((RELEASE, "mise.toml", f"{FOREST}/mise.toml", f"{FOREST}/Cargo.lock",
                      MANIFESTS, f":(glob){FOREST}/**/rust-toolchain*",
                      f":(glob){FOREST}/**/.cargo/config*", *NON_RUNTIME),),
}


def changed(scope, before, after):
    for paths in SCOPES[scope]:
        result = subprocess.run(["git", "diff", "--quiet", "--no-renames", before, after, "--", *paths])
        if result.returncode == 1:
            return True
        result.check_returncode()
    return False


def newer_forest_commit(before, after):
    paths, = SCOPES["forest"]
    return subprocess.check_output([
        "git", "rev-list", "--full-history", "-1", f"{before}..{after}", "--", *paths,
    ], text=True, timeout=20).strip()


def event_range():
    if os.environ["GITHUB_EVENT_NAME"] == "pull_request":
        # Checkout uses the PR's test merge commit. Its first parent is the
        # base of that merge, not a moving branch or a paginated file list.
        return "HEAD^1", "HEAD"

    with open(os.environ["GITHUB_EVENT_PATH"]) as event:
        before = json.load(event)["before"]
    if subprocess.run(["git", "cat-file", "-e", f"{before}^{{commit}}"], stderr=subprocess.DEVNULL).returncode:
        subprocess.run(["git", "fetch", "--quiet", "--no-tags", "--depth=1", "origin", before], check=True)
    return before, "HEAD"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    classify = commands.add_parser("classify")
    classify.add_argument("scopes", choices=SCOPES, nargs="+")
    diff = commands.add_parser("diff")
    diff.add_argument("scope", choices=SCOPES)
    for command in (diff, commands.add_parser("newer-forest")):
        command.add_argument("before")
        command.add_argument("after")
    args = parser.parse_args()

    if args.command == "classify":
        before, after = event_range()
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            for scope in args.scopes:
                print(f"{scope}={str(changed(scope, before, after)).lower()}", file=output)
    elif args.command == "diff":
        return int(changed(args.scope, args.before, args.after))
    else:
        print(newer_forest_commit(args.before, args.after))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(2)
