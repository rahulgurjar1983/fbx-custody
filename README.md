# fbx-custody

Custody for the FBX exchange: the `Custody` interface, its backends, and the custody service
(spec 3). The exchange stays the only writer of its journal; this repo keeps nothing that
matters anywhere else.

## CI

`check` runs on the self-hosted fleet (`[self-hosted, fbx-custody]`, runner `fbx-custody-m93p-3`),
with no `setup-*` or cache action, its own Cargo and rustup homes under
`~/.cache/fbx-custody-ci`, and a cleanup of regtest nodes left by a cancelled run (spec 1).

- Verify: `python3 check/ci_jobs.py && python3 check/ci_jobs_selftest.py` (needs PyYAML, which
  `check/ci_tools.sh` provides): two `PASS` lines, the second refusing 22 planted breaches.
