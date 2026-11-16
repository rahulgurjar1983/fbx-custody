# Spec 3b: Ethereum USDT custody

Status: draft, 2026-11-13. Slice 7 of Rahul's approved pilot plan. Risk tier A. This designs spec 3 phase 3b and the Ethereum parts of exchange spec 1m. Spec 1m was approved at gate 1 on 2026-11-13. Mainnet use waits for its funding gates and controls.

## What it adds

A Rust Ethereum backend serves `USDT/ethereum-sepolia` and its `ETH/ethereum-sepolia` gas rail. Anvil replaces Sepolia in CI. The pilot adds `USDT/ethereum` and `ETH/ethereum`. Mainnet USDT is Tether at `0xdAC17F958D2ee523a2206206994597C13D831ec7`. Spec 1m pins its runtime code hash and measured block. The provider spike must reproduce that pin. A different address or hash is refused.

Deploy our own six-decimal ERC-20 `tUSDT` on Sepolia and anvil. Its public mint has a fixed supply cap enforced by the contract. Record its deployment address, chain id, code hash, cap and deployment block in certification configuration. Do not call it Tether. Amounts are integer micro-USDT and wei. Use checked 256-bit arithmetic at the RPC boundary. Reject values the journal cannot represent; never truncate them.

The service holds the lease and reconstructs state from the exchange journal. Provider indexes and local caches are disposable. The exchange remains the only journal writer. No signed transaction is broadcast before its prepared record reaches the backup's verified run. Address display waits for the address record there too.

## Keys and addresses

The service derives keys from a BIP-39 seed at `m/44'/60'/0'/0/<index>`. The seed is an SSM SecureString protected by KMS, as in 1m. The service derives with the BIP-32 and secp256k1 code the custody workspace already has (the `bitcoin` crate) and signs locally. Never send seed or private keys to a provider. The service wipes the seed and every private key it holds as soon as it is done with it; the `bitcoin` crate's BIP-32 derivation and the `bip39` crate's mnemonic parsing and PBKDF2 (and a normalized copy of a passphrase) keep short-lived internal copies they do not wipe (reviewed 2026-11-14 and 2026-11-15), which is accepted: reading them needs code running on the custody host, the risk spec 1m already accepts for that host. To keep that exposure small, the service derives the account's extended public key at `m/44'/60'/0'/0` once at start and computes deposit addresses from it by public derivation; only signing (slice 7g) derives a private key, for that one call.

Spec 1m wins: index 0 is the house on each Ethereum network. Account indices start at 1. The exchange owns allocation. Its `address_requests` read supplies the index the writer will take; the backend only derives that index and keeps no counter. Replay requires each new account `deposit_address` to use the next unused index on that network, starting at 1, and refuses index 0, reuse, collisions and changed assignments. The writer serializes requests; stale proposed indices are refused and reread. Repeats return the recorded address. Verify derivation on restore. Back up and restore the seed under 1m before funding.

One address serves both USDT and ETH on the same network. Both rails' `deposit_address` records bind that address and index to the same account; the second binding reuses the first network allocation. Both rails' `house_address` records carry the same index 0 address. Neither binding allocates a second index. Display waits for the relevant record in the verified backup.

Normalize addresses and hashes to canonical lowercase hexadecimal for identity and comparison. Accept valid 20-byte hexadecimal addresses, checking EIP-55 when mixed case is supplied. Ethereum addresses do not encode a network; validate the configured chain separately. Reject zero addresses, the token contract, and our own addresses as withdrawal destinations. Spec 1m's allowlist remains an additional mainnet check.

## Providers and finality

Run a provider spike on the two chosen providers. Spec 1m recommends Alchemy and Infura. Measure finalized tags, `eth_getLogs` ranges, historical balances, archive state and optional traces. Record limits and results. Spec 1m's pin wins: runtime Keccak-256 `0xb44fb4e949d0f78f87f79ee46428f23a2a5713ce6fc6e0beb3dda78c2ac1ea55` at finalized block 26,403,638 (hash `0xb9511fcd…02b9`). Both chosen providers must reproduce it at that block. A difference stops the build and goes to the owner. Resolve missing required capabilities before 7d. The owner alone creates the two provider accounts and supplies their keys. The reviewer cannot create accounts in the owner's name. Slices 7a–7c use anvil and do not wait for the spike; 7d waits for it.

Provider spike, measured 2026-11-16 on the owner's Alchemy (free tier) and Infura accounts, mainnet and Sepolia. Both reproduce the pin: Keccak-256 `0xb44fb4e949d0f78f87f79ee46428f23a2a5713ce6fc6e0beb3dda78c2ac1ea55`, 11,075 bytes, block 26,403,638 hash `0xb9511fcd1483df7dbc9e4097ad4e887bb2c5d34c3cdd2c895803451da9c602b9`, finalized. Both serve `safe` and `finalized` tags and agree on chain id, genesis and the finalized hash at the common height; finalized blocks were 13 to 19 minutes old. Both serve archive balances, `balanceOf` calls, code and nonces 1,000,000 blocks back, reads by block hash with `requireCanonical`, receipts with `effectiveGasPrice`, block receipts, full blocks, fee history and batches of 100. An unknown block hash is an error on both (Alchemy -32001, Infura -32000). Over one finalized 100-block range both returned the same 6,135 Tether logs. Alchemy accepts `eth_getLogs` over at most 10 blocks (HTTP 400, -32600). Infura accepts at most 10,000 blocks (-32602) and 10,000 results (-32005, with a suggested range). Neither plan offers `debug_traceTransaction`, `trace_transaction` or `trace_block`. Infura answers bursts with HTTP 429 and a bare `{"code": -32005, "message": "Too Many Requests"}` body, including after a 100-call batch; Alchemy served 30 concurrent calls. So the backend scans logs in 10-block pages with the same boundaries on both providers, halves a page on -32005, sends batches of at most 10, rate-limits each provider, and treats a 429 as an unavailable answer: it backs off, pauses progress and never counts it as agreement. No required capability is missing; the trace check in ETH funding does not run on these plans.

Use two independent providers on Sepolia and mainnet. CI uses two RPC endpoints over anvil, with a controllable fault proxy for disagreements. Bound calls and report errors. A timeout or missing response is not agreement. At startup both must agree on chain id, genesis hash, configured contract code and a common finalized block hash. Mainnet requires chain id 1 and a mainnet journal. Test chains require a test journal. Each provider's reported finalized block must be at most 30 minutes old by its timestamp. Reject a stale or unsynced provider and page.

For a common cut, choose the lower reported finalized height. Both must return the same canonical hash at that height and at every block used. Read receipts, logs, transaction details, historical balances and contract checks from both. Compare normalized values at the same block hash. Pagination must cover the complete range on both providers. A mismatch, missing history, malformed answer or unavailable provider pauses credits and sends and pages. Do not advance a cursor, assert death, or reconcile from one answer. Resume only after agreement and the other stop conditions clear. Broadcast may go to both; differing mempool views alone do not prove a chain disagreement.

Sepolia and mainnet finalize at the consensus `finalized` block. Anvil uses a configured depth of three blocks, including the containing block. A finality rollback is still possible. `in_chain` compares the given block's height and hash with both canonical chains at any depth. An unknown block or disagreement is an error, not `false`.

## Reads

| Method | Behaviour |
| --- | --- |
| `address(account, index)` | Derive the exchange-supplied index; the exchange records the binding. |
| `deposits(cursor)` | Scan complete canonical block ranges through the agreed final height. Read receipt status and `Transfer` logs from the configured token. Both providers must agree on the block, receipt and log. Order by height, transaction position and log position. |
| `pending()` | Show agreed included transfers above finality for display only. Never credit them. Mempool token calls need not appear. |
| `final_height()` | Return the agreed common finalized height and hash. |
| `balance(H)` | Sum historical balances at the agreed canonical hash at H across the house and every journaled deposit address. Read token `balanceOf` for USDT and native balance for ETH from both providers. Include unswept tokens and residual gas once each. |

`holdings()` returns, per rail, each controlled address’s final balance at the agreed cut and what pending views show, for spec 3a-3 section 6g and the US$100 target. `origin(deposit)` returns the pinned USDT log’s `from`; for ETH it returns the transaction sender. Only a successful top-level ETH transfer with empty calldata counts as an ETH deposit. Ethereum has no input without an address: replay refuses a null origin on its rails.

A deposit identity is `(network, txid, token, to, amount, k)`. Here `k` counts earlier identical transfers in the same transaction, in receipt log order. Log position is not identity. Ignore reverted receipts. Never classify our sweep as a deposit or house funding. Identify it from journaled signed transactions, including replacements. An unexpected USDT transfer to a house address is house funding. Other tokens sent to controlled addresses are foreign inventory, outside asset equations. Scan their logs separately and retain their contract identity.

The cursor contains the last completely scanned block height and hash. It advances only after all dispositions through that block reach the verified backup. On a replaced cursor, find the common ancestor and scan again. Run removals before re-inclusions. The exchange allocates a new occurrence after removal. A failed range or incomplete receipt stops the scan before that block.

For ETH funding, scan successful plain top-level transfers to the house from an active owner inventory address, as in spec 1m section 2. Only these are booked as funding. Exclude journaled top-ups and other internal transfers from funding. Count any other ETH arriving at controlled addresses in holdings, but never book it as funding. Where both providers offer traces, compare them as an optional extra check; the measured free plans offer none. Gas is never inferred from ETH transfer logs.

## Sending and sweeps

The house sends withdrawals. A sweep sends tokens from a deposit address to the house. Only final credited or suspense tokens may be swept. Sweep the available final token balance, excluding amounts already committed to live sweeps. A sweep changes no user balance. Wait for final sweep settlement before treating its tokens as house withdrawal liquidity. Do not sweep foreign tokens.

A deposit address needs ETH for gas. Spec 1m wins: the top-up is `max(0, 1.5 × (gas limit × max fee per gas) − final ETH balance)`, rounded up to a whole wei. Refuse a top-up above the launch-configured per-top-up cap; the default is 0.01 ETH. The owner must approve or set that value before launch. Wait for final top-up settlement before planning the sweep. Sweeps and top-ups are house operations: they hold no account balance. Their principal is internal and does not change the ETH house ledger; all actual gas is charged to the ETH house.

One live operation per sending address. A replacement or a cancel shares the operation and its nonce. House top-ups and withdrawals share this rule. Serialize under the lease. Derive the next nonce from journaled attempts and the agreed finalized account nonce. A gap, unexplained nonce use or pending external transaction pauses and pages. Never reuse a nonce because a mempool forgot it. Rebuild reservations from the journal. A new nonce is permitted only after the prior operation settles or every attempt is dead.

Spec 3a-3 and 1m win over the old `prepare` boundary. For withdrawals, sweeps and top-ups alike: `plan` returns unsigned `Terms`; the exchange journals `attempt_authorized` for exactly those terms; only then `sign` signs exactly them; the exchange journals `withdrawal_prepared` with the signed bytes; only after that record reaches the verified backup may `broadcast` send them. The records table names the operation-specific lifecycle. Reserve final ETH for the maximum fee and tokens for live sends. Refuse overflow or insufficient final liquidity. A replacement preserves sender, nonce, destination, value and calldata and raises fee caps. A cancel is a zero-value ETH transfer from the sender to its own address at that nonce. The sender is the house for a house send and the deposit address for a sweep.

At startup, every minute, and immediately before every mainnet token send, both providers check chain id, pinned code hash, zero `basisPointsRate` and `maximumFee`, unpaused status, false `deprecated()` and blacklist status of all controlled addresses at an agreed block. Failure pauses the rail and pages. Check chain id on reconnect too. Test contracts expose equivalent controls. Enforce 1m's allowlist and stale-backup stop.

Spec 1m wins on evidence. A status 1 receipt must contain exactly one expected pinned-contract `Transfer(from, to, value)` log. For each controlled address involved, its balance change across the block must equal the sum of all pinned-contract transfer logs into it minus those out of it. Compare complete logs and balances from both providers. Concurrent transfers are included in the sum. Missing, extra or different receipt logs or a balance mismatch make the outcome uncertain: pause the rail, keep the hold, and do not retry or release it. Only `attempt_resolved`, signed by both operators under spec 1c, ends that uncertainty. A status 0 receipt is a failed execution, not payment; journal `attempt_execution_failed` with its actual fee. It consumes the nonce and a new attempt may follow when the rail is clear. A resolution is undone if its block leaves the chain, as in 1c. Do not rely on Tether's return value.

`broadcast` sends only journaled bytes. Accepted or already known is `Broadcast`; a definite rejection by both is `Refused`; a timeout or mixed outcome is `Unknown`. Resolve either uncertain or refused results with `status` before retry. Never release a hold on a broadcast result. A restart checks status and rebroadcasts the same bytes only after backup and allowlist checks.

`status` uses agreed canonical receipts. A known unfinalized inclusion is `InFlight`. A final successful payment is `Final`, with its block and actual fee `gasUsed × effectiveGasPrice`. A final cancel is a cancellation, never a payment. A final revert is a failed execution with its fee, never a payment. An absent attempt is `NotSent` only when no final nonce conflict exists; it may still be broadcast later. A never-broadcast attempt with an unused nonce remains live until a cancel or replacement at its nonce is final. `Dead` requires an agreed final transaction from the same sender with the same nonce and a different txid. Its proof names sender, nonce, spender, receipt and block. Locate the spender in canonical full blocks from the operation's recorded starting height. A nonce count alone is not proof. Missing history is an error.

Watch every proof block in the spec 3 window. If it leaves the chain, recheck status. Reverse a failed withdrawal if its proof no longer holds, restoring the hold and freezing and paging on a negative balance. Watch completed attempts and fees too. Reopen their settlement when their block leaves, and record a new occurrence if re-included. `attempts_final` examines all signed journal attempts, including those of failed operations. Same-nonce replacements cannot both execute on one canonical chain. Attempts at different nonces can both pay after a reversal or operational fault. Record and watch each extra payment and its gas, reverse it on removal, and reapply it on re-inclusion. Never count a cancel or revert as a payment.

## Reconciliation

At journal cut W and agreed final block H, use spec 3's equation per asset:

`sum(balance(H)) + final_unjournaled_out - final_unjournaled_in = owed(W)`.

List every final external deposit and outgoing payment missing at W by identity and occurrence. Include actual gas from all final attempts missing at W in ETH outflows. Include mined reverts and cancels. Internal sweeps and top-ups contribute no principal to either side. Their fees do. Match each fee to its execution occurrence exactly once. Compare both providers at H before publishing the cut. List foreign inventory separately. Any difference pages. On mainnet, any difference pauses credits and withdrawals for the affected asset. Apply spec 3's shortage stop on testnets.

## Exchange format 2 amendment

The exchange developer writes the spec 1c amendment in spec 1m's step-0 gate. The table defines its required records. The exchange journals every row; the service supplies chain evidence and requests. Sweeps and top-ups are house operations, with no account hold. Their principal stays internal and fees debit the ETH house. The Python line checker and valid and invalid vectors come first, as in 1m. No backend code past 7c starts before that gate is green. The amendment also specifies exact encodings, database constraints, snapshots and writer transitions. Replay and snapshots must agree with the vectors.

| Record kind and fields | Who journals | Replay checks | Existing 1c rule reused |
| --- | --- | --- | --- |
| `deposit_address {account, rail, address, index}`; `house_address {rail, asset, address, index, operators}` | Exchange | Network index allocation and paired rail bindings above; house index 0; signatures where required | Address binding, verified backup, signed mainnet house address |
| `sweep_requested {id, rail, source, destination, token, amount}` | Exchange on service request | Controlled source, house destination, final available tokens, unique id and no overlapping reservation | Idempotent request and reservation |
| `top_up_requested {id, sweep_id, rail, source, destination, amount}` | Exchange on service request | Linked sweep, house source, deposit destination, formula, cap, available ETH, unique id | Idempotent request and reservation |
| `attempt_authorized {id, operation, attempt, kind, terms, fence}` | Exchange before signing | Exact unsigned terms and bound; live sender/nonce ownership; replacement consistency; lease fence and stops | Mainnet authorization and live reservation |
| `withdrawal_prepared {id, operation, attempt, kind, tx, txid, network_fee}` | Exchange after signing | Bytes decode to authorized terms and txid; fee is bound; no second preparation; operation is withdrawal, sweep or top-up | Prepared transaction and authorization match |
| `withdrawal_broadcast {id, operation, attempt, result}`; `withdrawal_sent {id, operation, attempt, txid}` | Exchange after service report | One broadcast record per change of result; equal newest result writes none; sent matches signed attempt | Broadcast and sent transitions |
| `withdrawal_completed {id, operation, attempt, occurrence, txid, block, receipt, network_fee}` | Exchange on final evidence | Successful evidence; `network_fee` equals receipt gas used times effective gas price and is within the bound; one live occurrence; internal principal does not move ledger balances | Completion, occurrence and fee |
| `attempt_execution_failed {id, operation, attempt, occurrence, txid, block, receipt, gas_used, effective_gas_price, network_fee}` | Exchange on final status 0 | Receipt status 0, fee equals product and is within bound; nonce consumed; no payment; charge ETH house once; withdrawal hold stays for retry | Occurrence, failed execution and fee accounting |
| `withdrawal_failed {id, operation, occurrence, proof, network_fee}`; `withdrawal_failure_reversed {id, operation, occurrence}` | Exchange on service proof | Every live authorization dead by final nonce spender; watch proof; reversal restores prior hold or house reservation and fee | Failure proof and failure reversal |
| `withdrawal_reopened {id, operation, attempt, occurrence}`; `attempt_execution_failed_reversed {id, operation, attempt, occurrence}` | Exchange on removal | Live occurrence's block left; undo principal and actual fee once; re-inclusion gets next occurrence | Reopening and removal |
| `withdrawal_paid_twice {id, attempt, occurrence, txid, block, amount, network_fee}`; `withdrawal_paid_twice_reversed {id, attempt, occurrence}` | Exchange on service evidence | Earliest canonical final paying attempt settles; each extra payment and fee once; reverse and reapply on re-inclusion; freeze and page on negative account | Paid-twice occurrence and reversal |
| `attempt_resolved {id, operation, attempt, outcome, evidence, nonce, network_fee, operators}` | Exchange after both operators sign | Paused rail, uncertain evidence, signatures, nonce and other live attempts under 1c; `network_fee` is actual gas charged once; `paid` settles, `not_paid` keeps hold for retry; undo on removal | Mainnet resolution and reopening |
| `custody_cursor {rail, height, hash}`; `reconciliation {asset, cut, heights, holdings, in, out, foreign}` | Exchange on service report | Complete agreed cut, token identity, internal principal excluded, each unjournaled actual fee once | Cursor and reconciliation at a cut |
| `launch` / `format_upgrade` rail configuration and `deposit_credited`, `deposit_suspense`, `house_funded`, `foreign_received`, `deposit_removed` | Exchange | Contract pin, origin, rail and network, identity and occurrence; refuse internal transfers as funding and wrong token | Rail configuration, origin, disposition and removal |

A final cancel is recorded as a successful execution with no payment and its actual fee. Its final conflict can prove other attempts dead. Every final execution occurrence is watched, reversed on removal and charged again on re-inclusion. A withdrawal hold is released only under 1c's proof or resolution rules. Internal operations use the same lifecycle without a user hold.

## Interface amendment

This is one interface with spec 3a-3, not a second Ethereum API. Replace the built signatures and Bitcoin-only reservations with the following shapes; retain the other 3a-3 methods and their error and asynchronous conventions:

```rust
fn address(&self, account: AccountId, index: u32) -> impl Future<Output = Result<Address, CustodyError>> + Send;
fn final_height(&self) -> impl Future<Output = Result<BlockRef, CustodyError>> + Send;
fn in_chain(&self, height: u64, hash: &str) -> impl Future<Output = Result<bool, CustodyError>> + Send;
fn holdings(&self) -> impl Future<Output = Result<Holdings, CustodyError>> + Send;
fn origin(&self, deposit: &Deposit) -> impl Future<Output = Result<Vec<Option<Address>>, CustodyError>> + Send;
fn plan(&self, operation: &str, attempt: u32, to: &Address, amount: u128, live: &[Terms]) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
fn sign(&self, terms: &Terms, replaces: &[Signed], fee_cap: u128) -> impl Future<Output = Result<Signed, CustodyError>> + Send;
fn spenders(&self, reserved: &Reservation) -> impl Future<Output = Result<Vec<Spender>, CustodyError>> + Send;
```

`Terms` retains 3a-3's withdrawal/operation id, attempt, kind, destination, amount and `reserved`. `Reservation` has `Bitcoin { outpoints, fee }` and `Ethereum { sender, nonce, fee_bound }` arms. Ethereum terms also carry chain id, `to`, ETH value, calldata, gas limit, max fee per gas and max priority fee per gas; `fee_bound` is checked `gas_limit × max_fee_per_gas` and is the authorized `network_fee` bound. `Signed` carries the same rail arm and terms, transaction bytes and txid. `plan_bump` and `plan_cancel` return `Terms`; `sign` verifies every field and replacement fee rules before signing. `spenders` accepts authorized-only reservations as well as signed ones. `Status::Final` adds `outcome` (`Succeeded` or `Reverted` for Ethereum) and actual `network_fee` (`gas_used × effective_gas_price`); Bitcoin returns `Succeeded` and its existing fixed fee. `Holdings` carries the cut, per-address final amounts and pending views. `origin` is sorted and distinct; `None` is an input with no address form (Bitcoin only, spec 1c's `null` origin), and the Ethereum backend never returns it.

Bitcoin `final_height` returns its existing final height and the canonical hash at that height. Bitcoin `in_chain` checks the supplied hash at the supplied height, including deep blocks; unknown blocks remain errors. Bitcoin `address` ignores the new index and retains its existing account derivation. Its outpoint locks, fee, signing and existing tests retain their behavior. Use `u128` for ledger amounts and fees in the shared interface, with checked conversion from 256-bit RPC values. Bitcoin widens its current `u64` values losslessly; refuse values outside the journal's bounds.

## Build or buy

| Need | Considered | Choice |
| --- | --- | --- |
| Rust Ethereum types, encoding and signing | Alloy (meta-crate, or sub-crates), ethers-rs, web3 libraries, RustCrypto `sha3` | RustCrypto `sha3` 0.12 for Keccak-256, `bip39` 3.0 and the workspace's `bitcoin` bip32 and secp256k1 for keys, and `alloy-rlp` alone for RLP when slice 7g signs. Measured 2026-11-14 against this workspace's lockfile (123 crates; `deny.toml` refuses duplicate versions; CI runs `cargo audit --deny warnings` over the whole lockfile): the `alloy` 2.5.0 meta-crate gives 390 crates and duplicate versions of a dozen crates; even `alloy-primitives` alone gives 317, because `ruint` records its optional dependencies (four `ark-ff` versions, `elliptic-curve`) in the lockfile, which brings RUSTSEC-2026-0387 (`crypto-bigint`) and two unmaintained-crate warnings although none of them is compiled; `sha3` gives 138 and a clean audit. Address checksums (EIP-55) and the EIP-1559 envelope are written here, short, and proved by the EIP's own vectors, anvil acceptance and spec 1m step 0's independent Python parser. Ethers-rs is unmaintained in favour of Alloy; web3 crates add a second stack. |
| JSON-RPC client | `alloy-provider`, `jsonrpsee`, the workspace's `reqwest` | The workspace's `reqwest` 0.13 (already used for Bitcoin Core RPC) with typed request and answer structs: the paired-provider rules (agreement, pagination, bounds) are ours either way, and `alloy-provider` brings the full Alloy tree. |
| Sweep mechanism | Existing sweeper contracts, EOAs | EOAs derived from the seed. They need gas top-ups but require no deployed sweep contract or contract custody assumptions. Existing contracts add deployment, audit and compatibility risks with Tether. |
| Chain data | Own node, hosted RPC | Two independent hosted providers, as 1m requires. Both must provide the required historical state and logs. Traces are optional. |

## Tests first

Write these tests before their implementation. Each must fail without the behaviour it names. Run against anvil with real signed transactions and deployed test contracts. Use `evm_snapshot` and `evm_revert` for every reorganisation case. Use a fault proxy only to alter provider answers or simulate transport failures. Exercise exchange replay and the line checker with the same recorded vectors.

| Outcome | Test |
| --- | --- |
| The capped public mint stops at its cap and uses six decimals | `mint_stops_at_the_cap` |
| Concurrent requests and a seed restore yield the same distinct journaled addresses | `addresses_survive_concurrency_and_restore` |
| Invalid addresses, wrong chains, wrong code and mixed journals are refused | `wrong_chain_or_contract_cannot_start` |
| A transfer waits for finality, then appears once with its block and stable identity | `deposit_waits_for_finality` |
| Identical logs have distinct k values and retain identities after re-inclusion | `identical_transfers_keep_their_identities` |
| A failed receipt is not credited and the cursor never skips an incomplete block | `failed_or_incomplete_receipts_do_not_advance_the_cursor` |
| A replaced cursor scans from its ancestor; removal precedes re-credit | `reorg_removes_and_recredits_deposit` |
| A deep replaced block is detected and an unknown block errors | `in_chain_detects_a_deep_reorg` |
| House funding, internal sweeps and foreign tokens get distinct dispositions | `internal_transfers_are_not_funding` |
| Only plain top-level transfers from active owner inventory addresses fund the ETH house; other ETH stays in holdings | `eth_funding_requires_owner_top_level_transfer` |
| Concurrent transfers are covered by each controlled address's block-level log sum | `block_balance_matches_transfer_log_sum` |
| Two providers must agree on finalized blocks, receipts, logs and historical balances | `provider_disagreement_pauses_the_rail` |
| Timeouts, missing history and stale providers stop progress without advancing cursors | `missing_provider_data_stops_progress` |
| Historical balances include unswept tokens and residual gas only at the requested height | `balances_include_all_controlled_addresses_at_the_cut` |
| A top-up finalizes before a sweep; neither principal changes a ledger balance | `top_up_then_sweep_preserves_principal` |
| Every final attempt's actual gas is charged once, including a revert and cancel | `every_execution_charges_actual_gas_once` |
| A reverted execution consumes its nonce but does not pay the recipient | `reverted_transfer_is_not_payment` |
| Token payments require a successful receipt, exact log and matching block-level balance sums | `token_payment_requires_chain_evidence` |
| Changed code, fees, pause, deprecation or blacklist stops a token send | `unsafe_token_state_stops_sends` |
| Prepared transactions wait for backup and restart with the same signed bytes | `restart_rebroadcasts_only_backed_up_bytes` |
| One live operation per sender includes withdrawals, sweeps and top-ups; replacements and cancels share its nonce | `one_live_operation_per_sender` |
| An unexplained nonce or gap pauses instead of reusing it | `unexplained_nonce_stops_sends` |
| A bump preserves payment and nonce; a cancel self-sends zero at that nonce | `replacement_preserves_nonce_and_cancel_self_sends` |
| An unfinalized conflict is not death; a final conflicting nonce supplies proof | `nonce_conflict_is_dead_only_when_final` |
| A replaced proof revives the attempt and reverses failure | `reorg_reverses_nonce_failure` |
| A replaced completion reverses its payment and gas; re-inclusion applies both once | `reorg_reopens_and_recompletes` |
| Two final payments at distinct nonces are charged, reversed and re-applied by occurrence | `paid_twice_survives_reorgs` |
| Unknown and refused broadcasts cannot release a hold | `uncertain_broadcast_keeps_the_hold` |
| Reconciliation accounts for pending journal entries and gas at the same cut | `reconciliation_accounts_for_unjournaled_gas` |
| Invalid records and duplicate fees fail writer, replay and line checker | `invalid_ethereum_records_are_rejected` |
| Removed allowlist entries and stale backup stop mainnet broadcasts | `mainnet_stops_before_broadcast` |
| Supplied indexes derive stable distinct addresses without backend allocation | `derivation_uses_supplied_index` |
| Malformed, checksum-invalid, zero, token-contract and own destinations are refused | `invalid_and_forbidden_destinations_are_refused` |
| Replay refuses account index 0 and duplicate or skipped network indices | `account_index_zero_and_gaps_are_refused` |
| A top-up uses the 1.5 estimate formula and is refused above its cap | `top_up_formula_and_cap` |
| A status 0 execution records its actual fee once and keeps the withdrawal hold | `failed_execution_records_actual_fee` |
| An uncertain status 1 receipt pauses and keeps its hold until two-operator resolution, including after reorg | `uncertain_receipt_requires_resolution` |
| Authorized unsigned terms cannot be signed before authorization or broadcast before prepared backup | `authorization_precedes_signing` |
| Ethereum origin rejects null and ETH calldata; holdings includes each address and pending views | `ethereum_origin_and_holdings` |
| Both providers reproduce the pinned code at its measured block | `provider_pin_matches_spec_1m` |

## Slices

Each row names the Tests first tests it turns green. Dependencies include the preceding rows unless stated otherwise. The format gate means the step-0 checker and vectors above are green.

| Slice | Builds | Tests first | Needs |
| --- | --- | --- | --- |
| 7a | Harness, capped test token and reproducible artifact. Pin Foundry v1.9.0 anvil and forge from `foundry_v1.9.0_linux_amd64.tar.gz` (SHA-256 `8d17599b42e3139f1a9c171be3798c4ed8e743ae17b84cc3435e57bf2a51ae99`); new `check/anvil.sh` verifies it in the style of `check/bitcoind.sh`. `sha3` 0.12.0 (default features off) and, from 7g, `alloy-rlp` 0.3.17 (Build or buy). Solc v0.8.38 `solc-static-linux` (SHA-256 `65c3180a336eabb6bdc4bbd49cc405aeb233976964ae6c11fba2a6c8be8f3243`) only proves the checked-in artifact reproducible; forge is pointed at it and never downloads a compiler. | `mint_stops_at_the_cap` | No format amendment; no provider accounts |
| 7b | Pure index derivation from the account public key and address validation | `derivation_uses_supplied_index`, `invalid_and_forbidden_destinations_are_refused` | No format amendment; anvil |
| 7c | Paired RPC, finality, block identity and fault proxy | `in_chain_detects_a_deep_reorg`, `provider_disagreement_pauses_the_rail`, `missing_provider_data_stops_progress` | No format amendment; anvil |
| 7d | Address requests and journal bindings, startup checks and provider spike integration | `addresses_survive_concurrency_and_restore`, `wrong_chain_or_contract_cannot_start`, `account_index_zero_and_gaps_are_refused`, `provider_pin_matches_spec_1m` | Format gate, 1o and 1c amendments, owner provider accounts and spike |
| 7e | Final deposit scan, origin, cursor and reorgs | `deposit_waits_for_finality`, `identical_transfers_keep_their_identities`, `failed_or_incomplete_receipts_do_not_advance_the_cursor`, `reorg_removes_and_recredits_deposit`, `ethereum_origin_and_holdings` | 7d and origin amendment |
| 7f | Holdings, funding, foreign assets and reconciliation | `internal_transfers_are_not_funding`, `eth_funding_requires_owner_top_level_transfer`, `balances_include_all_controlled_addresses_at_the_cut`, `reconciliation_accounts_for_unjournaled_gas` | 7e and reconciliation records |
| 7g | Plan, authorize, sign, backup and broadcast with sender reservations | `authorization_precedes_signing`, `restart_rebroadcasts_only_backed_up_bytes`, `one_live_operation_per_sender`, `unexplained_nonce_stops_sends`, `uncertain_broadcast_keeps_the_hold` | Format gate and 3a-3 interface |
| 7h | Top-ups and sweeps | `top_up_then_sweep_preserves_principal`, `top_up_formula_and_cap` | 7g and house operation records |
| 7i | Receipt evidence, finality, failures, replacements, resolution and reorgs | `block_balance_matches_transfer_log_sum`, `every_execution_charges_actual_gas_once`, `reverted_transfer_is_not_payment`, `token_payment_requires_chain_evidence`, `unsafe_token_state_stops_sends`, `replacement_preserves_nonce_and_cancel_self_sends`, `nonce_conflict_is_dead_only_when_final`, `reorg_reverses_nonce_failure`, `reorg_reopens_and_recompletes`, `paid_twice_survives_reorgs`, `failed_execution_records_actual_fee`, `uncertain_receipt_requires_resolution` | 7h and outcome records |
| 7j | Replay, end-to-end certification and launch stops | `invalid_ethereum_records_are_rejected`, `mainnet_stops_before_broadcast` | 7i, shared vectors and certification environment |

## Needs another spec

1. **Spec 1o, blocks 7d:** `address_requests(rail)` returns each account and the network index the writer will take. The address write includes that index. Concurrent stale writes are refused and reread. It exposes both rail bindings and all operation authorizations, attempts and outcomes to restart and watch.
2. **Spec 1c, blocks 7d:** add the network-scoped allocation and paired `deposit_address` and `house_address` rules in Keys and addresses and the records table. The second rail binding reuses the first allocation. Replay rejects account index 0, gaps, collisions and changed bindings. Update snapshots, checker and vectors.
3. **Spec 1c and 1m step 0, blocks 7d–7j:** adopt the full records table, actual-fee and uncertain-outcome lifecycle, grammar, replay, snapshots, checker and vectors. Add internal operation routes to 1o. The gate is green before backend work past 7c.
4. **Spec 3a-3, blocks 7g:** adopt the Interface amendment and apply authorization, backup, sender reservations and watches to all three operation types.
5. **Spec 1c origin, blocks 7e:** on Ethereum reject null origin, use the token log sender or the top-level empty-calldata ETH sender; preserve Bitcoin's input rules.

## For the owner before launch

The two provider accounts exist on free plans (spike above); decide whether mainnet needs paid plans, since the spike did not measure monthly quotas, and review the spike. Decide and approve the per-top-up launch cap (default 0.01 ETH). Approve spec 1m and its pilot controls, seed backup and restore drill, provider limits, certification evidence and launch configuration before funding mainnet.

## Certification

Run the complete workspace suite with anvil in CI. Fail if anvil or either provider endpoint is unavailable. On Sepolia, deploy and pin `tUSDT`, mint to an outside wallet, and fund the ETH house. Deposit to an account, observe pending and final credit, top up and sweep, then withdraw to the test wallet. Check each receipt, fee, journal record, backup gate and reconciliation cut against both providers. Exercise a replacement and cancel with test funds. Record deployment details, transaction ids, provider agreement and results in the certification evidence. Mainnet starts only after spec 1m approval, the key restore drill, contract checks and pilot controls pass.
