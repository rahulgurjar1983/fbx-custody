# Spec 1: CI runs on the fleet

Status: approved by Rahul on 2026-11-10 ("Fleet runner", answering decision 1 of the 12-hour
certification plan). It changes no product code.

## Why

GitHub has started no job on its own runners for this account since 2026-11-08: every job ends
in seconds with "The job was not started because recent account payments have failed or your
spending limit needs to be increased". `main` needs a green `check`, so nothing can merge,
the custody drill (PR #3) included. Self-hosted jobs are not billed. fbx-exchange moved to the
fleet the same way (its spec 1f), and this spec follows it.

## 1. Where the job runs

- `check` runs on `[self-hosted, fbx-custody]`. The runner is `fbx-custody-m93p-3` on m93p-3
  (labels `self-hosted`, `Linux`, `X64`, `fbx-custody`), registered for this repo alone, as a
  systemd service of its own, so one job of this repo runs at a time. m93p-3's fbx-exchange
  runner is stopped (its disk is too slow for fbx-exchange's Compose bounds); this job has no
  such bound, and its time limit is 60 minutes, since the box's first build is cold.
- The repo keeps its own Cargo and rustup homes and tools under `~/.cache/fbx-custody-ci`, so it
  never shares a tool with fbx-exchange's runs on the same user.
- No step uses a `setup-*` action (they install only builds made for GitHub's images) or a cache
  action (the box keeps the Cargo target; a cache restored across branches would carry one
  branch's files into another's run). Every action is pinned to a full commit SHA and every image
  to a digest. `check/ci_jobs.py` holds these rules for every workflow file and local action,
  from fbx-exchange; its self-test refuses 22 planted breaches.

## 2. The tools

`check/ci_tools.sh` provisions what `setup-python` did, into `~/.cache/fbx-custody-ci`, and
fails hard on a mismatch or a failed download: uv from its release tarball, checked against a
pinned SHA-256; Python 3.14.9 through uv (uv 0.13.5, fbx-exchange's pin, has no 3.14.10 build, which `setup-python` gave; `check/lints_deny.py` uses only the standard library); and a virtual environment with PyYAML (for
`check/ci_jobs.py`) from `check/ci-requirements.txt`, installed with `--require-hashes`. It keeps
one Cargo target for `main` and one for pull requests, and removes either once it passes 40 GB.
Rust comes from `dtolnay/rust-toolchain` into the repo's own rustup home, and the Cargo tools
from `taiki-e/install-action` into its own Cargo home, both pinned as before.

## 3. A cancelled run

`check/ci_cleanup.sh` runs first and again as the last step, `if: always()`. It stops any
`bitcoind` of this user whose data directory is under `/dev/shm` (the tests' regtest nodes) and
removes those directories. Nothing else on the box runs `bitcoind` from `/dev/shm`.

## 4. What it trusts

A pull request's code runs on the box as the runner's user, which can use Docker and is as good
as root there. It could change what a later `main` run reuses (the Cargo target, the tool
homes), or reach anything that user holds. The repo is private and only its collaborators open
pull requests, which is trust a collaborator already has. The same user may run the custody
drill's testnet4 node on that box (test coins only, nothing of value).

## Build or buy

- **GitHub's self-hosted runner** (actions/runner 2.338.2): used, as for fbx-exchange.
- **actions-runner-controller** (ephemeral runners on Kubernetes): closes section 4's gap with a
  fresh runner per job, but needs a cluster we do not run; not now.
- **fbx-exchange's spec 1f scripts**: `ci_jobs.py` and its self-test are copied with this repo's
  label; `ci_tools.sh` and `ci_cleanup.sh` are cut down from it (no MinIO, Go or Compose here). A
  shared copy in fbx-common would serve both, once a third repo needs them.

## Done when

1. `python3 check/ci_jobs.py` passes on this repo's workflows and `python3
   check/ci_jobs_selftest.py` refuses its 22 planted breaches, and the check failed on the hosted
   workflow before this change.
2. The `check` job of this pull request runs on `fbx-custody-m93p-3` and passes, with every step
   it had before (rustfmt, clippy, docs, lints, Bitcoin Core, tests, cargo-hack, cargo-udeps,
   cargo-audit, cargo-deny).

## Verify

| Claim | Command | Pass |
|---|---|---|
| Item 1 | `python3 check/ci_jobs.py && python3 check/ci_jobs_selftest.py` (needs PyYAML) | two `PASS` lines, exit 0 |
| Item 2 | `gh run view <run> --json jobs -q '.jobs[].runnerName'` | `fbx-custody-m93p-3`, conclusion `success` |
