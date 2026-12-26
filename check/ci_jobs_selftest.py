import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECK = HERE / "ci_jobs.py"
PIN = "fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09"

GOOD = f"""
on: pull_request
jobs:
  check:
    runs-on: [self-hosted, dl380]
    steps:
      - uses: actions/checkout@{PIN}
        with:
          fetch-depth: 0
          persist-credentials: false
      - id: changes
        env:
          BASE: ${{{{ github.event.pull_request.base.sha }}}}
          HEAD: ${{{{ github.event.pull_request.head.sha }}}}
        run: check/ci_changes.sh "$GITHUB_EVENT_NAME" "$BASE" "$HEAD"
      - name: a document check
        run: python3 check/ci_jobs.py
      - name: a Rust step
        if: ${{{{ steps.changes.outputs.scope != 'docs' }}}}
        run: cargo +1.96.0 test --workspace --locked
"""

SECRET = "${{ secrets.FBX_EXCHANGE_DEPLOY_KEY }}"
IF_LINE = "        if: ${{ steps.changes.outputs.scope != 'docs' }}\n"
FETCH = GOOD + f"""      - env:
          FBX_EXCHANGE_DEPLOY_KEY: {SECRET}
        if: ${{{{ steps.changes.outputs.scope != 'docs' }}}}
        run: check/exchange.sh fetch
"""

PLANTS = {
    "a hosted runner": GOOD.replace("[self-hosted, dl380]", "ubuntu-24.04"),
    "the fleet without its label": GOOD.replace("[self-hosted, dl380]", "[self-hosted]"),
    "no runs-on": GOOD.replace("    runs-on: [self-hosted, dl380]\n", ""),
    "the m93p label": GOOD.replace("[self-hosted, dl380]", "[self-hosted, fbx-custody]"),
    "setup-python": GOOD + f"      - uses: actions/setup-python@{PIN}\n",
    "setup-go": GOOD + f"      - uses: actions/setup-go@{PIN}\n",
    "actions/cache": GOOD + f"      - uses: actions/cache@{PIN}\n",
    "actions/cache/restore": GOOD + f"      - uses: actions/cache/restore@{PIN}\n",
    "Swatinem/rust-cache": GOOD + f"      - uses: Swatinem/rust-cache@{PIN}\n",
    "an action pinned to a tag": GOOD.replace(f"@{PIN}", "@v6"),
    "a second job on a hosted runner": GOOD + "  smoke:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: true\n",
    "no jobs": "on: pull_request\n",
    "setup-python in other case": GOOD + f"      - uses: actions/Setup-Python@{PIN}\n",
    "rust-cache in other case": GOOD + f"      - uses: swatinem/rust-cache@{PIN}\n",
    "another cache action": GOOD + f"      - uses: mozilla-actions/sccache-action@{PIN}\n",
    "a docker image by tag": GOOD + "      - uses: docker://alpine:3.20\n",
    "a service image by tag": GOOD.replace("    steps:\n", "    services:\n      postgres:\n        image: postgres:17.6\n    steps:\n"),
    "a service with no image": GOOD.replace("    steps:\n", "    services:\n      postgres:\n        env: {}\n    steps:\n"),
    "a job container by tag": GOOD.replace("    steps:\n", "    container: alpine:3.20\n    steps:\n"),
    "a job container mapping by tag": GOOD.replace("    steps:\n", "    container:\n      image: alpine:3.20\n    steps:\n"),
    "a secret in the workflow's env": FETCH.replace("jobs:\n", f"env:\n  K: {SECRET}\njobs:\n", 1),
    "a secret in a job's env": FETCH.replace("    steps:\n", f"    env:\n      K: {SECRET}\n    steps:\n", 1),
    "a secret in a with": GOOD + f"      - uses: actions/checkout@{PIN}\n        with:\n          ssh-key: {SECRET}\n",
    "a secret in run text": GOOD + f"      - run: echo {SECRET}\n",
    "a secret beside the fetch": FETCH.replace("run: check/exchange.sh fetch", "run: check/exchange.sh fetch && check/exchange.sh"),
    "a secret in the start step": FETCH.replace("run: check/exchange.sh fetch", "run: check/exchange.sh"),
    "a secret in a multi-line run": FETCH.replace("run: check/exchange.sh fetch", "run: |\n          check/exchange.sh fetch\n          check/exchange.sh"),
    "a secret in a uses step's env": GOOD + f"      - uses: actions/checkout@{PIN}\n        env:\n          K: {SECRET}\n",
    "a secret in a step name": GOOD + f"      - name: {SECRET}\n        run: true\n",
    "a mixed-case secret in a build step": GOOD + "      - env:\n          K: ${{ SeCrEtS.FBX_EXCHANGE_DEPLOY_KEY }}\n        run: check/exchange.sh\n",
    "an upper-case secret in run text": GOOD + "      - run: echo ${{ SECRETS.x }}\n",
    "a spaced secret in run text": GOOD + "      - run: echo ${{secrets . X}}\n",
    "a bracketed secret in run text": GOOD + "      - run: echo ${{ secrets['X'] }}\n",
    "a bracketed upper-case secret in a job's env": GOOD.replace("    steps:\n", "    env:\n      K: ${{ SECRETS['X'] }}\n    steps:\n", 1),
    "a Rust step without the condition": GOOD.replace("      - name: a Rust step\n" + IF_LINE, "      - name: a Rust step\n"),
    "a Rust step whose condition runs it on a docs-only pull request": GOOD.replace(IF_LINE, "        if: ${{ steps.changes.outputs.scope == 'full' }}\n"),
    "a Rust step that runs always": GOOD.replace(IF_LINE, "        if: always()\n"),
    "a document step with the full-run condition": GOOD.replace("      - name: a document check\n", "      - name: a document check\n" + IF_LINE),
    "a checkout without fetch-depth 0": GOOD.replace("          fetch-depth: 0\n", ""),
    "a changes step without its id": GOOD.replace("      - id: changes\n", "      - name: changes\n"),
    "a changes step running another command": GOOD.replace('run: check/ci_changes.sh "$GITHUB_EVENT_NAME" "$BASE" "$HEAD"', "run: true"),
    "a changes step with an if": GOOD.replace("      - id: changes\n", "      - id: changes\n        if: always()\n"),
}

COMPOSITE_GOOD = f"""
runs:
  using: composite
  steps:
    - uses: actions/checkout@{PIN}
"""

COMPOSITE_PLANTS = {
    "a composite action using setup-python": COMPOSITE_GOOD + f"    - uses: actions/setup-python@{PIN}\n",
    "a composite action using a cache": COMPOSITE_GOOD + f"    - uses: actions/cache@{PIN}\n",
    "a docker action by tag": "runs:\n  using: docker\n  image: docker://alpine:3.20\n",
    "a docker action built from a Dockerfile": "runs:\n  using: docker\n  image: Dockerfile\n",
}


BASE = "rust:1.96.0-slim-trixie@sha256:" + "c" * 64
RUN_BASE = "debian:trixie-slim@sha256:" + "d" * 64
DOCKERFILE_GOOD = f"""FROM {BASE} AS build
ARG CARGO_BUILD_JOBS
RUN cargo build --release --locked
FROM build AS again
FROM {RUN_BASE}
COPY --from=build /src/target/release/fbx-custody-service /usr/local/bin/fbx-custody-service
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/fbx-custody-service"]
"""

DOCKERFILE_PLANTS = {
    "a Dockerfile base by tag": DOCKERFILE_GOOD.replace(BASE, "rust:1.96.0-slim-trixie"),
    "a Dockerfile run stage by tag": DOCKERFILE_GOOD.replace(RUN_BASE, "debian:trixie-slim"),
    "a lower-case from by tag": DOCKERFILE_GOOD.replace(f"FROM {RUN_BASE}", "from debian:trixie-slim"),
    "a platform flag before a tag": DOCKERFILE_GOOD.replace(f"FROM {RUN_BASE}", "FROM --platform=linux/amd64 debian:trixie-slim"),
    "a copy from an image by tag": DOCKERFILE_GOOD.replace("COPY --from=build", "COPY --from=alpine:3.20"),
    "no user in the last stage": DOCKERFILE_GOOD.replace("USER 65532:65532\n", ""),
    "a user only in the build stage": DOCKERFILE_GOOD.replace("USER 65532:65532\n", "").replace("ARG CARGO_BUILD_JOBS\n", "ARG CARGO_BUILD_JOBS\nUSER 65532\n"),
    "user root": DOCKERFILE_GOOD.replace("USER 65532:65532", "USER root"),
    "user 0": DOCKERFILE_GOOD.replace("USER 65532:65532", "USER 0:0"),
    "root after a user": DOCKERFILE_GOOD.replace("USER 65532:65532", "USER 65532:65532\nUSER 0"),
    "a passphrase build argument": DOCKERFILE_GOOD.replace("ARG CARGO_BUILD_JOBS", "ARG WALLET_PASSPHRASE"),
    "a token in the environment": DOCKERFILE_GOOD.replace("USER 65532", "ENV GITHUB_TOKEN=x\nUSER 65532"),
    "a key in the environment": DOCKERFILE_GOOD.replace("USER 65532", "ENV FBX_CUSTODY_KEY=/k\nUSER 65532"),
    "a password argument with a default": DOCKERFILE_GOOD.replace("ARG CARGO_BUILD_JOBS", "ARG db_password=x"),
    "a secret in the environment": DOCKERFILE_GOOD.replace("USER 65532", "ENV A=1 SECRET_FILE=/s\nUSER 65532"),
}


def run_tree(workflow, composite, yaml_suffix, tmp, dockerfile=DOCKERFILE_GOOD):
    root = Path(tmp) / "tree"
    if root.exists():
        import shutil
        shutil.rmtree(root)
    (root / ".github" / "workflows").mkdir(parents=True)
    (root / ".github" / "workflows" / f"ci.{yaml_suffix}").write_text(workflow)
    if composite is not None:
        (root / ".github" / "actions" / "tools").mkdir(parents=True)
        (root / ".github" / "actions" / "tools" / "action.yml").write_text(composite)
    if dockerfile is not None:
        (root / "Dockerfile").write_text(dockerfile)
    return subprocess.run([sys.executable, "-I", str(CHECK), "--root", str(root)], capture_output=True, text=True)


def run(text, tmp, name):
    path = Path(tmp) / f"{name}.yml"
    path.write_text(text)
    return subprocess.run([sys.executable, "-I", str(CHECK), str(path)], capture_output=True, text=True)


def main():
    fails = 0
    with tempfile.TemporaryDirectory() as tmp:
        good = run(GOOD, tmp, "good")
        if good.returncode != 0:
            fails += 1
            print(f"FAIL a fleet workflow is refused: {good.stdout}{good.stderr}")
        fetch = run(FETCH, tmp, "fetch")
        if fetch.returncode != 0:
            fails += 1
            print(f"FAIL a secret in the env of the step that only runs check/exchange.sh fetch is refused: {fetch.stdout}{fetch.stderr}")
        for i, (what, text) in enumerate(PLANTS.items()):
            r = run(text, tmp, f"plant{i}")
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
        pinned = "alpine@sha256:" + "a" * 64
        good_tree = run_tree(
            GOOD.replace("    steps:\n", f"    container: {pinned}\n    services:\n      postgres:\n        image: postgres:17.6@sha256:{'b' * 64}\n    steps:\n")
            + f"      - uses: docker://{pinned}\n      - uses: ./.github/actions/tools\n",
            COMPOSITE_GOOD,
            "yml",
            tmp,
            DOCKERFILE_GOOD,
        )
        if good_tree.returncode != 0:
            fails += 1
            print(f"FAIL a fleet tree with pinned images, a clean composite action and a pinned Dockerfile is refused: {good_tree.stdout}{good_tree.stderr}")
        hidden = run_tree(GOOD.replace("[self-hosted, dl380]", "ubuntu-24.04"), None, "yaml", tmp)
        if hidden.returncode == 0:
            fails += 1
            print("FAIL a hosted job in a .yaml workflow is taken")
        for what, text in COMPOSITE_PLANTS.items():
            r = run_tree(GOOD, text, "yml", tmp)
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
        missing = run_tree(GOOD, None, "yml", tmp, None)
        if missing.returncode == 0 or "Dockerfile" not in missing.stdout + missing.stderr:
            fails += 1
            print(f"FAIL a tree with no Dockerfile is taken or not named: {missing.stdout}{missing.stderr}")
        for what, text in DOCKERFILE_PLANTS.items():
            r = run_tree(GOOD, None, "yml", tmp, text)
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
    if fails:
        sys.exit(f"{fails} failed")
    total = len(PLANTS) + len(COMPOSITE_PLANTS) + len(DOCKERFILE_PLANTS) + 2
    print(f"PASS: the CI job check refuses {total} planted workflows, actions and Dockerfiles and passes two fleet trees and a fetch step with its secret")


if __name__ == "__main__":
    main()
