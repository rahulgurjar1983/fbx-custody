import argparse
import re
import sys
from pathlib import Path

try:
    import yaml
except ImportError:
    sys.exit("FAIL: PyYAML is required (pip install PyYAML==6.0.3)")

ROOT = Path(__file__).resolve().parent.parent
FLEET = ["self-hosted", "dl380"]
SHA = re.compile(r"[0-9a-f]{40}")
DIGEST = re.compile(r"@sha256:[0-9a-f]{64}")
SECRET = re.compile(r"\bsecrets\s*[.[]", re.IGNORECASE)
FETCH_ONLY = "check/exchange.sh fetch"
SECRET_NAME = re.compile(r"passphrase|password|secret|token|key", re.IGNORECASE)
CHANGES_ID = "changes"
CHANGES_RUN = 'check/ci_changes.sh "$GITHUB_EVENT_NAME" "$BASE" "$HEAD"'
CHANGES_ENV = {
    "BASE": "${{ github.event.pull_request.base.sha }}",
    "HEAD": "${{ github.event.pull_request.head.sha }}",
}
FULL_IF = "${{ steps.changes.outputs.scope != 'docs' }}"
GATE_MARK = "steps.changes.outputs.scope"
CLEANUP_RUNS = {"check/ci_cleanup.sh", "check/exchange.sh stop"}
HEAVY_RUN = re.compile(
    r"\bcargo\s+(?:\+[^\s]+|(?:audit|deny|build|check|clippy|doc|fmt|hack|metadata|run|test|udeps)\b)"
    r"|\bdocker\b"
    r"|check/(?:lints_deny\.py|test_hooks\.py|exchange_selftest\.sh|exchange\.sh|docker_build\.sh|image_run\.sh)\b"
)


def step_problems(steps, where):
    found = []
    for step in steps or []:
        uses = step.get("uses") if isinstance(step, dict) else None
        if uses is None:
            continue
        uses = str(uses)
        if uses.startswith("./"):
            continue
        if uses.startswith("docker://"):
            if not DIGEST.search(uses):
                found.append(f"{where}: {uses} is not pinned to an image digest")
            continue
        action, _, ref = uses.partition("@")
        name = action.lower()
        if name.rsplit("/", 1)[-1].startswith("setup-"):
            found.append(f"{where}: {action} is a setup action, which may refuse a runner that is not a GitHub image")
        if "cache" in name:
            found.append(f"{where}: {action} keeps state in a cache this repo does not use")
        if not SHA.fullmatch(ref):
            found.append(f"{where}: {action} is pinned to {ref!r}, not a full commit SHA")
    return found


def image_problems(image, where):
    if not isinstance(image, str) or not DIGEST.search(image):
        return [f"{where}: image {image!r} is not pinned to a digest"]
    return []


def texts(node, path):
    if isinstance(node, dict):
        for key, value in node.items():
            yield path + (str(key),), str(key)
            yield from texts(value, path + (str(key),))
    elif isinstance(node, list):
        for i, value in enumerate(node):
            yield from texts(value, path + (str(i),))
    elif isinstance(node, str):
        yield path, node


def secret_problems(workflow, name):
    allowed = set()
    jobs = workflow.get("jobs") if isinstance(workflow, dict) else None
    for job_id, job in (jobs.items() if isinstance(jobs, dict) else []):
        steps = job.get("steps") if isinstance(job, dict) else None
        for i, step in enumerate(steps if isinstance(steps, list) else []):
            if not isinstance(step, dict) or "uses" in step or not isinstance(step.get("env"), dict):
                continue
            if str(step.get("run", "")).strip() == FETCH_ONLY:
                allowed.update(("jobs", str(job_id), "steps", str(i), "env", str(key)) for key in step["env"])
    return [
        f"{name}: a secret at {'.'.join(path)} is outside the env of a step whose whole run is {FETCH_ONLY!r}"
        for path, text in texts(workflow, ())
        if SECRET.search(text) and path not in allowed
    ]


def checkout_problems(steps, where):
    found = []
    for step in steps or []:
        if not isinstance(step, dict):
            continue
        if str(step.get("uses", "")).partition("@")[0] != "actions/checkout":
            continue
        with_ = step.get("with")
        depth = with_.get("fetch-depth") if isinstance(with_, dict) else None
        if depth not in (0, "0"):
            found.append(f"{where}: the checkout fetch-depth is {depth!r}, not 0, so the change diff cannot read the base commit")
        break
    return found


def step_gate_problems(job, name, job_id):
    steps = job.get("steps") if isinstance(job, dict) else None
    if not isinstance(steps, list):
        return []
    where = f"{name} job {job_id}"
    found = []
    changes_index = None
    for i, step in enumerate(steps):
        if not isinstance(step, dict) or step.get("id") != CHANGES_ID:
            continue
        if changes_index is not None:
            found.append(f"{where}: two steps have id {CHANGES_ID!r}")
        changes_index = i
        extra = set(step) - {"name", "id", "env", "run"}
        if extra:
            found.append(f"{where}: the {CHANGES_ID!r} step has keys {sorted(extra)}, not only name, id, env and run")
        if step.get("env") != CHANGES_ENV:
            found.append(f"{where}: the {CHANGES_ID!r} step env is {step.get('env')!r}, not {CHANGES_ENV!r}")
        if str(step.get("run", "")).strip() != CHANGES_RUN:
            found.append(f"{where}: the {CHANGES_ID!r} step runs {str(step.get('run', '')).strip()!r}, not {CHANGES_RUN!r}")
        if "if" in step:
            found.append(f"{where}: the {CHANGES_ID!r} step has if {step.get('if')!r}, so the decision could be skipped")
    if changes_index is None:
        found.append(f"{where}: has no step with id {CHANGES_ID!r} that decides whether a pull request's changed paths allow skipping the Rust suites")
        return found
    found += checkout_problems(steps, where)
    for i, step in enumerate(steps):
        if not isinstance(step, dict) or i == changes_index:
            continue
        run = str(step.get("run", "")).strip()
        condition = step.get("if")
        label = step.get("name") or step.get("uses") or " ".join(run.split())[:60]
        if run in CLEANUP_RUNS:
            continue
        if run and HEAVY_RUN.search(run):
            if i < changes_index:
                found.append(f"{where} step {label!r}: runs before the {CHANGES_ID!r} decision")
            if condition != FULL_IF:
                found.append(f"{where} step {label!r}: a Rust, image or node step has if {condition!r}, not {FULL_IF!r}")
        elif condition is not None and GATE_MARK in str(condition):
            found.append(f"{where} step {label!r}: a document or tool step has the full-run condition {condition!r}")
    return found


def workflow_problems(workflow, name):
    jobs = workflow.get("jobs") if isinstance(workflow, dict) else None
    if not isinstance(jobs, dict) or not jobs:
        return [f"{name}: no jobs"]
    found = []
    for job_id, job in jobs.items():
        where = f"{name} job {job_id}"
        if job.get("runs-on") != FLEET:
            found.append(f"{where}: runs on {job.get('runs-on')!r}, not {FLEET!r}")
        container = job.get("container")
        if container is not None:
            found += image_problems(container.get("image") if isinstance(container, dict) else container, f"{where} container")
        services = job.get("services") or {}
        for service, spec in (services.items() if isinstance(services, dict) else [("services", services)]):
            found += image_problems(spec.get("image") if isinstance(spec, dict) else None, f"{where} service {service}")
        found += step_problems(job.get("steps"), where)
        if str(job_id) == "check":
            found += step_gate_problems(job, name, job_id)
    return found + secret_problems(workflow, name)


def action_problems(action, name):
    runs = action.get("runs") if isinstance(action, dict) else None
    if not isinstance(runs, dict):
        return [f"{name}: no runs"]
    if str(runs.get("using", "")).lower() == "docker":
        image = runs.get("image")
        if not (isinstance(image, str) and image.startswith("docker://") and DIGEST.search(image)):
            return [f"{name}: Docker action image {image!r} is not a docker:// image pinned to a digest"]
        return []
    return step_problems(runs.get("steps"), name)


def instructions(text):
    lines, current = [], ""
    for raw in text.splitlines():
        stripped = raw.strip()
        if not current and (not stripped or stripped.startswith("#")):
            continue
        if stripped.endswith("\\"):
            current += stripped[:-1] + " "
            continue
        lines.append(current + stripped)
        current = ""
    if current:
        lines.append(current)
    for line in lines:
        word, _, rest = line.partition(" ")
        yield word.upper(), rest.split()


def dockerfile_problems(text, name):
    found, stages, user, started = [], set(), None, False
    for word, args in instructions(text):
        if word == "FROM":
            words = [a for a in args if not a.startswith("--")]
            image = words[0] if words else ""
            if image.lower() not in stages and not DIGEST.search(image):
                found.append(f"{name}: FROM {image!r} is not pinned to a digest")
            if len(words) >= 3 and words[1].lower() == "as":
                stages.add(words[2].lower())
            user, started = None, True
        elif word == "COPY":
            for a in args:
                if a.startswith("--from="):
                    source = a[len("--from="):]
                    if source.lower() not in stages and not source.isdigit() and not DIGEST.search(source):
                        found.append(f"{name}: COPY --from={source} is not an earlier stage or an image pinned to a digest")
        elif word == "USER":
            user = args[0] if args else ""
        elif word in ("ARG", "ENV"):
            if word == "ENV" and args and "=" not in args[0]:
                names = args[:1]
            else:
                names = [a.split("=", 1)[0] for a in args if word == "ARG" or "=" in a]
            found += [f"{name}: {word} {n} is named like a secret, which a layer keeps" for n in names if SECRET_NAME.search(n)]
    if not started:
        found.append(f"{name}: no FROM")
    elif user is None or user.split(":")[0] in ("", "0", "root"):
        found.append(f"{name}: the last stage runs as {user or 'root'}, not as a user other than root")
    return found


def load(path):
    try:
        return yaml.safe_load(path.read_text()), None
    except (OSError, yaml.YAMLError) as e:
        return None, f"{path}: unreadable: {e}"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("files", nargs="*", type=Path)
    args = parser.parse_args()
    if args.files:
        workflows, actions = args.files, []
    else:
        github = args.root / ".github"
        workflows = sorted(p for p in (github / "workflows").glob("*") if p.suffix in (".yml", ".yaml"))
        actions = sorted(p for p in (github / "actions").rglob("action.*") if p.suffix in (".yml", ".yaml"))
    if not workflows:
        sys.exit("FAIL: no workflow files")
    fails = []
    for path in workflows:
        data, error = load(path)
        fails += [error] if error else workflow_problems(data, path.name)
    for path in actions:
        data, error = load(path)
        fails += [error] if error else action_problems(data, str(path.relative_to(args.root)))
    dockerfiles = [] if args.files else [args.root / "Dockerfile"]
    for path in dockerfiles:
        if not path.is_file():
            fails.append(f"{path.name}: there is no Dockerfile at the repository root")
            continue
        fails += dockerfile_problems(path.read_text(), path.name)
    for f in fails:
        print(f"FAIL {f}")
    if fails:
        sys.exit(f"{len(fails)} failed")
    print(
        f"PASS: every job in {len(workflows)} workflow file(s) runs on the fleet, and no step there or in "
        f"{len(actions)} local action(s) uses a setup or cache action or an unpinned action, and every step, service and job image is pinned, and a secret is only in the env of a step that runs {FETCH_ONLY!r} alone, and {len(dockerfiles)} Dockerfile(s) pin every base image by digest, end as a user other than root and name no secret"
    )


if __name__ == "__main__":
    main()
