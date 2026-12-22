# Spec 5: the manual adapter's lease and verified-backup boundary

Status: plan (class A: custody, lease). Queue slice 18. It builds the part of fbx-exchange plan
1zs slice 4 ("the adapter's signing protocol") that governs the lease and the backup gates, in a
new crate `fbx-custody-manual`. The real hardware signer is slice 19; this slice puts the device
behind a boundary and signs, in tests only, through a software emulator of that boundary.

Source: fbx-exchange `specs/001zs-manual-signing-and-flow-caps.md` sections 2.2 to 2.4 and slice 4.

## The boundary

The adapter is one long-running process on the owner's small host. It speaks to the exchange's
custody listener over mutual TLS with the same client the custody service uses
(`fbx_custody_service::Exchange`), to our own node for coins and broadcasts (`BitcoinNode`), and to
a device through one trait:

```text
Device::sign(terms, fee_cap) -> Signed      (memory only; never broadcast by the device)
```

The device returns signed bytes to the adapter's memory. The adapter writes them nowhere but the
`prepared` call, and broadcasts only the bytes the journal holds, read back from `watch`.

## Pinned at the start of a session

| What | Read from | A change ends the session |
| --- | --- | --- |
| Journal | `journal`'s launch hash, against `FBX_CUSTODY_JOURNAL` | refused before the lease is taken |
| Lease token | the first `lease` answer (a grant: a fresh holder raises it by one) | any renewal refused, failed, late or with another token |
| Generation | the first `verified_run` (`Gate` notes it) | `Verdict::NewGeneration` at any later check |
| Term identity | the terms the adapter planned and authorized (withdrawal, attempt, kind, destination, amount, outpoints) | signed bytes whose inputs, payment or fee differ are refused before `prepared` |
| Verified position | the position `authorize` and then `prepared` answered | an act waits until that position is inside the verified run |

## The gates, in order

1. `journal` matches the pinned launch hash; `lease` granted (standby while another holder has it);
   `rail_state` read: a paused or closing rail is refused; `verified_run` notes the generation.
2. The renewal task starts: `lease` every 10 s of the adapter's clock from the grant, whatever the
   session is doing. It is the only renewer. Any answer other than the pinned token ends the session.
3. `withdrawals` and `watch`: the withdrawal is `requested` with no attempt and no authorization.
   An authorization an earlier process made has no age this process can prove (the listener does
   not answer an authorization's time), so it is refused here; a prepared attempt is resumed at
   step 8.
4. `plan` on our node (coins chosen and locked, nothing signed), then fenced `authorize` of those
   exact terms. The adapter's clock before the call is the authorization's start.
5. **Authorization-before-sign gate:** the device is asked only once the `attempt_authorized`
   position is inside the verified run (`Gate::check`), polled every 5 s of the clock.
6. **Age:** the device is not asked when more than 50 minutes have passed since step 4
   (`UNPREPARED_MAX` is 60 minutes in the writer; 10 minutes are left for the owner).
7. The device signs. A lost lease while it signs drops the signing future and its bytes: nothing
   is posted or broadcast and the session ends. After it signs, the bytes are checked against the
   pinned terms (inputs exactly the authorized outpoints, one payment of exactly the amount to the
   destination, fee at most the cap), then posted with fenced `prepared` under the pinned token,
   then dropped from memory.
8. **Backed-up-preparation gate:** the same check the custody service makes before a broadcast
   (`Gate::check` on the `prepared` position, `pass.rs` `broadcast`, points 6 to 8). A resumed
   prepared attempt learns its position by posting the journal's bytes again (the writer answers
   the existing record).
9. Broadcast of the journal's bytes from `watch` (never the device's), then fenced `broadcast` and,
   once the node has it, `sent`.

## Build or buy (searched 2026-12-23)

| Need | Considered | Choice |
| --- | --- | --- |
| A hardware wallet signing a PSBT without broadcasting | Bitcoin Core HWI (Python CLI and library; 3.x, `--emulators` to enumerate device emulators, `signtx` with `--stdin` for large PSBTs, the interface Bitcoin Core's `-signer` uses); vendor apps (can broadcast); our own APDU code; the Rust ports `async-hwi` and `bhwi` | **HWI**, in slice 19, run as a child with the PSBT on standard input, never on its command line. Not spiked here: slice 19 runs it against the emulator first and pins its real output |
| A device emulator to test against | the Trezor emulator (Trezor firmware's `core` emulator, which HWI's own tests use); Ledger's Speculos | **Trezor emulator through HWI** in slice 19. This slice tests the lease and gates only, so its emulator is a software signer behind the same `Device` trait: Bitcoin Core's own wallet signing a PSBT of exactly the terms (`walletprocesspsbt` through `BitcoinNode::sign`), never broadcasting, built only in a debug build with the feature `test-util` |
| A clock a test moves | `tokio::time::pause`; the repo's own `Clock`/`TestClock` | **The repo's `TestClock`** (`fbx-custody-service`, debug and `test-util` only), as the lease tests use |
| A client of the custody listener | a second client | **`fbx_custody_service::Exchange`**, with two more calls (`authorize`, `rail_state`) and its listener settings read on their own (`Listener::from_env`) |

Sources: [HWI CLI usage](https://hwi.readthedocs.io/en/stable/usage/cli-usage.html),
[HWI v3.0.0 release](https://nobsbitcoin.com/hwi-v3-0-0),
[Bitcoin Core external signer](https://github.com/bitcoin/bitcoin/blob/master/doc/external-signer.md),
[Trezor emulator](https://docs.trezor.io/trezor-firmware/tests/device-tests.html).

## Tests by outcome (`crates/fbx-custody-manual/tests/session.rs`)

Each runs against a real fbx-exchange at the pinned commit on a pilot-rules journal (the service
tests' `pilot` fixture records over real regtest transactions, its verifier listener deciding the
verified run) and a real Bitcoin Core 30.2 on regtest.

| Test | Outcome measured |
| --- | --- |
| `the_adapter_host_reaches_the_custody_listener` | the binary, over mutual TLS, takes the lease (token 2: a new holder), reads `rail_state` and `verified_run`, prints them and exits 0; the fixture's holder is then answered 409 `held` |
| `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes` | the device holds for 300 s of the clock; the exchange answers a `lease` at every 10 s mark (clock times recorded as the answers pass), 30 or more inside the device's 300 s, all with the first token; the `prepared` record's fence is that token |
| `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast` | a renewal's answer is lost while the device signs: the session ends lost; no `withdrawal_prepared` record, the node never saw the signed transaction |
| `asks_the_device_only_after_the_authorization_is_verified` | `attempt_authorized` is journaled and 60 s of the clock pass with the verified run before it: the device is not asked; after the verifier's checkpoint covers it, the device is asked |
| `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` | the checkpoint covers the authorization only after 51 minutes of the clock: the device is never asked and the session ends refused |
| `broadcasts_only_after_the_preparation_is_verified` | session A posts `prepared` and loses the lease before the checkpoint covers it: the node does not have the transaction. Session B, a new holder at a higher token, broadcasts the journal's bytes only once the checkpoint covers the preparation, without asking the device |
| `never_writes_signed_bytes_to_disk` | the binary runs a withdrawal with the emulator in a fresh directory (its working directory, `HOME` and `TMPDIR`): after the run no file there holds the signed transaction's hex or bytes; its standard output and error and its command line, read while the signature exists, do not hold the hex, and it has started no other process (its environment is the test's own, and a non-dumpable process's `environ` cannot be read) |

## Wrong-build table (plan)

| Wrong build | Test that goes red |
| --- | --- |
| Renewals only while the device is being asked or the terminal is active (no renewal task) | `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes` |
| Keep and post the signature after a lost lease | `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast` |
| Ask the device before the authorization gate | `asks_the_device_only_after_the_authorization_is_verified` |
| No age check | `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` |
| Broadcast the device's bytes directly (not the journal's) | `broadcasts_only_after_the_preparation_is_verified` |
| Broadcast without the backed-up-preparation gate | `broadcasts_only_after_the_preparation_is_verified` |
| Print the signed transaction | `never_writes_signed_bytes_to_disk` |

## Not in this slice

The adapter's own decoding of the unsigned and signed transaction by kind and rail (1zs 2.3
item 4), cancels and bumps, Ethereum, the recovery signer, HWI and the emulator run through it,
and resuming a signature from an authorization an earlier process made: slice 19 and later. The
route from the owner's real host to the pilot's listener is proved by running
`fbx-custody-manual reach` there; this slice proves the same route to a test exchange.
