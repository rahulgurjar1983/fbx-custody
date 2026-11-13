# Spec 3b: Ethereum USDT custody

Status: draft, 2026-11-13. Slice 7 of Rahul's approved pilot plan. Risk tier A. This designs spec 3 phase 3b and the Ethereum parts of exchange spec 1m. Spec 1m remains a draft at gate 1. Mainnet use waits for its approval and controls.

## What it adds

A Rust Ethereum backend serves `USDT/ethereum-sepolia` and its `ETH/ethereum-sepolia` gas rail. Anvil replaces Sepolia in CI. The pilot adds `USDT/ethereum` and `ETH/ethereum`. Mainnet USDT is Tether at `0xdAC17F958D2ee523a2206206994597C13D831ec7`. The provider spike records its runtime code hash at a named block. The launch pins that hash. A different address or hash is refused.

Deploy our own six-decimal ERC-20 `tUSDT` on Sepolia and anvil. Its public mint has a fixed supply cap enforced by the contract. Record its deployment address, chain id, code hash, cap and deployment block in certification configuration. Do not call it Tether. Amounts are integer micro-USDT and wei. Use checked 256-bit arithmetic at the RPC boundary. Reject values the journal cannot represent; never truncate them.

The service holds the lease and reconstructs state from the exchange journal. Provider indexes and local caches are disposable. The exchange remains the only journal writer. No signed transaction is broadcast before its prepared record reaches the backup's verified run. Address display waits for the address record there too.

## Keys and addresses

The service derives keys from a BIP-39 seed at `m/44'/60'/0'/0/<index>`. The seed is an SSM SecureString protected by KMS, as in 1m. Alloy derives and signs locally. Never send seed or private keys to a provider. Keep a separate journaled index for the house and each account. The same account address receives USDT and ETH on the network.

The exchange allocates each index atomically and journals it with `deposit_address`. Never reuse an index for another address, even after removal or restart. Repeated and concurrent requests return the recorded address. Verify the derived address against the record on restore. Back up and restore the seed under 1m before funding.

Normalize addresses and hashes to canonical lowercase hexadecimal for identity and comparison. Accept valid 20-byte hexadecimal addresses, checking EIP-55 when mixed case is supplied. Ethereum addresses do not encode a network; validate the configured chain separately. Reject zero addresses, the token contract, and our own addresses as withdrawal destinations. Spec 1m's allowlist remains an additional mainnet check.

## Providers and finality

First run a provider spike on the two chosen providers. Spec 1m recommends Alchemy and Infura. Measure support for finalized block tags, `eth_getLogs` ranges, historical balances and archive state, and debug or trace methods. Record the results and any plan or range limits for each provider. Measure and record Tether's runtime code hash at a named mainnet block. Use that recorded hash for the launch pin. Resolve any missing required capability before implementation. Traces are optional.

Use two independent providers on Sepolia and mainnet. CI uses two RPC endpoints over anvil, with a controllable fault proxy for disagreements. Bound calls and report errors. A timeout or missing response is not agreement. At startup both must agree on chain id, genesis hash, configured contract code and a common finalized block hash. Mainnet requires chain id 1 and a mainnet journal. Test chains require a test journal. Reject a stale or unsynced provider and page.

For a common cut, choose the lower reported finalized height. Both must return the same canonical hash at that height and at every block used. Read receipts, logs, transaction details, historical balances and contract checks from both. Compare normalized values at the same block hash. Pagination must cover the complete range on both providers. A mismatch, missing history, malformed answer or unavailable provider pauses credits and sends and pages. Do not advance a cursor, assert death, or reconcile from one answer. Resume only after agreement and the other stop conditions clear. Broadcast may go to both; differing mempool views alone do not prove a chain disagreement.

Sepolia and mainnet finalize at the consensus `finalized` block. Anvil uses a configured depth of three blocks, including the containing block. A finality rollback is still possible. `in_chain` compares the given block's height and hash with both canonical chains at any depth. An unknown block or disagreement is an error, not `false`.

## Reads

| Method | Behaviour |
| --- | --- |
| `address(account)` | Return the journaled derivation, allocating and recording its index once. |
| `deposits(cursor)` | Scan complete canonical block ranges through the agreed final height. Read receipt status and `Transfer` logs from the configured token. Both providers must agree on the block, receipt and log. Order by height, transaction position and log position. |
| `pending()` | Show agreed included transfers above finality for display only. Never credit them. Mempool token calls need not appear. |
| `final_height()` | Return the agreed common finalized height and hash. |
| `balance(H)` | Sum historical balances at the agreed canonical hash at H across the house and every journaled deposit address. Read token `balanceOf` for USDT and native balance for ETH from both providers. Include unswept tokens and residual gas once each. |

A deposit identity is `(network, txid, token, to, amount, k)`. Here `k` counts earlier identical transfers in the same transaction, in receipt log order. Log position is not identity. Ignore reverted receipts. Never classify our sweep as a deposit or house funding. Identify it from journaled signed transactions, including replacements. An unexpected USDT transfer to a house address is house funding. Other tokens sent to controlled addresses are foreign inventory, outside asset equations. Scan their logs separately and retain their contract identity.

The cursor contains the last completely scanned block height and hash. It advances only after all dispositions through that block reach the verified backup. On a replaced cursor, find the common ancestor and scan again. Run removals before re-inclusions. The exchange allocates a new occurrence after removal. A failed range or incomplete receipt stops the scan before that block.

For ETH funding, scan successful plain top-level transfers to the house from an active owner inventory address, as in spec 1m section 2. Only these are booked as funding. Exclude journaled top-ups and other internal transfers from funding. Count any other ETH arriving at controlled addresses in holdings, but never book it as funding. Where both providers offer traces, compare them as an optional extra check. Gas is never inferred from ETH transfer logs.

## Sending and sweeps

The house sends withdrawals. A sweep sends tokens from a deposit address to the house. Only final credited or suspense tokens may be swept. Sweep the available final token balance, excluding amounts already committed to live sweeps. A sweep changes no user balance. Wait for final sweep settlement before treating its tokens as house withdrawal liquidity. Do not sweep foreign tokens.

A deposit address needs ETH for gas. Request a house-to-deposit top-up when its final ETH balance cannot cover the sweep's gas limit times its fee cap. Top up only the checked shortfall plus a configured bounded margin. Wait for the top-up to become final before preparing the sweep. Both top-up and sweep are journaled operations with signed attempts. Their internal value transfers do not change the ETH house ledger balance. Actual gas for every final top-up, sweep, withdrawal, bump or cancel reduces the ETH house. Residual ETH remains in `balance(H)`.

One operation may have live attempts per sending address at a time. The house's top-ups and withdrawals share this rule. Serialize allocation under the lease. Derive the next nonce from journaled attempts and the agreed finalized account nonce. A gap, an unexplained nonce use, or a pending external transaction pauses and pages. Never reuse a nonce merely because an RPC mempool forgot it. Rebuild reservations from the journal after restart. A new nonce is permitted only after the prior operation settles or every attempt is dead.

`prepare` signs without sending. Persist sender, chain id, nonce, destination, value, calldata, gas limit, fee caps, txid, signed bytes and operation kind. The fee in a prepared attempt is the maximum `gas_limit × max_fee_per_gas`, not the eventual charge. Reserve sufficient final ETH for that maximum. Reserve tokens for live sends. Refuse overflow or insufficient final liquidity. A replacement uses the same sender, nonce, destination, value and calldata, with higher fee caps accepted by the configured providers. It is a new `bump` attempt. A cancel is a new signed zero-value self-send from that sender, at the same nonce and a sufficient replacement fee. It cannot cancel a different nonce.

Before every mainnet token send, and at startup, both providers check the pinned code hash, zero `basisPointsRate` and `maximumFee`, unpaused status, a false `deprecated()` flag, and blacklist status of the house and all deposit addresses. Check at an agreed block. Failure pauses the rail and pages. Check chain id on every reconnect. Test contracts expose equivalent controls for CI. The service also enforces 1m's allowlist before preparation and broadcast, and its stale-backup stop.

Tether's `transfer` returns no value. A successful token payment requires a successful final receipt and the exact pinned-contract `Transfer` from sender to recipient for the amount. For each block, check each controlled address: its token balance change from the previous block to the end of the block must equal the sum of that block's pinned-contract `Transfer` logs into it minus those out of it. Compare the balances and complete logs from both providers. Our sends are serialised per sender. Concurrent transfers add logs that the sum covers. A mismatch stops settlement and pages. Where both providers offer traces, compare them as an optional extra check. Do not rely on a return value. A reverted receipt, missing log, or mismatched balance is not payment. A mined revert still consumes its nonce and pays gas. Journal its final execution and fee, then permit a new attempt only after resolving that nonce. Unexpected outcomes pause and page.

`broadcast` sends only journaled bytes. Accepted or already known is `Broadcast`; a definite rejection by both is `Refused`; a timeout or mixed outcome is `Unknown`. Resolve either uncertain or refused results with `status` before retry. Never release a hold on a broadcast result. A restart checks status and rebroadcasts the same bytes only after backup and allowlist checks.

`status` uses agreed canonical receipts. A known unfinalized inclusion is `InFlight`. A final successful payment is `Final`, with its block and actual fee `gasUsed × effectiveGasPrice`. A final cancel is a cancellation, never a payment. A final revert is a failed execution with its fee, never a payment. An absent attempt is `NotSent` only when no final nonce conflict exists; it may still be broadcast later. `Dead` requires an agreed final transaction from the same sender with the same nonce and a different txid. Its proof names sender, nonce, spender, receipt and block. Locate the spender in canonical full blocks from the operation's recorded starting height. A nonce count alone is not proof. Missing history is an error.

Watch every proof block in the spec 3 window. If it leaves the chain, recheck status. Reverse a failed withdrawal if its proof no longer holds, restoring the hold and freezing and paging on a negative balance. Watch completed attempts and fees too. Reopen their settlement when their block leaves, and record a new occurrence if re-included. `attempts_final` examines all signed journal attempts, including those of failed operations. Same-nonce replacements cannot both execute on one canonical chain. Attempts at different nonces can both pay after a reversal or operational fault. Record and watch each extra payment and its gas, reverse it on removal, and reapply it on re-inclusion. Never count a cancel or revert as a payment.

## Reconciliation

At journal cut W and agreed final block H, use spec 3's equation per asset:

`sum(balance(H)) + final_unjournaled_out - final_unjournaled_in = owed(W)`.

List every final external deposit and outgoing payment missing at W by identity and occurrence. Include actual gas from all final attempts missing at W in ETH outflows. Include mined reverts and cancels. Internal sweeps and top-ups contribute no principal to either side. Their fees do. Match each fee to its execution occurrence exactly once. Compare both providers at H before publishing the cut. List foreign inventory separately. Any difference pages. On mainnet, any difference pauses credits and withdrawals for the affected asset. Apply spec 3's shortage stop on testnets.

## Exchange format 2 amendment

The exchange's developer writes this amendment as part of spec 1m's gate 2. This backend's code waits for it. The exchange amendment must specify encodings, keys, writer transitions, database constraints, replay, snapshots, line checker and shared valid and invalid vectors before implementation. It must add or amend:

- `deposit_address`: derivation index and network-scoped uniqueness; journal the house index as well. Replay rejects collisions and changed assignments.
- `sweep_requested`: operation id, rail, source, house destination, token and amount. Its principal never changes user or house balances. Make requests idempotent and prevent overlapping reservations.
- A journaled gas-top-up request with operation id, source, destination and wei amount. Its principal is internal. Link it to its sweep and reserve house ETH.
- Extend `withdrawal_prepared`, `withdrawal_broadcast` and `withdrawal_sent` attempt kinds to identify withdrawals, sweeps and top-ups. Preserve `send`, `bump` and `cancel`. Store signed bytes, sender, nonce, chain id, fee caps and gas limit. Enforce nonce ownership and replacement consistency across all operations.
- Record final execution occurrences, including successful sends, cancels and reverts, with receipt, block, actual gas and outcome. Debit the ETH house once per occurrence. Reverse that debit on removal and reapply on re-inclusion. A sweep settles only after its verified token transfer.
- Extend failure and failure reversal proofs to Ethereum nonce spenders. Define sweep and top-up settlement, failure, reversal, retries and reservations. Never release a withdrawal hold until all live attempts are dead.
- Extend `withdrawal_paid_twice` with occurrence and removal/re-inclusion lifecycle. Charge the user and ETH house once per extra payment. Freeze and page if the user becomes negative. Define settlement by the earliest final paying attempt in canonical order.
- Extend cursors, identities, rail configuration and reconciliation to include token contracts, block hashes, ETH gas, internal transfers and final unjournaled execution fees. Pin the mainnet contract and code hash. Enforce 1m's rail, cap and allowlist rules in replay.
- Update the line checker and vectors first. Reject duplicate indexes or nonces, invalid attempt transitions, duplicate fees, unproved failures, wrong token, and internal transfers presented as funding. Check replay and snapshot restoration against the same vectors.

The custody API must replace Bitcoin-only `Outpoint` and fixed-fee assumptions with rail-specific reservations, signed transaction metadata and execution outcomes. Keep Bitcoin behaviour intact. Pass all live operations and signed attempts from the journal; the backend holds no durable nonce state.

## Build or buy

| Need | Considered | Choice |
| --- | --- | --- |
| Rust Ethereum RPC, ABI and signing | Alloy, ethers-rs, web3 libraries | Alloy. Spec 1m selects it; its typed transactions and signing avoid hand-written encoding. Ethers-rs and Rust web3 add a second stack without a pilot benefit. |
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
| Concurrent house operations reserve different times, never the same live nonce | `one_live_operation_per_sender` |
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

## Certification

Run the complete workspace suite with anvil in CI. Fail if anvil or either provider endpoint is unavailable. On Sepolia, deploy and pin `tUSDT`, mint to an outside wallet, and fund the ETH house. Deposit to an account, observe pending and final credit, top up and sweep, then withdraw to the test wallet. Check each receipt, fee, journal record, backup gate and reconciliation cut against both providers. Exercise a replacement and cancel with test funds. Record deployment details, transaction ids, provider agreement and results in the certification evidence. Mainnet starts only after spec 1m approval, the key restore drill, contract checks and pilot controls pass.
