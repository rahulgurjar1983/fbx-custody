import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECK = HERE / "ci_jobs.py"
PIN = "fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09"
CACHE_PIN = "55cc8345863c7cc4c66a329aec7e433d2d1c52a9"
RUST_CACHE_PIN = "d1527c8f67ef9af357290475d4af4b0fab8f12e0"
TOOLCHAIN_PIN = "683b588c487a69d01f6c6ddf40f036ff682cc2c8"
INSTALL_PIN = "3a3daafd3b7f23b8f65d9f5ba2db203fb59b79e2"
INVENTORY = 'python3 check/test_inventory.py "$RUNNER_TEMP/cargo-test.log" --require-file check/required_tests.txt'
REQUIRED_LIST = "tests/plan.rs\ntests/session.rs\n"

GOOD = f"""
on: pull_request
jobs:
  check:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@{PIN}
        with:
          fetch-depth: 0
          persist-credentials: false
      - uses: actions/cache@{CACHE_PIN}
      - uses: Swatinem/rust-cache@{RUST_CACHE_PIN}
      - uses: dtolnay/rust-toolchain@{TOOLCHAIN_PIN}
      - uses: taiki-e/install-action@{INSTALL_PIN}
      - id: changes
        env:
          BASE: ${{{{ github.event.pull_request.base.sha }}}}
          HEAD: ${{{{ github.event.pull_request.head.sha }}}}
        run: check/ci_changes.sh "$GITHUB_EVENT_NAME" "$BASE" "$HEAD"
      - name: a document check
        run: python3 check/ci_jobs.py
      - name: a Rust step
        if: ${{{{ steps.changes.outputs.scope != 'docs' }}}}
        run: |
          set -o pipefail
          cargo +1.96.0 test --workspace --locked 2>&1 | tee "$RUNNER_TEMP/cargo-test.log"
          {INVENTORY} | tee -a "$GITHUB_STEP_SUMMARY"
"""

SECOND_JOB = GOOD + "  smoke:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: true\n"

SECRET = "${{ secrets.FBX_EXCHANGE_DEPLOY_KEY }}"
IF_LINE = "        if: ${{ steps.changes.outputs.scope != 'docs' }}\n"
FETCH = GOOD + f"""      - env:
          FBX_EXCHANGE_DEPLOY_KEY: {SECRET}
        if: ${{{{ steps.changes.outputs.scope != 'docs' }}}}
        run: check/exchange.sh fetch
"""

NAMED = {
    "a_job_on_a_self_hosted_label_is_refused": (
        GOOD.replace("runs-on: ubuntu-24.04", "runs-on: [self-hosted, dl380]"),
        "not 'ubuntu-24.04'",
    ),
    "an_action_not_pinned_by_sha_is_refused": (
        GOOD.replace(f"actions/checkout@{PIN}", "actions/checkout@v6"),
        "40-hex commit SHA",
    ),
    "an_action_outside_the_allow_list_is_refused": (
        GOOD + f"      - uses: actions/setup-python@{PIN}\n",
        "not on the allow-list",
    ),
    "the_test_step_naming_its_binaries_after_require_is_refused": (
        GOOD.replace(INVENTORY, INVENTORY.replace("--require-file check/required_tests.txt", "--require tests/plan.rs tests/session.rs")),
        "check/required_tests.txt",
    ),
    "the_test_step_without_the_required_file_is_refused": (
        GOOD.replace(f"          {INVENTORY} | tee -a \"$GITHUB_STEP_SUMMARY\"\n", ""),
        "--require-file check/required_tests.txt",
    ),
}

PLANTS = {
    "a self-hosted job": GOOD.replace("runs-on: ubuntu-24.04", "runs-on: [self-hosted, dl380]"),
    "a self-hosted job without its label": GOOD.replace("runs-on: ubuntu-24.04", "runs-on: [self-hosted]"),
    "no runs-on": GOOD.replace("    runs-on: ubuntu-24.04\n", ""),
    "a runner other than ubuntu-24.04": GOOD.replace("runs-on: ubuntu-24.04", "runs-on: ubuntu-latest"),
    "a runner label list": GOOD.replace("runs-on: ubuntu-24.04", "runs-on: [ubuntu-24.04]"),
    "setup-python": GOOD + f"      - uses: actions/setup-python@{PIN}\n",
    "setup-go": GOOD + f"      - uses: actions/setup-go@{PIN}\n",
    "actions/cache/restore": GOOD + f"      - uses: actions/cache/restore@{PIN}\n",
    "an action pinned to a tag": GOOD.replace(f"actions/checkout@{PIN}", "actions/checkout@v6"),
    "a second job on a self-hosted runner": GOOD + "  smoke:\n    runs-on: [self-hosted, dl380]\n    steps:\n      - run: true\n",
    "no jobs": "on: pull_request\n",
    "setup-python in other case": GOOD + f"      - uses: actions/Setup-Python@{PIN}\n",
    "rust-cache in other case": GOOD + f"      - uses: swatinem/rust-cache@{RUST_CACHE_PIN}\n",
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
    "the release graph check without the condition": GOOD + "      - run: python3 check/release_graph.py\n",
    "a document step with the full-run condition": GOOD.replace("      - name: a document check\n", "      - name: a document check\n" + IF_LINE),
    "a checkout without fetch-depth 0": GOOD.replace("          fetch-depth: 0\n", ""),
    "a changes step without its id": GOOD.replace("      - id: changes\n", "      - name: changes\n"),
    "a changes step running another command": GOOD.replace('run: check/ci_changes.sh "$GITHUB_EVENT_NAME" "$BASE" "$HEAD"', "run: true"),
    "a changes step with an if": GOOD.replace("      - id: changes\n", "      - id: changes\n        if: always()\n"),
    "a test step with both the required file and --require": GOOD.replace(INVENTORY, INVENTORY + " --require tests/session.rs"),
    "a test step with --require before the required file": GOOD.replace("--require-file check/required_tests.txt", "--require tests/session.rs --require-file check/required_tests.txt"),
    "a test step with --require= on the line": GOOD.replace(INVENTORY, INVENTORY + " --require=tests/session.rs"),
    "a test step reading another required file": GOOD.replace("--require-file check/required_tests.txt", "--require-file check/other.txt"),
    "a test step reading the required file under another name": GOOD.replace("--require-file check/required_tests.txt", "--require-file ./check/required_tests.txt"),
    "a check job with no workspace test step": GOOD.replace("cargo +1.96.0 test --workspace --locked", "cargo +1.96.0 clippy --workspace --locked").replace(f"          {INVENTORY} | tee -a \"$GITHUB_STEP_SUMMARY\"\n", ""),
    "a second workspace test step that names its binaries": GOOD + "      - if: ${{ steps.changes.outputs.scope != 'docs' }}\n        run: |\n          cargo +1.96.0 test --workspace --locked > t.log\n          python3 check/test_inventory.py t.log --require tests/session.rs\n",
    "an inventory with --require in another job": SECOND_JOB.replace("      - run: true\n", "      - run: python3 check/test_inventory.py t.log --require tests/session.rs\n"),
}

COMPOSITE_GOOD = f"""
runs:
  using: composite
  steps:
    - uses: actions/checkout@{PIN}
    - uses: actions/cache@{CACHE_PIN}
"""

COMPOSITE_PLANTS = {
    "a composite action using setup-python": COMPOSITE_GOOD + f"    - uses: actions/setup-python@{PIN}\n",
    "a composite action using an action outside the allow-list": COMPOSITE_GOOD + f"    - uses: actions/cache/restore@{CACHE_PIN}\n",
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


def run_tree(workflow, composite, yaml_suffix, tmp, dockerfile=DOCKERFILE_GOOD, required=REQUIRED_LIST):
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
    if required is not None:
        (root / "check").mkdir()
        (root / "check" / "required_tests.txt").write_text(required)
    return subprocess.run([sys.executable, "-I", str(CHECK), "--root", str(root)], capture_output=True, text=True)


def run(text, tmp, name):
    path = Path(tmp) / f"{name}.yml"
    path.write_text(text)
    return subprocess.run([sys.executable, "-I", str(CHECK), str(path)], capture_output=True, text=True)


def main():
    fails = 0
    total = 0
    with tempfile.TemporaryDirectory() as tmp:
        for name, text in [("a hosted workflow", GOOD), ("a second job on ubuntu-24.04", SECOND_JOB)]:
            total += 1
            r = run(text, tmp, f"good-{total}")
            if r.returncode != 0:
                fails += 1
                print(f"FAIL {name} is refused: {r.stdout}{r.stderr}")
        for name, (text, phrase) in NAMED.items():
            total += 1
            r = run(text, tmp, f"named-{total}")
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {name} is taken")
            elif phrase not in r.stdout + r.stderr:
                fails += 1
                print(f"FAIL {name} is refused, but not for {phrase!r}: {r.stdout}{r.stderr}")
        total += 1
        fetch = run(FETCH, tmp, "fetch")
        if fetch.returncode != 0:
            fails += 1
            print(f"FAIL a secret in the env of the step that only runs check/exchange.sh fetch is refused: {fetch.stdout}{fetch.stderr}")
        for i, (what, text) in enumerate(PLANTS.items()):
            total += 1
            r = run(text, tmp, f"plant{i}")
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
        pinned = "alpine@sha256:" + "a" * 64
        total += 1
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
            print(f"FAIL a hosted tree with pinned images, a clean composite action and a pinned Dockerfile is refused: {good_tree.stdout}{good_tree.stderr}")
        total += 1
        hidden_good = run_tree(GOOD, None, "yaml", tmp)
        if hidden_good.returncode != 0:
            fails += 1
            print(f"FAIL a hosted workflow in a .yaml file is refused: {hidden_good.stdout}{hidden_good.stderr}")
        total += 1
        hidden = run_tree(GOOD.replace("runs-on: ubuntu-24.04", "runs-on: [self-hosted, dl380]"), None, "yaml", tmp)
        if hidden.returncode == 0:
            fails += 1
            print("FAIL a self-hosted job in a .yaml workflow is taken")
        for what, text in COMPOSITE_PLANTS.items():
            total += 1
            r = run_tree(GOOD, text, "yml", tmp)
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
        total += 1
        missing = run_tree(GOOD, None, "yml", tmp, None)
        if missing.returncode == 0 or "Dockerfile" not in missing.stdout + missing.stderr:
            fails += 1
            print(f"FAIL a tree with no Dockerfile is taken or not named: {missing.stdout}{missing.stderr}")
        total += 1
        no_list = run_tree(GOOD, None, "yml", tmp, DOCKERFILE_GOOD, None)
        if no_list.returncode == 0:
            fails += 1
            print("FAIL a_tree_without_check_required_tests_txt_is_refused: a tree with no check/required_tests.txt is taken")
        elif "check/required_tests.txt" not in no_list.stdout + no_list.stderr:
            fails += 1
            print(f"FAIL a_tree_without_check_required_tests_txt_is_refused: refused, but not naming check/required_tests.txt: {no_list.stdout}{no_list.stderr}")
        for what, text in DOCKERFILE_PLANTS.items():
            total += 1
            r = run_tree(GOOD, None, "yml", tmp, text)
            if r.returncode == 0:
                fails += 1
                print(f"FAIL {what} is taken")
    if fails:
        sys.exit(f"{fails} failed")
    print(f"PASS: the CI job check refuses every planted workflow, action and Dockerfile and passes hosted trees and a fetch step with its secret ({total} checks)")


if __name__ == "__main__":
    main()
