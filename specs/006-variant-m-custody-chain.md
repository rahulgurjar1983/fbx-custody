# Spec 6: the Variant M custody chain (Money v0, S5 to S10)

Status: plan, draft 6. Class A (custody, keys, money). This is the custody build plan for
Money v0 (exchange `specs/001zzh-money-v0.md`, called 1zzh below) and the real-money plan version
2.1, sections 2, 4 and 10. Rule numbers V1 to V21 and gaps G1 to G7 refer to 1zzh. Money v0
decides the money rules. This spec decides where custody implements them and replaces the old
queue for slices 19 to 24. The scope is one owner, one separate money journal and the proposed
US$100 holdings stop (V1, V2, V15, V16).

**Summary for the owner.** You fund the house directly. Deposits stay where they arrive. Custody
pays withdrawals from the house after checking finalized funds and recording the exact unsigned
transaction. Your laptop checks the journaled transaction and your own address list before it
asks the device. Custody stops sending at closing.

## 1. Today's code

Custody references are at this spec's base, `82436a7`, unless a branch is named. Exchange
references marked “checkout” are from the local Money v0 worktree. The custody fixture still
pins a different revision at `check/exchange.sh:3`. A route read in the checkout is not evidence
that the fixture pin supports it.

| Claim | Where |
| --- | --- |
| The shared interface has Bitcoin networks, a hash and height type, scalar balances and outpoint reservations | `crates/fbx-custody-api/src/lib.rs:11-18`, `:88-96`, `:232-303` |
| The node's existing wallet signs. Its planner uses wallet funding and keeps the outpoints, and change already names the house | `crates/fbx-custody-node/src/lib.rs:527-552`, `crates/fbx-custody-node/src/write.rs:318-338`, `:825-887` |
| The Ethereum reader already checks paired finality. Public derivation takes an xpub. Mnemonic derivation and node-side sends also exist | `crates/fbx-custody-ethereum/src/providers.rs:330-376`, `crates/fbx-custody-ethereum/src/lib.rs:275-285`, `:324-375` |
| The service has lease and backup gates, watch and cursor reads, and an asset cut with total owed | `crates/fbx-custody-service/src/lib.rs:778-811`, `:1626-1634`, `:1959-1981`, `:2089-2179`, `:2354`, `:2554` |
| Slice 18 is on a separate branch. Its device interface takes a planned PSBT, and its CLI uses a one-shot session with a debug test signer | `q/18:crates/fbx-custody-manual/src/session.rs:30-55`, `q/18:crates/fbx-custody-manual/src/main.rs:40-113` |
| The checkout has fenced authorization, pause, reconciliation, removal, reopen and both recovery routes. Authorization and watch still carry the old terms, and watch omits authorization time | Checkout `crates/fbx-api/src/internal.rs:132-167`, `:412-462`, `:735-754`, `:858-874`; `crates/fbx-api/src/internal_protocol.rs:1622-1662`, `:2334-2386`; 1zzh G6 |
| The checkout's journal answer carries `mainnet`, limits and rails. The asset cut returns a position and total owed. The watch answer has no view position or address inventory | Checkout `crates/fbx-api/src/internal_protocol.rs:2020-2072`, `:2360-2386` |
| Signed address binding and the two-key house, resume and closing records have exchange routes | Checkout `crates/fbx-api/src/internal.rs:286-331`, `:189-192`, `:1271-1297` |

## 2. Decisions

### D1 to D3. Fixed addresses and public imports

| Use | House, index 0 | Deposit, index 1 | Public import |
| --- | --- | --- | --- |
| BTC | `m/84'/0'/0'/0/0` | `m/84'/0'/0'/0/1` | Bitcoin Core imports BIP84 receive and change descriptors from the hidden wallet's `m/84'/0'/0'` account xpub and device fingerprint |
| USDT on Ethereum | `m/44'/60'/0'/0/0` | `m/44'/60'/0'/0/1` | The Ethereum listener imports the device's `m/44'/60'/0'/0` xpub and uses public child derivation |
| ETH gas rail | Same Ethereum house | No deposit binding | The same Ethereum xpub and index-0 address, under the ETH house binding |

These are V9 and V21's standard paths. For testnet4 and regtest Bitcoin use the test coin type
`1'` at the same account and indexes (V21.1). Ethereum rehearsal uses the same path shape with
the test wallet and the rehearsal chain pin. The ETH rail is for gas (V18.1 and spec 3b
`specs/003b-ethereum-usdt.md:19`), so the listener also inventories ETH at Ethereum index 1 for
V13 and V14. Custody offers exactly the fixed journal bindings above. Bitcoin change pays index
0 on the receive branch. Watch-only import of the change branch is for inventory and recovery.
Keep the descriptor ranges and their birth timestamp in the public backup. On a pruned restore
import before sync passes the birth block, or obtain the missing history before accepting the
inventory.

The daemon checks the wallet's network, descriptor origins, ranges and disabled private keys
before accepting any work, and compares journaled bindings with the fixed derivations. A repeat
binding must resolve to the same address. A different address, extra index or wrong account
stops the operation. Do not allocate from Core's next index. The Ethereum listener checks both
providers against the chain and contract pins before use (D10). It derives only indexes 0 and 1.
The laptop derives the addresses independently from the device's xpubs. Before a binding is
signed, both operators check its fixed path and the owner checks the full address on the device
against the operator packet (D13). Exposure waits for the verified run to cover the binding.

V4 and 1zzh section 3 govern both deferrals. **Sweeps** and **gas top-ups** return only for a
second depositor or a float that must be recycled. The daemon refuses requests for either operation. The Money v0 planner, listener client,
daemon, laptop and recovery flow have only withdrawal attempts. Chain receipts to the fixed
house address use the existing `house_funded` classification (V4.2). Deposit addresses are read
for credit, reconciliation and recovery.

### D4, D5 and D8. Who checks a withdrawal

| Boundary | What runs and what it reads |
| --- | --- |
| Daemon before authorization | Under the current lease, read the journal launch, rail state, request or command, verified position and current watch, including authorizations with no preparation. Serialize the admission and authorization per rail, including across retries. Reread watch after an uncertain writer reply before retrying. Refuse a second withdrawal while any attempt of the first is live (V20). Read the agreed finalized cut and enforce V5.3. On BTC, select only spendable house outputs at that cut and read each named input's previous output from the node by outpoint, checking the parent txid, value and house script. Exclude spent or reserved inputs except the resources intentionally reused by a replacement. On Ethereum, read the house USDT balance, house ETH reserve and nonce from both providers, using the same cut for the balances. An unexplained nonce or disagreement stops planning. A short house leaves the request waiting for liquidity and pages the agent. |
| Journal before the device | Build and decode the whole unsigned transaction before asking for `attempt_authorized`. Submit the complete BTC non-witness serialization in order, the fee, and the node-read value of each input, or the complete unsigned EIP-1559 transaction, house sender and maximum fee for USDT (V19.1, G6). Record the BTC txid fixed by those bytes. Read the authorization back and wait for a fresh verified run covering it in the current generation (V2.12, V10, V19). |
| Laptop before the device | Read that journal authorization, the current live attempts and the verified position through the listener. Require the intended launch, current session and matching whole unsigned transaction. Independently fetch each Bitcoin prevout from the node through the read-only path, verify its parent txid, value and script, and recompute the fee from the inputs and outputs. Compare with the journal and the PSBT. Require every input and every change output to pay the laptop's derived house script. For USDT check the complete type-2 envelope and require the derived house sender. Refuse a second live withdrawal on the rail. Check the destination against the owner's laptop-local list (one per asset, written from his wallet, V11). The cancel exception uses the laptop's derived house address on either chain. |
| Laptop and daemon after the device | Laptop finalizes Bitcoin locally and checks the result before it hands bytes to the daemon. The daemon independently decodes and checks those bytes against the journaled authorization, node-read values and its public keys before posting `withdrawal_prepared`. The verified-run gate checks that the preparation is covered. Recheck the current lease and rail immediately before preparation and broadcast, and broadcast only the exact journaled bytes. The laptop has no broadcast path (V10, V19 and 1zzh D4). |

The writer's checks are the floor (V5.1, V10, V12.2). G2 is handled by the daemon's input
selection, the laptop's independent check, and reconciliation of inputs and house balances.
G3 is handled by the daemon's finalized house balance and reserve check before every
authorization. The laptop verifies the signed terms and fee bounds. Only the V19.7 exception
requires the laptop also to check finalized excess fee-coin balance and the evidence with both
operator signatures. There is no writer-side balance field to substitute for these reads.

**Bitcoin.** The PSBT is a carrier for the authorized transaction. Insert checked parents and
house key origins from the public derivation. Check version, lock time, sequences, exact input
and output order, empty scriptSigs, and `SIGHASH_ALL` as in V19.1 and spec 1zs section 2.3.
Reject unexpected PSBT fields and key paths. Validate each P2WPKH witness and signature against
the checked prevout, require strict DER and low S, then compare the stripped signed bytes and
txid with the journaled unsigned transaction. Refuse wrong, extra or reordered outputs and
fees outside V5 and V12. Core's signing and finalizing RPCs are outside the manual path.

**Ethereum.** Use the pinned network and contract. Compare chain id, nonce, both gas prices,
gas limit, recipient, value, calldata and empty access list. Require the V10.2 send or cancel
shape and recover the derived house sender from the signature. Check the effective fee bound
with checked arithmetic. Use the actual receipt gas for outcomes, including failed
executions. The gas rail supplies the fee coin only.

**Manual replacement.** Both daemon and laptop enforce V11 and V12. A command from the owner
is required. The attempt is fenced and conflicts with every live attempt of that withdrawal:
same house nonce on Ethereum, overlapping inputs with each live attempt on Bitcoin, subject
also to the writer's wider Bitcoin conflict rule (V12.2). For the expired unprepared cancel,
use V19.4's same reserved resource and V12.2's evidence and expiry exception. Bitcoin cancel
outputs all pay the derived house. Ethereum cancel is the zero-value, empty-data house
self-send. Keep and watch all attempts and keep the hold until finalized evidence decides the
winner. A stalled fee follows V12.6 and V19.7, with the whole cancel fee checked against excess
above the reserve at the finalized cut. Refuse one wei or one sat short. There is no automatic
replacement or extra closing reserve.

**Interface.** Keep the shared read boundary small: checked base-unit amounts, chain and token
identity, block hash with height, per-address holdings at the cut. Widen for Ethereum without
truncation and enforce the journal bound (spec 3b, `specs/003b-ethereum-usdt.md:9`). Use separate
outpoint and sender/nonce reservations for withdrawal attempts. Keep reservation order
separate from the ordered Bitcoin transaction. In the manual path, only a checked journal
binding yields a device request, only checked signatures can be prepared, and only
verified journal bytes can reach broadcast. Keep the constructors behind those checks.
On restart the types are reconstructed by rerunning the checks from the journal and chain.

### D6 and D7. Outcomes, fencing and recovery

**One keyless daemon.** Reuse the service's lease and verified-run gate (section 1). Run the
laptop client over the owner-only private path in V1.6, authenticating the operator session.
Only the daemon holds the writer lease. It renews independently of device calls, and bounded
monitor progress controls liveness. Bound startup and each monitor pass using the service's
existing call bounds. An incomplete pass pages and pauses the unchecked rails. A hung monitor
stops renewal and lets the lease lapse even during a device session. Lease loss or a journal
generation change invalidates every device session and drops unjournaled signed bytes. When merely short of
lease room, wait for renewal and recheck, using the existing `room` rule
(`crates/fbx-custody-service/src/pass.rs:786-794`). A broadcast already handed to transport
at lease loss can deliver only journaled, backed-up bytes. The new holder watches it before
acting. Keep signatures in memory until journaled and keep no signed copy outside the journal
(V9.5, V19.3 and 1zzh D4). A lost preparation reply is resolved by rereading the journal.

**Recovery is from authorization.** Under a new lease, read the journal and verify the live
authorization and its freshness again. Preserve the original authorization fence as data.
Watch BTC by the authorized txid and all its outpoints, and USDT by house sender and nonce,
starting at authorization (V19.5). If eligible for re-signing, reconstruct the carrier from
the same journaled unsigned transaction and checked node facts. Refunding a PSBT or
re-estimating its fee would change what was authorized. For ordinary signing preserve slice
18's device age guard, using verified time with its allowed staleness accounted for. Missing
time refuses re-signing. Once the writer expiry is reached, use the owner-commanded recovery
cancel under V12.2 and V19.4, or the stall paths in V19.7. Preparing again and fencing are
separate steps from declaring an outcome. An unresolved authorization blocks new withdrawals
and blocks resume.

**Final outcomes.** Apply V19.4: a finalized BTC spender decides paid or dead by txid and
outpoint, and a finalized Ethereum transaction must consume the right house nonce. USDT paid
needs V8 and the authorized call. A matching reverted execution or finalized empty house
cancel consumes the nonce and is dead, with gas accounted for. Uncertain evidence keeps the
hold and follows plan 1zzc. Use `recovered` and `recovered_executed` for the R1x cases only,
with final evidence. Recovery preparations are never broadcast (V19.4). Shared outcome code
may be reused from the service, but money-path decisions use these gates.

**Restore.** Follow V14's backup and pause order. Rebuild the address inventory from the
journal, watched descriptor ranges and both Ethereum indexes at the cut, with history since
launch. Rebuild attempt state from authorizations, preparations and finalized spend/nonce
evidence. Use a fresh laptop client and lease on the daemon. Reconcile at the same position
and cut before the two-key resume. Exercise the four V19.6 crash boundaries on both chains,
plus a crash before the first device call lasting past expiry. The recovery device signs
from the seed and passphrase in the rehearsal. See gates 11 and 12 and the V19 row of 1zzh
section 5.

### D9 to D12 and D16. Chain evidence and the listener

- **V6.** BTC credits and outcomes need six confirmations on the node with an agreeing
  explorer. Ethereum uses a common finalized height and hash from both providers. Each minute
  use the journal's live dispositions, outcomes, resolutions and cursor to check counted hashes
  at their heights for the whole journal life. A changed ancestry, missing evidence, stale source
  or disagreement pauses the affected rail with the existing `node` or `provider` cause
  (G5). Never advance a cursor on uncertain evidence.
- **V7, G1 and 1zzh D5.** Keep the daemon's usual feed and outcome loop from auto-reversing.
  The operator reversal command checks canonicality, finalized replacement ancestry, the
  evidence digest and both signatures before calling the fenced removal or reopen route
  for the affected occurrence. Keep the signed evidence beside the journal and in the
  backup. Use a clean reconciliation and two-key resume.
- **V8.** On both providers pin chain id and genesis, then verify Tether code and controls
  under 1m. For every counted receipt compare the block, receipt and exact log, contract
  state at that block, and beginning-to-end block balance movements against its logs at the
  affected addresses. A discrepancy pauses progress and keeps a payment's hold. Use
  H4's Tether-shaped fixture for no-return transfers, bad logs, fees, paused or changed code,
  and a balance movement without a log. Keep the public mint fixture for its own tests.
- **D16.** Keep the deposit identity and its existing `k` rule (`specs/003-testnet-custody.md:104-109`; 1zzh V7.5).
  An occurrence added after a reversal uses the same identity when the transfer is the
  same. Origin checks and suspense classification follow 1m and V1.7.
- **Listener.** Reuse the existing address, watch, lease, verified run, cursor, credit, outcome,
  recovery, pause, cut and reconciliation routes where they meet the rule. See section 4
  for missing fields and required exchange work. For chain selection, read the journal and
  configured launch pin before opening a wallet. The automated service must refuse money
  and manual rehearsal journals. Keep the live test-rules service's wallet and existing
  behavior on its own path, including the old journal answer. Its legacy classification
  checks `mainnet` and `deposit_day` as applicable, and refuses a malformed reply. The
  full profile gate waits for V18 and the journal read in section 4.

### D13 to D15 and D17. Ceremony, screen and backups

Use the device and pinned tool family in V9 and 1zzh section 6. The owner enters the passphrase
on the device. Keep key material, private descriptors and the device passphrase off all servers
and server backups. Save the recovery seed and passphrase offline per V9.7. Keep public backup
material private and include key origins, descriptor birth data, both journal bindings and the
owner's ceremony packet. No mnemonic parsing or node-wallet signing in the money release
graph. The test fixture path can use its own test keys.

The laptop and the operator's independent packet use ceremony xpubs taken directly from the
device. Before signing an address record, compare the path and every address character with
the device. Before signing a send or cancel, check the address, amount and fee on the device
against the packet and the owner's own wallet. Unknown contract warnings stop a mainnet send.
Check emulator screens through the production device client, and prove the physical display
on the supported release before funding. V21.2's separate Suite proof covers all four addresses,
both Ethereum indexes and all six rehearsal dust sends, including BTC coin control. These are
owner-operated rehearsal sends. No device or Suite proof is recorded as passed here.

### Reconciliation, funding stop and closing

Fix one journal position W for the run and one finalized hash and height H per rail (V13).
Use the same Ethereum H for USDT and its fee coin. The daemon reads the owed accounts,
bindings, cursor, live authorizations and observations as of W. It reads each address balance
and transfer from the specified H, checking that H remains canonical. Retry on an inconsistent
view. Use V13's pending and unjournaled categories, book each actual ETH gas fee once, and list
foreign tokens outside the equation. Check house inputs and the one-live-withdrawal invariant
again. On any difference pause the affected asset and fee coin and page. Resume requires
V13.4. Use V15's US$100 stop and under-US$90 threshold with 1m's fresh-price rules as used by
V2.6. Use the existing funding-stop flag for address display (V15.3). A bad source or failed
reconciliation also invokes the applicable rail pause.

V17 and 1zzh D9 govern closing. Use the ordinary withdrawal path while open. Before the final
snapshot, stop admitting new sessions and quiesce in-flight writer and broadcast calls, then
refresh the view at W. Require V17.2's closing conditions, final evidence on both chains and
both operators' signatures on the inventory digest. Include acknowledged attempts by
authorized BTC txid or Ethereum sender and nonce, amounts and identifiers, and the owner
and exchange account groups from V13. Wait when a cut cannot be proved. Under G7, disable all
custody signing and sends, including retries, before making the journal volume read-only and
listing the launch hash as closed. Startup and the laptop refuse that launch hash, even for a
cancel. The owner's later Suite use follows V17.5 and V21.3. G4 needs no custody or journal
machinery.

## 3. The hidden work

The old H1 interface work is S5. The daemon and BTC device path are S6. The public Ethereum
binding, provider pin and finalized feed are S7. The USDT device path is S8. Ancestry,
replacement, outcomes and recovery are S9. Reconciliation, funding stop and closing evidence
are S10. The checkout exposes both recovery routes. Verify their request and outcome contracts
and pin the fixture before using them. The old H10 and H11 exchange work is still called out
where its data or operator check is needed. Keep the writer witness and sighash layer as a
precondition of kept rehearsal evidence (V19.1, old review issue #503). Check the actual
release at that gate.

## 4. Order and each slice's acceptance

Each row is a separate Class A build, sized to one outcome family for a build and review in
less than a day. Tests first in their own commit, with the red outcome, then the implementation.
Use real regtest, anvil, pinned exchange fixtures and the device emulator as applicable. Each
row's named proofs are planned. Finish with the Class A wrong builds and journey review and
the 1zzh section 5 gates on the exact release. The production-shaped rehearsal and any
real-funding approval stay with plan S14 and S15.

**Exchange prerequisites.**

| Needed first | Existing evidence and remaining work |
| --- | --- |
| S1b, launch | V18's approved profile, launch renderer and check. Offline or test-chain-only work can start against today's exchange. No money launch until S1b. |
| S1c, signing recovery | G6 and V19.2. Need the complete body on authorization and watch, including node-read Bitcoin values and fees, a journal timestamp for each authorization and all live attempts before preparation. The checkout's fields are listed in section 1. Require the writer and replay to check the new body and the same transaction at preparation, including V19.1's BTC shape. Pin that release before integrating a signing session. |
| Journal and address reads (old H10) | Need explicit manual rehearsal classification and journaled house/deposit bindings with account and position. Today's journal and watch response shapes are in section 1. Refuse missing data on the money path. |
| Operator binding check (old H11) | Require the operator tool to check the fixed paths using independently imported ceremony xpubs before the two-key binding is signed. The existing signed routes are in section 1. Offline derivation can start before that tool. |
| Verified-run and outcomes | S3 provides the deployment verifier. Use the existing listener gate in fixture work. Pin a release exposing the recovery calls before testing R1x, and account for V2.8 and V12.7 before funding (S12, issues #518 and #521). |
| Positioned reconciliation view | Need a trustworthy W across the owed accounts, binding, cursor and watch reads, and the per-account and house/fee breakdown required for the closing evidence. Today's asset cut and watch are separate reads (section 1 and checkout `crates/fbx-server/src/ledgers.rs:7015-7023`). Use position-consistent journal replay or have the exchange expose reads explicitly tied to W. Repeated unpositioned reads do not establish W. Require aligned W also before sharing a cut between ETH gas and USDT. |

Paths below are relative to custody. In the table, `api`, `node`, `ethereum`, `service`,
`manual` and `drill` mean `crates/fbx-custody-<name>/`. New files are marked as such. The `manual` crate comes from `q/18` as noted in
section 1. “Today” means no prior exchange-side change for the row, after its custody
dependencies. It does not qualify the fixture as Money v0 launch evidence. A row with an
exchange prerequisite may still develop its pure checks before integration. Each proof family
gets a README Verify row when built (`README.md:51`, `:65`, `:182`).

| Slice and gate | Custody depends on | Exchange needed first | Custody files and starting points | Proof by outcome |
| --- | --- | --- | --- | --- |
| S5a (A), checked amounts and Ethereum network names | — | Today | `api/src/lib.rs:11,110,262`; amount consumers in `node/src/lib.rs:1119`, `service/src/lib.rs:2098`, `service/src/pass.rs:576`; `drill/src/lib.rs:954` | `an_ethereum_amount_above_the_journal_bound_is_refused`, `bitcoin_amounts_round_trip_losslessly` |
| S5b (A), cut and reservation types | S5a | Today | `api/src/lib.rs:88,255,273,290,319`, `node/src/lib.rs:1112`, `node/src/write.rs:1404`, `service/src/pass.rs:568`, `drill/src/lib.rs:954`, `ethereum/src/providers.rs:8,330` | `a_final_read_names_the_hash_and_height_it_used`, `a_sender_nonce_reservation_cannot_be_used_as_bitcoin_outpoints` |
| S5c (A), separate the service outcome pass and manual signing boundary | S5b | Today | `api/src/lib.rs:413,483`, `service/src/pass.rs:1349,2324`, `node/src/write.rs:1529,1596`, `service/tests/withdrawals.rs:738` | `restored_bytes_cannot_skip_the_manual_broadcast_gate`, `the_test_pilot_still_signs_bumps_and_rebroadcasts` |
| S6a (A), daemon lease and laptop session transport | S5c, slice 18 | Today for transport and lease; launch classification waits for S1b and journal read | `q/18:manual/src/main.rs:40`, `q/18:manual/src/session.rs:40`, `q/18:manual/Cargo.toml:15-23`, `service/src/lib.rs:2354,2556`, `service/src/main.rs:25,85`, `service/tests/pilot_wallet.rs:343`; new `manual/src/daemon.rs` | `a_lost_lease_discards_a_laptops_reply`, `a_blocked_device_cannot_keep_a_dead_monitor_alive`, `the_hot_service_refuses_a_manual_launch` |
| S6b (A), public BTC wallet and bindings | S5b, S6a for binding | Today for import; journal/address read and operator check for binding | `node/src/lib.rs:527,874`, `node/src/write.rs:1733`, `service/src/lib.rs:1586`, `service/tests/deposits.rs:267`; new `node/src/watch_only.rs` | `a_wallet_with_private_keys_is_refused`, `restore_derives_the_same_two_bitcoin_addresses`, `a_binding_waits_for_the_verified_run` |
| S6c (A), six-confirmation BTC feed and house receipts | S6b | Today for chain proof and current credit/cursor route; binding read for money integration | `node/src/lib.rs:1027,1112`, `service/src/pass.rs:1002`, `service/tests/deposits.rs:351,403` | `a_bitcoin_credit_waits_for_six_confirmations_and_an_agreeing_explorer`, `a_final_bitcoin_house_receipt_is_house_funded` |
| S6d (A), BTC liquidity and unsigned plan | S6b | Today for planner; S1c at the authorization boundary in S6f | `node/src/write.rs:825,850,912`, `node/tests/plan.rs:85,185`; new `node/src/write/house_plan.rs` | `a_deposit_output_cannot_fund_a_withdrawal`, `a_bitcoin_plan_waits_until_the_house_covers_amount_and_fee_at_the_cut` |
| S6e (A), laptop BTC check and HWI | S6d; H3 spike | Today for emulator and transaction checks | `node/src/write.rs:912` for existing terms checks, `q/18:manual/src/session.rs:40`; new `manual/src/laptop.rs`, `manual/src/laptop/hwi.rs` and `manual/tests/device.rs` | `a_forged_psbt_prevout_is_refused`, `the_laptop_refuses_bitcoin_tampering_and_an_unlisted_destination`, `hwi_returns_the_exact_transaction_and_shows_the_payment` |
| S6f (A), BTC authorization, preparation and broadcast | S6a, S6d, S6e | S1c, manual journal read and S1b for mainnet | `service/src/lib.rs:1626,2556`, `service/src/pass.rs:2324`, `node/src/write.rs:1672`, `q/18:manual/src/session.rs:40`; new `manual/tests/money_withdrawals.rs` | `the_device_waits_for_the_complete_verified_authorization`, `broadcast_waits_for_the_verified_preparation`, `a_second_live_bitcoin_withdrawal_is_refused_on_both_sides` |
| S7a (A), Ethereum xpub and fixed bindings | S5b, S6a for binding | Today for public import; journal/address read and operator check for binding | `ethereum/src/lib.rs:324,363`, `ethereum/Cargo.toml:12`, `ethereum/tests/derivation_uses_supplied_index.rs:6`, `service/src/lib.rs:1586`, `Cargo.lock` | `the_ethereum_listener_derives_only_the_two_ceremony_addresses`, `the_money_release_links_no_mnemonic_parser`, `only_usdt_binds_the_ethereum_deposit` |
| S7b (A), pinned paired reads | S5b | Today; network/contract pins follow V18 for money | `ethereum/src/providers.rs:101,191,229,330,362`, `ethereum/tests/providers.rs:67` | `two_agreeing_providers_on_the_wrong_chain_are_refused`, `the_finalized_cut_requires_both_sources`, `every_genesis_pin_matches_its_independent_source` |
| S7c (A), finalized Ethereum deposit feed and house funding | S7a, S7b, S9a | Today for feed integration with credit/cursor; binding read for money | `ethereum/src/providers.rs:177,330`, `service/src/pass.rs:1002`, `service/tests/deposits.rs:403`; new `ethereum/src/deposits.rs` | `a_usdt_credit_waits_for_finality_and_receipt_evidence`, `house_usdt_and_direct_eth_funding_are_house_receipts`, `a_lost_cursor_reply_does_not_duplicate_a_credit` |
| S8a (A), unsigned USDT plan and gas reserve | S5b, S7a, S7b | Today for codec and planner | `ethereum/src/lib.rs:174,283`, `ethereum/Cargo.toml:12`, `Cargo.lock`; new `ethereum/src/transaction.rs` and `ethereum/src/house_plan.rs` | `type_two_bytes_match_anvils_decoder`, `usdt_waits_until_the_finalized_house_covers_tokens_and_gas_reserve` |
| S8b (A), laptop USDT check and device client | S8a; H3 spike | Today for emulator and signature checks | `q/18:manual/src/session.rs:40`; new `manual/src/laptop/trezor.rs`, `manual/tests/device.rs` from S6e, and S8a's codec | `the_laptop_refuses_tampered_usdt_fields_or_a_wrong_sender`, `the_emulator_shows_the_usdt_recipient_amount_and_fee` |
| S8c (A), USDT authorization, preparation and broadcast | S6f, S7c, S8b | S1c and S1b for mainnet | `q/18:manual/src/session.rs:40`, `service/src/lib.rs:1626,2556`, `ethereum/src/providers.rs:177`; `manual/tests/money_withdrawals.rs` from S6f | `a_usdt_send_broadcasts_only_the_backed_up_bytes`, `two_daemons_cannot_duplicate_a_usdt_withdrawal`, `the_laptop_refuses_a_second_live_usdt_withdrawal` |
| S9a (A), receipt evidence shared by feed and outcomes | S7b, H4 fixture | Today | `ethereum/src/providers.rs:177,330`, `ethereum/src/lib.rs:292`, `q/h4-token:contracts/UsdtShapedToken.sol:12,58,121`; new `ethereum/src/receipt_evidence.rs` and `ethereum/tests/receipt_evidence.rs` | `both_receipts_and_block_balances_must_agree`, `fee_paused_and_unexplained_balance_changes_cannot_count` |
| S9b (A), counted ancestry and pause | S6c, S7c | Checkout watch, cursors and rail pause; S1c and a positioned view where needed for complete outcome ancestry | `service/src/lib.rs:1626,1959`, `service/src/pass.rs:835,1002`, `ethereum/src/providers.rs:341`, `service/tests/deposits.rs:519` | `a_changed_counted_hash_pauses_without_reversal`, `a_provider_failure_pauses_and_leaves_the_cursor` |
| S9c (A), BTC manual replacement and expiry cancel | S6f | S1c for live unsigned terms and time | `node/src/write.rs:1425,1469,1769`, `node/tests/plan.rs:260,322`, `q/18:manual/src/session.rs:40`; new `manual/src/replacement.rs` and `manual/tests/replacement.rs` | `a_bitcoin_replacement_conflicts_with_every_live_attempt`, `an_expired_unprepared_bitcoin_attempt_is_fenced_by_a_final_house_cancel` |
| S9d (A), USDT manual replacement and expiry cancel | S8c, S9c for shared command and fee-exception gates | S1c for live unsigned terms and time | `ethereum/src/providers.rs:177`, `q/18:manual/src/session.rs:40`; `ethereum/src/house_plan.rs` from S8a, `manual/src/replacement.rs` and `manual/tests/replacement.rs` from S9c | `only_an_owner_command_reuses_the_live_house_nonce`, `a_cancel_with_the_wrong_house_data_is_refused`, `a_higher_fee_cancel_one_wei_over_excess_is_refused` |
| S9e (A), BTC final outcomes and recovery | S6c, S6f, S9c | S1c watch and time; checkout R1x route pinned | `node/src/write.rs:727,1769`, `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `service/tests/withdrawals.rs:738`; new `manual/tests/money_recovery.rs` | `bitcoin_restarts_from_authorization_and_pays_once_or_is_fenced`, `a_mined_unprepared_bitcoin_attempt_is_recorded_with_its_outcome` |
| S9f (A), USDT final outcomes and recovery | S8c, S9a, S9d; reuse S9e restart cases | S1c watch and time; checkout recovery and failed execution routes pinned | `ethereum/src/providers.rs:177`, `service/src/lib.rs:1626`, `service/src/pass.rs:1349`; `manual/tests/money_recovery.rs` from S9e | `usdt_restarts_from_authorization_and_pays_once_or_is_fenced`, `a_final_revert_consumes_the_nonce_and_books_only_gas`, `an_uncertain_receipt_keeps_the_hold` |
| S10a (A), one W and finalized H, BTC reconciliation | S6c, S9e | Positioned reconciliation view; current cut/reconcile for fixture work | `service/src/lib.rs:2089,2168`, `service/src/pass.rs:474,568`, `service/tests/reconciliation.rs:261,446` | `mixed_journal_positions_cannot_reconcile`, `a_bitcoin_in_flight_payment_creates_no_difference`, `a_bitcoin_shortage_or_surplus_pauses_and_pages` |
| S10b (A), USDT and gas at the same cut | S10a, S9f | Positioned reconciliation view, with the current reconciliation entries for actual gas (1zzh V13) | `service/src/lib.rs:2098,2168`, `service/src/pass.rs:667`, `ethereum/src/providers.rs:330`, `service/tests/reconciliation.rs:261` | `unrecorded_final_gas_counts_once_at_the_token_cut`, `a_usdt_or_gas_difference_pauses_and_pages`, `a_busy_rail_with_two_live_withdrawals_is_detected` |
| S10c (A), manual reversal and resume checks | S9b, S10b | Existing remove, reopen and two-key resume routes; verify mainnet behavior at the integration gate (1zzh section 7) | `service/src/lib.rs:2010`, `service/src/pass.rs:835`, `service/tests/deposits.rs:519`; new `manual/src/reversal.rs` and `manual/tests/reversal.rs` | `a_still_canonical_credit_or_one_signature_cannot_reverse`, `a_lost_completion_restores_the_hold`, `a_clean_cut_and_two_keys_are_required_to_resume` |
| S10d (A), priced funding stop | S10b | Checkout funding stop, rail state and BTC reference price routes; S2 owns launch preflight | `service/src/lib.rs:2168`, `service/src/pass.rs:334`; new `manual/src/funding_stop.rs` and `manual/tests/funding_stop.rs` | `unpriced_or_over_stop_holdings_stop_funding`, `only_fresh_prices_below_the_resume_threshold_clear_the_funding_stop` |
| S10e (A), restore inventory and closing evidence | S10b, S10c; S9e and S9f for attempts | Positioned view, S1b, S1c; existing closing route plus G7 runbook control | `service/src/pass.rs:474`, `service/tests/recovery.rs:347`, `q/18:manual/src/main.rs:40`; new `manual/src/closing.rs` and `manual/tests/closing.rs` | `restore_accounts_for_every_exposed_address_and_live_attempt`, `closing_waits_for_both_cuts_and_lists_acknowledged_items`, `custody_sends_nothing_after_closing_even_on_restart` |

## 5. Gates on the complete journey

Use 1zzh section 5 as the gate table. Exercise the full ordinary path, refusal paths, manual
replacement race, expiry and high-fee stall, reorganisation and signed reversal, restore and
closing. For the fee exception, include exact excess, one unit short, above the cap ceiling and
missing second signature. For BTC and USDT include a crash at each V19.6 boundary, lost replies
and a new daemon holder. For closing cover an unattempted request, a blocked live withdrawal,
both customer obligations and exchange accounts, and a late arrival after the final cut.

Owner and real-device gates are V3, V9, V14, V17 and V21. The two-chain dress rehearsal uses
testnet4 and Sepolia, the exact release and the money custody path. The independent verification,
zero-funded clean period and explicit per-transfer go remain V2's funding gates.

## 6. Build or buy

Use the prior spike and Money v0's choices (V9 and 1zzh section 6): HWI 3.2.0, trezorlib
0.20.2 and Bitcoin Core watch-only descriptors. Reuse rust-bitcoin for PSBT and witness
checks, the existing paired reader and fault proxy, and the narrow RLP and Keccak dependencies
chosen in spec 3b (`specs/003b-ethereum-usdt.md:127-136`). Keep the exchange decoder
independent. The prior tool and provider selections govern this plan.

## 7. Decisions for the owner, and the overseer's answers

1. **Device vendor.** V9 decides the supported Trezor models and tool versions. The owner
   selects a supported model and passes the display and Suite gates before funding (V10.5,
   V21.2).
2. **Dedicated wallet, devices and paths.** V9 and V21 decide the dedicated passphrase wallet
   and account-0 paths. Keep the production, recovery and rehearsal device roles. Recovery
   and rehearsal evidence follows V14.5 and V21.2.
3. **Gas top-up cap.** Superseded by V4 and deferred to 1zzh section 3 with the operation.
4. **Sepolia test-token display.** Record the physical device's display as part of the
   rehearsal (V9.6, V10.5 and 1zzh section 5). Owner acceptance of the test-token display
   remains open for that rehearsal.
5. **Bitcoin fee cap.** V5.3 and V12.6 decide the normal cap and V19.7 the one higher-fee
   cancel exception. Funding and Ethereum F remain 1zzh D3.
6. **Backup model.** V9.7, V14 and 1zzh D4 decide what custody restores and how signatures are
   handled. Confirm the owner-controlled offline storage and demonstrate the recovery signer.
7. **Inputs and places.** V1.5 and V9.5 put the daemon on the node host and the client on the
   owner's laptop. The owner provides the rehearsal chains, devices, ceremony packet and the
   independent sources for V6 and V8.

1zzh section 4 owns the launch hash, caps, funding, active-address delay, counsel, transfer
approval and owner-operated exit decisions (D1–D3, D6–D9). Its D4 and D5 are already decided.
The earlier overseer answers on authorization time, R1x recovery, independent decoders and
writer witness checks are reflected in sections 2 and 4. Section 4 replaces the old queue
brief corrections.

## 8. Other specs

For Money v0, follow 1zzh's amendments to exchange specs 1m, 1zs and 1zp and this spec's
custody boundaries. The earlier custody spec 3a-3 service flow remains the reference for the
test service. Spec 3b remains the provider and token reference where consistent with 1zzh.
This commit changes spec 6 only.

## 9. Not verified

The new authorization and positioned reads, the launch and rehearsal profile, the mainnet
reversal integration, and the kept release's writer witness refusals need build proofs.
Device screens, Suite recovery sends, live sources, the production-shaped restore and
closing, and the funding gates need their named rehearsals. Nothing in this plan records
a pass on those gates.

## 10. Review history

| Round | Findings carried into this draft |
| --- | --- |
| 1 (Codex and Opus) | Check before and after the device, use independently derived addresses and node-read parents, preserve the hot test path, keep outcomes and monitoring running, check fee headroom before authorization, and rehearse the device and backup. |
| 2 | Bind signing to verified journal terms and lease generation, include even prepared-but-unbroadcast attempts when judging a replacement, verify the correct input and change paths, and have the owner compare the full screen address with an independent packet. |
| 3 | Derive the house from ceremony keys on both sides, recheck the current lease before effects, keep test-only signing out of the manual release, reject malformed legacy journal replies and distinguish healthy monitor progress from device activity. |
| 4 | Use the existing lease room check, bound startup and incomplete monitoring, require the explicit preparation gate for all sends and resumed broadcasts, and prove the writer witness checks on the kept release. |
| Money v0 amendment | Replaces the old address allocator and account-1 paths (V21), the old partial authorization and resume planner (V19), the old funding and operation scope (V4, V5, V15–V17), and automatic outcome reversal (V6, V7). Section 4 supersedes the old H1–H11 and 19–24 build schedule. |

The full round-by-round answers are in draft 5 at `82436a7`, section 10.
