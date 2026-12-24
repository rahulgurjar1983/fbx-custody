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

**The cancel's fee meets both replacement rules** (review round 2, H2). Core takes a replacement
only when its absolute fee is at least the replaced fees plus `incrementalrelayfee` times its size,
and its fee rate is above every transaction it replaces (section 3, cases 2b, 3 and 6). The
backend's cancel fee (`cancel_fee`, used by `sign` for a cancel and by `cancel_reserve`) is now the
larger of:
- the absolute part as before, the replaced fees' sum plus the size estimate at 3 sat/vB; and
- for each replaced transaction, its fee times the cancel's size estimate plus one byte for each
  coin, divided by its own virtual size from its bytes, plus one satoshi.
The extra byte for each coin is slack: 68 vB already assumes the largest standard signature (72
bytes with its sighash, low-S). The estimate (68 vB a coin, 42 more) is an exact upper bound only
for P2WPKH coins and a P2WPKH house output. Any other input or house type makes the rate part too
low, and then `testmempoolaccept` refuses the cancel and nothing is journaled. The spike's case 3 shows it: a send of 2,000 sat
(141 vB) and a cancel over 31 coins (estimate 2,150 vB). The absolute part is 8,450, which Core
refused for its fee rate. The rate part is 2,000 × 2,181 / 141 + 1 = 30,937. Under the 5,000 sat
cap such a send is refused for the reserve, and a cancel signed with no cap is one
`testmempoolaccept` takes (adapter test A5).

**Where the reserve applies.** Only to a send or bump this service journals, which today means
test journals: on a pilot-rules journal the service journals no send or bump (it has no `authorize`
call for them). So on the pilot nothing in this PR keeps a cancel under the cap. **Requirement for
custody slice 19 (the manual adapter):** before a send or bump is authorized or prepared on a
pilot-rules journal, refuse it unless `cancel_reserve` over its coins and every live attempt it
replaces is at most the cap. That is the same reserve and the same calculation. The adapter must
build its cancels with `plan_cancel` and `sign`, never the trait's older `cancel()`, which still
pays the absolute rule only. Not built here.

**The reserve is checked before the wallet signs** (review round 3, K2; round 4). The service signs
a send or bump with `sign_reserving`. It funds the transaction as `sign` does, then computes the
cancel reserve from that funded transaction: its actual fee, as `walletcreatefundedpsbt` set it
(change dropped into the fee included), and its size, which is `analyzepsbt`'s estimate of the
signed vsize less one byte for each coin. A smaller size asks a higher fee rate of the cancel, so
the bound is conservative. Over the cap, it refuses before `walletprocesspsbt`, and the service
pages `cancel_reserve` for that withdrawal. After signing, the exact check on the signed fee stays.
Round 3's estimate from the terms alone (2 sat/vB over 68 vB a coin plus 73) is gone: a P2TR
destination or change dropped into the fee made it too low.

**A reused cancel authorization is checked first** (review round 2, H3; round 3, K1). Only the
newest authorization of the withdrawal is a candidate, and only if it is a live cancel never
prepared: the writer prepares only the newest. It is reused while every one of its coins is still
unspent in the chain, so `plan_cancel` over its own coins keeps them all. A node error in that check
ends the pass, and nothing is authorized. Only the check's own answer that a coin is spent in the
chain leads to a fresh cancel. That answer is fewer coins kept, or the refusal that every coin is
spent. When a coin has been spent elsewhere, the service authorizes a fresh cancel, one past the newest authorization, over the coins of the live
attempts that are still unspent. The writer takes it because it shares a coin with every earlier
authorization. The fee cap, `testmempoolaccept` and the verified-run gate apply as to any cancel.
Under section 11 a coin spent outside the journal is a stranger's spend, so the leg it belonged to
is dead with a stranger as spender. The fresh cancel then kills the attempts that could still pay,
and the withdrawal pages `stranger_spend` and keeps its hold. It is not refunded (test S15).

**A cancel that does not confirm pages `cancel_stuck`** (review round 2, H4; round 3, K3). The
age of a journaled cancel in the mempool is the tip's height less the height at which it entered
the node's mempool (`getmempoolentry` `height`). That is the node's own record, so a restart of the
service does not reset it. At 6 blocks or more it pages `cancel_stuck`, naming its attempt, txid,
fee and age. A cancel whose broadcast was recorded but which is in neither the node's mempool nor a
block pages `cancel_stuck` at once, saying it is not in the mempool. The pass also broadcasts it
again. A cancel never yet broadcast, waiting for the verified run, does not page. This PR has no
replacement cancel (a custody issue, to settle before any transfer beyond the owner's own first
ones). **What the operator does on `cancel_stuck`:**
1. Check the node's mempool and the fee market. The age is the node's own mempool entry, so a
   restart of the node, or an eviction and the service's broadcast again, starts it again.
2. If the cancel is in the mempool and its fee is merely low, wait. The hold is safe, and a payment
   that confirms instead completes the withdrawal once.
3. If the cancel was evicted, the service broadcasts it again each pass (`NotSent`). If the node
   keeps refusing it, or it will not confirm within the owner's patience, escalate to the owner.
   Raising the cap does not re-plan a journaled cancel, and freeing the hold needs the replacement
   cancel feature or a code change.

**A writer refusal of the cancel ends one withdrawal, not the pass** (review round 2, H5). A 409
`refused` answer to the cancel's `authorize` or `prepared` pages `cancel_blocked` with the
exchange's (shaped) reason, and the pass goes on to the next withdrawal, as a reserve refusal does.
Any other error still ends the pass.

**One chain view for the normal path's failure** (review round 2, H1). On the normal path the
legs' spenders are read before the pass's second read of the pinned tip, as on the ambiguous path.
A tip that moved between the reads discards the whole decision, and the next pass starts over
(test S14).

Custody broadcasts no bytes but a cancel's while ambiguous (PR #33's rule, with the one exception
1zzc names). `cancel_blocked` repeats each pass with the numbers until the owner raises the cap
for that cancel (001zs item 7), the competitor confirms (then the `Dead` rows apply) or it leaves
the mempools.

**Known limits (follow-ups, not fixed here).**
- A journaled cancel is never replaced or fee-bumped when the mempool moves under it: it pages
  `cancel_stuck` after 6 blocks (H4), and the replacement cancel is a separate custody issue.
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
| A5 | `a_cancel_over_many_coins_pays_a_fee_rate_above_the_send_it_replaces` (review round 2, H2): the spike's case 3, a send of 2,000 sat in the mempool and a cancel over it and 30 more coins; `cancel_reserve` is above the 5,000 sat cap, and the cancel signed with no cap is taken by `testmempoolaccept` |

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
| S8 also (H7) | the cancel's inputs are coin A and the house coin X |
| S5 also (H8) | four passes of one service page no `refused` deposits step |
| S14 (H1) | `a_tip_that_moves_between_the_leg_read_and_the_failure_writes_no_failure_that_pass`: S9's journey to the reversal, the cancel final again; a block is mined while the leg's `scanblocks` is held; that pass writes no failure, a later one does |
| S15 (H3) | `a_stale_reused_cancel_authorization_gives_way_to_a_fresh_one`: UnpreparedBump, a cut at `Point::Authorized`, then a stranger spends coin X and it confirms; a new service authorizes cancel 4 over coin A only, broadcasts it, and it is final; the send is dead; the withdrawal pages `stranger_spend` and the hold stays |
| S16 (H4) | `a_cancel_unconfirmed_for_6_blocks_pages_cancel_stuck`: the cancel in the mempool, 6 empty blocks; page `cancel_stuck` naming its fee |
| S18 (K1) | `a_node_error_at_the_reuse_check_authorizes_nothing`: SentNamedElsewhere, a cut at `Point::Authorized`; in a new service the reuse check's `gettxout` is dropped at the node RPC proxy; that pass authorizes nothing, and a later one prepares cancel 2 |
| S19 (K1) | `two_cancel_authorizations_prepare_the_newest`: UnpreparedBump, a cut after cancel 3's authorization, a stranger's spend of coin X, a cut after the fresh cancel 4's authorization; the next service prepares cancel 4 and authorizes nothing more |
| S20 (K2) | `a_send_over_the_reserve_is_refused_before_the_wallet_signs` (test journal, 500 sat cap, through the node RPC proxy): page `cancel_reserve`; no `walletprocesspsbt` reaches the node |
| A6 (round 4) | `a_send_to_a_taproot_address_over_the_reserve_is_refused_before_the_wallet_signs`: a one-coin send to a P2TR address under a cap of the old estimate plus 8 sat; `sign_reserving` refuses; no `walletprocesspsbt` reaches the node |
| A7 (round 4) | `a_send_with_its_change_in_the_fee_over_the_reserve_is_refused_before_the_wallet_signs`: a send of 99,550 sat from a 100,000 sat coin, its dust change dropped into the fee, under a 700 sat cap; refused before the wallet signs |
| S21 (K3) | `cancel_stuck_survives_a_restart_inside_the_interval`: 3 empty blocks, a new service, 3 more; page `cancel_stuck` |
| S17 (H5) | `a_writer_refusal_of_the_cancel_pages_and_ends_no_pass`: the journal's house record is not the wallet's house address, so the writer refuses the cancel's authorization; page `cancel_blocked`; no pass fails; nothing written |

S7, S12 and the S4 assertion pass on round 1's pre-rework code (`60662d4`: `test_accept`, the no
cap page and the confirmation wait were there already). They are red on `origin/main` and against
W2, W16 and W8, so the PR-level rule holds, but `080e9e9` is not their failing commit (review round
2, Opus P3-6).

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
| W17 | the cancel's coins from prepared attempts only (no authorized-coin extension) | S8 (its inputs), S9 |
| W18 | the cancel's fee from the absolute rule only | A5 |
| W19 | the normal path reads legs after the pinned-tip check | S14 |
| W20 | a reused cancel authorization is used whatever its coins | S15 |
| W21 | no `cancel_stuck` page | S16 |
| W22 | a writer refusal of the cancel ends the pass | S17 |
| W23 | a node error at the reuse check read as a spent coin | S18 |
| W24 | the first unprepared cancel authorization reused, not the newest | S19 |
| W25 | the reserve checked only after the wallet signs | S20 |
| W26 | the cancel's age counted from the service's first sighting | S21 |
| W27 | the reserve from round 3's estimate, not the funded transaction | A6, A7 |

Broadcasting the signed bytes in place of the journaled ones has no row: the service now refuses
unless they are the same bytes, so no test can tell the two apart.

## 6b. Review round 2 (Codex: REWORK, one P1 and three P2; independent reviewer: MERGE, eleven P3)

| Finding | Decision | Where |
|---|---|---|
| Codex P1 / Opus P3-4: the normal path mixes two chain views | Fixed (H1): legs read before the pinned-tip check | 4; S14, W19 |
| Codex P2: the reserve ignores the fee-rate rule | Fixed (H2): the cancel fee meets both rules; slice 19 must keep the reserve on pilot journals | 4; A5, W18 |
| Codex P2 / Opus P3-1: a stale reused cancel authorization wedges | Fixed (H3): reused only while its coins are unspent, otherwise a fresh cancel | 4; S15, W20 |
| Codex P2 / Opus P3-2: a journaled cancel can stay stuck | Page fixed (H4: `cancel_stuck`, with the operator's steps); replacement deferred to a custody issue | 4; S16, W21 |
| Opus P3-3: a writer 409 on the cancel ends the pass | Fixed (H5) | 4; S17, W22 |
| Opus P3-5: S8 does not prove the cancel covers X | Fixed (H7) | 6 |
| Opus P3-6: S7, S12 and the S4 assertion pass on pre-rework code | Recorded in section 6 | 6 |
| Opus P3-7: a leg in a block with 1 to 5 confirmations pages `cancel_blocked` each pass | Deferred: safe (nothing is written), noise only | |
| Opus P3-8: a reused authorization's destination comes from `house()`, not the journal | Deferred: the wallet's house label and the journaled house record are the same address wherever this service runs; if they ever differ, H5 now pages instead of ending the pass | |
| Opus P3-9: after a reversal, a stranger's final spend of every prepared attempt sends a new unauthorized send on a pilot journal | Deferred: older than this PR (3a-3's normal path); the writer refuses it; it wedges the withdrawal, not money | |
| Opus P3-10: a node error in `legs()` ends the pass | Deferred: availability only; an error is never read as dead | |
| Opus P3-11: `cancel_blocked` names only the prepared attempts' fees | Deferred: wording | |
| Codex P3: a cut at `Point::Recorded` can lose the refusal page | Rejected: nothing is lost. A refused cancel is `NotSent`, so the next pass broadcasts it again and pages the refusal again; a refused send pages again at the next block (`retry`) | |
| Opus 9: the deposits page `409 refused: reason withheld` | The rig, not the service: the fixture put the deposits cursor at the tip, and the service's next cursor is `tip - 5`, so every pass from the second posted a lower cursor ("a cursor below the rail's last"). Fixed in the fixture (H8). The reason was withheld only because it contains an apostrophe (`shaped`), left alone here | 6 |

## 6c. Review round 3 (Codex: REWORK, three P2; independent reviewer: MERGE, one liveness defect and nine notes)

| Finding | Decision | Where |
|---|---|---|
| Opus F1 / Codex P2: the reuse rule takes the first authorization, and a node error counts as stale | Fixed (K1) | 4; S18, S19, W23, W24 |
| Codex P2: a send is signed before its reserve is checked | Fixed (K2): reserve from the planned terms, before the signer | 4; S20, W25 |
| Codex P2 / Opus F2: `cancel_stuck` resets on a restart | Fixed (K3): age from the node's mempool entry; a cancel missing from the mempool pages at once | 4; S21, W26 |
| Codex P3: the H6 rejection is not universal | Accepted as a limit: a cut at `Point::Recorded` loses one `refused` page only when the cancel then becomes final (the failure path follows) or dead (a completion or `stranger_spend` follows). The condition it reported is then over, so nothing depends on the lost page | |
| Opus F3: the size estimate assumes P2WPKH | Recorded in section 4; a mismatch is refused by `testmempoolaccept`, never journaled | 4 |
| Opus F4: the trait's `cancel()` pays the absolute rule only | Recorded as a slice 19 requirement: use `plan_cancel` and `sign`, never `cancel()` | 4 |
| Opus F5: a stale authorization plus a reorganisation can leave a fresh cancel sharing no coin with it | Limit: the writer refuses it and H5 pages each pass; it needs two stranger spends and a reorganisation | |
| Opus F6: S15's hold has no exit in today's exchange (`not_paid` refused, a stranger spender never relates) | For the owner: the customer is provably unpaid and the coins are back at the house, but releasing the hold needs an operator or recovery route the exchange does not have. Decide it before outside customers | |
| Opus F7: S8's H7 assertion is green on round 1 code; A5's first assertion holds under W18 | Recorded: S8 is red against W17 and A5 against W18 through its `testmempoolaccept` assertion | 6 |
| Opus F8: the "extra byte" wording | Fixed in section 4 | 4 |
| Opus F9: `cancel_stuck` pages every pass once due | Limit: noise only | |
| Found in the round 3 gates run: S4's restart passed 30 s under the full binary's load at 5 s seals | Rig: 15 s seals (section 7b) | 7b |

## 6d. Review round 4 (Codex: REWORK, two P2; independent reviewer: MERGE)

| Finding | Decision | Where |
|---|---|---|
| Codex P2 / Opus follow-up: the pre-sign reserve can underestimate (P2TR destination, change dropped into the fee) | Fixed: `sign_reserving` checks the reserve on the funded transaction before `walletprocesspsbt` | 4; A6, A7, W27 |
| Codex P2: a coin absent from the chain's coin set (a reorganisation that removed its creation, or a lagging node) is read as spent, so a fresh cancel over fewer coins can be authorized | Recorded, not built (custody issue 40). The writer still makes every cancel share a coin with every authorization, so it is never a double outcome. The follow-up: require a confirmed spender before reading a coin as spent | |
| Opus: the rig's backlog is a test artefact | Recorded in 7b. Follow-up: take a snapshot after the fixture's backlog, so the test world can seal at production's interval | 7b |
| Spec wording: "a fifth of a record"; the `cancel_stuck` age resets | Fixed in 7b and section 4 | 4, 7b |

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

**Fix, in the rig only.** No bound is widened and nothing is retried. The pilot world first ran at
`FBX_SEAL_INTERVAL_MS=5000`, as fbx-exchange's own mainnet page check runs a journal launched
more than a day back (`check/page_e2e.py`, `MAINNET_SEAL_INTERVAL_MS = "5000"`,
`MAINNET_HOURS_BACK = 29`). In review round 3's gates run the whole withdrawals binary still failed
one restart (S4, "the call was abandoned at its bound"): about 18,000 records, with every pilot
world of the binary sharing the server. It now runs at 15,000 ms, about 6,000 records, a fifteenth
of the 1 s count. 15 s divides an hour, as the writer requires. The 30 s is the rig's own wait
(`until_serving`), not the exchange's start bound. The backlog is an artefact of a journal dated
about 25 h back. Its launch moves from 26 h to 24 h 56 min back, the 24 h delay plus a
minute's margin before the authorization 40 minutes ago. Each second of launch age now costs a
fifteenth of a record.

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
