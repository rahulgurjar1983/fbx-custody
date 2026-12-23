# Spec 3a-4: an ambiguous withdrawal ends by our own cancel (custody side of plan 1zzc)

Status: plan, draft 1, 2026-12-23. Risk tier A (custody, money). It builds PR D of fbx-exchange plan
1zzc ("a not_paid needs dead attempts", issue fbx-exchange #471; read at fbx-exchange `67c5591b`,
which holds 1zzc's PRs A, B and C; pinned at `483ea5ac`, which adds the full-replay follow-up
#480 on top). It closes custody issue #34 on the custody side. It amends
spec 3a-3 section 6d for a withdrawal in state `ambiguous` (plan 1zo), and reverses the two
`not_paid` journeys custody PR #33 added.

## 1. Why, and what is in and out

Since fbx-exchange `73068095` (plan 1zzc PR B) a pilot-rules journal refuses every two-key
`not_paid` of an `ambiguous` withdrawal, with reason `NOT_PAID_AMBIGUOUS` ("an ambiguous withdrawal
is refunded only by a failure that relates: cancel its live attempts"). Since `67c5591b` (PR C) it
takes a `cancel`'s authorization and preparation from `ambiguous` and the withdrawal stays
`ambiguous` until a failure that relates. Custody PR #33 waits for both operators' `not_paid`,
which can no longer come. So the hold of such a withdrawal can only end if custody kills the live
attempts itself and reports the kill.

- **In.** Plan 1zzc section 5 on Bitcoin, in the custody service: read the chain, classify each
  spender against the journal, cancel what is unspent or only in mempools, the cancel reserve
  under the fee cap, and the pages `cancel_blocked`, `stranger_spend` and `cancel_reserve`. The
  regtest spike section 5 asks for, its answers pinned in adapter tests. Rehearsal runs 1, 2 and 4
  of plan 1zzc section 10 on a real pilot-rules journal and the pinned exchange. The two PR #33
  journeys reversed. The exchange pin moved to `483ea5ac`.
- **Out, and why.** Recovery forms (a) and (b) on the custody side, and rehearsal runs 3 and 5:
  the exchange's custody listener has no route that writes a recovery preparation (section 7).
  The Ethereum cancel at each live nonce: custody has no Ethereum withdrawal writer yet (spec 3b).
  The exchange itself: nothing here changes fbx-exchange.

## 2. Build or buy

| Need | Existing tool | Choice | Why |
|---|---|---|---|
| A double spend of our own coins to the house | Bitcoin Core's replace-by-fee: full RBF by default (`getmempoolinfo` `fullrbf: true`, Core 30.2), `createpsbt` + `walletprocesspsbt` + `finalizepsbt`, as the backend's `sign` already builds a cancel (spec 3a-2) | **Core** | the cancel is the existing `plan_cancel` + `sign`; nothing new builds transactions |
| Whether the network takes the cancel before anything is journaled | `testmempoolaccept` (Core's own policy check, no broadcast) | **Core** | it runs every replacement rule of `doc/policy/mempool-replacements.md`, dust and missing inputs. The service never re-implements the fee-rate, incremental-fee, dust or adds-unconfirmed rules: it asks the node and pages the node's words |
| `bumpfee` / `psbtbumpfee` for the cancel | Core's wallet bump RPCs | not used | they bump a wallet transaction's own outputs; a cancel replaces every live attempt, including one never sent, and pays only the house. `bumpfee` also cannot replace a transaction that is not in the wallet's mempool view (an unsent prepared attempt) |
| The cancel's fee | the backend's existing formula (`cancel_fee`, spec 3a-2: the replaced fees' sum plus the cancel's estimated size at `FEE_RATE` + 1 = 3 sat/vB) | **kept** | the spike shows it always meets Core's absolute-fee rule (it adds 3 sat/vB where the node asks 0.1); its fee rate is checked by `testmempoolaccept`, not assumed |

Searched on 2026-12-23: "bitcoin core cancel unconfirmed transaction replace to self", "bitcoin
core testmempoolaccept replacement", "bitcoin core 30 incrementalrelayfee default". The answers
are Core's own RPCs above; no library adds anything a custody service needs.

## 3. The spike, run for real (2026-12-23)

Bitcoin Core 30.2 from `check/bitcoind.sh` (hash-checked), regtest, the tests' own settings
(`-prune=550 -fastprune -blockfilterindex=1`, no fee setting), one descriptor wallet, P2WPKH
coins and house address. Every transaction is built with `createrawtransaction`, signed with
`signrawtransactionwithwallet` and judged by `testmempoolaccept`, then `sendrawtransaction`.
Script: appendix A. Run: `eval "$(check/bitcoind.sh)"; python3 -I cancel_spike.py "$(dirname
"$BITCOIND_EXE")"`, exit 0, datadir in `/dev/shm`, removed at the end.

Node settings read: `getnetworkinfo` `incrementalfee` `0.00000100` and `relayfee` `0.00000100`
BTC/kvB (0.1 sat/vB), `getmempoolinfo` `fullrbf: true`, version `300200`.

| # | Case | The node's answer |
|---|---|---|
| 1 | A cancel (1 in, 1 out, 110 vB) replacing one unconfirmed send (141 vB, fee 300) | fee 300 and 301: `insufficient fee, rejecting replacement …, not enough additional fees to relay; 0.00 < 0.00000011` and `0.00000001 < 0.00000011`; 310: `0.0000001 < 0.00000011`; **311 allowed**. Custody's formula, 630 (300 + 110 × 3): allowed and sent; the send left the mempool; after 6 blocks the cancel has 6 confirmations |
| 2 | A send on coin A (141 vB, fee 300), then a bump on A and X (208 vB, fee 924) that replaced it, then a cancel over A and X (177 vB) | the mempool holds the bump only. 941: `not enough additional fees to relay; 0.00000017 < 0.00000018`; **942 allowed** (the bump's fee + 18). Custody's formula, 1,758 (300 + 924 + 178 × 3): allowed and sent |
| 2b | Two unconfirmed sends on disjoint coins (fees 300 and 500), one cancel over both (177 vB) | 518: `new feerate 0.00002926 BTC/kvB <= old feerate 0.00003546 BTC/kvB`; 817: `0.00000017 < 0.00000018`; **818 allowed** (the sum + 18) |
| 3 | A higher absolute fee at a lower fee rate: a send of 2,000 sat (14.18 sat/vB), a cancel over 31 coins (2,142 vB) paying 2,215 | `insufficient fee, rejecting replacement …; new feerate 0.00001034 BTC/kvB <= old feerate 0.00014184 BTC/kvB` |
| 3b | A cancel over the send's coin and an unconfirmed coin the send does not spend | `replacement-adds-unconfirmed, replacement … adds unconfirmed input, idx 1` |
| 4 | A send of 4,800 sat; a cancel above the 5,000 sat cap | the node takes 4,811 and custody's 5,130 alike (`allowed: true`). The cap is custody's rule only |
| 5 | A coin of 1,000 sat: a cancel paying the house 293 or 294 sat | 293: `dust, tx with dust output must be 0-fee`; **294 allowed**. A fee above the coin cannot be written at all: `createrawtransaction` answers `-3 Amount out of range` |
| 6 | A stranger's spend of the send's coin (fee 3,000) replaced our send in the mempool | custody's cancel over the send's fee (630): `new feerate 0.00005727 BTC/kvB <= old feerate 0.00027272 BTC/kvB`; **3,011 allowed** (outbids). Once the stranger's spend is in a block: `testmempoolaccept` `missing-inputs`, `sendrawtransaction` `-25 bad-txns-inputs-missingorspent`, `gettxout` empty |

**Against plan 1zzc section 5: no contradiction.** Full RBF is the default (case 1). The absolute
fee must be at least the sum of the fees of everything the cancel replaces plus
`incrementalrelayfee` times its own size, rounded up (cases 1, 2b: 11 for 110 vB, 18 for 177 vB),
and its fee rate must be above each replaced one (cases 2b, 3, 6). Two facts section 5 does not
state, both consistent with it:
- "Everything it replaces" is what is in the node's mempool: after a bump replaced a send, only
  the bump's fee counts (case 2). Custody's formula sums every live attempt's fee, which is never
  less.
- A replacement may not add an unconfirmed coin that no replaced transaction spends (case 3b).
  `plan_cancel` takes only coins of the live attempts, unspent in the chain; `testmempoolaccept`
  catches the rest.

**The cancel reserve, pinned.** A cancel of `n` coins replacing attempts whose fees sum to `F`
pays `F + (68 n + 42) × 3` sat (the estimate is 110 vB for one coin, 178 for two; measured 110 and
177). Under the 5,000 sat cap a one-coin send may pay at most 4,670 sat, a two-coin one 4,466. The
service refuses to journal a `send` or `bump` whose cancel would pass the cap: the reserve is
`cancel_reserve(coins, replaced + this)`, the backend's own formula, never a second copy.

## 4. What the service does with an `ambiguous` withdrawal

The pass reads every journaled attempt's `status` (as today). On a pilot-rules journal it also
reads one **leg** for each send or bump `watch`'s `authorizations` names and no `withdrawal_prepared`
does (review round 1, P2-1). A leg has no bytes, so its status comes from the node's `spenders` of
its authorized coins: `Dead` with those spenders when a final transaction spends one, otherwise
live. The writer's proof must name every live authorized send and bump (`failure_check`, `paying`;
on Bitcoin every authorization is live until the withdrawal is completed or failed,
`live_authorization`). So `dispatch` takes legs as evidence like prepared attempts, needs them dead
before `Fail`, and names them in the proof. The change from PR #33 is what `Hold` and
`Resolve { paid: false }` do.

| What the chain shows | Act | Records |
|---|---|---|
| A send or bump `Final` | `completed` (unchanged) | `withdrawal_completed` |
| Every send, bump and leg `Dead`, every spender our own journaled attempt that shares a coin (our cancel) | `failed` with that proof, legs included | `withdrawal_failed`: the hold returns once, the cancel's fee once |
| Every send, bump and leg `Dead`, some spender unknown to the journal and final, paying elsewhere | page `stranger_spend`, nothing written, the hold stays (1zzc section 11) | none |
| … the same, paying the destination its amount | page the operators' `paid` (unchanged) | none until both operators |
| A cancel of ours live: `NotSent` | broadcast its journaled bytes again (inside the verified run, as every broadcast) | `withdrawal_broadcast` on a changed result |
| A cancel of ours live: `InFlight`, its newest result not `broadcast` (a pass cut between the node call and the record) | record the broadcast | `withdrawal_broadcast` |
| A cancel of ours live: `InFlight`, `broadcast` recorded | wait | none |
| A send or bump `InFlight` with 1 or more confirmations | wait: only a reorganisation could undo it | none |
| Every live send, bump and leg `NotSent` or `InFlight` with 0 confirmations, no live cancel | the cancel, below | `attempt_authorized` (cancel), `withdrawal_prepared`, `withdrawal_broadcast` |

**The cancel.** One per pass, over every live attempt:
1. Terms: the coins of every live send and bump and of every live leg, through `plan_cancel`, as
   attempt one past the newest authorization. A live cancel authorization never prepared (a pass
   cut between `authorize` and `prepared`) is used again with its own number and coins.
2. `sign` with the live prepared attempts as `replaces` and the service's fee cap. A refusal (no
   fee cap, the fee above the cap, coins that cannot cover the fee) pages `cancel_blocked` with the
   backend's numbers and stops there. Nothing is written.
3. `testmempoolaccept` of the signed bytes. A refusal pages `cancel_blocked` with the cancel's
   fee, its txid, the replaced fees and the node's `reject-reason` and `reject-details`, and stops
   there. Nothing is written.
4. `POST /internal/v1/authorize` (kind `cancel`, the house address, amount `0`, the coins), then
   `POST /internal/v1/prepared`, then the verified-run gate and `broadcast` of the bytes `watch`
   now shows for that attempt, which must be the signed ones. `sent` is never called for it: the
   writer takes `withdrawal_sent` only from `sending` (`ledgers.rs` `sent_check`).

PR D's first draft called `one_view` (spec 3a-3 6d) before the cancel's signature. That call is
removed. Its two checks are the writer's own: an authorization over a coin another operation
reserves is refused (`reservation_elsewhere`), and so is one that does not conflict with every
earlier authorization of the withdrawal. Nothing signed is broadcast before both records are
written, so a refused cancel never leaves the service.

**After a reversal.** A reorganisation that takes the cancel's block out of the chain reverses the
failure (spec 3a-3 6a). `proof_relates` and the reversal's own dead check read a leg's coins from
`authorizations`, as `dispatch` does. The writer puts the withdrawal back to `in_flight`. The
normal path then keeps the cancel's bytes on the network, never `sent` for a cancel outside
`sending` (review round 1, P3 (a)), and when the cancel is final again fails it with every send,
bump and leg in the proof.

**Not keyed on `may_prepare`.** The exchange's `withdrawals` view keeps `may_prepare` false for an
ambiguous withdrawal, and `with_ambiguous` sets it false too. The cancel is decided in
`Pass::ambiguous` → `cancel_ambiguous`, entered when the state is `ambiguous`, and reads no
`may_prepare`.

**The reserve refuses one withdrawal, not the pass** (review round 1, P2-2). A send or bump whose
cancel would pass the cap pages `cancel_reserve`, journals nothing, and the pass goes on to the
next withdrawal, `paid_twice` and `pending`. It bites at about 14 one-input P2WPKH coins under
5,000 sat (a send of 2,049 sat plus (68 × 14 + 42) × 3 = 5,031). The send is not re-planned over
fewer coins: the wallet's coin choice is Core's, and a loop that drops coins until the reserve fits
is not shown to end. That is a follow-up. Authorized but unprepared coins are not counted: the
reserve runs only for a send or bump this service journals, and it journals neither on a
pilot-rules journal, the only one with authorizations. Its one `authorize` call is the cancel's.

Custody broadcasts no bytes but a cancel's while ambiguous (PR #33's rule, with the one exception
1zzc names). `cancel_blocked` repeats each pass with the numbers until the owner raises the cap
for that cancel (001zs item 7), the competitor confirms (then the `Dead` rows apply) or it leaves
the mempools.

**Known limits (follow-ups, not fixed here).**
- A journaled cancel is never replaced or fee-bumped when the mempool moves under it.
- A reused unprepared cancel authorization keeps the coins it was authorized with, even if they
  have gone stale.
- The reserve models Core's absolute-fee rule only, not the rule that the fee rate must rise.
- Paging noise: every pass pages `ambiguous` for each ambiguous withdrawal, and a `NotSent`
  cancel is broadcast again on every pass.
- A send over too many coins for the reserve is not re-planned with fewer.

## 5. Issue #34

The pass's read and send are still not atomic. The exchange's rule makes the window harmless: a
`not_paid` can no longer refund while a send of ours can confirm, and the only refund is a failure
naming our own final cancel. A late send either loses to the cancel (dead, the refund is right) or
wins (the completion is booked and no failure that relates can be true). The `ambiguous` branch
also sends nothing but a cancel, read from the same pass's statuses.

## 6. Tests and wrong builds

Adapter tests, `crates/fbx-custody-node/tests/cancel.rs`, against Bitcoin Core 30.2 on regtest;
each ends in a cancel `testmempoolaccept` takes or a refusal with the numbers:

| # | Test |
|---|---|
| A1 | `a_cancel_over_a_send_and_its_bump_is_taken_by_the_node`: a send, a bump on more coins that replaced it; the cancel over both at `cancel_reserve` is accepted, sent, and the bump leaves the mempool |
| A2 | `a_strangers_higher_spend_refuses_the_cancel_with_the_numbers`: a send whose fee passed the reserve, then a stranger's spend of its coin at 3,000 sat; `test_accept` refuses, naming the fee rates; after the stranger's spend is mined it refuses with `missing-inputs` |
| A3 | `coins_too_small_for_the_cancel_fee_and_a_non_dust_output_are_refused`: a coin of 600 sat pays the house 270 sat after the cancel's fee of 330 and the node refuses it as `dust` (the spike, case 5, pins 294 sat as the least it takes); a coin of 300 sat is below the fee, and the cancel is not signed, the refusal naming 300 and 330 |
| A4 | `the_cancel_reserve_is_the_cancel_fee_formula`: `cancel_reserve` for one and two coins over replaced fees equals the signed cancel's fee |

Service tests, `crates/fbx-custody-service/tests/withdrawals.rs`, on a real pilot-rules journal
replayed by the pinned exchange (`PilotWorld`):

| # | Test |
|---|---|
| S1 (reversed) | `a_pilot_journal_ends_an_unsent_ambiguous_attempt_by_its_own_cancel_once` (was `…never_broadcasts_an_ambiguous_attempt_the_operators_refund`): both operators' `not_paid` is refused 409 with `NOT_PAID_AMBIGUOUS`; the service cancels the unsent send, the cancel is broadcast only inside the verified run, final after 6 blocks, the failure names it, the hold returns once, the send never reaches the node; a restart writes nothing |
| S2 (reversed) | `a_pilot_journal_holds_a_strangers_final_spend` (was `…ends_its_ambiguity_on_two_keys_once`): `not_paid` refused; page `stranger_spend`; nothing written; the hold stays across a restart |
| S3 (run 1) | `a_pilot_journal_cancels_a_send_in_the_mempool_under_the_cap_once`: the send's bytes are in the mempool; the cancel replaces it under the 5,000 sat cap, 6 blocks, the hold returns once, the owner is never paid |
| S4 (run 2) | `a_pilot_journal_ends_its_ambiguity_on_the_proved_payment_once` gains: both operators' `not_paid` is refused before the payment is proved |
| S5 (run 4) | `a_pilot_journal_pages_cancel_blocked_when_the_cancel_passes_the_cap`: page `cancel_blocked` with the cancel's fee and the cap; nothing written; the send stays in the mempool; the hold stays |
| S6 | `a_send_that_leaves_no_cancel_under_the_cap_is_never_journaled` (test journal): page `cancel_reserve`; no attempt journaled |
| S4 also | no `cancel_blocked` page while the send has a confirmation |
| S7 | `a_pilot_journal_pages_cancel_blocked_when_the_node_refuses_the_cancel`: a stranger's 3,000 sat spend of the send's coin in the mempool (the spike's case 6); page `cancel_blocked` naming `insufficient fee` and the cancel's fee; nothing written |
| S8 | `a_pilot_journal_ends_an_unprepared_bump_by_its_own_cancel_once`: send 1 prepared on coin A, bump 2 authorized on A and a house coin X and never prepared; the cancel covers A and X; the failure names attempts 1 and 2; the hold returns once; the exchange and a new service restart between every step; a reorganisation of the cancel's block reverses the failure; once the cancel is final again it fails again, with no `sent` |
| S9 | `a_pilot_journal_ends_an_authorized_never_prepared_send_by_its_own_cancel_once`: only send 1 authorized; the same journey, the failure naming attempt 1 |
| S10 | `a_cancel_broadcast_cut_before_its_record_is_recorded_by_the_next_pass`: a cut at `Point::Broadcast`; the next service records the broadcast once |
| S11 | `a_cancel_authorized_and_cut_before_preparation_is_prepared_under_its_own_number`: a cut at the new `Point::Authorized`; the next service prepares the cancel as attempt 2 and authorizes nothing more |
| S12 | `a_pilot_journal_with_no_fee_cap_pages_and_writes_nothing` |
| S13 | `a_withdrawal_over_too_many_coins_pages_and_the_next_is_served` (test journal, 5,000 sat cap): a send over 14 coins pages `cancel_reserve` and is skipped, the next withdrawal is sent in the same run, and no pass fails |

| # | Wrong build | Red |
|---|---|---|
| W1 | the `ambiguous` branch still only holds (PR #33) | S1, S3 |
| W2 | the cancel journaled even when `testmempoolaccept` refuses it | S7 |
| W3 | `sent` called for the cancel from `ambiguous` | S1 |
| W4 | a cancel broadcast before the verified run holds its preparation | S1 |
| W5 | the stranger's final spend still waits for `not_paid` (no page) | S2 |
| W6 | no cancel reserve on a send | S6 |
| W7 | the cancel's fee from a hand-written rule instead of the backend's formula | A4 |
| W8 | a cancel while a send has a confirmation | S4 |
| W9 | the exchange pin left at `4e74e93d` | S1 to S5 |
| W10 | the proof built from prepared attempts only (no legs) | S8, S9 |
| W11 | `proof_relates` and the reversal's dead check ignore legs | S9 |
| W12 | a reserve refusal ends the pass | S13 |
| W13 | `sent` called for a cancel after a reversal | S8 |
| W14 | an `InFlight` cancel with no recorded result is only waited for | S10 |
| W15 | an unprepared cancel authorization is not used again | S11 |
| W16 | no fee cap taken as no limit | S12 |

Broadcasting the signed bytes in place of the journaled ones has no row: the service now refuses
unless they are the same bytes, so no test can tell the two apart.

## 7. The exchange's routes (checked at `67c5591b`, `crates/fbx-api/src/internal.rs`, `fn custody`)

Found and used: `authorize`, `prepared`, `broadcast`, `failed`, `completed`, `execution_failed`,
`watch` (with `authorizations` and `resolutions`), `withdrawals`, `verified_run`.

**Missing: any route to a recovery preparation.** `Writer::recovery_prepared`,
`Writer::recovery_prepared_with_gas` and `Writer::recovery_executed` (`fbx-server/src/writer.rs`)
are called by no handler: `grep -rn recovery_prepared crates/fbx-api/src` finds nothing. Custody
needs, on the custody listener, fenced like `prepared`:

- `POST /internal/v1/recovered`: `{holder, token, id, attempt, kind, tx, txid, network_fee, change,
  expiry, landing: {txid, block: {hash, height}, network_fee}, gas}` where `gas` is absent on
  Bitcoin and `{used, price}` on Ethereum: form (a), the preparation and its final completion in
  one transaction (`recovery_prepared`, or `recovery_prepared_with_gas` when `gas` is present).
- `POST /internal/v1/recovered_executed`: `{holder, token, id, attempt, kind, tx, txid,
  network_fee, change, expiry, landing: {txid, block: {hash, height}}, gas: {used, price}}`: form
  (b), the preparation and its final failed execution (`recovery_executed`).

Until those exist, rehearsal run 3 (R1x from `ambiguous`) and run 5 (form (b) on anvil) are not
built, and custody writes no recovery preparation. A mined signature of an unprepared attempt is
then a spender unknown to the journal: its withdrawal pages `stranger_spend` or `paid`, and the
hold stays, which is safe.

## 7b. Found while building: S1's restart outran the rig's 30 s (a rig defect, fixed in the rig)

S1 first failed at its restart: the exchange did not answer `GET /internal/v1/journal` within the
30 s `until_serving` gives it. A first reading blamed the exchange. fbx-exchange issue #484 and a
measurement on S1 itself show the cause is the rig. Measured on server 2, 2026-12-23, pinned
`483ea5ac`, S1 before the fix: the journal held 49,000 `seal_skipped` records out of 49,024 when
the exchange restarted. The listeners were announced at 0.10 s, the `start:` line came at 32.7 s
and the first 200 at 34.1 s, about 1,500 records a second of replay from the launch in a debug
build. The pilot world's launch was 26 h back, because `owner_wallet_added` needs `active_at` at
least 24 h after the record (`INVENTORY_DELAY`, "wallet activation is less than 24 hours after
addition") and a pilot withdrawal must pay an active owner wallet. At 1 s seals the writer
journals one `seal_skipped` for every second since the launch. No test needs a younger journal
or a shortcut around the delay, and none exists (`owner_wallet_confirmed` only lifts a
suspension).

**Fix, in the rig only.** No bound is widened and nothing is retried. The pilot world runs at
`FBX_SEAL_INTERVAL_MS=5000`, as fbx-exchange's own mainnet page check runs a journal launched
more than a day back (`check/page_e2e.py`, `MAINNET_SEAL_INTERVAL_MS = "5000"`,
`MAINNET_HOURS_BACK = 29`). Its launch moves from 26 h to 24 h 56 min back, the 24 h delay plus a
minute's margin before the authorization 40 minutes ago. Each second of launch age now costs a
fifth of a record.

## 8. Prove-on

`cargo +1.96.0 fmt --all --check`, `cargo +1.96.0 clippy --workspace --all-targets --locked -- -D
warnings`, `cargo +1.96.0 test -p fbx-custody-node --test cancel`, `cargo +1.96.0 test -p
fbx-custody-service --test withdrawals`, then the whole workspace as CI runs it with
`check/test_inventory.py`, each judged by its exit code.

## Appendix A. The spike script, as run

```python
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from decimal import Decimal

BIN = sys.argv[1]
ROOT = tempfile.mkdtemp(prefix="fbx-cancel-spike-", dir="/dev/shm")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


RPC = free_port()
P2P = free_port()
BASE = [f"-datadir={ROOT}", "-regtest", f"-rpcport={RPC}"]


def cli(*args, wallet=None, ok=True):
    cmd = [f"{BIN}/bitcoin-cli", *BASE]
    if wallet:
        cmd.append(f"-rpcwallet={wallet}")
    cmd += [str(a) for a in args]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if ok and r.returncode != 0:
        raise SystemExit(f"FAILED {args}: {r.stderr.strip()}")
    out = r.stdout.strip()
    if r.returncode != 0:
        return r.returncode, r.stderr.strip()
    try:
        return json.loads(out, parse_float=Decimal)
    except json.JSONDecodeError:
        return out


def sats(btc):
    return int((Decimal(btc) * 100_000_000).to_integral_value())


def btc(s):
    return f"{Decimal(s) / Decimal(100_000_000):.8f}"


def show(label, value):
    print(f"{label}: {json.dumps(value, default=str)}")


subprocess.run(
    [f"{BIN}/bitcoind", *BASE, f"-port={P2P}", "-listen=0", "-prune=550", "-fastprune",
     "-blockfilterindex=1", "-daemonwait", "-fallbackfee=0.0001"],
    check=True, capture_output=True,
)
try:
    show("version", cli("getnetworkinfo")["version"])
    ni = cli("getnetworkinfo")
    mi = cli("getmempoolinfo")
    show("incrementalrelayfee BTC/kvB", ni["incrementalfee"])
    show("relayfee BTC/kvB", ni["relayfee"])
    show("mempoolinfo.minrelaytxfee", mi["minrelaytxfee"])
    show("mempoolinfo.incrementalrelayfee", mi["incrementalrelayfee"])
    show("mempoolinfo.fullrbf", mi["fullrbf"])
    cli("createwallet", "w")
    miner = cli("getnewaddress", wallet="w")
    cli("generatetoaddress", 150, miner)
    house = cli("getnewaddress", "house", "bech32", wallet="w")
    dest = cli("getnewaddress", "dest", "bech32", wallet="w")

    def coin(value_sats):
        addr = cli("getnewaddress", wallet="w")
        txid = cli("sendtoaddress", addr, btc(value_sats), wallet="w")
        tx = cli("getrawtransaction", txid, 1)
        for o in tx["vout"]:
            if o["scriptPubKey"].get("address") == addr:
                return {"txid": txid, "vout": o["n"], "value": value_sats}
        raise SystemExit("no coin")

    def mine(n=1):
        cli("generatetoaddress", n, miner)

    def build(coins, outs):
        ins = [{"txid": c["txid"], "vout": c["vout"], "sequence": 0xFFFFFFFD} for c in coins]
        raw = cli("createrawtransaction", json.dumps(ins), json.dumps([{a: btc(v)} for a, v in outs]))
        signed = cli("signrawtransactionwithwallet", raw, wallet="w")
        assert signed["complete"], signed
        d = cli("decoderawtransaction", signed["hex"])
        fee = sum(c["value"] for c in coins) - sum(v for _, v in outs)
        return {"hex": signed["hex"], "txid": d["txid"], "vsize": d["vsize"], "fee": fee}

    def accept(tx):
        r = cli("testmempoolaccept", json.dumps([tx["hex"]]))
        return r[0]

    def send(tx):
        return cli("sendrawtransaction", tx["hex"], ok=False)

    def send_tx(coins, to, amount, fee):
        total = sum(c["value"] for c in coins)
        return build(coins, [(to, amount), (house, total - amount - fee)])

    def cancel_tx(coins, fee):
        total = sum(c["value"] for c in coins)
        return build(coins, [(house, total - fee)])

    print("\n== case 1: a cancel replaces one unconfirmed send ==")
    a = coin(100_000)
    mine()
    s = send_tx([a], dest, 50_000, 300)
    show("send", {k: s[k] for k in ("txid", "vsize", "fee")})
    show("send accepted", send(s))
    probe = cancel_tx([a], 1)
    vs = probe["vsize"]
    show("cancel vsize", vs)
    for fee in (s["fee"], s["fee"] + 1, s["fee"] + vs // 10, s["fee"] + (vs + 9) // 10 - 1,
                s["fee"] + (vs + 9) // 10, s["fee"] + vs * 3):
        c = cancel_tx([a], fee)
        show(f"cancel fee {fee} (send fee {s['fee']} + {fee - s['fee']}) testmempoolaccept", accept(c))
    custody_fee = s["fee"] + (68 + 11 + 31) * 3
    c = cancel_tx([a], custody_fee)
    show(f"custody formula cancel fee {custody_fee} sendrawtransaction", send(c))
    show("send still in mempool", s["txid"] in cli("getrawmempool"))
    show("cancel in mempool", c["txid"] in cli("getrawmempool"))
    mine(6)
    show("cancel confirmations", cli("gettransaction", c["txid"], wallet="w")["confirmations"])

    print("\n== case 2: a send and a bump on different outpoint sets, then a cancel over both ==")
    a = coin(100_000)
    x = coin(20_000)
    mine()
    s = send_tx([a], dest, 50_000, 300)
    show("send", {k: s[k] for k in ("txid", "vsize", "fee")})
    show("send accepted", send(s))
    b_probe = send_tx([a, x], dest, 50_000, 1)
    bfee = s["fee"] + b_probe["vsize"] * 3
    b = send_tx([a, x], dest, 50_000, bfee)
    show("bump", {k: b[k] for k in ("txid", "vsize", "fee")})
    show("bump sendrawtransaction", send(b))
    show("mempool holds send, bump", [s["txid"] in cli("getrawmempool"), b["txid"] in cli("getrawmempool")])
    c_probe = cancel_tx([a, x], 1)
    cvs = c_probe["vsize"]
    least_mempool = b["fee"] + (cvs + 9) // 10
    show("cancel vsize", cvs)
    show(f"cancel fee {least_mempool - 1} (bump fee + incr*vsize - 1)", accept(cancel_tx([a, x], least_mempool - 1)))
    show(f"cancel fee {least_mempool} (bump fee + incr*vsize)", accept(cancel_tx([a, x], least_mempool)))
    custody_fee = s["fee"] + b["fee"] + (68 * 2 + 11 + 31) * 3
    c = cancel_tx([a, x], custody_fee)
    show(f"custody formula (send+bump fees + size*3) {custody_fee} sendrawtransaction", send(c))
    show("mempool holds bump, cancel", [b["txid"] in cli("getrawmempool"), c["txid"] in cli("getrawmempool")])
    mine(1)

    print("\n== case 2b: two separate unconfirmed txs on disjoint coins, one cancel over both ==")
    a = coin(100_000)
    x = coin(100_000)
    mine()
    s1 = send_tx([a], dest, 50_000, 300)
    s2 = send_tx([x], dest, 50_000, 500)
    show("s1 s2 sent", [send(s1), send(s2)])
    cvs = cancel_tx([a, x], 1)["vsize"]
    total = s1["fee"] + s2["fee"]
    show(f"cancel fee {s2['fee'] + (cvs + 9)//10} (only the larger replaced fee + incr)", accept(cancel_tx([a, x], s2["fee"] + (cvs + 9) // 10)))
    show(f"cancel fee {total + (cvs + 9)//10 - 1} (sum + incr*vsize - 1)", accept(cancel_tx([a, x], total + (cvs + 9) // 10 - 1)))
    show(f"cancel fee {total + (cvs + 9)//10} (sum + incr*vsize)", accept(cancel_tx([a, x], total + (cvs + 9) // 10)))
    mine(1)

    print("\n== case 3: the replacement policy refuses on fee rate though the absolute fee is higher ==")
    a = coin(100_000)
    pad = [coin(600) for _ in range(30)]
    mine()
    s = send_tx([a], dest, 50_000, 2_000)
    show("send", {k: s[k] for k in ("txid", "vsize", "fee")})
    send(s)
    big = cancel_tx([a, *pad], 1)
    fee = s["fee"] + (big["vsize"] + 9) // 10
    c = cancel_tx([a, *pad], fee)
    show(f"cancel over 31 coins, vsize {c['vsize']}, fee {fee} (rate {fee / c['vsize']:.3f} vs send {s['fee'] / s['vsize']:.3f})", accept(c))
    mine(1)

    print("\n== case 3b: a cancel that adds an unconfirmed coin the send did not spend ==")
    a = coin(100_000)
    mine()
    u = coin(30_000)
    s = send_tx([a], dest, 50_000, 300)
    send(s)
    show("cancel over send's coin plus an unconfirmed coin", accept(cancel_tx([a, u], s["fee"] + 5_000)))
    mine(1)

    print("\n== case 4: a cancel above the certification fee cap (5,000 sat) ==")
    a = coin(100_000)
    mine()
    s = send_tx([a], dest, 50_000, 4_800)
    show("send", {k: s[k] for k in ("txid", "vsize", "fee")})
    send(s)
    cvs = cancel_tx([a], 1)["vsize"]
    least = s["fee"] + (cvs + 9) // 10
    show(f"least cancel the node takes: fee {least}", accept(cancel_tx([a], least)))
    custody_fee = s["fee"] + (68 + 11 + 31) * 3
    show(f"custody formula fee {custody_fee} (above 5000) testmempoolaccept", accept(cancel_tx([a], custody_fee)))
    mine(1)

    print("\n== case 5: inputs that cannot cover the cancel fee plus a non-dust house output ==")
    a = coin(1_000)
    mine()
    s = send_tx([a], dest, 330, 300)
    show("send", {k: s[k] for k in ("txid", "vsize", "fee")})
    show("send accepted", send(s))
    for out in (293, 294):
        fee = 1_000 - out
        show(f"cancel paying the house {out} sat, fee {fee}", accept(cancel_tx([a], fee)))
    show("cancel with fee above the coin: createrawtransaction", cli("createrawtransaction",
         json.dumps([{"txid": a["txid"], "vout": a["vout"]}]), json.dumps([{house: btc(-10)}]), ok=False))
    mine(1)

    print("\n== case 6: an input already spent by a stranger ==")
    a = coin(100_000)
    stranger = cli("getnewaddress", "stranger", wallet="w")
    mine()
    s = send_tx([a], dest, 50_000, 300)
    t = build([a], [(stranger, 100_000 - 3_000)])
    show("send accepted", send(s))
    show("stranger replaces it in the mempool", send(t))
    cvs = cancel_tx([a], 1)["vsize"]
    late = cancel_tx([a], t["fee"] + 1_000)
    show(f"cancel at custody formula over send fee only ({s['fee'] + 110*3})", accept(cancel_tx([a], s["fee"] + 110 * 3)))
    show(f"cancel outbidding stranger ({t['fee'] + (cvs + 9)//10})", accept(cancel_tx([a], t["fee"] + (cvs + 9) // 10)))
    mine(1)
    show("stranger confirmed", cli("gettransaction", t["txid"], wallet="w")["confirmations"])
    show("cancel (signed before) after the stranger's spend is mined", accept(late))
    show("sendrawtransaction of it", send(late))
    show("gettxout of the coin", cli("gettxout", a["txid"], a["vout"]))
finally:
    subprocess.run([f"{BIN}/bitcoin-cli", *BASE, "stop"], capture_output=True)
    for _ in range(60):
        if not os.path.exists(f"{ROOT}/regtest/bitcoind.pid"):
            break
        time.sleep(0.5)
    shutil.rmtree(ROOT, ignore_errors=True)
    print(f"\ncleaned {ROOT}: {not os.path.exists(ROOT)}")
```

The adapter tests A1 to A4 re-run the cases that bear on the service against every CI run, so the
pinned answers are checked on each change, not kept only here.
