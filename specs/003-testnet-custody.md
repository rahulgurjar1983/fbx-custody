# Spec 3: deposits and withdrawals, testnet first

Draft 5, 2026-11-08, approved by Rahul on 2026-11-08 ("Agree on all test net proposals"). Rahul, 2026-11-07: build and certify deposits and withdrawals on testnets
before the custody provider's contract (BTC testnet4, Tron Nile USDT, Ethereum Sepolia), keep the
faucet, and concentrate on product features. It replaces the own-keys spec 3 draft (PR #14),
superseded by Rahul's 2026-11-05 decision: a custody provider behind our own `Custody` interface.
Reviews: `spec3-review-1.md` (12 findings), `spec3-review-2.md` (10), `spec3-review-3.md` (9),
`spec3-review-4.md` (6); "Changes" maps each to its fix. This spec is risk tier A: at most 4
review rounds, all used; draft 5 answers round 4 and goes to Rahul unreviewed.

## What a user can do

In certification, a user or a market maker can:

1. ask for a deposit address for an asset on a network: BTC on Bitcoin testnet4, or USDT on Tron
   Nile or Ethereum Sepolia;
2. send test coins there from their own wallet, taken from the public faucets;
3. see the deposit as pending, then credited once the network has finalised it;
4. trade the credited balance as any other;
5. withdraw to an address of their own, on a network of their choice, and see the withdrawal
   requested, sent (with its transaction id) and completed.

The faucet stays, and now draws on test coins the house really holds (see "The house").

## Existing tools

| Need | Tool | Decision |
|---|---|---|
| Custody in production | BitGo or Fireblocks, under contract before milestone 9 | **Provider behind our `Custody` interface** (Rahul, 2026-11-05). |
| Custody in certification | BitGo's test environment is self-serve and connects to the testnets of the assets BitGo supports (tbtc4; Sepolia as `sepeth`; Tron's `ttrx` appears in BitGo's libraries but is unconfirmed in the test environment) | **Use it if it covers all three rails**, so one backend runs in certification and production. Needs Rahul to open a BitGo test account. |
| Custody without a provider, and CI | Bitcoin Core 28+ (testnet4 and regtest, descriptor wallets, `invalidateblock`); Foundry `anvil` (`evm_snapshot`/`evm_revert`); TronBox `tronbox/tre` | **A `node` backend**: our own keys on worthless test coins, for CI against real chain software, and for certification on a rail the provider's test environment lacks. Production refuses it. |
| Test USDT on Ethereum | Tether publishes none on Sepolia | **Deploy our own `tUSDT`** (ERC-20, 6 decimals) with a capped public mint. |
| Test USDT on Tron | A Nile USDT test contract (`TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf`, to confirm on nile.tronscan.org) and the official Nile faucet | **Use it.** |

## Where the code lives

Rahul, 2026-11-06: custody and settlement go in their own repo.

- **fbx-custody** (new): the `Custody` interface, its backends (`node` now, `bitgo` next), and the
  custody service.
- **fbx-exchange**: the ledger side: record kinds, the withdrawal state machine, holds and limits,
  the house account, the API, and an internal API for the custody service. The exchange stays the
  only writer of its journal, and the journal is the only durable store: the custody service keeps
  nothing that matters anywhere else. Its cursors, every disposition's block hash and every
  signed attempt live in the journal; a backend's own index is a cache it can rebuild.

## Units

- **BTC balances move from lots to satoshis** (1 lot = 10,000 satoshis); order sizes stay in lots,
  and an order reserves `lots × 10,000` satoshis. This changes spec 1's units, balance records and
  engine. It lands in record format 1 itself (`specs/001a-record-format-1.md`, approved 2026-11-08),
  before 3a, so no journal ever holds BTC in lots; 3a's new record kinds are a later format.
- USDT stays in micro-USDT on every rail: 6 decimals on Tron and on our `tUSDT`.
- **Gas coins are ledger assets too**: ETH (in wei) on Sepolia and TRX (in sun) on Nile. Users
  never hold them; only the house does (below).
- The API takes and returns amounts as decimal strings in the asset's unit (`"0.00015"` BTC,
  `"12.5"` USDT), exact to a satoshi or a micro-USDT; anything finer is refused.

## Rails, pooling and the house

One asset on one network is a *rail*: `BTC/bitcoin-testnet4`, `USDT/tron-nile`,
`USDT/ethereum-sepolia` (regtest, anvil and TRE stand in for them in CI). An account's balance is
**pooled per asset**: USDT deposited on Tron and on Sepolia is one USDT balance, traded and
withdrawn on any USDT rail.

**The house** is a journal account per asset (BTC, USDT, ETH, TRX), beside a fee account per asset.
It holds the venue's own coins:

- Each rail has **house addresses**, journaled as `house_address {rail, asset, address}`. A final
  transfer to a house address is recorded only as `house_funded {rail, asset, identity, amount}`
  (from the deposit feed, keyed by identity), never as a deposit or suspense. The operator funds a
  rail this way (from a testnet faucet, or by minting `tUSDT`); gas is funded the same way.
- A faucet claim moves test coins from the house account to the user's account. A claim the house
  cannot cover is refused as `faucet_empty`, so every faucet balance is backed by coins on a rail.
- Every on-chain network fee (each send attempt and each bump) is journaled with the attempt and
  taken from the house account **of the coin that paid it**: BTC fees from the BTC house, Sepolia
  gas from the ETH house, Nile energy and bandwidth from the TRX house.

**Solvency** is per asset, gas coins included: everything all of an asset's rails hold must equal
everything the ledger owes in that asset: user balances (free, reserved by orders, held for
withdrawals), the asset's suspense, its fee account and its house account. A token that is none
of our assets (USDC sent to a USDT address) is **foreign inventory**: listed in every
reconciliation, in no asset's equation, and left for the operator. **Liquidity** is per rail: a withdrawal on a rail is sent only
while that rail holds enough; one that waits is shown as `waiting for liquidity`, and the operator
is paged to fund the rail.

In the local environment, which has no chains and no custody service, the faucet is not backed and
there is no reconciliation; production refuses the faucet (spec 1).

## The `Custody` interface

A backend implements, per rail:

- `address(account) -> Address`: the account's deposit address, the same one every time.
- `deposits(after: Cursor) -> (Vec<Deposit>, Cursor)`: transfers to the rail's addresses (deposit
  and house) that became final, in order. The cursor never passes one that is not yet final.
- `in_chain(block_hash) -> bool`: whether a block is still in the chain. The custody service calls
  it for **every** disposition and completed attempt in the journal whose block it has not yet
  seen buried past finality plus a day; there is no depth limit inside that window, and the window
  itself is a setting.
- `attempts_final(withdrawal_id) -> Vec<(attempt, txid, block)>`: every attempt of a withdrawal that
  is final, so an attempt that lands after another one completed is seen.
- `pending() -> Vec<Deposit>`: deposits seen but not final, for display only.
- A `Deposit` carries its **identity** `(network, txid, token contract, to, amount, k)` (`k` counts
  identical transfers within the transaction; a log or output index is not part of it, because a
  reorganisation can change them), the token contract (none for the native coin), the address,
  the amount in base units and its block hash. **The exchange allocates the occurrence**: a
  reported deposit whose identity has no live disposition (none, or the last one removed) is a new
  occurrence, numbered from the journal.
- `prepare(withdrawal_id, attempt, to, amount) -> Signed{tx, fee, expiry}`: builds and signs one
  attempt without broadcasting it; deterministic for the same input state.
- `cancel(withdrawal_id, attempt) -> Signed{tx, fee}`: the cancelling transaction above; it is
  journaled and broadcast like an attempt, and its network fee is the house's.
- `broadcast(signed) -> Broadcast | Unknown | Refused{reason}`: `Refused` means the network did not
  take it and nothing changed; it may be retried. `Unknown` means the outcome is not known yet.
- `status(withdrawal_id, attempt) -> NotSent | InFlight{txid} | Final{txid, block, network_fee} |
  Dead{proof}`. A final attempt's inclusion occurrence is allocated by the exchange the same way as
  a deposit's.
- **`Dead` per rail**, the only proof that lets an attempt be abandoned. A signed attempt in the
  journal can be broadcast by anyone who reads it, so "never broadcast" is never proof:
  - Bitcoin (amended by 3a-2): **any** input of the attempt is gone for good: spent by a final transaction that is not the attempt, or made by a transaction itself dead by this rule;
    to abandon an attempt the backend broadcasts a **cancel** that spends the same inputs back to
    the house's own address, and the attempt is dead once the cancel is final;
  - Ethereum: the attempt's nonce is used by a final transaction that is not the attempt; the
    cancel is a zero-value transaction to the sender's own address with the same nonce;
  - Tron: a solidified block past the attempt's signed expiry exists and no final block holds the
    attempt.
- `bump(withdrawal_id, attempt)`: Bitcoin, replace-by-fee (same inputs); Ethereum, a replacement
  with the same nonce and a higher fee (only one of the two can execute); Tron, none (wait for
  expiry, then a new attempt). The bump is itself prepared and journaled before broadcast.
- `balance(at: Height) -> Amount`: holdings from blocks at or below `Height` only.
- `validate(address) -> bool`.

## Finality

| Rail | Final when (certification) | In CI |
|---|---|---|
| Bitcoin testnet4 | 6 confirmations | regtest, 6 blocks, `invalidateblock` for reorganisations |
| Ethereum Sepolia | at or below the consensus layer's `finalized` height | anvil, a configured depth of 3, `evm_snapshot`/`evm_revert` |
| Tron Nile | solidified | TRE, a configured depth |

Finality makes a reversal rare, not impossible; `removed` catches one at any depth.

## Records

New record kinds in the exchange's journal; they go into the record-format amendment, which waits
on Rahul's record-format decision. Each is **once per key**: a repeat returns the first record as
success, never a second.

| Record | Key | Effect |
|---|---|---|
| `deposit_address {account, rail, address}` | (account, rail) | The address belongs to the account. The API shows it only once this record is inside the backup's verified run. |
| `house_address {rail, asset, address}` | (rail, address, asset) | A transfer of that asset to it is house funding; one address may be a house address for several assets on one network (USDT and ETH gas on Sepolia). Any other token sent to it is `foreign_received`. |
| `house_funded {rail, asset, identity, occurrence, amount, block}` | (identity, occurrence) | The asset's house account rises. |
| `foreign_received {rail, identity, occurrence, token, address, amount, block}` | (identity, occurrence) | A token that is none of our assets: foreign inventory, outside every equation. |
| `deposit_credited {rail, identity, occurrence, address, account, amount, block}` | (identity, occurrence) | Credits the account the exchange resolves from its own `deposit_address` records; the custody service sends the address, never the account. |
| `deposit_suspense {rail, identity, occurrence, address, asset, amount, reason}` | (identity, occurrence) | One of our assets, but below the rail's minimum or sent to an address the exchange did not assign: held in that asset's suspense for the operator. |
| `deposit_removed {identity, occurrence}` | (identity, occurrence) | The block left the chain: whatever the occurrence's current disposition is, it is reversed: a credit, or a suspense entry later credited out, is taken back from the account it went to (a negative balance freezes the account: no withdrawal, no new order; and pages); a suspense entry is cancelled; house funding and foreign inventory are taken back. A re-inclusion arrives as a new occurrence. |
| `suspense_credited {identity, occurrence, account}` | (identity, occurrence) | The operator credits a suspense entry to an account, an unassigned-address deposit included, after checking whose it is. On-chain returns of suspense and foreign inventory are 3e. |
| `withdrawal_requested {id, client_id, account, rail, to, amount, fee}` | (account, client_id) | Moves `amount + fee` from free balance into a hold. A repeat with the same `client_id` returns the first id. |
| `withdrawal_cancelled {id}` | id | Only from `requested`; the hold returns. |
| `withdrawal_prepared {id, attempt, kind, tx, fee, expiry}` | (id, attempt) | `requested` or `in flight` → `sending`: the signed attempt is stored before any broadcast. Cancelling is refused from here on. `kind` is `send`, `bump` or `cancel`: every bump and cancel is an attempt with its own number (3a-2). |
| `withdrawal_sent {id, attempt, txid}` | (id, attempt) | `sending` → `in flight`. |
| `withdrawal_completed {id, attempt, occurrence, txid, block, network_fee}` | (id, attempt, occurrence) | The hold becomes paid; the fee goes to the asset's fee account; the network fee is taken from the house of the coin that paid it. |
| `withdrawal_reopened {id, attempt, occurrence}` | (id, attempt, occurrence) | A completed attempt's block left the chain: the paid amount and the fee return to the hold, and the network fee to its house; the withdrawal is `in flight` again and waits for the attempt's re-inclusion (a new occurrence), for `Dead`, or a new attempt. |
| `withdrawal_paid_twice {id, attempt, txid, block, amount}` | (id, attempt) | A second attempt of a withdrawal also became final: the amount is taken from the account (a negative balance freezes it and pages); the network fee from its house. |
| `withdrawal_broadcast {id, attempt, result}` | (id, attempt, seq) | Every change of an attempt's broadcast result (`broadcast`, `refused`, `unknown`); a broadcast whose result equals the newest journaled result writes no record, so a restart knows the newest result. |
| `withdrawal_failed {id, occurrence, proof}` | (id, occurrence) | Only from `sending` or `in flight`, with every prepared attempt `Dead` by a final conflicting spend or nonce use (a cancel, on Bitcoin and Ethereum): the hold returns to the account. The proof carries its spenders' blocks, which are watched (3a-2). |
| `withdrawal_failure_reversed {id, occurrence}` | (id, occurrence) | A spender in that failure's proof left the chain and no other is final: the hold is taken back from the account (a negative balance freezes it and pages) and the withdrawal is `in flight` again (3a-2). |
| `house_adjusted {asset, amount, reason, evidence, operators}` | (asset, seq) | An operator's signed adjustment of the house account, plus or minus, with no change to holdings: books a loss (an unexplained outflow) or a gain (an inflow the feed missed) once its cause is recorded, so reconciliation can be brought to zero. Two operators sign it, as spec 1's operator events. |
| `custody_cursor {rail, feed, position}` | (rail, feed, position) | The custody service's cursors, advanced only per the backup rule. |
| `reconciliation {asset, cut, heights, held, owed, final_unjournaled_in, final_unjournaled_out, difference}` | (asset, cut) | Below. |

**3a-2 also changes the interface:** `cancel`, `bump`, `status` and `attempts_final` take the journal's signed attempts, and `prepare` takes the live attempts' coins, so a backend remembers nothing.

The withdrawal state machine: requested → cancelled; requested → sending (prepared) → in flight
(sent) → completed; completed → in flight (reopened); in flight → sending (a bump or a new attempt,
prepared); sending or in flight → failed (every attempt dead). Every other transition is refused.

## The backup rule and one custody service

Spec 1 acknowledges a record once it is in the primary database and bucket; the backup region
trails, and a region loss rolls back to its recovery point. So:

- The custody service **broadcasts an attempt only after its `withdrawal_prepared` is inside the
  backup's verified run** (the exchange's published backup position). After any restart or region
  loss it rebuilds from the journal: an attempt whose `withdrawal_prepared` survived is re-checked
  with `status` and re-broadcast only as the same signed transaction; one whose record did not
  survive was never broadcast.
- It journals its cursors (`custody_cursor`) and advances them only past dispositions inside the
  verified run; after a recovery it re-reads from the restored cursor, and the exchange's
  occurrence allocation makes the replay record each occurrence once.
- The API shows a deposit address only once its `deposit_address` record is inside the verified run,
  so a region loss can never unbind an address a user was shown.
- **One custody service runs at a time**: it holds a lease through the exchange's internal API, as
  spec 1's writer does; a service without the lease makes no internal call that writes.

## The API

Signed like every other request (spec 1 part 2):

- `GET /v1/deposit-address?asset=USDT&network=tron-nile` -> the address (made on first ask).
- `GET /v1/deposits` -> credited, removed and suspense deposits, and the pending ones the custody
  service reports, newest first, paged.
- `POST /v1/withdrawals {client_id, asset, network, to, amount}` -> the withdrawal id. Refused when
  the address is invalid for the network, the amount is below the rail's minimum, not exact to the
  asset's unit, or above the account's daily limit, the free balance is short, the account is
  frozen, or withdrawals on the rail are paused.
- `DELETE /v1/withdrawals/{id}` -> cancels one still `requested`; refused once `sending`.
- `GET /v1/withdrawals` -> history with state, attempts, txids and confirmations.

A key needs the `withdraw` permission to withdraw; a key does not have it unless asked for.

## The custody service

It runs beside the exchange under its lease and loops, calling the exchange's internal API
(loopback locally; mutual TLS on a private network in AWS; only the custody service may call it):

1. **Removals first**: for every disposition and completed attempt in the journal still inside
   the watch window, call `in_chain(block)`; report each one gone as `deposit_removed` or
   `withdrawal_reopened`. Only then, on that rail:
2. **Deposits**: read `deposits(cursor)`; call `credit(rail, identity, address, token, amount,
   block)`; the exchange allocates the occurrence and answers `credited`, `suspense`,
   `house_funded` or `foreign` (or the first answer for a repeat). The exchange refuses a credit
   whose identity has a live disposition in a different block until that disposition's removal
   is journaled, so the order holds even if the two passes overlap. Advance the cursor per the
   backup rule. Report `pending()` for display.
3. **Withdrawals**: for each withdrawal the exchange lists as `requested` or needing a new attempt,
   `prepare`, journal `withdrawal_prepared`, wait for it to reach the verified run, `broadcast`, and
   report `withdrawal_sent`. Report `Final` as `withdrawal_completed`. Past a rail's patience
   (Bitcoin 6 blocks, Ethereum 20 blocks, Tron the attempt's expiry) `bump` or, once the attempt is
   `Dead`, prepare a new attempt. To give up on a withdrawal (the network refuses the address),
   cancel every live attempt, wait for each cancel to be final, then report `withdrawal_failed`
   with the proofs. A restart reads `withdrawal_broadcast` to know what was tried. An
   `Unknown` broadcast is left alone until `status` resolves it. For every withdrawal inside the
   watch window, read `attempts_final`; a second final attempt is reported as
   `withdrawal_paid_twice`.
4. **Reconciliation**: every minute, per asset: fix a cut, a journal position `W` from the exchange
   and a final height `H` per rail. Then
   `Σ balance(H) + final_unjournaled_out − final_unjournaled_in = owed(W)`, where
   `final_unjournaled_in` lists deposits final at or below `H` but not disposed of at `W`, and
   `final_unjournaled_out` lists attempts final at or below `H` but not completed at `W`, both by id;
   anything not final appears in neither, and an attempt that already has a disposition at `W`
   (completed, paid twice) is not in `final_unjournaled_out`. Gas coins are reconciled the same
   way. Foreign inventory is
   listed, in no equation. **Any** difference pages. A shortage also pauses
   withdrawals and new credits on that asset's rails (deposits stay pending) until an operator
   records the cause and reconciliation is clean.

## Certification limits

- Per account per day: 0.05 BTC and 5,000 USDT withdrawn.
- Rail minimums: 10,000 satoshis (0.0001 BTC), 1 USDT.
- Withdrawal fee: 0 on testnets; the field is carried so production can set one. The network fee
  is the house's.
- Tron sends are judged by the transaction receipt and the balance change, never by the token's
  return value (Tron USDT's `transfer` can return false on success).

## Phases

| Phase | What | Depends on |
|---|---|---|
| 3a | the house account; fbx-custody; the interface; the `node` backend for Bitcoin (regtest in CI, testnet4 in certification); the exchange's records, state machine, holds, API and internal API; the custody service, its lease and the backup rule; reconciliation | the record-format decision for the new record kinds |
| 3b | `tUSDT` on Sepolia (anvil in CI) | 3a |
| 3c | USDT on Nile (TRE in CI) | 3a |
| 3d | the `bitgo` backend against BitGo's test environment | Rahul opens a BitGo test account |
| 3e | production: allowlisted addresses with a delay, travel-rule data, on-chain returns of suspense, the provider's production environment | the provider contract (before milestone 9) |

## How to check it (3a)

Named tests against Bitcoin Core regtest and the real PostgreSQL and MinIO:

| Claim | Test |
|---|---|
| A final deposit is credited once; a replay or a repeat credits nothing more | `deposits_credit_once` |
| The cursor waits for finality and passes credits and suspense alike | `cursor_waits_for_finality`, `cursor_passes_suspense` |
| A removed deposit is taken back (a negative balance freezes the account); its re-inclusion credits again | `reorg_removes_and_recredits` |
| A removal deeper than finality is still caught | `deep_reorg_is_caught` |
| A removed suspense deposit leaves suspense; one already credited out is taken back from the account | `reorg_removes_suspense`, `reorg_takes_back_a_suspense_credit` |
| A re-included completed attempt completes again as a new occurrence | `reorg_reincludes_a_completed_attempt` |
| An address is shown only once its record is in the backup's verified run | `address_waits_for_backup` |
| A transfer to a house address is house funding, never a deposit or suspense | `house_funding_is_not_a_deposit` |
| A wrong token is foreign inventory, outside every equation | `foreign_token_is_inventory` |
| The occurrence comes from the journal, not the backend's index | `occurrence_survives_a_backend_reset` |
| A completed attempt whose block leaves is reopened, then completes again or fails with proof | `reorg_reopens_then_settles` |
| A repeated request with the same client id makes one hold | `withdrawal_request_is_idempotent` |
| A cancel after `prepared` is refused; one before succeeds | `cancel_races_prepare` |
| An attempt is broadcast only once its `withdrawal_prepared` is in the backup's verified run, and a restart re-broadcasts the same signed transaction, never a new one | `broadcast_waits_for_backup`, `restart_rebroadcasts_the_same_attempt` |
| A refused broadcast can be retried; an `Unknown` is never released | `refused_is_retried`, `unknown_is_held` |
| A stuck attempt is bumped by replace-by-fee; a double-spent one is `Dead` and a new attempt follows | `stuck_send_is_bumped`, `dead_attempt_is_replaced` |
| A withdrawal whose broadcasts are all refused is failed only once a cancel spending its inputs is final; its journaled transaction broadcast afterwards pays nothing | `fail_needs_a_final_cancel` |
| A feed pass that reports a re-inclusion while its removal is pending credits it only after the removal | `reinclusion_waits_for_its_removal` |
| An unexplained outflow and a missed inflow each pause and page, are booked by `house_adjusted`, and reconcile to zero | `house_adjustment_clears_a_difference` |
| A second custody service without the lease writes nothing | `second_service_is_fenced` |
| The faucet draws on the house; an empty house refuses it | `faucet_draws_on_the_house` |
| Network fees and house funding keep reconciliation at zero; a shortage pauses withdrawals and credits; a surplus pages | `reconciliation_differences` |
| End to end in certification | a testnet4 deposit from a faucet, a trade, a withdrawal to a test wallet, each state shown in the API, the journal and the explorer |

Tron and Ethereum `Dead`, cancel and bump rules, gas accounting, the house address shared by USDT
and ETH, and Tron attempts that land late (after another completed, or after the withdrawal
failed) get their tests in 3b and 3c.

**Open for 3c (Tron), from round 4, not yet designed:** `withdrawal_paid_twice` needs a full
lifecycle (watched by `in_chain`, reversed when its block leaves, re-applied on re-inclusion, with
the settlement defined as the earliest final paying attempt), and a Tron attempt that becomes final
after its withdrawal failed needs a record that takes the refund back. Every withdrawal's attempts
are watched until a final history passes their latest expiry plus the watch window, failed ones
included. These are designed before 3c starts.

## Changes

Round 1: (1) the backup rule; (2) reconciliation at a cut; (3) a re-inclusion-stable identity,
removal and reopening; (4) USDT pooled, solvency per asset, liquidity per rail; (5) client ids,
once-per-key records, a state machine; (6) a final-only cursor, an idempotent credit, a pending
view; (7) suspense and any-difference paging; (8) `Unknown` and `Dead`; (9) `bump` and Tron by
receipt; (10) the token on deposits, the account resolved by the exchange; (11) BTC in satoshis;
(12) finality per rail and environment.

Round 2:
1. Deposit records are keyed by (identity, occurrence) and withdrawal records by (id, attempt), so
   a re-credit and a re-completion can be recorded.
2. Reopening has a defined ledger effect (paid back to hold, network fee back to the house) and
   exits to completed, a new attempt, or failed with proof.
3. `withdrawal_prepared` is the claim: cancel is refused from `sending` on.
4. `Dead` is defined per rail (inputs spent, nonce used, Tron expiry passed); Ethereum bumps use the
   same nonce; Tron waits for expiry and then prepares a new attempt.
5. A house account per asset: house funding, network fees and the fee account are in `owed`.
6. The faucet draws on the house and is refused when the house is empty, so it is backed.
7. `removed` reports any depth and covers suspense; the cursor passes every disposition.
8. Signed attempts are journaled before broadcast and broadcast only from the verified run; one
   service under a lease; `Refused` is retryable.
9. `balance(at H)` counts only blocks at or below H; the equation's two lists are final-but-not-yet-
   journaled items, by id.
10. On-chain return of suspense is out of this spec (3e); suspense can only be credited to an
    account in the rail's asset.

Round 3:
1. Completion and reopening are keyed (id, attempt, occurrence), so a re-included attempt completes
   again.
2. Gas coins (ETH, TRX) are ledger assets held by the house; network fees come from the house of the
   coin that paid them; fee and house accounts are per asset.
3. A token that is none of our assets is foreign inventory, outside every equation; suspense is per
   asset.
4. Ethereum's `Dead` requires an agreed final transaction from the same sender with the same nonce and a different txid; a never-broadcast attempt with an unused nonce stays live until a cancel or replacement at that nonce is final (3b).
5. `attempts_final` finds a second final attempt; `withdrawal_paid_twice` takes it from the account.
6. A deposit address is shown only once its record is in the verified run; the operator can credit
   an unassigned-address deposit to an account.
7. The exchange allocates occurrences from the journal; cursors are journaled; removals are checked
   against the journal's own block hashes.
8. A removal reverses the occurrence's current disposition, a suspense credit included.
9. House addresses are journaled; transfers to them are only house funding.

Round 4:
1. "Never broadcast" is no longer proof of death on Bitcoin or Ethereum; giving up needs a final
   cancel spending the same inputs or nonce; every broadcast result is journaled. (Blocked 3a.)
2. Removals run before deposits, and the exchange refuses a credit that overtakes a pending
   removal. (Blocked 3a.)
3. `house_adjusted`, signed by two operators, books a loss or gain so a recorded difference can be
   cleared. (Blocked 3a's reconciliation.)
4. and 5. Tron's paid-twice lifecycle and late payment after failure: written down as open for 3c.
6. `house_address` is keyed by (rail, address, asset) and checks the token; any other token is
   foreign.
