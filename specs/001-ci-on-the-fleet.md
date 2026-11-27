# Spec 1: CI runs on the fleet

Status: approved by Rahul on 2026-11-10 ("Fleet runner", answering decision 1 of the 12-hour
certification plan). It changes no product code.

## Why

GitHub has started no job on its own runners for this account since 2026-11-08: every job ends
in seconds with "The job was not started because recent account payments have failed or your
spending limit needs to be increased". `main` needs a green `check`, so nothing can merge,
the custody drill (PR #3) included. Self-hosted jobs are not billed. fbx-exchange moved to the
fleet the same way (its spec 1f), and this spec follows it.

Since 2026-11-27 the job runs on the HP DL380 server 2 instead, runner `fbx-custody-dl380-2`
(labels `self-hosted`, `Linux`, `X64`, `dl380`), so m93p-3 can be switched off. Its setup is in
`~/claude/fbx-next/dl380-usb/RUNNERS.md`.

## 1. Where the job runs

- `check` runs on `[self-hosted, dl380]`. The runner is `fbx-custody-dl380-2` on DL380 server 2
  (labels `self-hosted`, `Linux`, `X64`, `dl380`), registered for this repo alone, as a
  systemd service of its own, so one job of this repo runs at a time. m93p-3's fbx-exchange
  runner is stopped (its disk is too slow for fbx-exchange's Compose bounds); this job has no
  such bound, and its time limit is 60 minutes, since the box's first build is cold.
- The repo keeps its own Cargo and rustup homes, tools and cache (`XDG_CACHE_HOME`, where
  `check/bitcoind.sh` keeps Bitcoin Core) under `~/.cache/fbx-custody-ci`, so it never shares a
  tool with another repo's runs on the same user. `check/bitcoind.sh` keeps the release tarball,
  checks its pinned SHA-256 on every call and unpacks it again, so a binary changed in the cache
  is never used; `check/bitcoind_selftest.sh` swaps the binary and changes the tarball to prove
  it.
- No step uses a `setup-*` action (they install only builds made for GitHub's images) or a cache
  action (the box keeps the Cargo target; a cache restored across branches would carry one
  branch's files into another's run). Every action is pinned to a full commit SHA and every image
  to a digest. `check/ci_jobs.py` holds these rules for every workflow file and local action,
  from fbx-exchange, which also requires a local Docker action's image to be `docker://` with a
  digest; its self-test refuses 24 planted breaches.

## 2. The tools

`check/ci_tools.sh` provisions what `setup-python` did, into `~/.cache/fbx-custody-ci`, and
fails hard on a mismatch or a failed download: uv from its release tarball, checked against a
pinned SHA-256; Python 3.14.9 through uv (uv 0.13.5, fbx-exchange's pin, has no 3.14.10 build, which `setup-python` gave; `check/lints_deny.py` uses only the standard library); and a virtual environment with PyYAML (for
`check/ci_jobs.py`) from `check/ci-requirements.txt`, installed with `--require-hashes`. It keeps
one Cargo target for `main` and one for pull requests, and removes either once it passes 40 GB.
Rust comes from `dtolnay/rust-toolchain` into the repo's own rustup home, and the Cargo tools
from `taiki-e/install-action` into its own Cargo home, both pinned as before.

## 3. A cancelled run

The tests make their regtest nodes under `TEMPDIR_ROOT` (corepc-node's own variable; `/dev/shm`
when it is unset), and the job sets it to `/dev/shm/fbx-custody-ci`. `check/ci_cleanup.sh` runs
first and again as the last step, `if: always()`. It stops each process of this user named
exactly `bitcoind` whose `-datadir` is under `TEMPDIR_ROOT`, then empties that directory. It
refuses to run without `TEMPDIR_ROOT` or with one outside `/dev/shm/fbx-custody-ci*`, and fails
if it cannot list processes or a node does not stop. `check/ci_cleanup_selftest.sh` plants a node
inside and one outside, and checks only the inside one goes.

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
   check/ci_jobs_selftest.py` refuses its 24 planted breaches, and the check failed on the hosted
   workflow before this change; `check/ci_cleanup_selftest.sh` and `check/bitcoind_selftest.sh`
   pass.
2. The `check` job of this pull request runs on `fbx-custody-m93p-3` and passes, with every step
   it had before (rustfmt, clippy, docs, lints, Bitcoin Core, tests, cargo-hack, cargo-udeps,
   cargo-audit, cargo-deny).

## Verify

| Claim | Command | Pass |
|---|---|---|
| Item 1 | `python3 check/ci_jobs.py && python3 check/ci_jobs_selftest.py` (needs PyYAML), then `check/ci_cleanup_selftest.sh && check/bitcoind_selftest.sh` | four `PASS` lines, exit 0 |
| Item 2 | `gh run view <run> --json jobs -q '.jobs[].runnerName'` | `fbx-custody-m93p-3`, conclusion `success` |
