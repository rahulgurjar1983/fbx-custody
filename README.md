# fbx-custody

Custody for the FBX exchange: the `Custody` interface, its backends, and the custody service
(spec 3). The exchange stays the only writer of its journal; this repo keeps nothing that
matters anywhere else.

## CI

`check` runs on GitHub-hosted `ubuntu-24.04` runners. Every action is pinned to a full commit
SHA and on `check/ci_jobs.py`'s allow-list; the pinned tool downloads (uv, Python, Bitcoin Core,
Foundry and solc) are cached with `actions/cache`, and the Cargo target with
`Swatinem/rust-cache` (spec 1).

- Verify: `python3 check/ci_jobs.py && python3 check/ci_jobs_selftest.py` (needs PyYAML, which
  `check/ci_tools.sh` provides), then `check/ci_cleanup_selftest.sh && check/bitcoind_selftest.sh`:
  four `PASS` lines.
- Verify: `git ls-files -z '*.sh' | xargs -0 shellcheck -S warning` with shellcheck 0.11.0 from
  the hash-pinned shellcheck-py in `check/ci-requirements.txt` (`check/ci_tools.sh` installs it):
  exit 0, no finding.
- Verify: `eval "$(check/anvil.sh)"`, then `check/token_artifact.sh` and
  `cargo test -p fbx-custody-ethereum`.
- Two test tokens live in `contracts/`, each with its checked-in artifact that
  `check/token_artifact.sh` rebuilds and compares (`check/token_artifact.sh write` rewrites them):
  `TestUsdt.sol`, the capped public mint, and `UsdtShapedToken.sol`, shaped like mainnet Tether
  (spec 3b, "Build or buy"): `transfer`, `transferFrom` and `approve` return nothing, and the owner
  can switch on a capped fee, a pause, a blacklist and a deprecation. `tests/usdt_shaped_token.rs`
  proves each behaviour against anvil. Verify: `eval "$(check/anvil.sh)"`, then
  `check/token_artifact.sh` (exit 0; one changed byte in `contracts/UsdtShapedToken.json` fails
  it) and `cargo test -p fbx-custody-ethereum --locked --test usdt_shaped_token`: `PASS`, every
  test run, none ignored.
- The service's image (`Dockerfile`, spec 3a-3 deployment need B3, row 49) builds on
  fbx-exchange's digest-pinned Rust and Debian bases, copies only the binary into the run stage
  and runs as `65532:65532`; it takes every setting and secret at `docker run`. `check/ci_jobs.py`
  refuses a base or `COPY --from` image without a digest, a last stage running as root, and an
  `ARG` or `ENV` named like a secret, and fails when the root `Dockerfile` is missing. Verify: `check/docker_build_selftest.sh` and
  `check/docker_build.sh` (it needs Docker and fails without it): two `PASS` lines.
- The image holds no system CA store, and each of the service's HTTP clients names its trust (row
  50): the exchange client only `FBX_CUSTODY_CA`; the node client none, as it speaks plain HTTP to
  the node on its own host, so a node URL other than `http` is refused, and it follows no
  redirect, so no RPC body reaches another host (row 51). `check/image_run.sh` also fails when the
  image's file list holds a CA store file at any standard place (`check/ca_store.sh`; its
  selftest `check/ca_store_selftest.sh`: `PASS`). Verify:
  `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `check/image_run.sh` (it
  builds the image and runs it against a real regtest node and the test exchange; it needs Docker
  and fails without it): `PASS`, the image says `lease held` and completes a pass with no node page.
- Tests make their regtest nodes under `TEMPDIR_ROOT` (default `/dev/shm`); CI sets it to a
  folder under the runner's `$RUNNER_TEMP`.

## The custody interface (spec 3, spec 6 slice S5a)

`fbx-custody-api` shares checked base-unit amounts, at most the journal's 2^126 bound, and the
Bitcoin and Ethereum network names.

- Verify: `cargo test -p fbx-custody-api --locked`: `PASS`, with `tests/amounts.rs` and
  `tests/bitcoin_amounts.rs` both run.

## The final cut and reservations (spec 6 slice S5b)

A final read names its cut: `final_height` gives the final block's hash and height, and `balance`
refuses a cut whose hash is not the canonical block at its height. An attempt reserves coins on
Bitcoin or one sender's nonce on Ethereum. The Bitcoin backend refuses a nonce reservation before
any wallet call. Holdings, an attempt's amount and what it pays, its fee, the fee cap and the
cancel reserve cross the interface as checked amounts. The Bitcoin backend refuses an amount or
fee cap above `u64` satoshis before any node call, and a journaled fee above it on restore.

- Verify: `eval "$(check/bitcoind.sh)"`, then `cargo test -p fbx-custody-node --locked --test
  cut_and_reservations > test.log 2>&1 && python3 check/test_inventory.py test.log --require
  tests/cut_and_reservations.rs`: `PASS`.

## The manual broadcast gate (spec 6 slice S5c part 1)

Journal bytes reach the manual adapter's node only as `Gated`. Only `Gate::gated` makes one, once
the bytes' `prepared` record is inside the verified run. Bytes restored from the journal are data:
handed straight to the node's broadcast, they do not build. The service's pass broadcasts through
the same gate, and the test service still signs, bumps and rebroadcasts the journal's bytes.

- Verify: `python3 check/test_hooks.py`: `PASS restored_bytes_cannot_skip_the_manual_broadcast_gate`
  (its two probes fail to build with exactly one E0308 and exactly one E0451, and its control
  builds). Then
  `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"` and `cargo test -p
  fbx-custody-service --locked --test withdrawals the_test_pilot_still_signs_bumps_and_rebroadcasts`:
  `PASS`.

## The prepared record and its bytes (spec 6 slice S5c part 2)

A `prepared` record's position and the journal's bytes of its attempt are one `Prepared`. Only
`Posted::read_back` makes one (since part 2e-1), from the position the writer answered and
`Restored` bytes of the same attempt, and `Gate::gated` takes nothing else. Another attempt's bytes
may not take that place. `Gated` has no `Clone` and no constructor but the gate.

- Verify: `python3 check/test_hooks.py`: `PASS a_prepared_record_gates_only_its_own_attempts_bytes`
  (its three probes fail to build with exactly one E0308; one E0451 and one private-type error;
  one E0277, one E0308 and two E0599). Then `cargo test -p
  fbx-custody-service --locked --lib a_prepared_record_takes_back_only_its_own_attempts_bytes`:
  `1 passed`.

## The signing methods (spec 6 slice S5c part 2a)

The five backend methods that make a signature, `prepare`, `bump`, `cancel`, `sign` and
`sign_reserving`, belong to `CustodySign`, which extends `CustodyWrite`. `CustodyWrite` keeps the
methods that plan, restore, check, broadcast and read. `BitcoinNode` implements both, and the
service's pass and the drill behave as before.

- Verify: `python3 check/test_hooks.py`: `PASS a_custody_write_bound_alone_reaches_no_signing_method`
  (its probe fails to build with five E0599 errors and no other, and its control builds). Then
  `cargo test -p fbx-custody-service --locked --test withdrawals
  the_test_pilot_still_signs_bumps_and_rebroadcasts`: `PASS`.

## The outcome pass (spec 6 slice S5c part 2b)

`Service::pass_outcomes` runs the pass over a backend that needs only `CustodyWrite`. Where the
hot pass would make a new signature (a first send, a bump, a cancel, or a send after a dead
attempt), it keeps the withdrawal's hold and state, pages `signer_needed` with the withdrawal, the
act and the reason, and goes on. It still broadcasts prepared bytes after the gate and settles
payments and failures. `Service::pass` behaves as before.

- Verify: `python3 check/test_hooks.py`: `PASS the_outcome_pass_runs_on_a_backend_without_signing`
  (its probe builds, and its companion fails to build with one E0599 naming `B: CustodySign`).
  Then `cargo test -p fbx-custody-service --locked --test withdrawals
  an_outcome_pass_holds_a_withdrawal_that_needs_a_signer`: `PASS`.

## Checked device bytes (spec 6 slice S5c part 2c)

The node's verifier, `BitcoinNode::signed_as_planned`, answers a `CheckedSigned`: the device's
bytes, read through `signed()`. Nothing else makes one; it has no other constructor and no
`Clone`. A `Planned` is read through accessors, so no caller can change a plan's txid, fee or
coins before the verifier checks a device's answer against it. The manual session posts the
checked bytes as before.

- Verify: `python3 check/test_hooks.py`: `PASS only_the_verifier_makes_checked_device_bytes` (its
  two probes fail to build with exactly one E0451; one E0277, one E0308 and two E0599, and its
  control builds) and `PASS a_verified_plan_cannot_be_changed_by_hand` (its probe fails with
  nine E0616 errors, `scripts` and `values` among them, and no other, and its control builds). Then `eval "$(check/bitcoind.sh)" && eval
  "$(check/exchange.sh)"` and `cargo test -p fbx-custody-manual --locked --test session`: `PASS`.

## Journal provenance (spec 6 slice S5c part 2d)

The exchange client's `watch` and `withdrawals` answer each attempt as a `JournaledAttempt`: the
withdrawal's id and the journal's row, read only, bound to the `Exchange` client that read it.
Only `JournaledAttempt::restored` makes `Restored` bytes, and only when the backend's reading of
the row's bytes has the row's withdrawal, attempt, kind, bytes, txid, fee and change, through the
same client. The service's pass and the manual session restore the bytes they post and broadcast
this way. A row whose txid is not its bytes pages `exchange`, and nothing is broadcast.

- Verify: `python3 check/test_hooks.py`: `PASS
  a_raw_restore_or_a_hand_built_attempt_is_no_journal_provenance` (its probe fails with three
  E0308 errors and no other, and its control builds) and `PASS
  journal_provenance_cannot_be_made_or_changed_by_hand` (its probes fail with exactly two E0451
  and two private-type errors; three E0616 and one E0277; one E0596 and three E0594). Then `cargo test -p fbx-custody-service
  --locked --lib only_bytes_that_decode_as_their_journal_row_are_restored`: `1 passed`, and
  `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"` and `cargo test -p
  fbx-custody-service --locked --test withdrawals
  a_journal_row_whose_txid_is_not_its_bytes_is_never_broadcast`: `PASS`.

## Sealed posts and read-back (spec 6 slice S5c part 2e-1)

`Gate::prepared` posts only a `Sealed` value: `Checked`, the verifier's `CheckedSigned`, or
`Journaled`, `Restored` bytes read through the same `Exchange` client. Bytes of a withdrawal other
than the id are refused with `CallError::Unsent`, and nothing is sent. The answer is a `Posted`:
the record's position and the attempt's withdrawal, number and txid, with no bytes and no route
to `Gated`. Only `Posted::read_back`, given `Restored` bytes of the same attempt through the same
client, makes the `Prepared` that the gate takes. The raw serializer is private. The hot pass
posts its own signatures through a crate-private route. Fixtures use `Exchange::prepared_for_test`,
which only a debug build with the feature `test-util` has.

- Verify: `python3 check/test_hooks.py`: `PASS only_checked_or_journal_restored_bytes_can_be_posted`
  (its probes fail with exactly three E0308 and two E0624 errors, and `prepared_for_test` is
  missing from a release build with and without `test-util`) and `PASS
  a_prepared_record_cannot_gate_caller_supplied_bytes` (exactly three E0308); the controls build.
  Then `cargo test -p fbx-custody-service --locked --lib`: `PASS`, and `eval
  "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"` and `cargo test -p fbx-custody-manual
  --locked --test session checked_bytes_of_another_withdrawal_are_never_posted_under_this_ones_id`:
  `PASS`.

## Seal and binding (spec 6 slice S5c part 2e-2a)

`Gate::gated` refuses a `Prepared` posted and read back through another `Exchange` client, before
any call. `Gate::prepared` and the hot pass's route take the attempt the caller posts for. Bytes of
another attempt are refused with `CallError::Unsent`, and nothing is sent: the manual session
refuses checked bytes of the next attempt and posts nothing. The client and its link, the `watch`
and `withdrawals` decoders, the raw serializer and the gate types live in a private module. The
service's own pass cannot make `Gated`, change a `Posted` or `Prepared`, read the link or name a
decoder. Its only route to a `Posted` is the crate-private `Gate::hot_prepared`. The
crate-private `Exchange::write` can still send any JSON to any path, `prepared` among them, with
neither check: code in the crate can post bytes it chose, though they give it no `Posted` and so
no `Gated`.

- Verify: `python3 check/test_hooks.py`: `PASS
  the_pass_cannot_make_gate_types_or_journal_provenance_or_call_the_raw_post` (its three in-crate
  probes fail with exactly one E0451; five E0616 and four E0624; two E0603 and one E0624; its
  control builds).
  Then `cargo test -p fbx-custody-service --locked --lib`: `PASS`, and `eval "$(check/bitcoind.sh)"
  && eval "$(check/exchange.sh)"` and `cargo test -p fbx-custody-manual --locked --test session
  checked_bytes_of_another_attempt_are_never_posted_for_this_one`: `PASS`.

## A keyless node build (spec 6 slice S6a part 1a)

`fbx-custody-node` has a feature `hot-wallet`, off by default, which `test-util` does not turn
on. Only with it does the crate have `BitcoinNode::connect`, `connect_pilot`,
`connect_pilot_with_unlock`, `Passphrase` and the wallet's unlock and its supervision. Without it
the crate has no constructor; planning, the verifier, restore, relay and reads stay. The service
(its feature `hot-wallet`, which its binary needs and the `Dockerfile` selects), the drill and the
test fixtures opt in, so they behave as before. Signing gets its fence in part 1b.

Since part 2a no library selects the node's `hot-wallet` without condition: a service or manual
build has it only through its own feature `hot-wallet`, or when the same invocation selects the
node's, as the drill or `--features fbx-custody-node/hot-wallet` does. A build of the whole
workspace, or of the service package without `--bin` and the feature, builds no service binary.

- Verify: `python3 check/test_hooks.py`: `PASS a_keyless_node_has_no_wallet_opener` (each probe
  builds the node alone with `--no-default-features`: exactly four errors with no feature and with
  `test-util`, and four inside the crate; the same programs build with `hot-wallet`; the keyless
  control builds; `cargo tree` shows `test-util` without `hot-wallet`).

## A keyless node build cannot sign (spec 6 slice S6a part 1b)

Only with `hot-wallet` does `fbx-custody-node` implement `CustodySign` for `BitcoinNode` and
have the wallet calls that need the keys (`walletprocesspsbt`, `psbtbumpfee`,
`signrawtransactionwithwallet`) and the helpers only signing uses; `sign_planned` needs
`hot-wallet` and `test-util`. Without it `CustodyWrite`, unsigned planning, the verifier, restore,
relay and reads stay. Every user of `CustodySign` builds the node with `hot-wallet` today, so
none behaves differently.

- Verify: `python3 check/test_hooks.py`: `PASS a_keyless_node_cannot_sign` (the node built alone
  with `--no-default-features`, with no feature and with `test-util`: exactly two errors, the
  unsatisfied `CustodySign` bound and no `sign_planned`; inside the crate exactly three, no
  `signing`, `plain` or `sign_psbt`; the same programs build with `test-util,hot-wallet`).

## A keyless service build (spec 6 slice S6a part 2a)

Only with its own feature `hot-wallet`, which turns the node's on, does `fbx-custody-service` have
`Service::pass`, `tick` and `renew`, the hot policy and its signing steps, `Gate::hot_prepared`, the fee
cap, and the settings `FBX_BITCOIN_PILOT` and `FBX_BITCOIN_PASSPHRASE_FILE` with the passphrase
reader. Without it `pass_outcomes`, `Gate::prepared` with `Sealed` bytes, `Posted::read_back` and
`Gate::gated` stay; `Gate::prepared` and `hot_prepared` share one private post, with the same
checks in the same order. `fbx-custody-manual` has its own `hot-wallet`, which `test-util` does
not turn on: its device emulator needs both, and a `test-util` build without it refuses
`withdraw` before any node is contacted, as the release build does. The service binary, the
`Dockerfile` and every test build select the feature, so none behaves differently.

- Verify: `python3 check/test_hooks.py`: `PASS the_keyless_service_has_no_hot_pass` (the service
  built alone with `--no-default-features`, with no feature and with `test-util`: exactly six
  errors, no `pass`, `tick`, `renew` or passphrase and pilot settings; inside the crate exactly four, no
  `Hot`, `hot_prepared`, `pilot_wallet` or `passphrase`; the same programs build with
  `hot-wallet`; the keyless control builds; `cargo tree` shows the node without `hot-wallet` for
  the service and the manual crate, with no feature and with `test-util`).

## The money binaries, closed (spec 6 slice S6a part 2b)

`fbx-custody-daemon` and `fbx-custody-laptop` exist and refuse to start: no core dumps, then exit 2
with one line, before any certificate or connection. They, `fbx-custody-manual` and a keyless
service refuse `FBX_BITCOIN_PILOT` and `FBX_BITCOIN_PASSPHRASE_FILE` when set, by name, not value.
`check/release_graph.py` builds each binary alone and reads the compiler's own record of it.

- Verify: `python3 check/release_graph_selftest.py && python3 check/release_graph.py`: `PASS
  the_money_release_cannot_open_or_sign_with_the_hot_wallet`. Then `python3 check/test_hooks.py`:
  `PASS a_keyless_service_refuses_the_hot_wallet_settings`, and `cargo test -p fbx-custody-manual
  --locked --test closed_start`: `PASS`.

## A dead lease stays dead (spec 6 slice S6a part 3a)

The manual session takes the lease once, as an epoch, and pins it. A renewal answered at or after
the old deadline, or after any drop, publishes nothing and ends the epoch for good. The hot
service still takes a lost lease again, as before.

- Verify: `eval "$(check/exchange.sh)"`, then `cargo test -p fbx-custody-service --locked --test
  service a_late_renewal_cannot_republish_a_dead_epoch`: `PASS`; then `eval "$(check/bitcoind.sh)"`
  and `cargo test -p fbx-custody-manual --locked --test session
  a_lease_taken_again_under_the_same_token_ends_the_session`: `PASS`; then `check/exchange.sh stop`.

## A lease epoch has one owner (spec 6 slice S6a part 3b-1)

`Lease::take` hands out a new epoch each time, never one a clone has: on a lease live already it
refuses and sends nothing. An epoch is refused by every lease but its own. The lease reads its
clock under its lock and writes its lines after releasing it, so a blocked output stops no drop and
no check. The hot service's one renewer says a line after each renewal, so there it still stops the
renewals. The release graph check refuses a package that is neither ours nor from crates.io's index.

- Verify: `python3 check/release_graph_selftest.py`: `PASS`. Then `eval "$(check/exchange.sh)"` and
  `cargo test -p fbx-custody-service --locked --test service epoch`: `PASS`, and the same with
  `a_blocked_output_does_not_stop_a_drop_or_a_check`: `PASS`; then `check/exchange.sh stop`.

## The lease needs a working monitor (spec 6 slice S6a part 3b-2a)

`Progress` expects one pass per configured rail and each asset's reconciliation. Only a round with
all of them complete moves its deadline, which counts from the start of its oldest check. A pass
that failed or stopped early is not complete; a backup that is missing or only behind is told
apart. `Lease::renew_while` publishes nothing once that deadline has passed, and ends the epoch. A
`Handle` reads the lease and ends only the epoch it was given. No binary uses these yet.

- Verify: `eval "$(check/exchange.sh)"`, then `cargo test -p fbx-custody-service --locked --test
  service -- progress round handle one_step`: `PASS`; then `check/exchange.sh stop`.

## A check is as old as its reads, and a run can begin anew (spec 6 slice S6a part 3b-3)

The two bounds are sums over the service's own constants and outlast one skipped reconciliation, if
no pass takes longer than `PASS_BOUND`: part 3b-6 must see to that. A missing backup keeps the watcher
alive and closes signing. One snapshot names each missing check, standing refusal and difference,
and never says that anything may be signed. A run begins anew only once no epoch is held, and ignores
older checks. A keyless service has no `Lease::renew`.

- Verify: `python3 check/test_hooks.py`: `PASS`. Then `eval "$(check/exchange.sh)"` and `cargo test
  -p fbx-custody-service --locked --test service -- a_check a_missing a_snapshot a_new_run
  the_bounds`: `PASS`; then `check/exchange.sh stop`.

## The lease's supervisor has a thread of its own (spec 6 slice S6a part 3b-4)

`Supervisor::start` takes and renews the lease, on one thread with a runtime and exchange
connections nothing else uses. It renews only while the monitor completes rounds. It ends the epoch
at their deadline, when its thread panics and when it is dropped, and tells a `Reader` why, never
holding an ended epoch out as held. It prints nothing itself, but Rust's default panic hook does: if
standard error is blocked then, the epoch ends only by lapsing (part 3b-4c). No binary uses it yet.

- Verify: `eval "$(check/exchange.sh)"`, then `cargo test -p fbx-custody-service --locked --test
  service -- a_blocked a_dead_supervisor a_supervisor a_standby another_leases`: `PASS`; then
  `check/exchange.sh stop`.

## The supervisor starts again by itself (spec 6 slice S6a part 3b-4b)

It asks for the lease, the first time too, only once the monitor has reported a pass: one that
started after the last end and a pause, or in standby after its last request. A dead monitor so loses
its place. The pause grows from 5 s to 60 s after an exchange failure, and is 40 s after the monitor's
own, so that a healthy standby gets the lease first. `Reader::runs` counts each start and end and
keeps the last reason. Another part's lease, a drop or a dead thread stops it for good.

- Verify: `eval "$(check/exchange.sh)"`, then `cargo test -p fbx-custody-service --locked --test
  service -- an_exchange_restart a_dead_monitor a_pause a_sick_instance a_standby a_suspension`:
  `PASS`; then `check/exchange.sh stop`.

## A refused withdrawal write leaves only its withdrawal (spec 6 slice S6a part 3b-5a)

The exchange's 409 `refused` on `prepared`, `sent`, `completed`, `failed`, `paid_twice` or a reversal
no longer ends the pass. It pages when new, then once at each new tip; refused twice the same way, it
stands in the pass's report. A lost lease and any other error still end
the pass. The hot service behaves so too.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --locked --test withdrawals -- a_shortage a_refused a_lost_lease`: `PASS`; then
  `check/exchange.sh stop`.

## One cancel for two live sends that share no coin (spec 3a-3, 6d, custody issue 109)

On a test journal a reorganisation can bring a dead send back beside the one that replaced it. One
cancel then takes the coins of both. Later passes send it, wait for it and page `give_up` once a tip;
none replaces a cancel the node has, before or after a restart, a payment or another reorganisation.
One the node refused gives way to one that outbids the node's mempool; above the fee cap the withdrawal
pages and waits. A send left alone by a dead cancel goes on as any single one. A single send's cancel
never pays for a recipient's child: it waits.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --locked --test withdrawals -- apart a_send_the_live_cancel a_send_left_alone
  a_single_send`: `PASS`; then `check/exchange.sh stop`.

## No first broadcast on a paused rail (spec 6 slice S6a part 3b-5b)

Right before a first broadcast the service reads `rail_state`. On a paused rail no bytes go out but a
cancel's, or an attempt's the network once had: one page a tip says so, and the pass goes on. After a
pause in the last gap the page says the bytes are out. The hot service behaves so too.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --locked --test withdrawals -- a_pause a_refused_broadcast`: `PASS`; then
  `check/exchange.sh stop`.

## No first broadcast from the manual adapter on a paused rail or to a removed destination (spec 6 slice S6a part 3b-5d)

After its wait for the backup, in a fresh session and in a resumed one, the manual adapter reads
`rail_state` right before the broadcast. On a paused rail, or when the destination is not an `active`
owner wallet, no bytes go out, and the text says what is known of them and what to do next.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-manual --locked --test session -- a_pause a_removed a_rail_state`: `PASS`; then
  `check/exchange.sh stop`.

## No first broadcast from the service to a removed destination (spec 6 slice S6a part 3b-5e)

The same read stops a first broadcast when the address the bytes pay is not an `active` owner wallet:
no bytes and no record, one page a tip, and the other withdrawals go on. A cancel still goes out. A
test journal, which has no owner wallets, pays as before.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --locked --test withdrawals -- a_removed a_rail_state a_cancel_still`: `PASS`;
  then `check/exchange.sh stop`.

## No repeat broadcast to a removed destination (spec 6 slice S6a part 3b-5g)

When the node dropped a payment, the service asks for its destination before it sends the bytes again.
To a wallet that is not `active` it sends nothing and records nothing; one page a tip says what is
known. A pause does not stop such a repeat (spec 3a-3, 6h): the page `paused_repeat` says so, with the
payment's txid. A cancel goes out again in both cases.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --locked --test withdrawals -- a_removed a_repeat a_cancel_still
  a_paused_rail_still`: `PASS`; then `check/exchange.sh stop`.

## The manual adapter records a payment the node already has (spec 6 slice S6a part 3b-5f)

When the node has the attempt's bytes and the wallet was removed or the rail paused since, the same
command records them as `sent` alone, hands the node nothing and exits 4 (spec 5 lists the codes). The
custody service then never sends them to a removed wallet, even if the node loses them. A closing rail
still pays a withdrawal already prepared. A send needs 10 s of lease left. After a removal the text says
that all the attempt's coins stay locked, that nothing closes it yet, and that adding the wallet again
makes it payable, which is never right for a lost or stolen one.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-manual --locked --test session -- a_payment_the_node a_recorded a_closing_rail too_little
  a_removed` and `cargo test -p fbx-custody-service --locked --test withdrawals -- a_removal_page
  a_stopped`: `PASS`; then `check/exchange.sh stop`.

## The token's own decode (spec 6 slice S5c part 2e-2b)

`JournaledAttempt::restored` takes the backend, as `&dyn Restore`, not decoded bytes. It hands the
backend its own withdrawal and row, so a `Signed` copied from the row's public fields makes no
`Restored`. Every `CustodyWrite` backend is a `Restore`; the manual session hands its node. The
check is only as true as the backend: with `BitcoinNode`, six of the eight compared fields are
echoed from the row, and only the txid and the client can refuse. The `Exchange` client's HTTP
client and base URL cannot be assigned outside the `provenance` module. The manual session refuses
a row whose txid is not its bytes before any `prepared` call. The service's lib unit binary must
run in CI.

- Verify: `python3 check/test_hooks.py`: `PASS
  a_raw_restore_or_a_hand_built_attempt_is_no_journal_provenance` (the copied row fails with exactly
  one E0308) and `PASS the_pass_cannot_make_gate_types_or_journal_provenance_or_call_the_raw_post`.
  Then `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"` and `cargo test -p
  fbx-custody-manual --locked --test session
  the_session_never_posts_a_journal_row_whose_txid_is_not_its_bytes`: `PASS`.

## The node backend (specs 3a-1, 3a-2 and 3a-3 slice 5)

`fbx-custody-node` keeps one Bitcoin rail's keys in a Bitcoin Core descriptor wallet. For a test
journal it makes its wallet on first use. Under the pilot's rules (`connect_pilot`: the mainnet
journal, and certification on testnet4) it makes no wallet and no house address, refuses a
missing, unencrypted or legacy wallet, and opens the wallet for one signing call at a time. It
also gives the custody service a deposit's `origin`, the wallet's `holdings`, the `tip` and the
final `spenders` of a set of coins. For the custody service's withdrawals (spec 3a-3 slice 3) it
`plan`s an attempt's coins without signing, `sign`s exactly those terms (the destination paid its
amount once, change to the house, a fee at most the cap and above each attempt it replaces) or
signs nothing, and `restore`s a journaled attempt from its bytes. For an ambiguous withdrawal's
cancel (spec 3a-4) it asks the node's own `testmempoolaccept` whether the network takes signed
bytes (`test_accept`, the node's reason and numbers when not), and gives the fee of the cancel
over a set of coins and replaced attempts (`cancel_reserve`), the same fee `sign` pays: the larger
of the absolute replacement fee and the fee that puts its fee rate above every attempt it replaces.

- Verify: `eval "$(check/bitcoind.sh)"`, then `cargo test -p fbx-custody-node --locked > test.log
  2>&1 && python3 check/test_inventory.py test.log --require tests/read.rs tests/write.rs
  tests/pilot.rs tests/service.rs tests/plan.rs tests/cancel.rs tests/cut_and_reservations.rs`:
  `PASS`.

## The custody drill (spec 3a-D, certification only)

`fbx-custody-drill` runs the node backend on testnet4 or regtest for testers: a deposit address
per tester, their final deposits, withdrawals recorded before they are broadcast, fee bumps, and a
reconciliation of what the wallet holds against what moved. It never runs in production.

- Settings: `FBX_BITCOIN_RPC_URL` (localhost only), `FBX_BITCOIN_RPC_COOKIE`, `FBX_BITCOIN_WALLET`
  (an empty wallet the first time) and `FBX_DRILL_STATE` (its owner-only state file).
- Actions: `address <tester>`, `deposits`, `send <withdrawal> <tester> <address> <satoshis>`,
  `bump <withdrawal>`, `rebroadcast <withdrawal>`, `status`, `report`.
- Verify: `eval "$(check/bitcoind.sh)"`, then `cargo test --workspace --locked > test.log 2>&1 &&
  python3 check/test_inventory.py test.log --require-file check/required_tests.txt`: `PASS`, with
  every test binary's count (CI writes the same table to its job summary). It fails when a binary
  in `check/required_tests.txt` did not run or ran no test. That file holds one path a line,
  sorted bytewise, with no blank, duplicate or comment line; a slice that adds a test binary adds
  its line there (`python3 check/test_inventory_selftest.py`: `PASS`).

## The custody service (spec 3a-3, slices 1 and 2)

`fbx-custody-service` reads its settings from the environment and exits 2 naming a missing or
refused one, or a journal other than `FBX_CUSTODY_JOURNAL`. It speaks to the exchange's custody
listener over mutual TLS, trusting only `FBX_CUSTODY_CA`, and holds the custody lease on an
injected monotonic clock: an answer that arrives at or after `t0 + lease_ms` is dropped, and a
second service stands by until the first's lease runs out. Against a test journal the exchange
launches with a rail (`FBX_LAUNCH_TERMS`), the binary reaches its lease loop, prints `lease held`,
and prints `lease lost` when the exchange goes; a rail the journal does not have stops it, exit 2
(spec 3a-3, "Slice 1, part b").

On a test journal it runs one pass per rail each tick beside its lease task (slice 2): a live
deposit whose block left the chain is reported removed first, each waiting account gets the
backend's one address, each final deposit is credited, the deposits cursor moves only once every
credit of its batch is inside the verified run, and deposits not yet final are sent as
`pending`. Steps that write from chain reads discard them when the tip moved. A pass that fails
pages one `page rail=… cause=… detail=…` line on standard error, and the lease is renewed
whatever the passes do. It reaches every rail's node before it asks for the lease, so one that
cannot reach its node leaves the lease to a standby; a renewal answer that arrives after a pass
dropped the lease holds nothing. Across a recovery (fbx-exchange's test fixture `fbx-recover-at`,
plan 1y) a record that survived passes the verified-run gate again once its write is repeated, and
an orphaned one never passes on its old position (row 6).

A withdrawal on a test journal goes through the points of spec 3a-3 section 6d (slice 3): the
backend plans its coins, signs exactly those terms under the fee cap (`FBX_BITCOIN_FEE_CAP`), the
signed attempt is journaled with `prepared`, and only the journal's bytes are broadcast, once that
record is inside the verified run; a `broadcast` result is recorded only when it differs from the
newest in `watch`, then `sent` once the node has it and `completed` at 6 confirmations. The
withdrawal's change to the house is neither credited nor sent as `pending`. A service stopped
after any point of 6d, or inside a signing or broadcast call, or a binary killed with SIGKILL once
`prepared` is journaled, is followed by one that pays the address exactly once and signs nothing
once `prepared` is journaled; across a recovery between the gate check and the broadcast the
`prepared` record the broadcast relied on survives (rows 7, 13, 14). After `prepared` each pass
acts by the newest journaled result and the node's status (row 15): bytes not on the network go
again each pass while the newest result is none or `unknown`, and once at each new block after
`broadcast` or `refused`; after 6 blocks of refusals, with `refused` newest, the withdrawal is
given up with a cancel over the live attempts' coins to the house; an older attempt that is final
completes the withdrawal with no `sent`. Spenders first (rows 25 to 27): a dead attempt's final
spender is named as one of the withdrawal's own attempts, another withdrawal's journaled attempt,
or a stranger; a stranger that pays the destination its amount (`pays`) holds the withdrawal with
a page; otherwise, once every attempt is dead, the dead bytes go once more and a new `send`
follows. No new `send` while an attempt is live; two live attempts that share no coin get one
cancel over both; and terms over another withdrawal's live coin, by `watch`, are never signed. Two
live attempts that share no coin, while the writer takes no cancel yet, page and are held. A send
unconfirmed for 6 blocks is bumped over the same coins, signed without the wallet's funding
(rows 16 and 25), and a send or bump is journaled only when the cancel that would replace it
stays under the fee cap, or it pages `cancel_reserve` and the pass goes on to the next withdrawal
(spec 3a-4); a second final paying attempt is journaled `paid_twice` once, with the amount
its own bytes pay, and pages (row 17); a final give-up cancel with every send and bump dead ends
the withdrawal `failed`, its spenders the proof (row 18); a completion, a paid-twice record or a
failure whose block left the chain is reopened or reversed, with a page, and settles again (rows
18 and 19). Every attempt in flight goes to `pending` with its confirmations. Each pass reads
every attempt's status, and classifies each withdrawal's spenders, between two reads of the tip,
and decides nothing when it moved; paid twice reads its attempts' statuses between two tip reads
of its own. A `prepared` that loses the race to another signature of the same terms broadcasts
the journal's bytes, never its own (row 22). A `plan`, bump, cancel or broadcast starts only with 10 s of
lease left and is abandoned at 10 s; a signature needs 10 s left and is abandoned at 5 s, and
nothing from it is journaled or broadcast; a broadcast or a lock release that lands after a
takeover sends only journaled bytes and shares no coin (rows 20 and 21). A refused `address`,
`credit`, `removed` or `cursor` ends its own step, not the pass, and pages, with the exchange's
reason, only when the next pass is refused the same way. The reason shows only when it is 1 to
120 lower-case letters, digits, spaces and `. _ : -`; any other is `reason withheld`.

On a pilot-rules journal an `ambiguous` withdrawal (fbx-exchange plans 1zo and 1zzc; spec 3a-4)
keeps its hold until the chain proves something: a final send or bump completes it, and a failure
whose every spender is our own journaled attempt returns the hold once. Both operators' `not_paid`
is refused by the exchange. While its sends and bumps can still be mined and none is in a block,
the service cancels them all: one cancel over every coin of every live send and bump, prepared or
only authorized (an authorized one never prepared is followed by the node's final spenders of its
coins and named in the failure's proof, as the writer requires), signed under the fee cap and taken by the node's `testmempoolaccept` before it is
authorized, prepared and broadcast inside the verified run (never `sent`). After 6 blocks the
failure names the cancel. A cancel the backend will not sign, or the node will not take (a
competitor that outbids it, dust, a spent coin), pages `cancel_blocked` with the numbers and
writes nothing; a stranger's final spend pages `stranger_spend` and the hold stays. No bytes but a
cancel's are broadcast while ambiguous. A reused cancel authorization whose coins are no longer
all unspent gives way to a fresh one; a writer refusal of the cancel pages `cancel_blocked` and the
pass goes on; a journaled cancel 6 blocks in the node's mempool (by its mempool entry's height), or broadcast and
gone from it, pages `cancel_stuck`. A send or bump whose cancel reserve is over the cap is refused
before the wallet signs it.

Once a minute of the injected clock, after a tick's passes, the service reconciles each asset it
runs (slice 4, spec 3a-3 section 6f): `cut`, then per rail, between two reads of the tip, the
deposit feed to its next cursor's block `H`, the wallet's `balance(H)` and the status of every
journaled withdrawal's attempts, then `reconcile` with `holdings`, the final deposits with no live
disposition (own change left out, a credited one past the cursor too) and the final attempts with
no live completion (a send or bump at what it pays plus its fee, a cancel at its fee). A moved tip
starts the reads over, three tries at most, then the minute is skipped with a page and nothing is
sent. The exchange's `difference` is `"0"` through deposits, a coin to an address of no account
(suspense), a send and a bump; a coin that leaves outside the journal gives `-(amount + fee)` and
a page. A refusal pages, a `409 lease` drops the lease, and a lost answer is not repeated: the next
minute takes a new cut. One reconciliation of every asset has 20 s of the service's clock
(`RECONCILE_BOUND`); past it, it is dropped where it is and nothing more is sent that minute, so the
passes never wait longer; the second such minute in a row pages (row 24).

For the pilot's certification host (fbx-exchange plan 1zb), `FBX_BITCOIN_PILOT=1` puts a test
rail under the pilot's wallet rules: the binary opens the operator's encrypted descriptor wallet
with `connect_pilot`, makes no wallet and no house address, and unlocks the wallet for one signing
call at a time. `FBX_BITCOIN_PASSPHRASE_FILE` must then be set, owner-only and not empty; it is
read once at the start (one trailing newline dropped) and its text is kept in memory only, never in
argv, the environment or any output line. A wrong passphrase pages and sends nothing. The flag is
`1` or unset; a passphrase file on a test journal without it exits 2, and so does the flag on a
mainnet journal, before any node or lease call. Before it reads any setting the binary makes itself
not dumpable and sets its core size limit to 0, so no core dump holds a secret (row 47). While it
holds the lease the binary says `lease held` again 45 s of its clock after its last line, on its own
timer and only while the shared lease state holds the lease, so two lines are at most 50 s apart;
`lease standby` and `lease lost` are said on change only (row 48).

Before it opens a wallet, the binary classifies the journal and refuses a manual launch:
`mainnet: true`, a `pilot_rules: true` answer, or an older answer whose limits name a
non-null `deposit_day`. An older test-rules answer (an explicit null limits and markets pair, or
certification's four-asset limits) still starts; a missing, malformed or inconsistent answer
does not decode and the binary refuses it with exit 2 (spec 6, S6a0).

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --test service --locked > test.log 2>&1 && python3
  check/test_inventory.py test.log --require tests/service.rs`: `PASS`; then
  `check/exchange.sh stop`.
- Verify: `check/exchange.sh fetch` (it clones fbx-exchange at its pinned commit, with
  `FBX_EXCHANGE_DEPLOY_KEY` through a short-lived `ssh-agent` when set) and
  `check/exchange_selftest.sh`: `PASS`; then `eval "$(check/exchange.sh)"` (it builds that commit
  and `fbx-recover-at` with the feature `test-util`, and starts its PostgreSQL and MinIO, with no
  deploy key) and `eval "$(check/bitcoind.sh)"`,
  `cargo test -p fbx-custody-service --locked > test.log 2>&1 && python3 check/test_inventory.py
  test.log --require tests/service.rs tests/clock.rs tests/deposits.rs tests/recovery.rs
  tests/withdrawals.rs tests/reconciliation.rs tests/pilot_wallet.rs`: `PASS`; then
  `check/exchange.sh stop`.
- Verify: `python3 check/test_hooks.py`: `PASS`. The stop point the tests end a pass with
  (`Service::stop_after`), the clock they move by hand (`TestClock`) and the manual adapter's
  device emulator (`NodeEmulator`) build only in the dev profile with the feature `test-util`; a
  release build with that feature has none of them.

## The pilot's certificates (fbx-exchange plan 1zb, check C.5)

The pinned exchange's `deploy/pilot-cert/cert-ca.sh` makes the pilot's three CAs and signs a
server and a custody leaf from `openssl` CSRs. The real exchange serves its custody listener with
the server leaf and takes the custody CA and the custody leaf's printed SPKI. The service's client
and binary, given the server CA, the custody leaf and its key, read the journal. Given the custody
CA or the operator CA instead, the binary is refused the server's certificate and never reads it.
With the server CA configured, the binary is also refused a server leaf of the custody CA, of the
operator CA, and of a CA that `SSL_CERT_FILE` and `SSL_CERT_DIR` name; the listener, every SPKI
listed, refuses the operator leaf and a client leaf of the server CA.
`check/exchange.sh` exports `FBX_PILOT_CERT_CA` and fails without the script or `openssl`.

- Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test -p
  fbx-custody-service --test pilot_certs --locked > test.log 2>&1 && python3
  check/test_inventory.py test.log --require tests/pilot_certs.rs`: `PASS`; then
  `check/exchange.sh stop`.

## The manual adapter (spec 5)

`fbx-custody-manual` holds the custody lease while the owner signs on a device: a renewal every
10 s of its clock from the grant, whatever the device or the terminal is doing, and any renewal
refused, failed, late, after the lease's deadline or with another token ends the session with
every signature not yet journaled dropped. Our node plans the transaction (the authorized coins,
the payment, the change to the house, the fee from the coins' values at most the cap). The device
is asked to sign that plan only once its `attempt_authorized` is inside the verified run and at
most 50 minutes after it, with the rail not paused; its answer is taken only if it is the planned
transaction itself (the same id, so the same inputs, sequences, outputs and lock time), every
input a house P2WPKH coin with a valid low-S `SIGHASH_ALL` signature, and what is posted is the
transaction's own serialisation with the plan's fee. The wait for the checkpoint ends at 50
minutes, the device at the authorization's 60, and the post has its own bound: a post with no
answer in time, any answer but a 200 or a 4xx, or a 200 that does not decode is reported as
unknown, never as not posted. Only the journal's bytes are broadcast, once the
preparation is inside the verified run, and a node's refusal is journaled with a fixed reason. It writes no file and prints no
signature. `fbx-custody-manual reach` reads the journal, the rail's state and the verified run
over mutual TLS, takes no lease, prints one line and exits: run on the owner's host against the
pilot's listener, it is the route's proof. The only signer in this slice is a device emulator over
our node's wallet, in a debug build with the feature `test-util`; the hardware signer is slice 19.

- Verify: `eval "$(check/exchange.sh)"`, `eval "$(check/bitcoind.sh)"` and
  `eval "$(check/trezor_emulator.sh)"`, then `cargo test -p fbx-custody-manual --locked > test.log
  2>&1 && python3 check/test_inventory.py test.log --require tests/session.rs`: `PASS`; then
  `check/exchange.sh stop`.

## The Trezor emulator (spec 6 slices S6e0 and S6e0b)

`check/trezor_emulator.sh` fetches the Trezor Model T (`T2T1`), Safe 5 (`T3T1`) and Safe 3
emulators of firmware 2.13.2 and checks each against its pinned SHA-256. The Safe 3 has two
hardware revisions, `T2B1` and `T3B1`; the source publishes both for 2.13.2, and both are pinned.
It installs Python 3.12 through the pinned uv, with `trezor==0.20.2` and `hwi==3.2.0` hash-locked
in `check/trezor/requirements.txt`. It builds the emulator's image on a digest-pinned Debian base
from a dated snapshot. CI keeps the fetched files in its cache, keyed on this script and the
requirements, and checks every emulator against its pin again on each run. Then
`check/trezor_emulator.sh probe` checks each file and pin again and starts each emulator in a
container with no network. It asks the emulator for its model, firmware and capabilities through
trezorlib. The owner's devices run the Universal firmware, so a build whose capabilities name
neither `Bitcoin_like` nor `Ethereum` is refused as Bitcoin-only: USDT could not be signed on it.
An absent or changed emulator, a changed pin, a Bitcoin-only build, or a missing tool or client
fails the gate and names it; nothing is skipped, and no `PASS` line prints unless every model
passes. The device's own screens stay an owner gate.

- Verify: `eval "$(check/trezor_emulator.sh)"`, then `check/trezor_emulator.sh probe` (it needs
  Docker and fails without it): four `PASS` lines, models `T2T1`, `T3T1`, `T2B1` and `T3B1`,
  firmware 2.13.2, a Universal build; then `cargo test -p fbx-custody-manual --locked --test
  trezor_emulator --test trezor_emulator_gate > test.log 2>&1 && python3 check/test_inventory.py
  test.log --require tests/trezor_emulator.rs tests/trezor_emulator_gate.rs`: `PASS`.

## URLs never print (spec 4)

A `Debug`, `Display` or error text in any crate shows a provider or node URL's scheme, host and
port only, never its user, password, path, query or fragment (a provider URL carries its key
there). A node's wallet call names its wallet. The limit: two nodes behind one host and port are
not told apart in the quarantine text; a configured label for each node is a follow-up.

- Verify: `eval "$(check/anvil.sh)"`, `check/token_artifact.sh` and `eval "$(check/bitcoind.sh)"`,
  then `cargo test -p fbx-custody-ethereum -p fbx-custody-node -p fbx-custody-drill --locked >
  test.log 2>&1 && python3 check/test_inventory.py test.log --require
  tests/provider_urls_never_print.rs tests/url_secrets_never_print.rs`: `PASS` (it fails if either
  binary did not run or ran no test), and `python3 check/test_inventory_selftest.py`: `PASS`.
