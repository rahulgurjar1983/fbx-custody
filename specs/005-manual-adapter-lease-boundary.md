# Spec 5: the manual adapter's lease and verified-backup boundary

Status: plan (class A: custody, lease), revised after review rounds 1 and 2. Queue slice 18. It builds the
part of fbx-exchange plan 1zs slice 4 ("the adapter's signing protocol") that governs the lease,
the backup gates and what the adapter accepts from a device, in a new crate `fbx-custody-manual`.
The real hardware signer is slice 19; this slice puts the device behind a boundary and signs, in
tests only, through a software emulator of that boundary.

Source: fbx-exchange `specs/001zs-manual-signing-and-flow-caps.md` sections 2.2 to 2.4 and slice 4.
Code references to the exchange are at the pinned commit `4e74e93d` (`check/exchange.sh`).

## The boundary

The adapter is one long-running process on the owner's small host. It speaks to the exchange's
custody listener over mutual TLS with the same client the custody service uses
(`fbx_custody_service::Exchange`), to our own node through the `Node` trait (`BitcoinNode`), and
to a device through one trait:

```text
Device::sign(&Planned) -> signed transaction, hex      (memory only; never broadcast by the device)
```

`Planned` is what our node built and checked: the funded PSBT of exactly the authorized terms
(`BitcoinNode::planned`, which runs the node's own `terms_met`: the reserved coins and no other,
the destination paid exactly once with exactly the amount, the change to the house, nothing else,
the fee from the coins' values on our node at most the cap), its transaction id, its fee and its
change output. The device never chooses an output, a fee or a lock time.

The device's answer is taken only through `BitcoinNode::signed_as_planned`, which checks:

1. **The same transaction.** Its id equals the planned id. The id covers the version, every input
   (outpoint and sequence), every output (amount and script) and the lock time, so a device that
   moves the change, pays more fee, or changes a sequence or the lock time is refused.
2. **The fee is ours.** The fee journaled is the plan's (inputs' values on our node less the
   outputs), never a figure from the device; with the outputs fixed by (1), it is the
   transaction's real fee, at most the cap.
3. **Every signature commits to every input and output.** Each input spends a P2WPKH coin of the
   house wallet (the only input type it uses; any other is refused), has an empty script sig, and a
   witness of exactly one signature and the key the coin pays. The signature's hash type must be
   `SIGHASH_ALL`; `NONE`, `SINGLE` and any `ANYONECANPAY` variant are refused.

4. **Every signature is valid.** It is low-S, and it verifies, under the key the coin pays,
   against the BIP 143 signature hash of the planned transaction with the coin's value read from
   our wallet (`SighashCache::p2wpkh_signature_hash`). A well-formed signature over anything else
   is refused before it can enter the journal as a preparation no node would take.

Refusals are fixed texts that never quote the device's bytes. After that check the transaction's
own serialisation (lower-case hex, whatever case the device answered in) is posted with
`prepared` and dropped; the adapter broadcasts only the bytes the journal holds, read
back from `watch`, after checking that their id is the one it posted.

## Pinned at the start of a session

| What | Read from | A change ends the session |
| --- | --- | --- |
| Journal and rail | `journal`'s launch hash, against `FBX_CUSTODY_JOURNAL`; `FBX_CUSTODY_RAIL` one of its rails | refused before the lease is taken |
| Lease token | the first `lease` answer (a grant: a fresh holder raises it by one) | any renewal refused, failed, late, after the lease's deadline, or with another token |
| Generation | the first `verified_run` (`Gate` notes it) | `Verdict::NewGeneration` at any later check |
| The plan | the terms our node planned and authorized, and the transaction it built for them | a device answer other than that transaction, signed `SIGHASH_ALL`, is refused before `prepared` |
| Verified position | the position `authorize` and then `prepared` answered | an act waits until that position is inside the verified run |

## The gates, in order

1. `journal` matches the pinned launch hash and the rail is one of its rails; `lease` granted
   (standby while another holder has it).
2. The renewal task starts at once from the grant: `lease` again 10 s of the adapter's clock after
   the clock read before the last renewal was sent, whatever the session is doing. It is the only
   renewer. A lease whose deadline passed before its renewal, a renewal answered at or after the
   deadline it was sent to extend, or any answer other than the pinned token, ends the session. Every later call of the start-up (`rail_state`, the first
   `verified_run`) is raced against the loss.
3. `rail_state`: a paused or closing rail is refused, except for the preparation of step 10: a closing
   rail lets it go out (3a-3, 6h), and on a paused one it is recorded if the node has it already (step
   11). `verified_run` notes the generation.
4. `withdrawals` and `watch`: the journal runs the pilot rules, and the withdrawal is `requested`
   with no attempt and no authorization. An authorization an earlier process made has no age this
   process can prove (the listener does not answer an authorization's time), so it is refused
   here; a prepared attempt is resumed at step 10.
5. `plan` on our node (coins chosen and locked), then `planned` (the PSBT funded and checked,
   nothing signed), then fenced `authorize` of those exact terms. The adapter's clock before the
   call is the authorization's start; its **deadline** is that start plus the writer's
   `UNPREPARED_MAX`, 60 minutes (`fbx-budget/src/lib.rs:545`, mirrored as `AUTHORIZATION_LIFETIME`).
6. **Authorization-before-sign gate:** the device is asked only once the `attempt_authorized`
   position is inside the verified run (`Gate::check`), polled every 5 s. The wait ends at the
   50-minute mark of step 7: past it the device can no longer be asked, so the lease is not held
   for nothing.
7. **The rail again, then the age:** `rail_state` is read again (a paused or closing rail is
   refused, saying the withdrawal is authorized and nothing is signed or prepared), then, immediately before the device is asked, the age: not more than 50 minutes since
   step 5 (the slice's brief; 10 minutes are left for the owner).
8. The device signs the plan, raced against the lost-lease signal and the deadline: either drops
   the signing future and its bytes; nothing is posted or broadcast and the session ends.
9. The answer is checked as "The boundary" says and the deadline is checked again. The bytes are
   posted with fenced `prepared` under the pinned token, and the post is not raced: its own bound
   is the smaller of the lease left and the time to the deadline. If the post was sent and no
   answer came within that bound, or any answer but a 200 or a 4xx came, or a 200 whose body does
   not decode, its outcome is unknown (the write may have been journaled); only a 4xx is a refusal; the session says exactly that, and that
   the journal (`watch`) is read before any next step. "Nothing is posted" is said only when nothing
   was sent. The checked bytes go only as `Sealed::Checked`, and bytes of a withdrawal other than
   the session's are refused before any call (spec 6 S5c part 2e-1). The answer is a `Posted`:
   the position and the attempt's withdrawal, number and txid, without the bytes, which are dropped.
10. **The journal's bytes, read back and checked:** a resumed prepared attempt (a send within the
    fee cap) first learns its position by posting the journal's bytes again; the writer answers the
    existing record. `watch` is read, and the journal's bytes of the attempt are restored. Their
    id must equal the one posted and the journal's own id, and `Posted::read_back` binds these
    `Restored` bytes to the record, as one `Prepared`, only through the same exchange client and
    for the same withdrawal and attempt number, the record the writer answered. From here
    these bytes, not the posted ones, are in memory.
11. **Backed-up-preparation gate, then the node:** the gate the custody service asks before a
    broadcast (`Gate::gated` on the `Prepared`), read every 5 s. Four things end the wait: the
    record is inside the verified run; the run is of a new generation; a read of it fails, other than
    503 `backup`; or the lease is lost. It has no time limit, and the adapter prints nothing while it
    waits (spec 6 slice 5a brings a status). Then **the rail and the destination** (spec 6 slice
    3b-5d): `rail_state` is read once more, in a fresh session and in a resumed one. Any pause, a
    destination that is not an `active` owner wallet, or a failed read ends the session, with no bytes
    and no record. A closing rail does not (3a-3, 6h). The text says
    whether the bytes may be out, with the txid to look up. After a pause, the same command resumes.
    After a removal nothing closes it unpaid yet: S9c brings the cancel signed on the device. Until
    then its hold stays and so do all the coins the attempt spends, what would come back as change
    too: with few house coins no other BTC withdrawal can be paid (custody issue 117). If the owner
    adds the wallet again and it is `active`, 24 hours later at the earliest, the same command pays
    it: never do that for a stolen wallet.
    **Bytes the node has already** (`InFlight` or `Final`), where a pause or the destination stops a
    first broadcast, are recorded as `sent` alone and never handed over (spec 6 slice 3b-5f), as in
    3a-3, 6d. On a paused rail the writer refuses the first `broadcast` record. After a removal it
    would take one, but the service then no longer asks for the destination, and would send the bytes
    to the removed wallet again if the node lost them. This is asked at the start of a resumed session,
    before any wait, and again here. A node that does not say ends the session, and the text says that
    the bytes may be out.
    Only the `Gated` bytes go to the node, under a fence checked just before, with the 10 s of lease
    left that the service asks (`RPC_BOUND`), and raced against the
    loss; then fenced `broadcast` and, once the node has them, `sent`. A refusal's reason from the
    node (free text, which could quote the bytes) is replaced by a fixed text before it is posted. After a journal restore that
    lost the attempt, `watch` does not show it and the session ends `Refused` before the gate;
    nothing is broadcast. When the exchange does not take the `broadcast` record, as after a pause in
    the last gap, the text says that the bytes are out; the same command records them, on the still
    paused rail as `sent` alone.

What the exit code of `fbx-custody-manual` means; the line on standard error always says more:

| Code | Meaning |
| --- | --- |
| 0 | `reach` read the listener; or `withdraw` handed the payment to the node, and its result is recorded |
| 2 | refused: the text says why, whether the bytes may be on the network, and what is not recorded |
| 3 | the lease was lost or the verified run is of a new generation: read the text, then run it again |
| 4 | the payment was on the network before this run, on a paused rail or to a wallet that is no longer active: it is recorded as sent, and this run handed the node nothing |

Any other code is a failure of the program itself: read the journal before any next step.

## Lease loss around a post or a broadcast

A post or a broadcast already on its way when the lease is lost cannot be called back, so neither
is cancelled once sent (the post has only its own bound, step 9); what keeps that safe is this:

- **The exchange's own fence.** Every write carries the pinned holder and token. The exchange
  checks holder, token and its monotonic expiry at every fenced call (`check_custody`), and the
  writer refuses an `attempt_authorized` or `withdrawal_prepared` whose fence is below the highest
  journaled (plan 1zs section 2.1). A post that arrives after the lease passed to another holder is
  refused, and its bytes are not journaled.
- **A broadcast in flight is the next holder's act.** The adapter sends the node only bytes that
  are journaled and inside the verified run. Any holder after it, the adapter restarted or the
  custody service, would send exactly those bytes for the same attempt (step 10). A broadcast
  that lands after the loss is therefore the act the next holder performs anyway; it records
  nothing, and the next holder's `broadcast` record follows from the node's own answer.
- **A later cancel.** If the attempt is then given up, the cancel spends the same coins, so at most
  one of them is mined (plan 1zs section 2.2 item 6). A failure report whose proof the writer cannot
  relate makes the withdrawal `ambiguous`, and fbx-exchange plan 1zzc ("A refund from `ambiguous`
  only from a failure that relates") governs it: a cancel is taken from `ambiguous` and the hold is
  returned only by a failure that relates or both operators' resolution.

**No token window** (closed by spec 6 slice S6a part 3a). A renewal that answers another token, or
answers late, is never published: `Lease::renew_epoch` ends the epoch instead. `fenced()` sends
only the token of the epoch pinned at the grant, and only while the lease holds that very epoch.

## An authorization this adapter made but never prepared

The writer keeps it, and these rules decide what follows (fbx-exchange `ledgers.rs` at `4e74e93d`):

- **R1** (`:4276`): a `withdrawal_prepared` of a send more than 60 minutes after its authorization
  is refused. So a signature that comes late can never enter the journal; this adapter's deadline
  stops before it.
- **R2** (`refuse_after_expiry`, `:4091`): once expired, only a `cancel` is authorized for that
  withdrawal.
- **R3** (`rail_expired`, `:4169`): while any withdrawal on the rail has an expired attempt, new
  withdrawals on that rail are refused, so the owner must clear it first.
- No `withdrawal_cancelled` once any attempt is authorized (plan 1zs 2.2 item 5; the writer's
  test `authorized_withdrawal_cannot_be_cancelled`, `:9328`): the hold stays until the chain shows
  how the withdrawal ended. The way on is a cancel signed on the device (plan 1zs 2.4, "What the
  operator must do"), which this slice does not build.

## Build or buy (searched 2026-12-23)

| Need | Considered | Choice |
| --- | --- | --- |
| A hardware wallet signing a PSBT without broadcasting | Bitcoin Core HWI (Python CLI and library; 3.x, `--emulators` to enumerate device emulators, `signtx` with `--stdin` for large PSBTs, the interface Bitcoin Core's `-signer` uses); vendor apps (can broadcast); our own APDU code; the Rust ports `async-hwi` and `bhwi` | **HWI**, in slice 19, run as a child with the PSBT on standard input, never on its command line. Not spiked here: slice 19 runs it against the emulator first and pins its real output |
| A device emulator to test against | the Trezor emulator (Trezor firmware's `core` emulator, which HWI's own tests use); Ledger's Speculos | **Trezor emulator through HWI** in slice 19. This slice's emulator is a software signer behind the same `Device` trait: Bitcoin Core's own wallet signing the planned PSBT (`walletprocesspsbt`, `SIGHASH_ALL`, through `BitcoinNode::sign_planned`), never broadcasting, built only in a debug build with the feature `test-util` |
| Checking the device's transaction | a second decoder in the adapter | **The node crate's own checks**: `terms_met` on the plan, and `rust-bitcoin` (already the node crate's) for the id and the witnesses, in `BitcoinNode::signed_as_planned` |
| A clock a test moves | `tokio::time::pause`; the repo's own `Clock`/`TestClock` | **The repo's `TestClock`** (`fbx-custody-service`, debug and `test-util` only), as the lease tests use |
| A client of the custody listener | a second client | **`fbx_custody_service::Exchange`**, with two more calls (`authorize`, `rail_state`) and its listener settings read on their own (`Listener::from_env`) |

Sources: [HWI CLI usage](https://hwi.readthedocs.io/en/stable/usage/cli-usage.html),
[HWI v3.0.0 release](https://nobsbitcoin.com/hwi-v3-0-0),
[Bitcoin Core external signer](https://github.com/bitcoin/bitcoin/blob/master/doc/external-signer.md),
[Trezor emulator](https://docs.trezor.io/trezor-firmware/tests/device-tests.html).

## Tests by outcome (`crates/fbx-custody-manual/tests/session.rs`)

Each runs against a real fbx-exchange at the pinned commit on a pilot-rules journal (the service
tests' `pilot` fixture records over real regtest transactions, its verifier listener deciding the
verified run) and a real Bitcoin Core 30.2 on regtest. The test clock moves only while the session
holds the lease, and waits at each renewal mark for the renewal.

| Test | Outcome measured |
| --- | --- |
| `the_adapter_host_reaches_the_custody_listener` | the binary prints one line with the journal's launch hash, the rail's state and the verifier's checkpoint, read over mutual TLS, and exits 0; it took no lease: the fixture's holder still renews its own at token 1 |
| `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes` | the device holds for 300 s of the clock; the exchange answers a `lease` exactly every 10 s of the clock from the grant, 30 or more inside the device's 300 s, all with the first token; the `prepared` record's fence is that token |
| `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast` | a renewal's answer is lost while the device holds a signature; the device is then released in real time: the signing future was dropped before it answered, no `withdrawal_prepared` record holds the bytes, the node never has them |
| `asks_the_device_only_after_the_authorization_is_verified` | 60 s of the clock after `attempt_authorized` is journaled, outside the verified run, the device was not asked; it is asked after the checkpoint |
| `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` | the checkpoint comes 51 minutes after the authorization: a device that fails the test when asked is never asked; the session ends refused |
| `signs_an_authorization_verified_at_forty_nine_minutes` | at 49 minutes the device is asked and the attempt broadcast |
| `stops_waiting_for_the_authorization_checkpoint_at_fifty_minutes` | no checkpoint comes: the session ends refused at 50 minutes, before 51 of the clock; the device is never asked |
| `a_signature_after_the_authorization_lifetime_is_never_posted` | the device answers only after 61 minutes: the session has ended by 62 with the signing dropped at 60, and nothing is posted |
| `a_renewal_after_its_deadline_ends_the_session` | once the last renewal has landed, the clock jumps past the lease's deadline while the device signs: the next renewal is not sent, the lease stays dropped, and the session ends with exactly "the lease's deadline passed before its renewal" |
| `a_renewal_answered_after_the_previous_deadline_ends_the_session` | a renewal sent 20 s before the deadline is held until the clock is past it, then answered with the same token: the lease stays dropped and the session ends lost |
| `does_not_ask_the_device_when_the_rail_is_paused_after_the_authorization` | the rail is paused (`rail_pause`, under the session's own lease) after the authorization: the device is never asked, and the refusal says the withdrawal is authorized and nothing is signed or prepared, never that nothing is authorized |
| `a_post_answered_after_its_bound_is_reported_unknown_and_journaled` | the listener journals `prepared` and holds its answer longer than any bound the post can have (the lease's 30 s): the session says the outcome is not known and to read the journal, never "nothing is posted"; the record is there |
| `a_post_answered_500_after_its_commit_is_reported_unknown_and_journaled`, `a_post_answered_302_after_its_commit_is_reported_unknown_and_journaled`, `a_post_answered_200_that_does_not_decode_is_reported_unknown_and_journaled` | the listener journals `prepared`, and the test proxy turns its answer into a 500, a 302 (the client follows no redirects), or a 200 whose body is a JSON string, not a written record: the same as the row above |
| `refuses_a_signature_that_does_not_verify`, `refuses_a_high_s_signature` | the planned transaction with one bit of a signature's `r` flipped (still well formed), or with the high-S twin of a valid signature: refused before posting |
| `posts_the_transactions_own_bytes_not_the_devices_spelling` | an answer in upper-case hex is taken, posted as lower-case hex, and broadcast |
| `the_authorization_lifetime_is_the_exchanges_unprepared_max` | `AUTHORIZATION_LIFETIME` equals `UNPREPARED_MAX` as written in the pinned exchange checkout's `fbx-budget` |
| `broadcasts_only_after_the_preparation_is_verified` | for 2 s after session A's `prepared`, and until its lease is lost, the node does not have the transaction; session B, a new holder at token 2, broadcasts the journal's bytes once the checkpoint covers the preparation, never asking the device |
| `a_pause_during_the_gate_wait_sends_no_payment`, `a_pause_during_the_gate_wait_in_resume_sends_no_payment` | the operator pauses the rail while the preparation's backup lags: the node is handed nothing and nothing is recorded, in a fresh session and in a resumed one, and the text says what is known and what to do. The same command then says that it did nothing on the still paused rail; with a pause while the node has the bytes, that they are out and not recorded; and after the resume it records them |
| `a_removed_destination_gets_no_first_broadcast`, `a_removed_destination_in_resume` | both operators remove the destination during that wait: no bytes, no record, and the text says that it was removed; the same command again ends the same way |
| `a_rail_state_without_wallets_sends_nothing` | the last read's answer has no `wallets`, or null, or a state the client does not know: the session ends refused. It has no wallet, the destination in upper-case letters only, or the destination as `pending` or `suspended`: the text says so. The node is handed nothing each time |
| `a_payment_the_node_has_is_recorded_after_its_wallet_was_removed`, `a_payment_the_node_has_is_recorded_as_sent_on_a_paused_rail`, `a_payment_the_node_has_is_recorded_after_the_gate_wait` | the node has the bytes with no record of it, and the wallet is removed or the rail paused, before the command or during the wait: `sent` alone is journaled, the text says so, and the node is handed nothing. A node that does not answer ends the session with a text that says the bytes may be out, on a paused rail too |
| `a_recorded_payment_the_node_lost_never_goes_to_the_removed_wallet` | the node's mempool drops the recorded payment after two weeks: passes of the custody service hand the node nothing, and page that the destination was removed |
| `a_recorded_payment_has_its_own_exit_code` | the binary ends with 4 when it only recorded the payment, and with 2 when run again |
| `a_closing_rail_still_sends_a_prepared_payment`, `a_closing_rail_starts_no_request` | paused and closed during the wait, then resumed: the same command pays once. A request on a closing rail is refused, the device never asked |
| `too_little_lease_left_sends_nothing` | 1 ms under `RPC_BOUND` of lease left before the send: the node is handed nothing; with exactly that much the payment goes out |
| `broadcasts_the_journal_bytes_not_the_device_bytes` | `watch` serves the journal's attempt with its witnesses removed (same id): what the node is handed is those bytes, it refuses them, the journal records `refused`, and the device's valid bytes never reach it |
| `takes_the_planned_transaction_signed_sighash_all_and_journals_its_own_fee` | the control: the plan signed `SIGHASH_ALL` is posted as signed, and its journaled fee is the coin's value less the outputs |
| `refuses_a_signature_that_moves_the_change`, `…_pays_more_fee_than_planned`, `…_with_another_lock_time` | refused before posting as "not the transaction our node planned"; nothing journaled; the node never has it |
| `refuses_a_signature_with_sighash_none`, `…_with_sighash_single_anyonecanpay` | the planned transaction itself, signed with that hash type: refused before posting as "not SIGHASH_ALL" |
| `errors_from_the_device_and_the_node_never_carry_the_transaction` | a device and a node whose errors quote the bytes, and a node whose refusal's reason quotes them: the session's texts and the journal's `withdrawal_broadcast` record do not; `Debug` of a journal `Attempt` and of a `Signed` leaves the bytes out |
| `refuses_a_node_url_that_is_not_loopback` | `http://127.0.0.1:1@other.host:8332/` is refused with exit 2 before any node call |
| `never_writes_signed_bytes_to_disk` | the binary runs in its own user and mount namespace (`unshare`), with `/tmp` and `/dev/shm` bound to directories of this test alone, made under Cargo's `CARGO_TARGET_TMPDIR`; the test first checks that this directory lies outside `/tmp` and `/dev/shm` (which the binds cover) and fails at once, naming it, if not. After a run with the emulator, no file in the data directory (working directory, `HOME`, `TMPDIR`), the settings directory, its `/tmp` or its `/dev/shm` holds the signed bytes, as hex or raw; standard output and error and the command line do not hold them; and the process started no other process. No path another test writes is read |
| `the_adapter_process_is_not_dumpable` | the binary, run outside any namespace and waiting for the authorization's checkpoint, has an `environ` this user cannot read: it made itself not dumpable. (Inside the disk test's user namespace its creator could read it anyway, so the check is a test of its own) |

## Wrong-build table (plan; the measured results are in the slice report)

| Wrong build | Test that goes red |
| --- | --- |
| No renewal task; renew only at the gate's polls (the terminal's activity) | `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes` |
| Keep and post the signature after a lost lease | `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast` |
| Ask the device before the authorization gate | `asks_the_device_only_after_the_authorization_is_verified` |
| No 50-minute age check | `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` |
| No lifetime race on the device's answer and no check before `prepared` | `a_signature_after_the_authorization_lifetime_is_never_posted` |
| The checkpoint wait to 60 minutes, not 50 | `stops_waiting_for_the_authorization_checkpoint_at_fifty_minutes` |
| No holding check before a renewal | `a_renewal_after_its_deadline_ends_the_session` |
| No check of a renewal's answer against the deadline it extends | `a_renewal_answered_after_the_previous_deadline_ends_the_session` |
| No second rail read | `does_not_ask_the_device_when_the_rail_is_paused_after_the_authorization` |
| The post raced against the deadline, its loss reported as "nothing is posted" | `a_post_answered_after_its_bound_is_reported_unknown_and_journaled` |
| No signature verification; no low-S check | `refuses_a_signature_that_does_not_verify`, `refuses_a_high_s_signature` |
| Post the device's string | `posts_the_transactions_own_bytes_not_the_devices_spelling` |
| Forward the node's refusal reason | `errors_from_the_device_and_the_node_never_carry_the_transaction` |
| Broadcast the device's bytes (not the journal's) | `broadcasts_the_journal_bytes_not_the_device_bytes` |
| Broadcast without the backed-up-preparation gate | `broadcasts_only_after_the_preparation_is_verified` |
| Accept any transaction id; accept any hash type | the five `refuses_a_signature_…` tests |
| Show the device's words | `errors_from_the_device_and_the_node_never_carry_the_transaction` |
| Check the node URL by its text's prefix | `refuses_a_node_url_that_is_not_loopback` |
| Print the signed transaction | `never_writes_signed_bytes_to_disk` |
| No `no_core_dumps` at the start | `the_adapter_process_is_not_dumpable` |

## Review round 1 (Codex and Opus, on `9ee3984`, REWORK)

| Finding | Ruling |
| --- | --- |
| Codex P1-1, Opus P1-1: the check trusted the device's fee and change and read no hash type, lock time or sequence | Fixed: the device signs our node's plan; the answer must have its id, the fee is the plan's, every input `SIGHASH_ALL` on a house P2WPKH coin ("The boundary") |
| Codex P1-2: lease loss racing a post or a broadcast | Fixed as far as it can be: fence checked just before the node broadcast and the broadcast raced against the loss; the rest is argued in "Lease loss around a post or a broadcast" |
| Codex P1-3, Opus P2-6: renewal started late; `reach` took the lease and could stand by forever | Fixed: the renewal task starts at the grant and races the start-up; `reach` takes no lease |
| Codex P2: the token window | Argued and accepted (round 2 ruling E6): `fenced()` sends only the token pinned at the grant, and only while the shared state holds exactly that token, so no write can carry another; the adapter is its own process, so no other user of its `Lease` sees the window. The shared crate is unchanged |
| Codex P2: `Debug` and error texts could carry the bytes | Fixed: hand-written `Debug` for `Signed` and `Attempt`; fixed texts at the device and node-broadcast boundaries |
| Opus P2-1, P2-2: no limit on the device's answer or the checkpoint wait | Fixed: one deadline, the writer's 60 minutes, over the wait, the device and the post |
| Codex P2, Opus P2-3 to P2-5, Codex P3: tests red only by timeout; device and journal bytes indistinguishable | Fixed: real-time device release with a drop guard; a device that fails when asked; a 2 s watch after `prepared`; `watch` served without witnesses |
| Opus P3-1: renewal timed from a fixed 30 s | Fixed: 10 s after the clock read before the last renewal was sent |
| Opus P3-2: a renewal after the deadline was accepted | Fixed: the lease must still be held when the renewal is due |
| Opus P3-3: the rail read only at the start | Fixed: read again before the device is asked. Not tested: no route lets a test pause the rail while the adapter holds the lease |
| Opus P3-4: `one_view` skipped, `live` from listed withdrawals only | Deferred to slice 19: the writer's `reservation_elsewhere` is the backstop meanwhile |
| Opus P3-5: pilot rules not required | Fixed: a journal whose `watch` does not run the pilot rules is refused |
| Opus P3-6: the txid read back not compared | Fixed |
| Opus P3-7: resume ignored the fee cap and `may_prepare` | Fixed for the fee cap and the kind; `may_prepare` rejected: it is about a new attempt's preparation, and resume prepares none |
| Opus P3-8: the node URL checked by its text | Fixed: parsed, `http`, a loopback host, a port, no user or password |
| Opus P3-9: `BitcoinNode::connect` in a release build | Fixed: a release `withdraw` refuses before any node call |
| Opus P3-10: two connections, `FBX_MANUAL_DEVICE` checked late | Fixed for the order; the emulator keeps its own connection (rejected as harmless: test builds only) |
| Opus P3-11: the rail not checked against the journal | Fixed; `mainnet` deferred to slice 19, whose signer is the first that can run there |
| Opus P3-12: a refused or unknown broadcast cannot be resumed | Recorded: that stays the custody service's job (`pass.rs` retries and gives up) |
| Opus P3-13: dropping is not scrubbing | Deferred to slice 19: the bytes stay in freed memory (and reqwest's buffers) until reused; zeroizing them needs the device path's buffers too |
| Opus P3-14: the disk test's reach | Fixed: settings directory, `/tmp`, non-dumpable asserted; `/dev/shm` excluded with reason |
| Opus P3-15: 60 s real per renewal mark | Rejected: the test measures the clock schedule, not latency; on the shared build server a renewal took 1.6 s under load, so a 2 s bound would flake |
| Opus P3-16: `LAPSED` duplicated the lease | Fixed: derived from `FIRST_CALL_BOUND` |
| Opus P3-17: a standby hangs a library test | Recorded: no library test stands by; the second holder starts after the first holder's lease lapsed |
| Opus P3-18: a device asked after a fixed delay | Fixed: the age test's device fails at once if asked |
| Opus P3-19: no test of the age from below | Fixed: `signs_an_authorization_verified_at_forty_nine_minutes` |
| Opus P3-20: slice 19 notes (kill the HWI child on drop, keep PSBTs off its error text) | Deferred to slice 19; the device's words are already never shown |
| Opus P3-21: `Gate::check` ignores the position's generation | Rejected here: existing code; the tag of the noted generation covers it |

## Review round 2 (Codex and Opus, on `e2a564e`, REWORK; the overseer's rulings E1 to E8)

No result in this table is measured yet: the tests named here run in the slice's full gate.

| Finding | Ruling |
| --- | --- |
| Opus P2-1, Codex P3 (E1): signatures parsed, never verified | Fixed: low-S required, and each signature verified against the planned transaction's BIP 143 hash with our wallet's coin value |
| Opus P2-2, Codex P2 (E2): the `prepared` write raced against the deadline, and its loss reported as "nothing is posted" | Fixed: the post is not raced; its bound is the smaller of the lease left and the time to the deadline; an unanswered post is reported as unknown, with the journal to be read first |
| Opus P2-3 (E3): the late-renewal test could fail on correct code under load | Fixed: the clock is moved by hand only after the last renewal has landed, and the exact message is required |
| Codex P2 (E4): a node refusal's free-text reason could carry the bytes into the journal | Fixed in the adapter: replaced by a fixed text before posting. The custody service forwards the reason the same way (`Exchange::broadcast` posts `Broadcast::Refused`'s reason); not changed here, reported to the overseer |
| Codex P2 (E5): a renewal sent before the previous deadline and answered after it | Fixed in the adapter: an answer at or after the deadline it extends ends the session; `Lease::renew` is unchanged. The test `a_renewal_answered_after_the_previous_deadline_ends_the_session` decides it; its result and its wrong build go in the slice report. Since spec 6 slice S6a part 3a the session renews with `Lease::renew_epoch`, which refuses such an answer itself |
| Codex P2, Opus P3-1 (E6): the token check after publication | Argued and accepted; see the round 1 table |
| Codex P2, Opus P3-3, P3-4, P3-13 (E7): the age check before the rail read; the checkpoint wait to 60 minutes; no rail test | Fixed: the rail, then the age, immediately before the device; the wait ends at 50 minutes; a test pauses the rail with `rail_pause` |
| Opus P3-2 (E8): the device's string posted verbatim | Fixed: the transaction's own serialisation is posted |
| Opus P3-5 (E8): the checkpoint test's wrong build red only at the 15-minute limit | Fixed: its steps fail at 51 minutes of the clock if the session has not ended; the lifetime test's at 62 |
| Opus P3-6 (E8): the lost-lease test's race window | Fixed: the device is released only after its signing future is seen dropped |
| Opus P3-7 (E8): the long-clock tests near the test limit under load | In part. The clock now steps every 2 ms of real time instead of 10, so the steps of 60 minutes of clock take 7 s instead of 36 s. The renewals cannot be cut: one per 10 s of clock (`RENEW_EVERY`, the property under test), so 49 to 62 minutes of clock are 294 to 372 real round trips to the exchange; at the 1.6 s per renewal measured under load in round 1 that would be 8 to 10 minutes, under the unchanged 15-minute limit (an estimate, not a measurement). Shorter would need a shorter `AUTHORIZATION_LIFETIME` or `DEVICE_AGE_MAX`, which are what these tests pin |
| Opus P3-8 (E8): the 60-minute constant a hand copy | Fixed: a test reads `UNPREPARED_MAX` from the pinned exchange checkout and compares |
| E8: the disk test read paths other tests write | Fixed: the binary runs in its own mount namespace with a private `/tmp` and `/dev/shm`; only this test's directories are read |
| (found running round 2) Holding one answer in the test proxy (`Rewriter`) held its rules lock, so every other answer through it, renewals included, waited; and a failed test could hold a runtime thread for ever | Fixed in the tests: `Rewriter` (the service tests' shared helper) now calls its rules outside the lock, and the hold runs under `block_in_place` and gives up after 3 minutes |
| (found running round 2) Near the 50-minute mark a fast test clock turned real latency into clock minutes | Fixed in the tests: the two tests that post the checkpoint at 49 and 51 minutes step the clock every 20 ms of real time, and the clock stands while any checkpoint they need is posted |
| Opus P3-9: `coin_script` duplicated `output_script`; `planned` repeats `sign`'s funding | `coin_out` now uses `output_script`. Making `sign` call `planned` is deferred to slice 19: another builder is changing the node crate, and `sign` serves the custody service |
| Opus P3-10: node errors from `planned` hidden | Fixed: shown whole, since no signature exists yet |
| Opus P3-11: the standby before the grant is silent and unbounded | Deferred to spec 006's daemon, which owns the process's output; the library has no output channel |
| Opus P3-12: `children` read once | Rejected for this slice: no code path starts a process; slice 19's HWI child is where it matters |
| Opus P3-14: no start-up check that the house address is P2WPKH | Deferred to slice 19: an answer is refused for any other input type before posting |

## Review round 3 (Codex and Opus, on `b9814d7`, REWORK; the overseer's rulings J1 to J6)

| Finding | Ruling |
| --- | --- |
| Opus B1 (J1): the disk test cannot start the adapter when `TMPDIR` is unset | Fixed in the test: its four directories are made under `CARGO_TARGET_TMPDIR`, outside `/tmp` and `/dev/shm`; the slice report runs it with `TMPDIR` unset |
| Opus B2 (J2): the long-clock tests use most of their 15-minute limit | Fixed in the tests: at most 6 worlds (a bitcoind and an exchange each) run at once in the test binary. A world waits for its turn before it starts, so no wait of its test is timed while it queues; no bound changes. The measured times are in the slice report |
| Codex P2, Opus follow-up 1 (J3): `Lease::renew` publishes a late same-token renewal before the renewal task drops it | Argued and accepted, `Lease::renew` unchanged. The token is the same, so no other holder came between the two answers. The exchange holds the lease as renewed, so a `prepared` sent in that window carries a fence the exchange takes as current. Closed since by spec 6 slice S6a part 3a: `Lease::renew_epoch` publishes no such renewal |
| Codex P2, Opus follow-up 2 (J4): after `prepared` was sent, a 5xx or an undecodable 200 reported as refused | Fixed: both are reported as an unknown outcome with the journal to be read first; two tests journal the write and spoil its answer |
| Codex P2 (J5): the second rail check said nothing was authorized | Fixed: it says the withdrawal is authorized and nothing is signed or prepared; the rail test requires that text |
| Opus follow-up 3 (J6): the clock stood, and no renewal was sent, for the whole checkpoint wait | Fixed in the tests: the bucket is read while the clock runs, before the mark, and the clock stands only while the checkpoint is posted |

## Review round 4 (Codex REWORK, Opus MERGE, on `3ab5020`; the last round)

| Finding | Ruling |
| --- | --- |
| Codex P2, Opus follow-up 3: the disk test assumes `CARGO_TARGET_TMPDIR` lies outside `/tmp` and `/dev/shm` | Fixed in the test: it checks that first and fails at once with a message naming the directory; it never picks another place |
| Opus follow-up 1: after `prepared` was sent, a 2xx other than 200 or a 3xx was a refusal | Fixed: only a 4xx is a refusal; every other answer but a 200 is an unknown outcome. Test: a 302 after the commit |
| Opus follow-up 2: one test held three worlds, so three of the six turns | Fixed in the test: each world is dropped before the next is made, so no test holds more than one turn |
| Opus follow-up 4: the rail-read test's clock ran at 2 ms a second near its bound | Fixed in the test: it steps every 20 ms of real time, as the 49- and 51-minute tests do |
| Round 3 found: the shared assertion of the unknown-outcome tests spoke only of a late answer | Fixed in the test: its text fits all of them |
| Opus follow-up 5: since E7, `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` ends at 50 minutes through the checkpoint-wait limit, before its 51-minute checkpoint is posted | Known overlap, kept: it repeats `stops_waiting_for_the_authorization_checkpoint_at_fifty_minutes`, and only `refuses_to_ask_the_device_when_fifty_minutes_pass_during_the_rail_read` covers the age check after the rail read |

## Not in this slice

The adapter's decoding by kind and rail beyond a send (1zs 2.3 item 4: cancels, bumps, house
operations), Ethereum, the recovery signer, HWI and the emulator run through it, zeroizing, and
resuming a signature from an authorization an earlier process made (the exchange is to answer each
authorization's time in `watch` first): slice 19 and later. The route from the owner's real host to
the pilot's listener is proved by running `fbx-custody-manual reach` there; this slice proves the
same route to a test exchange.
