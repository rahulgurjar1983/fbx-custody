# Spec 3a-2: the Bitcoin node backend's write side

Status: draft 5, approved by Rahul on 2026-11-08, after review rounds 1 to 4 (`spec3a-2-review-1.md` to
`-4.md`: 5, 6, 4 and 1 findings, all taken). Round 4 was the tier-A cap, so its one fix comes to
Rahul without a fifth round. Slice 2 of spec 3 phase 3a (fbx-custody `specs/003-testnet-custody.md`). It follows
3a-1 (fbx-custody #1, merged). Risk tier A. Bitcoin Core picks coins and bumps fees; we do not
(Rahul, 2026-11-08: "are we reinventing the wheel?").

## What it adds

The write half of the `Custody` interface for one Bitcoin rail: `prepare`, `cancel`, `bump`,
`broadcast`, `status`, `relock` and `attempts_final`, on the 3a-1 descriptor wallet.

## Every transaction is an attempt

A bump and a cancel are **attempts in their own right**: each takes the next attempt number of its
withdrawal, is signed, and is journaled as `withdrawal_prepared {id, attempt, tx, fee, kind}`
(`kind` is `send`, `bump` or `cancel`) before any broadcast. So:
- a restart re-broadcasts whichever attempts the journal holds, the bump and the cancel included,
  never a transaction it signs again;
- "cancel every live attempt" and `attempts_final` see bumps and cancels like any attempt;
- a bump or cancel that becomes final is a final attempt of that withdrawal: a final bump pays the
  user (it completes the withdrawal); a final cancel pays the house (it proves the others dead).

This changes spec 3's `withdrawal_prepared` (it gains `kind`) and is recorded for the format that
brings spec 3's record kinds.

## Dead, and when it stops being true

- An attempt is `Dead` once **any** of its inputs is gone for good: spent by a final transaction
  that is not the attempt, or made by a transaction that is itself dead by this same rule (its
  block left the chain and one of its own inputs is spent by a final other transaction). A
  transaction needs all its inputs, so it can never confirm while that stands. The walk up a dead
  input's makers stops at the first coin that is unspent or final, and the attempt's coins were
  final when it was prepared, so the walk is short.
- The proof is every such spender, an ancestor's included: `Dead {spenders: [(txid, block hash,
  height)]}`. A spender with
  fewer than 6 confirmations, or in the mempool, proves nothing: the attempt is `InFlight` or
  `NotSent`, never `Dead`.
- **A verdict can be undone.** A spender's block can leave the chain. The custody service watches
  the blocks in every `Dead` proof it has used, as it watches dispositions (`in_chain`, the same
  window), including for withdrawals already `failed`. When a watched block leaves, the service
  runs `status` on the attempt again; the attempt is live again only if no spender in its proof,
  an ancestor's included, is still final (two spenders can each kill it alone).
- For a failed withdrawal that comes back to life, the exchange records that the failure is
  reversed: the hold is taken back from the account (a negative balance freezes it and pages), and
  the withdrawal is `in flight` again until an attempt or a cancel is final once more. A withdrawal
  can fail and be reversed more than once, so `withdrawal_failed` is keyed by `(id, occurrence)`
  and carries its proof's blocks, and `withdrawal_failure_reversed {id, occurrence}` names the
  failure it reverses. Spec 3 already plans this record for Tron in 3c.

## How

| Method | How |
|---|---|
| `prepare(id, attempt, to, amount, live)` | First `relock(live)`: the node's locks become exactly the inputs of the journal's live attempts, which the custody service passes (a node can restart under a running service and forget its locks, and a crash between lock and journal can strand a lock). Then `walletcreatefundedpsbt` with `minconf: 6` and `include_unsafe: false`, so it spends only final coins, never a live attempt's change at any depth; RBF on, change to the rail's house address, `lockUnspents: true`; then `walletprocesspsbt` and `finalizepsbt`. Not sent. A failure after the lock unlocks those coins. Returns `Signed {kind: send, tx, txid, inputs, fee, change}`, where `fee` is the inputs' total minus the outputs' total, read from the decoded transaction, and `change` is Core's change position, kept in the journal |
| `bump(attempt, next)` | `psbtbumpfee` with `original_change_index` set to the attempt's journaled `change` (the bumped transaction's change is found again by its script, as Core may reorder outputs, and a bump that changes any other output is refused), so only change pays the higher fee, at the attempt's own rate plus `FEE_RATE` (so a bump can itself be bumped); refused if Core would add an input, so a bump keeps exactly the attempt's inputs. Signed and finalized, not sent. `Signed {kind: bump, ...}` under attempt number `next` |
| `cancel(attempts, next)` | Refuses if any attempt is `Final` (the withdrawal has paid), unless every attempt whose coins a confirmed transaction already spent is `Dead`, and if a dead attempt's spender pays its payee (a bump that paid, named or not). A cancel cannot replace such an attempt, so it may not claim to. Otherwise spends every input that any live attempt of the withdrawal uses and that is still unspent, to the house address, at a fee above each one it replaces by the BIP 125 minimum. Signed, not sent. `Signed {kind: cancel, ...}` under `next` |
| `relock(live)` | Makes the node's locks exactly `live` (the inputs of every journaled attempt that is neither final nor dead): unlocks any other locked coin (`listlockunspent`), locks the missing ones. Core's locks live in memory only, so `prepare` calls it every time |
| `broadcast(signed)` | `sendrawtransaction`. Taken, or `-27` (already in a block): `Broadcast`. `-25` or `-26`: `Refused {code, reason}`. Transport failure or timeout: `Unknown`. The service resolves every `Refused` and `Unknown` with `status` before it retries or gives up, so a refusal never loops |
| `status(signed)` | Read from the node, not the wallet: the node runs with `-txindex` (the backend refuses to start without it, and `status` refuses while the index is catching up), so `getrawtransaction` places any transaction, the attempt and every maker, ours or not. In a block with 6+ confirmations: `Final {txid, block, height, network_fee}`. In a block with 1-5: `InFlight {txid, confirmations}` (too deep to bump). In the mempool: `InFlight {txid, confirmations: 0}` (bumpable). Neither: `Dead {spenders}` if any input is gone for good (above), else `NotSent`. The walk keeps a visited set and a block cache, and past 256 coins it stops with an error, never a guessed `NotSent`. A spender is found by outpoint from the node, not the wallet, because a dead maker's inputs were never the wallet's: a scan of the blocks from the coin's own height (placed through the index) to the tip (`getblock` with verbosity 2), one block cache per `status`, each spender listed once. A maker off the chain is walked to its own inputs; a coin the node cannot place is an error |
| `attempts_final(signed...)` | `status` of every journaled attempt of a withdrawal (sends, bumps and cancels), passed by the custody service from the journal; every `Final` one. Two final paying attempts mean the withdrawal paid twice |

The interface takes the signed attempts from the journal, not an id the backend would have to
remember, so the journal stays the only durable store.

## Tests first (regtest, Bitcoin Core 30.2)

| Claim | Test |
|---|---|
| A prepared attempt is not on the network until broadcast; then in flight with 0, then 1-5 confirmations; then final at 6 | `prepare_does_not_send` |
| A second withdrawal never spends the first's coins, nor its change at 0, 2 or 5 confirmations (5 is the deepest a live attempt can be) | `prepare_locks_its_inputs`, `prepare_never_spends_a_live_attempts_change` |
| After a restart of the node alone, under a running backend, the next `prepare` still leaves a prepared attempt's coins alone, and a lock the journal does not know is released | `a_node_restart_keeps_the_locks_the_journal_names` |
| A `prepare` that fails after locking leaves its coins unlocked at once (`listlockunspent` read right after the failure, before any other call), and the next `prepare` can spend them | `failed_prepare_unlocks` |
| `Signed.fee` is the transaction's real fee, and change goes to the house address | `prepare_reports_its_fee_and_change` |
| The same bytes broadcast twice is `Broadcast`; broadcast again after they are final is `Broadcast` too | `rebroadcast_is_idempotent`, `rebroadcast_after_final_is_broadcast` |
| A broadcast whose inputs are spent by a final transaction is `Refused`, and `status` then says `Dead` | `refused_after_final_is_dead` |
| A bump keeps exactly the attempt's inputs, takes the next attempt number, and the original is not `Dead` while the bump is unconfirmed, then `Dead` once it is final | `bump_keeps_inputs_and_kills_only_when_final` |
| A cancel spends exactly the live attempts' inputs to the house; the attempts are `Dead` only once it is final; broadcasting an attempt afterwards is `Refused` | `cancel_kills_only_when_final` |
| An attempt whose inputs a 0-conf or a 5-conf transaction spends is not `Dead` | `an_unconfirmed_conflict_is_not_death` |
| A final spend of one input of two makes the attempt `Dead` | `one_spent_input_is_death` |
| An attempt never broadcast with its inputs unspent is `NotSent` | `never_broadcast_is_not_dead` |
| A `Dead` verdict whose only spender's block is replaced becomes live again | `a_replaced_spender_revives_the_attempt` |
| An attempt killed by two spenders stays `Dead` when one of their blocks is replaced | `one_of_two_spenders_replaced_stays_dead` |
| A spender whose block is replaced but which is mined again in the new chain keeps the attempt `Dead` | `a_reincluded_spender_keeps_the_attempt_dead` |
| An attempt whose input's maker leaves the chain and is killed by a final conflicting spend is `Dead`, with that spend in its proof, and a `cancel` of it is not needed to fail it | `a_dead_makers_coin_makes_the_attempt_dead` |
| The same when the maker was a deposit from another wallet and the conflicting spend is that wallet's: the spend is found by outpoint and the withdrawal can fail | `an_outside_makers_double_spend_is_found` |
| A restart re-broadcasts the journaled bump and the journaled cancel, byte for byte | `restart_rebroadcasts_the_bump_and_the_cancel` |
| Two final paying attempts of one withdrawal, made from two sets of coins, are both reported | `attempts_final_finds_both` |
| A final attempt whose block is replaced is `InFlight` or `NotSent` again, never `Final` | `a_replaced_final_attempt_is_not_final` |

The exchange-side records (`kind`, a failure keyed by occurrence and its reversal, including fail,
reverse, fail, reverse) are tested with the records in the format that brings spec 3's kinds.

## Changes to spec 3

This slice amends spec 3 ("The `Custody` interface" and "Records"), and the amendments go into
`specs/003-testnet-custody.md` with this slice:
- `Dead` on Bitcoin: **any** input spent by a final other transaction (spec 3 said every input),
  since a transaction needs all its inputs.
- `cancel`, `bump`, `status` and `attempts_final` take the signed attempts from the journal rather
  than a withdrawal id, and `prepare` takes the live attempts' inputs, so the backend remembers
  nothing.
- `withdrawal_prepared` gains `kind`; `withdrawal_failed` is keyed by `(id, occurrence)` and
  carries its proof's blocks; `withdrawal_failure_reversed {id, occurrence}` is new.

## Open

- The fee rate on testnet4 (a setting; certification chooses it).
- One house address per rail for change and cancels (as here), or a rotating one.

## Verify

| Command | Expected |
|---|---|
| `eval "$(check/bitcoind.sh)" && cargo test --locked --workspace` | `10 passed` in `read`, `33 passed` in `write` |
