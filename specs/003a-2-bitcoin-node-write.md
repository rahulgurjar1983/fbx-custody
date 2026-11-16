# Spec 3a-2: the Bitcoin node backend's write side

Status: draft 5, approved by Rahul on 2026-11-08, after review rounds 1 to 4 (`spec3a-2-review-1.md` to
`-4.md`: 5, 6, 4 and 1 findings, all taken). Round 4 was the tier-A cap, so its one fix comes to
Rahul without a fifth round. Slice 2 of spec 3 phase 3a (fbx-custody `specs/003-testnet-custody.md`). It follows
3a-1 (fbx-custody #1, merged). Risk tier A. Bitcoin Core picks coins and bumps fees; we do not
(Rahul, 2026-11-08: "are we reinventing the wheel?"). Draft 6, 2026-11-17: the node runs pruned,
with block filters and no transaction index (section "The node: pruned, with block filters").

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

## The node: pruned, with block filters

The pilot's node is pruned (spec 1p decision 15: `prune=150000`, `blockfilterindex=1`). Bitcoin Core
30.2 refuses `-prune` with `-txindex`: "Prune mode is incompatible with -txindex" (measured
2026-11-17). So the backend needs no transaction index. It needs `-blockfilterindex`, the BIP 158
basic filters. A block's filter holds every script the block pays and every script its inputs spend,
so `scanblocks` names the blocks that touch a coin's script (measured: a spend found by the spent
coin's script alone). The rules:
- `connect` refuses a node without the filter index: `getindexinfo` has no `basic block filter
  index`. `status` and `spenders` refuse while it is catching up (`synced` false).
- The backend refuses a wallet born below `pruneheight`: at `connect`, and again at the start of
  every read of the next rule, so a process that runs for months refuses once pruning comes near.
  Bitcoin Core's own rescan of a wallet starts at the first block whose running maximum time
  (`GetBlockTimeMax`) is at or after the wallet's `birthtime` less two hours (`TIMESTAMP_WINDOW`).
  The backend does not walk the headers to find that block. It reads the newest pruned block, at
  height `pruneheight` - 1. It refuses when that block's time is at or after `birthtime` less two
  hours less a margin of a day (`BIRTH_MARGIN`, 86,400 s), and when the wallet has no `birthtime`.
  The margin covers block times out of order. A block's time is above the median of the 11 before
  it and at most two hours ahead of the clock of the node that takes it, so an older block's time
  is above a newer one's by a few hours in practice, not a day. The margin is not a proof; the
  operating guard stays the custody service's page and pause about a month before `pruneheight`
  comes near (spec 3a-3, section 3). Core lowers `birthtime` to the time of any earlier
  transaction the wallet takes (measured 2026-11-17: a wallet made at T + 3 days and paid in a block
  at T shows `birthtime` T). So every block of the wallet's own transactions is at or after its
  birth, and is kept.
- `status`, `attempts_final`, `spenders` and `origin` each read under one chain view. A read
  records `getbestblockhash` first, with its height, and checks it again at its end, before it
  gives any answer: `NotSent`, `Dead`, `Final`, a spender list or an origin. If the tip moved, the
  read is thrown away and made again, at most `VIEW_TRIES` (3) times; then it is an error, never a
  verdict. Inside a read the final blocks are those 6 or more deep under the pinned tip, and each
  block `scanblocks` names is checked in the chain (`getblockheader`, confirmations 1 or more)
  before its transactions count. This closes the race between the wallet read and the mempool read
  of `status` when the attempt is mined. Its inclusion in a block connects a block, which moves the
  tip, and the pin catches that; a different block at the same height moves it too, since the hash
  changes. Eviction, expiry and replacement can take a transaction out of the mempool with no tip
  change. Then `NotSent` is the node's honest current view: the attempt is in no block and not in
  the mempool, and the final-spender walk reads chain state only, so no such departure gives a
  false `Dead` or `Final`. The one way back to the same tip is `invalidateblock` then
  `reconsiderblock`, which the runbook forbids on the service's node (spec 3a-3 section 10, for the
  owner point 12).
- `origin` refuses a deposit whose block is not in the chain under its pinned tip
  (`getblockheader`): an `Origin` error, never the inputs of a block that left the chain.
- `scanblocks` runs in chunks of `SCAN_CHUNK` (1,000) blocks, each its own call with start and stop
  heights, each under the 10 s `RPC_BOUND`. Core runs one scan at a time, so one lock per node URL,
  shared by the whole process, lets one chunk run at a time. A chunk runs in a task of its own that
  holds the lock, so a caller that gives up stops nothing. When a chunk's call ends without an
  answer (a timeout, or a dropped answer), Core may still be scanning. So the task, still holding
  the lock, sends `scanblocks abort`, then `scanblocks status`, and releases the lock only once
  `status` shows no scan. Until then the node URL stays unsettled: the next chunk first aborts and
  confirms again, and is an error if that fails. The backend aborts only after its own chunk ended
  so. While it holds the lock it starts no other scan, and the service's node runs no other
  client's scans. "Scan already in progress" on a chunk's start is so another client's scan, or a
  late request of this process's own (below): an error either way, and the backend does not abort
  it. A timeout, a dropped answer, "Scan already in progress"
  and a chunk whose `completed` is false (Core's answer for an aborted scan) are each an error,
  never an empty set of spenders. The bound that remains: a `start` or an `abort` whose call ended
  without an answer can still reach Core after the settling `status`, and so start a scan, or stop
  a later one, out of order. A later chunk can then meet "Scan already in progress" or `completed:
  false`, which is an error the read's caller retries, never a verdict. Core's RPC carries no
  request id that would let the backend tell such a late request apart, so this costs availability
  only. Measured on 30.2 (2026-11-17): `scanblocks status` with no scan
  answers null, and with one running `{"progress": 0, "current_height": 0}`; a second `start`
  while one runs is -8 "Scan already in progress, use action "abort" or "status""; `abort` answers
  `true` when it stopped a scan, whose own answer is then `completed: false`, and `false` when none
  ran. The chunk size is a first guess. It is measured on the pilot's node before launch, once its
  sync is done (Rahul measures it); a chunk that passes `RPC_BOUND` there means a smaller one.
- Without the index, `getrawtransaction` places a transaction only in the mempool, or in a block it
  is told. Measured on 30.2: without a block, a confirmed transaction is -5 "No such mempool
  transaction". With its block it answers, with `prevout` at verbosity 2, also for a block off the
  chain (`in_active_chain` false), while the block is kept.
- A block the backend needs that is pruned is an error. Core answers -1 "Block not available"
  (`getrawtransaction`) or "Block not available (pruned data)" (`getblock`). It is never read as
  "not sent", "not spent" or "dead".
- The page and pause about a month before `pruneheight` reaches the birth height (the operating
  rule for the pilot's node) is the custody service's (spec 3a-3, section 3).

## How

| Method | How |
|---|---|
| `prepare(id, attempt, to, amount, live)` | First `relock(live)`: the node's locks become exactly the inputs of the journal's live attempts, which the custody service passes (a node can restart under a running service and forget its locks, and a crash between lock and journal can strand a lock). Then `walletcreatefundedpsbt` with `minconf: 6` and `include_unsafe: false`, so it spends only final coins, never a live attempt's change at any depth; RBF on, change to the rail's house address, `lockUnspents: true`; then `walletprocesspsbt` and `finalizepsbt`. Not sent. A failure after the lock unlocks those coins. Returns `Signed {kind: send, tx, txid, inputs, fee, change}`, where `fee` is the inputs' total minus the outputs' total, read from the decoded transaction, and `change` is Core's change position, kept in the journal |
| `bump(attempt, next)` | `psbtbumpfee` with `original_change_index` set to the attempt's journaled `change` (the bumped transaction's change is found again by its script, as Core may reorder outputs, and a bump that changes any other output is refused), so only change pays the higher fee, at the attempt's own rate plus `FEE_RATE` (so a bump can itself be bumped); refused if Core would add an input, so a bump keeps exactly the attempt's inputs. Signed and finalized, not sent. `Signed {kind: bump, ...}` under attempt number `next` |
| `cancel(attempts, next)` | Refuses if any attempt is `Final` (the withdrawal has paid), unless every attempt whose coins a confirmed transaction already spent is `Dead`, and if a dead attempt's spender pays its payee (a bump that paid, named or not). A cancel cannot replace such an attempt, so it may not claim to. Otherwise spends every input that any live attempt of the withdrawal uses and that is still unspent, to the house address, at a fee above each one it replaces by the BIP 125 minimum. Signed, not sent. `Signed {kind: cancel, ...}` under `next` |
| `relock(live)` | Makes the node's locks exactly `live` (the inputs of every journaled attempt that is neither final nor dead): unlocks any other locked coin (`listlockunspent`), locks the missing ones. Core's locks live in memory only, so `prepare` calls it every time |
| `broadcast(signed)` | `sendrawtransaction`. Taken, or `-27` (already in a block): `Broadcast`. `-25` or `-26`: `Refused {code, reason}`. Transport failure or timeout: `Unknown`. The service resolves every `Refused` and `Unknown` with `status` before it retries or gives up, so a refusal never loops |
| `status(signed)` | Read from the node; the wallet only says where to look (section "The node: pruned, with block filters"). The attempt is read in the block the wallet's `gettransaction` names, with `getrawtransaction(txid, 1, block)`, which gives its confirmations; without one, `getrawmempool` says if it waits there. In a block with 6+ confirmations: `Final {txid, block, height, network_fee}`. In a block with 1-5: `InFlight {txid, confirmations}` (too deep to bump). In the mempool: `InFlight {txid, confirmations: 0}` (bumpable). Neither: `Dead {spenders}` if any input is gone for good (above), else `NotSent`. Each coin of the walk: a coin `gettxout` shows unspent in the chain (the mempool aside) has no final spender, and no block is read for it. Otherwise its maker is placed. A wallet transaction is placed by the block `gettransaction` names, if `getblockheader` shows that block in the chain. One in the mempool is read by `getrawtransaction` without a block. Any other is looked for in the node's other branches (`getchaintips`: the `valid-fork` and `invalid` ones, however deep they fork, each block read with `getblock` at verbosity 1). There `getrawtransaction` at verbosity 2 gives each input's previous script and height, from the block's undo data. For a maker in the chain, the coin's spender is found by outpoint, from the node, not the wallet: `scanblocks` with the coin's script (`raw(hex)`), in chunks, from the maker's height to the last final block under the pinned tip, then `getblock` at verbosity 2 of each block it names that is still in the chain. There is one block cache per `status`, and each spender is listed once. A maker in the mempool or off the chain is walked to its own inputs. Those of a maker off the chain are looked for above the branch's fork. Below the fork the chain and the branch are one, and the branch spent the input after it. So an input made at or below the fork has its maker in the chain. One made above it has its maker found by the same scan of its script, by txid, or else placed as any maker is. The walk keeps a visited set, and past 256 coins it stops with an error, never a guessed `NotSent`. A coin the node cannot place, and a block the walk needs that is pruned, are errors |
| `attempts_final(signed...)` | `status` of every journaled attempt of a withdrawal (sends, bumps and cancels), passed by the custody service from the journal; every `Final` one. Two final paying attempts mean the withdrawal paid twice |

The interface takes the signed attempts from the journal, not an id the backend would have to
remember, so the journal stays the only durable store.

## Tests first (regtest, Bitcoin Core 30.2)

Every test runs on a pruned node with `-blockfilterindex` and no `-txindex`. The node runs
`-prune=550 -fastprune`: its small block files let `pruneblockchain` prune on regtest.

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
| A double spend of the input of an outside maker's own outside maker, both of which leave the chain, is found, and the attempt is `Dead` with it as its proof | `a_double_spend_two_makers_up_is_found` |
| The backend refuses a node without `-blockfilterindex` | `a_node_without_a_block_filter_index_is_refused` |
| The backend refuses a wallet born before the node's pruned blocks, the node's time set by `setmocktime` so the pruned blocks' times are known | `a_wallet_born_before_the_pruned_blocks_is_refused` |
| Once a block `status` needs is pruned, `status` is an error naming the call and Core's "Block not available", never `NotSent` and never `Dead`: a final attempt's own block (`getrawtransaction`), and the maker's block of a coin a final conflict spent (`getblock`). The birth check refuses such a read first, so the test prunes while the read waits at the node RPC proxy: the call held, the blocks pruned, the call released, after the check passed | `a_pruned_block_is_an_error_never_a_verdict` |
| A never-broadcast attempt whose coins are unspent is `NotSent` with their blocks pruned: the UTXO set says so, not a missing block (pruned while `gettxout` waits at the proxy) | `an_unspent_coin_needs_no_block` |
| A backend connected before its wallet's blocks were pruned refuses its next `status`, the node's time set by `setmocktime` | `a_backend_refuses_once_its_wallets_blocks_are_pruned` |
| With block times set by `setmocktime`, a wallet born less than two hours and a day after the newest pruned block's time is refused, and one born more is taken. A pruned block whose time is later than the newest pruned block's (times out of order) is inside the margin: the wallet born two hours after it is refused | `the_birth_check_keeps_a_day_of_margin`, `a_pruned_block_out_of_time_order_is_inside_the_margin` |
| A block mined between the wallet read and the mempool read of `status` (the node RPC proxy holds `getrawmempool`, the test mines, then releases it) gives `InFlight` with 1 confirmation, never `NotSent` | `a_send_mined_during_status_is_not_reported_not_sent` |
| A final conflict's block replaced while `status` reads it (the proxy holds `getblock`) gives no `Dead`: the read is made again, and the attempt is `NotSent` | `a_reorg_during_a_scan_gives_no_false_dead` |
| A tip that moves during each of `VIEW_TRIES` reads (the proxy lets one `getrawmempool` through per block mined) is an error, never a verdict | `a_chain_that_keeps_moving_is_an_error_not_a_verdict` |
| A spender in the last of several `SCAN_CHUNK` chunks is found, with one `scanblocks` call per chunk; the last chunk dropped unanswered (by the proxy) is an error, never an empty set | `a_scan_in_chunks_finds_a_spender_in_the_last_chunk`, `a_dropped_scan_chunk_is_an_error` |
| After a dropped chunk the backend sends `scanblocks abort` and then `scanblocks status` before it lets the next scan start, and the next read finds the spender | `a_dropped_scan_chunk_is_aborted_before_the_next_read` |
| A `scanblocks` answer with `completed` false is an error, never an empty set (the proxy marks one real answer incomplete, as Core marks an aborted scan's: a scan of 1,000 regtest blocks ends too fast to abort on cue) | `an_incomplete_scan_is_an_error` |
| A different block at the same height that replaces the tip while `status` reads (the proxy holds the read's closing `getbestblockhash`; the test invalidates the tip and mines another) makes the read run again: no verdict from the old view | `a_same_height_reorg_during_a_read_is_read_again` |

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
| `eval "$(check/bitcoind.sh)" && cargo test --locked --workspace` `test result: ok` for `read` and `write`, on the pruned node |
