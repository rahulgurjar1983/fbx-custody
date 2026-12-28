# Spec 6: the Variant M custody chain (Money v0, S5 to S10)

Status: plan, draft 8. Class A (custody, keys, money). This is the custody build plan for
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
| The verified-run read carries `verified_at`. A clock fault or stale verifier checkpoint fails the read | Checkout `crates/fbx-api/src/internal_protocol.rs:2410-2436`, `crates/fbx-api/src/service.rs:2000-2029`, `crates/fbx-api/src/verified_run.rs:60-74` |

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
second depositor or a float that must be recycled. The daemon rejects both legacy operation
requests at admission, before any writer call or device session. The Money v0 planner, listener
client, daemon, laptop and recovery flow have only withdrawal attempts. Chain receipts to the fixed
house address use the existing `house_funded` classification (V4.2). Deposit addresses are read
for credit, reconciliation and recovery.

### D4, D5 and D8. Who checks a withdrawal

| Boundary | What runs and what it reads |
| --- | --- |
| Daemon before authorization | Under the current lease, read the journal launch, rail state, request or command, verified position and current watch, including authorizations with no preparation. Serialize the admission and authorization per rail, including across retries. Reread watch after an uncertain writer reply before retrying. Refuse a second withdrawal while any attempt of the first is live (V20). Read the agreed finalized cut and enforce V5.3 and the fee headroom below. On BTC, spend every house output unspent at the finalized cut and check them as described below; there is no coin selection. On Ethereum, read the house USDT balance, house ETH reserve and nonce from both providers at the same finalized cut, using the house account's nonce at the finalized cut and never a pending or locally counted nonce. An unexplained nonce or disagreement stops planning; an unexplained nonce stops the rail and pages, with closing under 1zzh V17 as the only exit. On BTC, a spend of a house or deposit output by a transaction the journal does not hold is an unexplained spend: check every such output on every planning pass and before the two-key resume, including a spender in the mempool or at any depth below finality. One stops planning and the feed on that rail and pages; the only exit is closing under 1zzh V17. This covers a restore that lost an attempt, including one already broadcast or under six confirmations, and the owner spending from the house in his own wallet while the journal is open, and it applies even when the spend conflicts with a live attempt's reserved inputs; the failure rule below applies only to an attempt the journal holds. A short house leaves the request waiting for liquidity and pages the agent. |
| Journal before the device | Build and decode the whole unsigned transaction before asking for `attempt_authorized`. Submit the complete BTC non-witness serialization in order, the fee, and the node-read value of each input, or the complete unsigned EIP-1559 transaction, house sender and maximum fee for USDT (V19.1, G6). Record the BTC txid fixed by those bytes. Read the authorization back and wait for a fresh verified run covering it in the current generation (V2.12, V10, V19). |
| Laptop before the device | Read that journal authorization, the current live attempts and the verified position through the listener. Require the intended launch, current session and matching whole unsigned transaction. Independently fetch each Bitcoin prevout directly from the configured Bitcoin node host over an authenticated read-only path that bypasses the daemon. Trust that host for chain facts. Verify the parent txid, value and script and recompute the fee from the inputs and outputs. Compare with the journal and the PSBT. Require every input and every change output to pay the laptop's derived house script. For USDT check the complete type-2 envelope and require the derived house sender. Refuse a second live withdrawal on the rail; this read goes through the daemon, not independently of it, a known limit covered by reconciliation (S10a and S10b). Check the destination against the owner's laptop-local list (one per asset, written from his wallet, V11). The cancel exception uses the laptop's derived house address on either chain. |
| Laptop and daemon after the device | Laptop finalizes Bitcoin locally and checks the result before it hands bytes to the daemon. The daemon independently decodes and checks those bytes against the journaled authorization, node-read values and its public keys before posting `withdrawal_prepared`. The verified-run gate checks that the preparation is covered. Recheck the current lease and rail immediately before preparation and broadcast, and broadcast only the exact journaled bytes. The laptop has no broadcast path (V10, V19 and 1zzh D4). |

The writer's checks are the floor (V5.1, V10, V12.2). G2 is handled by the daemon's plan over
every house output unspent at the cut, the laptop's independent check, and reconciliation of
inputs and house balances.
G3 is handled by the daemon's finalized house balance and reserve check before every
authorization. The laptop verifies the signed terms and fee bounds. Only the V19.7 exception
requires the laptop also to check finalized excess fee-coin balance and the evidence with both
operator signatures. There is no writer-side balance field to substitute for these reads.

**Bitcoin.** Every new send plan spends every house output unspent at the finalized cut it is
planned at; there is no coin selection. For a new send, first check every house and deposit
output for an unknown spender at mempool and shallow depths; an unknown spender stops planning
as above. Then take every house output unspent at the agreed finalized cut from the watch-only
wallet's `listunspent` view and spend all of them; V20 already refuses a new withdrawal while
any attempt is live, so no live reservation is excluded. Because a lost attempt's inputs remain
unspent at the later cut when it is not mined, the next plan shares an input with it and at most
one can be mined. House funding that finalizes between two plans makes the later plan a superset,
and the shared input remains because the earlier plan's inputs are still unspent at the later
cut. A replacement (fee bump) spends the same inputs as the attempt it replaces. For a bump
or cancel, recover the original candidates from the journaled outpoint reservations and query
Core's chain-only UTXO view (`gettxout` with `include_mempool=false`), as in
`crates/fbx-custody-node/src/write.rs:1441-1457`, `:1469-1477`. The original can still be in
Core's mempool. Check mempool spenders separately and allow conflicts only with the attempts
being replaced. An input already spent on chain is unavailable. In both cases check the
parent, value, house script and canonical inclusion at or before the agreed finalized cut.
Recheck the cut and V12 conflicts before authorizing.
Build the unsigned transaction and PSBT with exactly the plan's inputs. A send still pays the
destination its amount and change to the house's fixed index-0 address. Keep hot-wallet funding
and signing exclusive to the test service. The PSBT carries the authorized transaction and the
checked parents and house key origins from the public derivation. Check version, lock time,
sequences, exact input and output order, empty scriptSigs, and `SIGHASH_ALL` as in V19.1 and
spec 1zs section 2.3.
Reject unexpected PSBT fields and key paths. Validate each P2WPKH witness and signature against
the checked prevout, require strict DER and low S, then compare the stripped signed bytes and
txid with the journaled unsigned transaction. Refuse wrong, extra or reordered outputs and
fees outside V5 and V12. Core's signing and finalizing RPCs are outside the manual path.

**Ethereum.** Every USDT and ETH payment uses the house account's nonce at the finalized cut,
never a pending or locally counted nonce; a lost attempt at that nonce makes the next plan reuse
it, so at most one can be mined, and a mined lost attempt leaves an unexplained nonce that stops
the rail and pages. Use the pinned network and contract. Compare chain id, nonce, both gas prices,
gas limit, recipient, value, calldata and empty access list. Require the V10.2 send or cancel
shape and recover the derived house sender from the signature. Check the effective fee bound
with checked arithmetic. Use the actual receipt gas for outcomes, including failed
executions. The gas rail supplies the fee coin only.

**Fee headroom.** A send is authorized only with a fee at or under 80 percent of the rail's cap,
rounded down in integer units (USDT `maxFeePerGas` at most `floor(4/5 F)`, 1zzh D3; BTC at most
4,000 sat of the 5,000 sat launch cap from `FBX_BITCOIN_FEE_CAP`,
`crates/fbx-custody-service/src/lib.rs:340`); exactly the ceiling is allowed and one unit above is
refused. The setting is required and accepts any whole number above 0
(`specs/003a-3-custody-service.md:68`); the 5,000 sat launch value is proposed and owner-decided,
not fixed in the repository. On Bitcoin the daemon also computes one bump and one cancel from the
plan's actual inputs and size (no input bound today, `crates/fbx-custody-node/src/write.rs:850-887`)
and refuses a send if either would pass the cap. Because a plan spends every house output unspent
at the cut and drops none, N is that count and cannot be reduced to fit. With N inputs to a P2TR
destination a send is 68N + 85 vB, a cancel
68N + 42 vB and the code's bump model 68N + 73 vB (it adds one 31-byte output; its 3 sat/vB fee
still passes the 1 sat/vB BIP 125 minimum for a P2TR output); at `FEE_RATE` 2 the send pays about twice
its size, a cancel charges the replaced fees' sum plus 3 × its size (`write.rs:1176-1193`,
`crates/fbx-custody-service/src/pass.rs:2114-2118`, `:2156`), and `give_up` replaces every
non-final, non-dead attempt, so a cancel after a bump sums both fees. At this rate the cancel check
binds before the 80 percent ceiling, which a fixed-rate plan cannot reach: a send paying 4,000 sat
is about 2,000 vB (28 inputs) and its cancel about 9,800 sat, so it is refused, and at the launch
cap the model's largest plan is 13 inputs (send 1,938, cancel 4,716, bump 4,809 sat; 14 inputs give
cancel 5,056 and bump 5,149), so a house with 14 or more unspent outputs at the cut gives a plan
refused at the cap. A bump is authorized only when the cancel that would replace it and
every live attempt it replaces stays at or under the cap. A later cancel after a bump adds the bump
at 3 sat/vB of its size (`write.rs:1123-1129`) and sums both attempts: at 13 inputs 1,938 + 4,809
+ 3 × 926 = 9,525 sat, over the cap, and it fits only up to 6 inputs (680N + 685 sat; 7 inputs
give 5,445), so at the launch cap and `FEE_RATE` 2 a bump above 6 inputs is refused and a house
with 7 or more unspent outputs at the cut gives a plan that cannot be bumped. On Ethereum a
bump is authorized only with max fee and priority fee at or under `floor(F/1.1)`, so its later
cancel's 10 percent rise still fits at or under F; a bump above that is refused. The replacement or
cancel must also meet the relay rules: on Ethereum a 10 percent rise in both max fee and priority
fee (geth's default, an assumption to prove in the rehearsal because this repository does not pin
it; 0.8 F → 0.88 F → 0.968 F ≤ F); on Bitcoin BIP 125's replaced fee plus 1 sat/vB of the new size
(`write.rs:975-985`; spec 3a-3 line 1088; the node's incremental relay fee, default 1 sat/vB, is
configurable and an assumption to prove in the rehearsal). A send authorized under these bounds
has room for its cancel within the cap, and a bump has room for its later cancel when authorized;
if a stall still needs a fee above the cap, the only exit is the V19.7 higher-fee cancel exception
(whole cancel fee checked against excess above the reserve at the finalized cut, both operator
signatures), and otherwise the rail stays paused and pages. The bounds use the plan's actual fee
and sizes, so they carry over when the planner moves to market fee rates; the 13-input and
6-input figures are the counts of unspent house outputs at the launch cap and `FEE_RATE` 2.

**Manual replacement.** Both daemon and laptop enforce V11 and V12. A command from the owner
is required. Fence a Bitcoin replacement with overlapping inputs for every earlier
authorization under V12.2; a bump spends the same inputs as the attempt it replaces and a cancel
the inputs of the live attempts. An ordinary Ethereum replacement uses the house nonce at the
finalized cut shared by every live attempt of that withdrawal. Apply the reopening rule below for
multiple live nonces. For the expired unprepared cancel, use V19.4's same reserved resource and V12.2's
evidence and expiry exception. Bitcoin cancel outputs all pay the derived house. Ethereum
cancel is the zero-value, empty-data house self-send. Watch all attempts and keep the hold
until finalized evidence decides the
winner. A stalled fee follows V12.6 and V19.7, with the whole cancel fee checked against excess
above the reserve at the finalized cut. Refuse one wei or one sat short. There is no automatic
replacement or extra closing reserve.

**One payment resource and Ethereum reopening.** A withdrawal has exactly one payment nonce on
USDT and ETH or one set of inputs on BTC for its whole life. On BTC that set is every house output
unspent at the finalized cut when the send is planned; a bump spends the same inputs and a cancel
the inputs of the live attempts. On USDT and ETH the nonce is the house account's nonce at the
finalized cut, never a pending or locally counted nonce. The one-live-withdrawal-per-rail rule
(V20) still refuses a second live withdrawal before planning; with these rules a second plan would
also share an input or nonce with the live attempt, so at most one could be mined. A finalized
reverted USDT send, or a finalized conflicting spend the journal holds that does not pay the
withdrawal, fails that withdrawal and returns its hold; the owner then makes a new withdrawal
request, which gets its own authorization and the house nonce at the finalized cut. A finalized
paying send or bump completes the withdrawal as today
(`crates/fbx-custody-service/src/pass.rs:1191-1200`), including when replaying an earlier
send-and-bump journal. A spend of a house or deposit output by a transaction the journal does not
hold is an unexplained spend and takes the rail-stop route above, whether in the mempool, at a
shallow depth or finalized, even when it conflicts with a live attempt's inputs; closing under V17
is its only exit. The daemon and laptop enforce the
one-resource rule from S8c's first merge using the full authorization history, including attempts
declared dead. A finalized revert follows 1zzc section 5's existing failure proof path (the
failed-execution and hold-return proof is in S9f). A reopened failed execution or `not_paid`
resolution can revive an earlier nonce while a later one is live (1c:186; checkout
`ledgers.rs:5851-5879`, `:8537-8554`). The writer accepts overlap with one live nonce. V11.5 and
V12.2 require overlap with every live attempt. Agree the following amendment with the exchange
owner and record it in V11/V12 and V19.4 before implementing Ethereum replacement and reopening;
V19.4 is being amended to the same words in exchange slice s1r6.

For a restored or reopened withdrawal with multiple live nonces, keep the rail paused and
admit only owner-commanded house cancels, one per live nonce, in ascending nonce order, each at
the house account's nonce at the finalized cut.
Each conflicts with every live attempt at its nonce. Finalize or account for the current
nonce before proceeding to the next, following 1zs section 2.4 and 1zzc sections 4–5. This is
the cancel-only exception to V11.5 and V12.2 that the amendment must state. Keep watching
all affected nonces, including after a completion, and account for any already signed payment
that lands using the existing completion, paid-twice or related failure routes (1c:186).
If a payment wins before the next cancel and leaves the withdrawal completed, the writer
refuses a new cancel for it (checkout `ledgers.rs:1331-1338`). Keep the rail paused while that
nonce lacks final evidence. Release the hold only through a chain-proven outcome.

A finalized cancel at nonce 10 followed by an already signed payment at nonce 11 can leave
the cancel's gas unbooked. A failure proof must cover every live paying attempt, and the
writer refuses a new failure after completion (checkout `ledgers.rs:6226-6267`;
`001zzc:125-133`). Keep both the USDT and ETH gas rails paused. Record the payment through the
applicable outcome route and preserve the paired finalized evidence for both transactions,
including the actual gas and any unbooked amount. A temporary V13 reconciliation entry for
final but unjournaled gas cannot satisfy the clean-resume condition. With today's outcome
routes this case goes to manual closing under V17.2–4. List unresolved items in the owner's
signed acknowledgement and show the unbooked gas and resulting ETH house difference in the
signed final reconciliation. Resume on a future exchange release requires proof that each
payment and actual fee is booked exactly once, final evidence for every affected nonce, a clean
reconciliation and both keys. Enable multi-nonce cancels only after the amendment is agreed
and the pinned exchange release proves the applicable outcome routes.

**Interface.** Keep the shared read boundary small: checked base-unit amounts, chain and token
identity, block hash with height, per-address holdings at the cut. Widen for Ethereum without
truncation and enforce the journal bound (spec 3b, `specs/003b-ethereum-usdt.md:9`). Use separate
outpoint and sender/nonce reservations for withdrawal attempts. Keep reservation order
separate from the ordered Bitcoin transaction. In the manual path, only a checked journal
binding yields a device request, only checked signatures can be prepared, and only
verified journal bytes can reach broadcast. Keep the constructors behind those checks.
On restart the types are reconstructed by rerunning the checks from the journal and chain.
The outcome-only entry point is `Service::pass_outcomes`, which needs only `CustodyWrite`. Work that needs a new signature (a first send, a bump, a
cancel, or a send after a dead attempt) leaves the hold and the writer's state in place and pages
`signer_needed`, naming the withdrawal, the act and the reason. Outcome monitoring goes on: the
rebroadcast of journaled bytes after the gate, completions and related failures.
`signer_needed` is a signal, not permission to sign: a later device session must reread the
current journal and apply the money rules before it acts.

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
re-estimating its fee would change what was authorized. Preserve slice 18's 50-minute device
guard and preparation deadline for unprepared sends and bumps (`q/18:crates/fbx-custody-manual/src/session.rs:32-38`, `:618-640`).
On restart, daemon and laptop read the authorization time and the writer's persisted per-attempt
high-water time on watch, covered by the verified run in the current generation. The age upper
bound uses the later of that high-water time and `verified_at` plus its permitted staleness and
monotonic elapsed time since sending the read (checkout `crates/fbx-budget/src/lib.rs:538-545`).
After reading the rail, refresh watch and recheck the bound immediately before the device
call. Missing or untrusted time refuses re-signing. Once the device window closes, watch and
hold until final evidence arrives or the writer's expiry is proved. The exchange writer persists
its time in the reconciliation record on every pass that reaches the writer, including while a
rail is paused; a pass skipped for no lease, the bound or a moved tip writes nothing, leaving the
newest earlier record. A recovery cancel's expiry is proved against the newest such writer-recorded
time or a trusted expiry result, never the custody clock. The conservative device-age bound alone
cannot prove writer expiry. Then
use the owner-commanded recovery cancel under V12.2 and V19.4, or the stall paths in V19.7.

An authorized cancel on either chain has no device-age guard or authorization-age preparation
deadline (1zs:179-181). A new lease can recover the same cancel after a long interruption,
including on a paused rail where the writer permits it. The current lease, verified-run,
whole-transaction, fee and derived-house gates still apply. Preparing again and fencing are
separate steps from declaring an outcome. An unresolved authorization blocks new withdrawals
and resume.

**Final outcomes.** Apply V19.4: a finalized BTC spender decides paid or dead by txid and
outpoint, and a finalized Ethereum transaction must consume the right house nonce. USDT paid
needs V8 and the authorized call. A matching reverted execution or finalized empty house
cancel consumes the nonce, is dead and fails the withdrawal, with gas accounted for. Uncertain
evidence keeps the hold and follows plan 1zzc. Use `recovered` and `recovered_executed` for the
R1x cases only, with final evidence. Recovery preparations are never broadcast (V19.4). Shared outcome code
may be reused from the service, but money-path decisions use these gates.

**Restore.** Follow V14's backup and pause order. Rebuild the address inventory from the
journal, watched descriptor ranges and both Ethereum indexes at the cut, with history since
launch. Rebuild attempt state from authorizations, preparations and finalized spend/nonce
evidence. Use a fresh laptop client and lease on the daemon. Do not rely on backup newness: the
exchange restores PostgreSQL from pgBackRest with continuous WAL (exchange plan 1zp,
`archive_timeout=60`), so even the newest backup can lose the last unarchived stretch of the
journal, including an authorization already signed and broadcast. Instead the planning rules make
a lost attempt harmless by construction: on Bitcoin every new send plan spends every house output
unspent at the finalized cut it is planned at, so a lost attempt shares an input with every later
plan and at most one can be mined; a bump spends the same inputs, and house funding that finalizes
between two plans makes the later plan a superset while the earlier inputs remain unspent at the
later cut. On USDT and ETH every payment uses the house account's nonce at the finalized cut,
never a pending or locally counted nonce, so a lost attempt's nonce is reused and at most one can
be mined. Before the two-key resume, read every house and deposit output for a transaction the
journal does not hold at mempool and shallow depths as well as finalized; one stops the rail and
pages, with closing under V17 as the only exit. A lagging backup that lost a broadcast attempt
shows as such an unexplained spend even while the attempt is only in the mempool or under six
confirmations, and the restored journal shows its withdrawal open with no attempt; when the lost
attempt is mined the rail stops on both chains, and with an empty mempool on a replacement node the
next plan conflicts with it on Bitcoin or reuses its nonce on Ethereum, so only one can be mined.
The same applies when the owner spends from the house in his own wallet while the journal is open.
Reconcile at the same position and cut, after the checks pass and before the two-key resume.
Exercise the four V19.6 crash boundaries on both chains, including expiry before the first device
call and a second crash after authorizing the recovery cancel but before signing it. The recovery
device signs from the seed and passphrase in the rehearsal. See gates 11 and 12 and the V19 row
of 1zzh section 5.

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
  under 1m. Deposit discovery queries both providers and treats differing logs as a provider
  disagreement that pauses. For every counted receipt compare the block, receipt and exact log, contract
  state at that block, and beginning-to-end block balance movements against its logs at the
  affected addresses. A discrepancy pauses progress and keeps a payment's hold. Use
  H4's Tether-shaped fixture for no-return transfers, bad logs, fees, paused or changed code,
  and a balance movement without a log. Keep the public mint fixture for its own tests.
- **D16.** Keep the deposit identity and its existing `k` rule (`specs/003-testnet-custody.md:104-109`; 1zzh V7.5).
  An occurrence added after a reversal uses the same identity when the transfer is the
  same. Origin checks and suspense classification follow 1m and V1.7.
- **Listener.** Reuse the existing address, watch, lease, verified run, cursor, credit, outcome,
  recovery, pause, cut and reconciliation routes where they meet the rule. See section 4
  for missing fields and required exchange work. Before opening a wallet, validate the journal
  answer and configured launch pin. The automated service refuses `mainnet: true` and any
  manual rehearsal or money profile. For pilot rules use the explicit `pilot_rules` boolean
  when present. On an older answer without it, classify from the limits: a non-null
  `deposit_day` is pilot rules and is refused. An explicit null limits and markets pair or a
  valid four-key test-rules limits map can take the existing test wallet path. Refuse a missing,
  malformed or inconsistent answer that cannot establish a profile. Absence of the flag alone
  grants no permission. The pinned writer enforces the fallback's premise on both mainnet and
  rehearsal launches (`4e74e93d:crates/fbx-server/src/ledgers.rs:1614-1619`, `:1656-1667`).
  The hot service applies this guard with today's exchange. Money v0 launch needs the explicit
  profile under V18 and the journal read in section 4.

### D13 to D15 and D17. Ceremony, screen and backups

Use the device and pinned tool family in V9 and 1zzh section 6. The owner enters the passphrase
on the device. The laptop refuses to start if a host passphrase is configured. Use HWI without
`-p` and trezorlib with `PassphraseSetting.ON_DEVICE` (V9.2). Keep key material, private descriptors
and the device passphrase off all servers and server backups. Save the recovery seed and passphrase
offline per V9.7. Keep public backup material private and include key origins, descriptor birth
data, both journal bindings and the owner's ceremony packet. The daemon and laptop release builds
exclude mnemonic parsing, the hot node's passphrase and `connect_pilot`, and node-wallet signing
RPCs such as `walletprocesspsbt`. S6a checks both release targets with their actual features and
compile-fail probes for the hot signing path (pattern `check/test_hooks.py:12-38`). S7a repeats the
release graph check after adding Ethereum. The test fixture path can use its own test keys.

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

V17 and 1zzh D9 govern closing. Use the ordinary withdrawal path and release any unattempted
request the owner chooses to cancel before fencing. Persist irreversible send and write fences
for the launch hash in the durable G7 closing control, available to replacement hosts
independently of journal snapshots. Daemon startup, lease takeover and the laptop session gate
must verify the current control before serving. Recheck it at each send boundary. Once marked,
refuse authorization, device calls, preparation and broadcast, including cancels and retries.

The closing control needs an exchange writer fence for obligation-changing writes. Today's
`rail_closing` leaves withdrawal requests open (1zzh V17.4; checkout
`ledgers.rs:9753-9754`). Serialize the fence with writer commits across all rails. At the fence the
exchange writer durably records, in the durable closing control beside the write fence, its last
admitted journal position and the admitted requests, holds and attempt dispositions through it
(the admitted set).
Refuse any
new request or hold, and any write that changes balances, suspense, debt or withdrawal or
attempt dispositions, even if it was queued before the fence. A repeat may return an existing
result without writing. Drain admitted work by resolving all outstanding request and writer
calls against the journal, including lost replies, and quiesce in-flight broadcasts. Only then
fix W at the verified journal position. Permit only closing evidence and rail pauses after W.

Require V17.2's closing conditions and V17.3's final evidence on both chains at their cuts.
Include each request or hold committed before the fence that remains open at W, acknowledged
attempts by authorized BTC txid or Ethereum sender and nonce, amounts and identifiers, and the
owner and exchange account groups from V13. Wait when a cut cannot be proved. Before asking for
either signature, keep the snapshot and cuts bound to the launch hash and W in the durable
closing evidence. Both operators sign the inventory digest for that snapshot and those cuts.
On restart or takeover, verify both fences before any admission or send, and replay through W
once it has been fixed. A restore from a snapshot older than the fence, or taken between the fence
and W, rebuilds the admitted set from the writer's durable record (the recorded fence position and
admitted set in the closing control) rather than the snapshot alone.
An unavailable or unverified control, or a journal that cannot verify
the fixed W and its inventory, leaves closing waiting with obligation writes and sends blocked;
that wait ends by the owner's signed acknowledgement listing each open item, the same exit
1zzh V17.2 closing gives.
Complete V17.4 by making the journal volume read-only and listing the launch hash as closed
in the runbook. The owner's later Suite use follows V17.5 and V21.3. G4 needs no custody or
journal machinery.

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
| S1c, signing recovery | G6 and V19.2. Need the complete body on authorization and watch, including node-read Bitcoin values and fees, a journal timestamp for each authorization, and all live attempts before preparation. Watch also needs each unprepared send or bump's persisted writer high-water time, tied to its journal position and generation (1zs section 2.4; checkout `ledgers.rs:1987-1999`, `:4177-4193`). Use verified replay to supply it if the exchange read does not. The reconciliation record, written by the exchange writer on every pass that reaches it including while a rail is paused, persists the writer's time for expiry (today `Written` carries only position and first; `crates/fbx-custody-service/src/lib.rs:819-824`). Require the writer and replay to check the new body and the same transaction at preparation, including V19.1's BTC shape. Pin that release before integrating a signing session. |
| Ethereum reopening and V19.4 | Agreement with the exchange owner recorded in V11/V12 and V19.4 before implementing Ethereum replacement and reopening. V19.4 is amended to one payment nonce (USDT and ETH, the house account's nonce at the finalized cut, never a pending or locally counted nonce) or one set of inputs (BTC, every house output unspent at the finalized cut when the send is planned) for the withdrawal's whole life, with a finalized revert or a journal-held conflicting spend that does not pay the withdrawal failing it and returning its hold, and a new request getting its own authorization and the finalized-cut nonce (exchange slice s1r6); a conflicting spend or nonce the journal does not hold is unexplained and stops planning on that rail. The watch or verified replay must supply the full nonce history and every live attempt, including revived attempts. Prove the reopened execution and resolution, cancel, and existing outcome routes on the pinned exchange (1c:186, 1zzc sections 4–5). The mixed-payment case uses V17 manual closing until the exchange proves it can book both outcomes. |
| Journal and address reads (old H10) | Need explicit manual rehearsal classification and journaled house/deposit bindings with account and position. Today's journal and watch response shapes are in section 1. Keep the legacy guard from section 2 before this change lands. Prove `a_four_key_rehearsal_launch_is_refused` against the kept writer, the rehearsal twin of checkout `crates/fbx-server/src/ledgers/tests/deposit_day.rs:641`. Refuse missing data on the money path. |
| Operator binding check (old H11) | Require the operator tool to check the fixed paths using independently imported ceremony xpubs before the two-key binding is signed. The existing signed routes are in section 1. Offline derivation can start before that tool. |
| Verified-run and outcomes | Plan section 4 assigns the host verifier to S3. Use the existing listener gate in fixture work. Pin a release exposing the recovery calls before testing R1x, and account for V2.8 and V12.7 before funding (S12, issues #518 and #521). |
| Positioned reconciliation view | Need a trustworthy W across the owed accounts, binding, cursor and watch reads, and the per-account and house/fee breakdown required for the closing evidence. Today's asset cut and watch are separate reads (section 1 and checkout `crates/fbx-server/src/ledgers.rs:7015-7023`). Use position-consistent journal replay or have the exchange expose reads explicitly tied to W. Repeated unpositioned reads do not establish W. Require aligned W also before sharing a cut between ETH gas and USDT. |
| Final closing write fence | Extend the G7 host control to fence financial writes at the exchange writer before custody fixes W, recording the writer's last admitted journal position and the admitted set at the fence. Today's request entry point is checkout `crates/fbx-server/src/writer.rs:2266-2278` and the request and hold are written together at `crates/fbx-server/src/book.rs:1473-1495`. Prove queued and new requests are refused at the writer across restart and takeover, and that the positioned closing view can still be read with both fences active. The existing closing route alone cannot supply this proof (1zzh V17.4). |

**Exchange work 1zzh does not yet schedule (added in exchange slice s1r6).**
- Positioned reconciliation view: S9b where complete outcome ancestry needs it, S10a, S10b, S10e.
- Closing write fence: S10f1 to S10f4.
- Per-attempt high-water time, with writer time persisted by the reconciliation record on every pass that reaches the writer including paused rails: S6f1, S6f2 (and S6f3 through them), S8c, S9b partly, S9c, S9d, S9e1 to S9e5, S9f, S9g1 to S9g2.

Paths below are relative to custody. In the table, `api`, `node`, `ethereum`, `service`,
`manual` and `drill` mean `crates/fbx-custody-<name>/`. New files are marked as such. Land
slice 18 from `q/18` through S6-18 on the integration base before any row uses `manual`.
Land H4 from `q/h4-token` before S9a, including the artifact check, contracts and
`ethereum/tests/usdt_shaped_token.rs:14`. Preserve its required binary in the anvil test inventory.
“Today” means no prior exchange-side change for the row, after its custody
dependencies. It does not qualify the fixture as Money v0 launch evidence. A row with an
exchange prerequisite may still develop its pure checks before integration. Each proof family
gets a README Verify row when built (`README.md:51`, `:65`, `:182`).

The row that first adds a test binary adds its line to `check/required_tests.txt` (sorted bytewise), which the workspace test step in `.github/workflows/ci.yml` requires.
For a separate log, run the same inventory check with that binary required against its log.
Missing, empty, ignored or filtered-out proof binaries fail the gate (`check/test_inventory.py:34-45`,
`:66-84`). S6e0 brings the pinned Trezor emulator setup into CI. S6e and S8b run their device
proofs through the shipped laptop client with the pinned HWI or trezorlib, respectively. Require
`tests/device.rs` in that run and fail if the tools, emulator or screen evidence are missing.
S7 and S9 use the anvil step and pinned H4 artifact. S8 uses anvil for decoding and receipts
and the emulator for signing. Physical display evidence remains a separate owner gate.

| Slice and gate | Custody depends on | Exchange needed first | Custody files and starting points | Proof by outcome |
| --- | --- | --- | --- | --- |
| S5a (A), checked amounts and Ethereum network names | — | Today | `api/src/lib.rs:11,110,262`; amount consumers in `node/src/lib.rs:1119`, `service/src/lib.rs:2098`, `service/src/pass.rs:576`; `drill/src/lib.rs:954` | `an_ethereum_amount_above_the_journal_bound_is_refused`, `bitcoin_amounts_round_trip_losslessly` (control) |
| S5b (A), cut and reservation types, and the remaining checked amounts | S5a | Today | `api/src/lib.rs:88,255,273,290,319`, `node/src/lib.rs:1112`, `node/src/write.rs:1404`, `service/src/pass.rs:568`, `drill/src/lib.rs:954`, `ethereum/src/providers.rs:8,330`. Also widen the remaining shared-interface `u64` amounts to `Amount` before S7/S9: `holdings`, `Terms.amount`, `Signed.fee`, `Status::Final.network_fee`, and the amount and fee parameters and returns of `prepare`, `plan`, `payment`, `sign`, `restore` and `pays` (spec 3b Interface amendment; spec 6, Interface). | `a_final_read_names_the_hash_and_height_it_used`, `a_sender_nonce_reservation_cannot_be_used_as_bitcoin_outpoints`; part 2: `a_bitcoin_amount_above_u64_is_refused_before_the_wallet`; part 3: `a_bitcoin_fee_cap_above_u64_is_refused_before_signing`, `a_journaled_network_fee_above_u64_is_refused_on_restore` |
| S5c (A), separate the service outcome pass and manual signing boundary | S5b | Today | `api/src/lib.rs:413,483`, `service/src/pass.rs:306,761,850`, `node/src/write.rs:1529,1616`, `service/tests/withdrawals.rs:738,5192` | `restored_bytes_cannot_skip_the_manual_broadcast_gate`, `the_test_pilot_still_signs_bumps_and_rebroadcasts` (control); part 2 (issue 64): `a_prepared_record_gates_only_its_own_attempts_bytes`, `a_prepared_record_takes_back_only_its_own_attempts_bytes`; part 2a: `a_custody_write_bound_alone_reaches_no_signing_method`; part 2b, `Service::pass_outcomes` over `CustodyWrite` with one statically chosen new-attempt policy (a new signature leaves the hold and pages `signer_needed`, and outcome monitoring goes on): `the_outcome_pass_runs_on_a_backend_without_signing`, `an_outcome_pass_holds_a_withdrawal_that_needs_a_signer`; part 2c, the verifier answers an opaque `CheckedSigned` and `Planned` is read-only outside the node: `only_the_verifier_makes_checked_device_bytes`, `a_verified_plan_cannot_be_changed_by_hand`; part 2d, the `watch` and `withdrawals` decoders answer an opaque `JournaledAttempt` bound to their `Exchange` client, and only it makes `Restored` bytes, after its row matches the backend's reading (withdrawal, attempt, kind, bytes, txid, fee, change): `a_raw_restore_or_a_hand_built_attempt_is_no_journal_provenance`, `journal_provenance_cannot_be_made_or_changed_by_hand`, `only_bytes_that_decode_as_their_journal_row_are_restored`, `a_journal_row_whose_txid_is_not_its_bytes_is_never_broadcast`; part 2e-1, `Gate::prepared` takes only `Sealed::Checked(&CheckedSigned)` or `Sealed::Journaled(&Restored)` through the same client and refuses bytes of another withdrawal than its id unsent, the raw serializer is private, the hot pass posts its own signatures through a crate-private route and fixtures through `Exchange::prepared_for_test` (debug and `test-util` only), and the gate takes only the `Prepared` that `Posted::read_back` makes from the receipt and `Restored` bytes of the same attempt and client: `only_checked_or_journal_restored_bytes_can_be_posted`, `a_prepared_record_cannot_gate_caller_supplied_bytes`, `bytes_are_posted_only_under_their_own_withdrawal_through_their_own_client`, `checked_bytes_of_another_withdrawal_are_never_posted_under_this_ones_id`; part 2e-2a, `Prepared` keeps its client's link and `Gate::gated` refuses it through another client unsent before the verified-run call, `Gate::prepared` and the hot `Gate::hot_prepared` take the attempt the caller posts for (the manual session's authorized `terms.attempt` or the journal row's number, the hot pass's authorized terms) and refuse bytes of another attempt unsent before the call, and the client, its link, the `watch` and `withdrawals` decoders, the raw serializer and the gate types live in the private `provenance` module, so `pass.rs` makes no `Gated`, changes no `Posted` or `Prepared`, reads no link, mints no `JournaledAttempt` outside `cfg(test)` and reaches a `Posted` only through `Gate::hot_prepared` (the crate-private `Exchange::write` can still send hand-built JSON to `/internal/v1/prepared` with neither check and no `Posted`; part 2e-2b states this limit rather than fencing `write`, a general helper for every write route): `a_prepared_record_is_gated_only_through_the_client_it_was_posted_through`, `bytes_are_posted_only_as_the_attempt_they_are_of`, `checked_bytes_of_another_attempt_are_never_posted_for_this_one`, `the_pass_cannot_make_gate_types_or_journal_provenance_or_call_the_raw_post` (in-crate probes appended to `pass.rs`). Accepted limits of 2e-2a: the post binds the withdrawal and attempt number, not the plan, so a `CheckedSigned` an adapter made for other terms of the same withdrawal and attempt is still posted (the plan-terms check is S6f's, and what the writer does with such a post is not checked here); the seal is by visibility, so any code in the crate (the probes stand in `pass.rs`) can still make a fresh client through `Exchange::linked` and post its own bare bytes through the crate-private `Gate::hot_prepared`. Part 2e-2b, `JournaledAttempt::restored` takes the backend (`&dyn Restore`, which every `CustodyWrite` backend is, and the manual session's node through a private adapter) and decodes its own row, so a `Signed` copied from the row's public fields makes no `Restored`; `Exchange.http` and `.base` are private to `provenance` with read accessors; the manual session's row-bytes refusal has a runtime owner; the GATE, PAIR and CHECKED probes give exact error codes, the plan tamper probe assigns `scripts` and `values` (nine E0616), the service's lib unit binary is in `check/required_tests.txt`, and `CustodySign` documents that `Signed.withdrawal` and `Signed.attempt` echo what was asked: `the_session_never_posts_a_journal_row_whose_txid_is_not_its_bytes`, `a_raw_restore_or_a_hand_built_attempt_is_no_journal_provenance` (copied-row probe), `the_pass_cannot_make_gate_types_or_journal_provenance_or_call_the_raw_post` (base and http). Accepted limits of 2e-2b: `Restore` is public, so a backend that answers other than its decode is believed, and with `BitcoinNode` six of the eight comparisons are of fields its decode echoes from the row (only the txid and the client can refuse); `inputs` is not compared; `Exchange::write` and `Exchange::call` stay crate-private helpers that can reach the prepared path. Decided in 2e-2b: the status read, `sent` and `complete` keep the backend's first raw decode, because they carry no bytes to the exchange or the chain (`status` reads by the decoded txid, `sent` and `completed` post the attempt number and txid, and the decoded inputs only set the node's coin locks); a token is not bound to the journal generation, because every route to a broadcast goes through `Gate::gated`, whose `check` gives `Inside` only when the record's tag and the noted generation are the verified run's. Still owed: a pinned public-API listing of `CheckedSigned`, `Planned`, `Prepared`, `Gated`, `Posted`, `Sealed`, `Restored`, `JournaledAttempt` and `Exchange` (a text fixture compared in `check/`); the hot route gets its feature gate in S6a |
| S6-18 (A), land the existing slice 18 series with its proofs, reviewed in parts | — | Today's pinned test exchange | Bring in the reviewed `q/18` series (`q/18:specs/005-manual-adapter-lease-boundary.md:175-177`, `q/18:manual/Cargo.toml:12-31`, `q/18:manual/tests/session.rs:1285`), including its node and service changes and `Cargo.lock`. The workspace already includes `crates/*` (`Cargo.toml:1-3`). Preserve the `tests/session.rs` requirement from `q/18:.github/workflows/ci.yml:104`. Review the imported series in parts before landing. | `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` and the existing slice 18 authorization, lease-loss and broadcast ordering proofs against the integrated base |
| S6a0 (A), refuse manual launches in the hot service | — | Today, using the legacy `GET journal` response | `service/src/main.rs:25-44`, `service/src/lib.rs:507-588,762-771`, `service/tests/service.rs:647,693`, `service/tests/pilot_wallet.rs:343` | `the_hot_service_refuses_a_manual_launch`, `an_old_pilot_rules_journal_answer_without_the_flag_is_refused`, `a_malformed_journal_answer_is_refused` (include malformed data that the old decoder accepts), with `an_old_test_rules_journal_answer_without_the_flag_still_starts` as the positive control |
| S6a (A), daemon lease and laptop session transport | S5c, S6-18, S6a0 | Today for transport and lease. Explicit V18 profile and journal read for money launch in S6f1 | `q/18:manual/src/main.rs:40`, `q/18:manual/src/session.rs:40`, `q/18:manual/Cargo.toml:15-23`, `node/Cargo.toml:12-14`, `service/Cargo.toml:12-28`, `service/src/lib.rs:2354,2556`, `service/src/main.rs:25,85`, `service/tests/pilot_wallet.rs:343`, `check/test_hooks.py:801-950`; new `manual/src/daemon.rs` | `a_lost_lease_discards_a_laptops_reply`, `a_blocked_device_cannot_keep_a_dead_monitor_alive`, `the_money_release_cannot_open_or_sign_with_the_hot_wallet`. The outcome pass repeats `signer_needed` every tick, so the daemon de-duplicates it or shows it as status. Built in the twelve slices of the table "S6a slices" below; part 1a's owner `a_keyless_node_has_no_wallet_opener` is built; part 1b's owner `a_keyless_node_cannot_sign` is built; part 2a's owner `the_keyless_service_has_no_hot_pass` is built; part 2b's owner `the_money_release_cannot_open_or_sign_with_the_hot_wallet` is built for the closed binaries |
| S6b (A), public BTC wallet and bindings | S5b, S6a for binding | Today for import; journal/address read and operator check for binding. `house` and `plan` can create a wallet address (`getnewaddress`) on a non-pilot node, and `relock` and `plan` change wallet coin locks: wallet writes that need no key. The watch-only backend allows or refuses each of them on purpose | `node/src/lib.rs:603,621,637,874`, `node/src/write.rs:1733,1793,1930`, `service/src/lib.rs:1586`, `service/tests/deposits.rs:267`; new `node/src/watch_only.rs` | `the_backend_refuses_a_wallet_with_private_keys`, `a_wrong_wallet_network_descriptor_origin_or_range_is_refused_before_work`, `restore_derives_the_same_two_bitcoin_addresses`, `a_binding_waits_for_the_verified_run` |
| S6c (A), six-confirmation BTC feed and house receipts | S6b | Today for chain proof and current credit/cursor route; binding read for money integration | `node/src/lib.rs:1027,1112`, `service/src/pass.rs:1002`, `service/tests/deposits.rs:351,403` | `a_bitcoin_credit_waits_for_six_confirmations_and_an_agreeing_explorer`, `a_final_bitcoin_house_receipt_is_house_funded`, `an_unexplained_bitcoin_spend_stops_the_feed_and_pages` |
| S6d (A), BTC liquidity and unsigned plan | S6b, S6c | Today for planner; S1c at the authorization boundary in S6f1 | `node/src/write.rs:434-439,804-813,850-887,912`, `node/tests/plan.rs:85,185`; new `node/src/write/house_plan.rs` | `a_bitcoin_plan_is_built_from_a_funded_watch_only_wallet`, `a_bitcoin_plan_spends_every_house_output_unspent_at_the_cut`, `a_later_bitcoin_plan_after_house_funding_is_a_superset`, `a_deposit_output_cannot_fund_a_withdrawal`, `a_bitcoin_plan_waits_until_the_house_covers_amount_and_fee_at_the_cut`, `an_unexplained_bitcoin_spend_stops_planning`, `an_unexplained_bitcoin_mempool_spend_stops_planning`, `an_unexplained_bitcoin_one_confirmation_spend_stops_planning` |
| S6e0 (A), pin the emulator and run its proof in CI | S6-18, H3 spike | Today | Bring the Trezor pins and setup into CI from `q/h3-device-spike:check/spike-hardware-signer/pins.sh:1-12`, `q/h3-device-spike:check/spike-hardware-signer/run.sh:35-45` and its hash-locked requirements. Wire the probe and the downstream device test run at `.github/workflows/ci.yml:77-104` | `the_pinned_trezor_emulator_reports_the_expected_model`, `a_missing_emulator_fails_the_device_gate` |
| S6e1 (A), laptop authenticated read-only path to the Bitcoin node | S6a, S6b | Today | `q/18:manual/src/session.rs:40`, `q/18:manual/Cargo.toml:15-23`; new `manual/src/node.rs` and `manual/tests/node_path.rs` | `the_laptop_reads_bitcoin_prevouts_from_the_node_without_the_daemon`, `the_laptop_refuses_a_node_path_that_is_not_authenticated_read_only` |
| S6e (A), laptop BTC check and HWI | S6d, S6e0, S6e1 | Today for emulator and transaction checks | `node/src/write.rs:318,912`, `node/src/lib.rs:527`, `q/18:manual/src/session.rs:40`, `q/18:manual/Cargo.toml:15-23`; new `manual/src/laptop.rs`, `manual/src/laptop/hwi.rs` and `manual/tests/device.rs` | `a_forged_psbt_prevout_is_refused` (daemon offers matching forged data and the node supplies the real prevout), `the_laptop_refuses_bitcoin_tampering_and_an_unlisted_destination`, `the_client_refuses_a_host_passphrase`, `hwi_returns_the_exact_transaction_and_shows_the_payment` |
| S6f0 (A), refuse sweep and top-up on a money journal | S6a | Manual journal read (old H10) | `service/src/lib.rs:1626,2556`, `service/src/pass.rs:2324`, `node/src/write.rs:1672`, `q/18:manual/src/session.rs:40`; new `manual/tests/money_withdrawals.rs` | `a_sweep_or_top_up_on_the_money_journal_is_refused_by_the_daemon` (submit both legacy requests on an open money journal and assert rejection before any write or device call) |
| S6f1 (A), BTC authorization before the device | S6a, S6d, S6e, S6f0 | S1c and manual journal read; S1b for money profile proof | `service/src/lib.rs:1626,2556`, `service/src/pass.rs:2324`, `q/18:manual/src/session.rs:40`; `manual/tests/money_withdrawals.rs` from S6f0 | `the_device_waits_for_the_complete_verified_authorization`, `a_bitcoin_send_over_eighty_percent_of_the_cap_is_not_authorized` (the 4,000/4,001 sat fee check is a control for the 80 percent ceiling arithmetic; a house with 13 unspent outputs — the largest plan whose bump and cancel fit the cap at the launch cap and `FEE_RATE` 2 — is authorized, and a house with 14 unspent outputs is refused; also refuse a plan whose bump or cancel would pass the cap), `a_bitcoin_withdrawal_cannot_authorize_a_second_set_of_inputs` (one set of inputs for the withdrawal's whole life) |
| S6f2 (A), BTC preparation and broadcast gate | S6f1 | S1c and manual journal read; S1b for money profile proof | `node/src/write.rs:1672`, `service/src/pass.rs:2324`, `q/18:manual/src/session.rs:40`; `manual/tests/money_withdrawals.rs` from S6f1 | `broadcast_waits_for_the_verified_preparation` |
| S6f3 (A), one live BTC withdrawal and no duplicate from two daemons | S6f2 | S1c and manual journal read; S1b for money profile proof | `service/src/lib.rs:1626,2556`, `service/src/pass.rs:2324`, `q/18:manual/src/session.rs:40`; `manual/tests/money_withdrawals.rs` from S6f1 | `a_second_live_bitcoin_withdrawal_is_refused_on_both_sides`, `two_daemons_cannot_duplicate_a_bitcoin_withdrawal` |
| S7a (A), Ethereum xpub and fixed bindings | S5b, S6a for binding | Today for public import; journal/address read and operator check for binding | `ethereum/src/lib.rs:324,363`, `ethereum/Cargo.toml:12`, `ethereum/tests/derivation_uses_supplied_index.rs:6`, `service/src/lib.rs:1586`, `Cargo.lock` | `the_ethereum_listener_derives_only_the_two_ceremony_addresses`, `the_money_release_links_no_mnemonic_parser`, `only_usdt_binds_the_ethereum_deposit` |
| S7b (A), pinned paired reads | S5b | Today; network/contract pins follow V18 for money | `ethereum/src/providers.rs:101,191,229,330,362`, `ethereum/tests/providers.rs:67`. Also read RPC quantities and amounts through checked 256-bit arithmetic into `Amount`, refusing values above 2^126 without truncation (spec 3b). | `two_agreeing_providers_on_the_wrong_chain_are_refused`, `the_finalized_cut_requires_both_sources`, `every_genesis_pin_matches_its_independent_source`, `ethereum_rpc_amounts_are_checked_against_the_journal_bound` (against anvil: a balance above 2^64 wei is kept and a value above 2^126 is refused) |
| S7c (A), finalized Ethereum deposit feed and house funding | S7a, S7b, S9a | Today for feed integration with credit/cursor; binding read for money | `ethereum/src/providers.rs:177,330`, `service/src/pass.rs:1002`, `service/tests/deposits.rs:403`; new `ethereum/src/deposits.rs` | `a_usdt_credit_waits_for_finality_and_receipt_evidence`, `house_usdt_and_direct_eth_funding_are_house_receipts`, `a_lost_cursor_reply_does_not_duplicate_a_credit`, `differing_deposit_logs_from_the_two_providers_pause` |
| S8a (A), unsigned USDT plan and gas reserve | S5b, S7a, S7b | Today for codec and planner | `ethereum/src/lib.rs:174,283`, `ethereum/Cargo.toml:12`, `Cargo.lock`; new `ethereum/src/transaction.rs` and `ethereum/src/house_plan.rs` | `type_two_bytes_match_anvils_decoder`, `usdt_waits_until_the_finalized_house_covers_tokens_and_gas_reserve`, `an_ethereum_plan_uses_the_house_nonce_at_the_finalized_cut` (never a pending or locally counted nonce) |
| S8b (A), laptop USDT check and device client | S8a, S6e | Today for emulator and signature checks | New `manual/src/laptop/trezor.rs` alongside `q/18:manual/src/session.rs:40`, `manual/tests/device.rs` from S6e and S8a's codec | `the_laptop_refuses_tampered_usdt_fields_or_a_wrong_sender`, `the_emulator_shows_the_usdt_recipient_amount_and_fee`, plus `the_client_refuses_a_host_passphrase` through the USDT entry point |
| S8c (A), USDT authorization, preparation and broadcast with one payment nonce | S6f3, S7c, S8b | S1c (watch carrying the withdrawal's full attempt history, including dead attempts) and S1b for mainnet | `q/18:manual/src/session.rs:40`, `service/src/lib.rs:1626,2556`, `ethereum/src/providers.rs:177`; `manual/tests/money_withdrawals.rs` from S6f1 | `a_usdt_send_broadcasts_only_the_backed_up_bytes`, `a_usdt_withdrawal_with_declared_dead_attempts_cannot_authorize_or_sign_at_a_fresh_nonce` (one payment nonce for the withdrawal's whole life, the house nonce at the finalized cut: refuse a pending or locally counted or fresh nonce from the full authorization history including attempts declared dead by conflict or operator resolution; a new request has its own authorization and the house nonce at the finalized cut; the finalized-revert failure and hold return are proved in S9f), `a_usdt_send_over_eighty_percent_of_max_fee_is_not_authorized` (at `floor(4/5 F)` authorized, one wei above refused), `two_daemons_cannot_duplicate_a_usdt_withdrawal`, `the_laptop_refuses_a_second_live_usdt_withdrawal` |
| S9a (A), receipt evidence shared by feed and outcomes | S7b, H4 fixture | Today | `ethereum/src/providers.rs:177,330`, `ethereum/src/lib.rs:292`, `q/h4-token:contracts/UsdtShapedToken.sol:12,58,121`; new `ethereum/src/receipt_evidence.rs` and `ethereum/tests/receipt_evidence.rs` | `both_receipts_and_block_balances_must_agree`, `fee_paused_and_unexplained_balance_changes_cannot_count` |
| S9b (A), counted ancestry and pause | S6c, S7c | Checkout watch, cursors and rail pause; S1c and a positioned view where needed for complete outcome ancestry | `service/src/lib.rs:1626,1959`, `service/src/pass.rs:835,1002`, `ethereum/src/providers.rs:341`, `service/tests/deposits.rs:519` | `a_changed_counted_hash_pauses_without_reversal`, `a_provider_failure_pauses_and_leaves_the_cursor` |
| S9c (A), BTC manual replacement and expiry cancel | S6f2, S6f3 | S1c for live unsigned terms and time | `node/src/write.rs:1425,1445,1469,1474,1769`, `node/tests/plan.rs:260,322`, `q/18:manual/src/session.rs:40`; new `manual/src/replacement.rs` and `manual/tests/replacement.rs` | `a_bitcoin_replacement_conflicts_with_every_live_attempt`, `a_replacement_waits_for_the_original_in_the_verified_run`, `both_attempts_are_watched_until_one_is_final`, `two_replacements_race_exactly_one_finalizes_and_the_others_are_fenced`, `a_cancel_to_the_laptop_derived_house_address_is_accepted`, `an_expired_unprepared_bitcoin_attempt_is_fenced_by_a_final_house_cancel`, `a_house_cancel_closes_a_withdrawal_whose_destination_was_removed` (prepared, never broadcast: 3b-5d keeps it, and nothing else closes it), `a_bitcoin_bump_and_a_house_cancel_each_replace_an_original_in_cores_mempool` (separate runs, prove the original is present before planning and relaying, and the replacement displaces it and reaches finality), `a_higher_fee_cancel_one_sat_over_excess_is_refused` (the V19.7 exception: exact excess allowed; one sat short, above the cap ceiling and missing second signature refused), `a_bitcoin_bump_whose_later_cancel_would_pass_the_cap_is_refused` (a bump at 7 or more inputs would leave its cancel above the 5,000 sat cap and is refused; at 6 inputs the cancel after the bump is 4,765 sat and the bump is authorized) |
| S9d (A), USDT manual replacement and expiry cancel | S8c, S9c for shared command and fee-exception gates | S1c for live unsigned terms and time; agree the V11/V12 amendment before integration; V19.4 amendment (s1r6) | `ethereum/src/providers.rs:177`, `q/18:manual/src/session.rs:40`; `ethereum/src/house_plan.rs` from S8a, `manual/src/replacement.rs` and `manual/tests/replacement.rs` from S9c | `only_an_owner_command_reuses_the_live_house_nonce`, `a_cancel_with_the_wrong_house_data_is_refused`, `a_usdt_bump_whose_later_cancel_would_pass_the_cap_is_refused` (a bump with max fee or priority fee above `floor(F/1.1)` is refused; at the ceiling its later cancel at 1.1 times fits under F), `a_higher_fee_cancel_one_wei_over_excess_is_refused`; run the S9c replacement, watch and cancel-acceptance proofs on USDT too |
| S9e1 (A), BTC final outcomes | S6c, S6f2, S9c | S1c watch and time. Pin the checkout R1x route | `node/src/write.rs:727,1769`, `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `service/tests/withdrawals.rs:738`, `q/18:manual/tests/session.rs:1285-1299`; new `manual/tests/money_outcomes.rs` | `a_mined_unprepared_bitcoin_attempt_is_recorded_with_its_outcome`, `a_conflicting_bitcoin_spend_fails_the_withdrawal_and_returns_the_hold` (a journaled conflict that does not pay the withdrawal; a finalized paying send or bump completes it, and a spend the journal does not hold takes the rail-stop route) |
| S9e2 (A), BTC restart recovery from authorization | S9e1 | S1c watch and time. Pin the checkout R1x route | New `manual/tests/money_recovery.rs`, starting from `node/src/write.rs:727,1769`, `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `service/tests/withdrawals.rs:738`, `q/18:manual/tests/session.rs:1285-1299` | `bitcoin_restarts_from_authorization_and_pays_once_or_is_fenced` |
| S9e3 (A), BTC device window from trusted time | S6f1, S9e2 | S1c watch and time; checkout verified-run timestamps | `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `q/18:manual/tests/session.rs:1285-1299`; `manual/tests/money_recovery.rs` from S9e2 | `a_missing_clock_or_stale_checkpoint_cannot_extend_the_device_window` (include a rail read crossing the deadline) |
| S9e4 (A), BTC clock rollback cannot revive an expired send or bump | S9e3 | S1c watch and time; checkout verified-run timestamps | `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `q/18:manual/tests/session.rs:1285-1299`; `manual/tests/money_recovery.rs` from S9e2 | `a_clock_rollback_cannot_make_an_expired_bitcoin_send_or_bump_signable` |
| S9e5 (A), BTC recovery cancel expiry on an idle journal | S9e2 | S1c watch and time; the reconciliation record persists writer time on every pass that reaches the writer including paused rails | `service/src/pass.rs:1349`, `service/tests/recovery.rs:347`, `q/18:manual/tests/session.rs:1285-1299`; `manual/tests/money_recovery.rs` from S9e2 | `a_bitcoin_recovery_cancel_finalizes_after_its_own_age_passes_writer_expiry`, `an_idle_paused_journal_reaches_proved_expiry` (prove expiry from the writer-recorded time, not the custody clock) |
| S9f (A), USDT final outcomes and recovery | S8c, S9a, S9d, S9e2 to S9e5 for shared restart, time and expiry cases | S1c watch and time; checkout recovery and failed execution routes pinned; the V19.4 one-payment-nonce amendment (s1r6) for revert failure and hold return | `ethereum/src/providers.rs:177`, `service/src/lib.rs:1626`, `service/src/pass.rs:1349`; `manual/tests/money_recovery.rs` from S9e2 | `usdt_restarts_from_authorization_and_pays_once_or_is_fenced`, `a_final_revert_consumes_the_nonce_and_books_only_gas`, `a_reverted_usdt_withdrawal_fails_and_returns_its_hold`, `a_reverted_usdt_withdrawal_cannot_authorize_or_sign_at_a_fresh_nonce` (full history after the revert; the new request has its own authorization and nonce), `an_uncertain_receipt_keeps_the_hold`, `a_clock_rollback_cannot_make_an_expired_usdt_send_or_bump_signable`, `a_usdt_recovery_cancel_finalizes_after_its_own_age_passes_writer_expiry`; run the S9e3 to S9e5 device-window, clock-rollback and idle-paused expiry proofs on USDT too |
| S9g1 (A), multi-nonce recovery at two live nonces | S8c, S9b, S9d, S9f | Agreed V11/V12 amendment and pinned reopening and outcome routes | `service/src/lib.rs:1626`, `ethereum/src/providers.rs:177,330`, `manual/src/replacement.rs` and `manual/tests/replacement.rs` from S9c | `reopening_nonce_10_with_nonce_11_live_requires_a_final_outcome_at_each_nonce` (seed the older history, refuse send, bump and early resume, take a house cancel at each nonce) |
| S9g2 (A), mixed nonce outcomes and unbooked cancel gas | S9g1 | Agreed V11/V12 amendment and pinned reopening and outcome routes | `service/src/lib.rs:1626`, `ethereum/src/providers.rs:177,330`, `manual/src/replacement.rs` and `manual/tests/replacement.rs` from S9c | `unbooked_cancel_gas_blocks_resume_after_a_later_payment` (finalize the cancel at 10 then the already signed payment at 11, keep both rails paused, record both receipts and the actual unbooked fee, and refuse resume until each is booked; S10f4's closing inventory consumes this evidence) |
| S10a (A), one W and finalized H, BTC reconciliation | S6c, S9e1, S9e2 | Positioned reconciliation view; current cut/reconcile for fixture work | `service/src/lib.rs:2089,2168`, `service/src/pass.rs:474,568`, `service/tests/reconciliation.rs:261,446` | `mixed_journal_positions_cannot_reconcile`, `a_bitcoin_in_flight_payment_creates_no_difference`, `a_bitcoin_shortage_or_surplus_pauses_and_pages`, `a_busy_rail_with_two_live_bitcoin_withdrawals_is_detected` |
| S10b (A), USDT and gas at the same cut | S10a, S9f | Positioned reconciliation view, with the current reconciliation entries for actual gas (1zzh V13) | `service/src/lib.rs:2098,2168`, `service/src/pass.rs:667`, `ethereum/src/providers.rs:330`, `service/tests/reconciliation.rs:261` | `unrecorded_final_gas_counts_once_at_the_token_cut`, `a_usdt_or_gas_difference_pauses_and_pages`, `a_busy_rail_with_two_live_withdrawals_is_detected` |
| S10c (A), manual reversal and resume checks | S9b | Existing remove, reopen and two-key resume routes; verify mainnet behavior at the integration gate (1zzh section 7) | `service/src/lib.rs:2010`, `service/src/pass.rs:835`, `service/tests/deposits.rs:519`; new `manual/src/reversal.rs` and `manual/tests/reversal.rs` | `a_still_canonical_credit_or_one_signature_cannot_reverse`, `a_lost_completion_restores_the_hold`, `a_clean_cut_and_two_keys_are_required_to_resume` |
| S10d (A), priced funding stop | — | Checkout funding stop, rail state and BTC reference price routes; S2 owns launch preflight | `service/src/lib.rs:2168`, `service/src/pass.rs:334`; new `manual/src/funding_stop.rs` and `manual/tests/funding_stop.rs` | `unpriced_or_over_stop_holdings_stop_funding`, `only_fresh_prices_below_the_resume_threshold_clear_the_funding_stop` |
| S10e (A), restore inventory and closing evidence | S10b, S10c; S9e1 to S9e5 and S9f for attempts | Positioned view, S1b, S1c; existing closing route plus G7 runbook control | `service/src/pass.rs:474`, `service/tests/recovery.rs:347`, `q/18:manual/src/main.rs:40`; new `manual/src/closing.rs` and `manual/tests/closing.rs` | `restore_accounts_for_every_exposed_address_and_live_attempt` (including blocking resume on an unknown house or deposit spend in the mempool or at one confirmation), `a_lost_bitcoin_attempt_and_the_next_plan_conflict_so_only_one_is_mined` and `a_lost_ethereum_attempt_and_the_next_plan_reuse_the_same_nonce_so_only_one_is_mined` (after a restore that lost an authorized and broadcast attempt with an empty mempool on the node, the next plan conflicts with the lost transaction on Bitcoin and reuses its nonce on Ethereum, proven on regtest and anvil by showing only one of the two can be mined), `a_mined_lost_attempt_stops_the_rail` (when the lost attempt is mined, the rail stops on both chains), `closing_waits_for_both_cuts_and_lists_acknowledged_items` |
| S10f1 (A), closing write fence and concurrent request race | S10e | Existing closing route and final closing write fence above; confirm on the real host image | `manual/src/daemon.rs` from S6a, `q/18:manual/src/session.rs:40`, `service/src/lib.rs:2354,2556`; `manual/src/closing.rs` and `manual/tests/closing.rs` from S10e | `a_concurrent_withdrawal_cannot_escape_the_signed_inventory` (refuse a queued request at the fence, lose the reply to one committed before it and find its request and hold at W; retry and submit a fresh request after signing and across writer and custody lease takeover while the volume is still writable; verify the same inventory and no later obligation writes) |
| S10f2 (A), durable closing fences across restart, takeover and restore | S10f1 | Existing closing route and final closing write fence above; confirm on the real host image | `manual/src/daemon.rs` from S6a, `q/18:manual/src/session.rs:40`, `service/src/lib.rs:2354,2556`; `manual/src/closing.rs` and `manual/tests/closing.rs` from S10e | `a_replacement_daemon_refuses_sends_after_final_inventory_signing_with_a_writable_journal` (crash before recording the closed hash and verify the fences also survive restoring a snapshot older than W, including one taken between the fence and W and using the writer's durably recorded last admitted position and admitted set) |
| S10f3 (A), no send after closing on restart | S10f1 | Existing closing route and final closing write fence above; confirm on the real host image | `manual/src/daemon.rs` from S6a, `q/18:manual/src/session.rs:40`, `service/src/lib.rs:2354,2556`; `manual/src/closing.rs` and `manual/tests/closing.rs` from S10e | `custody_sends_nothing_after_closing_even_on_restart` |
| S10f4 (A), mixed outcome closing inventory | S10e, S9g2 | Existing closing route and final closing write fence above; confirm on the real host image | `manual/src/daemon.rs` from S6a, `q/18:manual/src/session.rs:40`, `service/src/lib.rs:2354,2556`; `manual/src/closing.rs` and `manual/tests/closing.rs` from S10e | `manual_closing_lists_the_unbooked_cancel_gas_and_house_difference` |

**S6a slices** (adopted 2026-12-27 after two designs and an attack; each about 200 to 400 changed
lines, its owner red first on hosted CI):

| Slice | What | Owner |
| --- | --- | --- |
| 1a | Node: wallet-opening constructors, passphrase and unlock behind `hot-wallet`; existing users opt in | `a_keyless_node_has_no_wallet_opener` (built: `check/test_hooks.py`, `KEYLESS`) |
| 1b | Node: signing implementation and signing calls behind `hot-wallet` | `a_keyless_node_cannot_sign` (built: `check/test_hooks.py`, `UNSIGNED`) |
| 2a | Service: hot policy, settings, `pass` and `tick`, `hot_prepared`; shared private serializer; remove the service library's unconditional selection of the node's `hot-wallet` (part 1a made the hot binary and Dockerfile opt in; until 2a every service and manual build is hot) | `the_keyless_service_has_no_hot_pass` (built: `check/test_hooks.py`, `KEYLESS_SERVICE`) |
| 2b | Daemon and laptop targets (closed start-up) and the release artifact checker | `the_money_release_cannot_open_or_sign_with_the_hot_wallet` (built: `check/release_graph.py`, `manual/tests/closed_start.rs`) |
| 3a | Atomic renewal; a dead epoch never comes back | `a_late_renewal_cannot_republish_a_dead_epoch` (built: `service/tests/service.rs`) |
| 3b-1 | An epoch has one owner and one lease; a blocked output holds no lease lock; the release graph takes third-party packages from crates.io's index only | `a_lease_epoch_has_one_owner`, `an_epoch_of_another_lease_is_refused`, `an_epoch_reads_its_clock_under_the_lock`, `a_blocked_output_does_not_stop_a_drop_or_a_check` (built: `service/tests/service.rs`, `check/release_graph.py`) |
| 3b-2a | Bounded monitor progress, checked in the step that publishes a renewal; a handle that neither takes nor renews and ends only its own epoch; the keyless service has no `renew` | `only_a_complete_round_is_progress`, `no_renewal_is_published_after_the_progress_deadline`, `a_handle_ends_only_the_epoch_it_was_given` (built: `service/tests/service.rs`) |
| 3b-3 | The progress contract after its review: ages from the reads, a missing backup keeps the watcher, one snapshot, bounds as sums over the service's constants, a run can begin anew; `Lease::renew` leaves the keyless surface | `a_check_is_as_old_as_its_reads`, `a_missing_backup_keeps_the_watcher_and_closes_signing`, `a_new_run_ignores_the_old_runs_reports`, `the_bounds_outlast_one_skipped_reconciliation_in_the_worst_phase` (built: `service/tests/service.rs`) |
| 3b-4 | Supervisor on its own thread, with its own exchange connections, the lease's only taker and renewer for one run; it ends the epoch when progress is late and on every way out, and tells readers why | `a_blocked_device_cannot_keep_a_dead_monitor_alive`, `a_blocked_runtime_cannot_keep_a_dead_monitor_alive`, `a_dead_supervisor_ends_its_epoch` (built: `service/tests/service.rs`) |
| 3b-4b | The supervisor starts another run by itself, after a report of a pass that started after the last end and a pause: fixed, capped steps, but longer than the exchange's lease and a standby's retry when the monitor was at fault; a standby asks again only after a pass that started since its last request, and its 409 `held` resets the steps; each end and restart is told and counted; `AlreadyHeld` still stops it for good | `an_exchange_restart_ends_a_run_and_the_next_starts_by_itself`, `a_dead_monitor_gets_no_second_run`, `a_dead_monitor_loses_its_place_in_standby`, `a_standby_goes_back_to_the_first_pause`, `a_pause_fits_why_the_run_before_it_ended`, `a_sick_instance_does_not_take_the_lease_back_from_a_standby`, `a_suspension_ends_the_epoch_within_a_tick_of_the_return` (built: `service/tests/service.rs`) |
| 3b-4c | A panic hook that writes nothing for the supervisor's thread and passes every other thread's panic on. The daemon installs it last, nothing sets one after it, and a check proves both. The panic's text and place are kept in memory and told through `Ended`, also for one that tokio catches in a connection's task on this thread. Until then a blocked hook under a panic raised with the lease's lock held keeps that lock, and every reader hangs. A build with `panic = "abort"` is refused | `a_panic_with_a_blocked_error_output_still_ends_the_epoch` (a real `panic!`, in a test binary of its own) |
| 3b-5a | A 409 `refused` on a withdrawal write other than `broadcast` leaves that withdrawal, pages once at each tip and lets the pass go on; refused the same way twice, it stands in the report. Every other error still ends the pass (custody issue 98) | `a_shortage_refuses_one_send_and_completes_the_other`, `a_refused_reversal_still_credits_deposits`, `a_refused_completion_or_failure_leaves_its_withdrawal`, `a_refused_sent_leaves_its_withdrawal`, `a_refused_repeat_of_prepared_records_nothing`, `a_lost_lease_or_answer_still_ends_the_pass` (built: `service/tests/withdrawals.rs`) |
| 3b-5b | No first broadcast starts once a pause was read, whichever step asks; a cancel and an attempt with any `broadcast` result still go. A refused `broadcast` record leaves its withdrawal, pages that the bytes are out, and they do not go again at that tip. A page says "not broadcast" only when the service knows it. Custody issue 98 stays open for 3b-5d | `a_paused_rail_gets_no_first_broadcast`, `a_refused_broadcast_leaves_the_other_withdrawals`, `a_pause_read_that_fails_or_is_late_starts_no_broadcast`, `a_pause_page_says_what_is_known_of_the_bytes`, `a_paused_rail_still_sends_a_cancel` (built: `service/tests/withdrawals.rs`) |
| 3b-5c | Not built. After the first refused new `prepared` in a pass, no further new send is signed on that rail in that pass. It changes four expectations of `a_shortage_refuses_one_send_and_completes_the_other`: two pages in the first pass become one, two locked coins become one, the standing refusals name the first withdrawal alone, and two pages at the next tip become one | `a_shortage_signs_one_new_send_a_pass` |
| 3b-5d | The manual adapter reads `rail_state` after its gate and right before each first broadcast, in `withdraw` and `resume`; one check (`RailState::stops`) judges the pause and asks that the destination is an `active` owner wallet. Closes custody issue 98; 112 stays open for 3b-5e | `a_pause_during_the_gate_wait_sends_no_payment`, `a_pause_during_the_gate_wait_in_resume_sends_no_payment`, `a_removed_destination_gets_no_first_broadcast`, `a_removed_destination_in_resume`, `a_rail_state_without_wallets_sends_nothing` (built: `manual/tests/session.rs`) |
| 3b-5e | The service asks `RailState::stops` for the destination too, before a first broadcast: the address the bytes pay, on a journal with the pilot rules or with any owner wallet. A cancel stays exempt. Closes custody issue 112 | `a_removed_destination_gets_no_first_broadcast`, `a_rail_state_without_wallets_sends_nothing`, `a_cancel_still_goes_out_after_its_destination_was_removed` (built: `service/tests/withdrawals.rs`) |
| 3b-5f | In the manual adapter, bytes the node has already are recorded as `sent` alone after a removal or on a paused rail, never handed over, with exit code 4; a closing rail pays a withdrawal already prepared; the send asks the service's 10 s of lease left; after a removal the text says that the attempt's whole coins stay locked. In both programs one place (`Stop::says`) says that this service, or this command, sends nothing for the withdrawal now, and names no cancel once the node has the bytes. The service writes it from the status its pass has read, with no node read of its own. Closes custody issue 118; 117 stays open for S9c | `a_payment_the_node_has_is_recorded_after_its_wallet_was_removed`, `a_payment_the_node_has_is_recorded_as_sent_on_a_paused_rail`, `a_payment_the_node_has_is_recorded_after_the_gate_wait`, `a_recorded_payment_the_node_lost_never_goes_to_the_removed_wallet`, `a_recorded_payment_has_its_own_exit_code`, `a_closing_rail_still_sends_a_prepared_payment`, `a_closing_rail_starts_no_request`, `too_little_lease_left_sends_nothing` (built: `manual/tests/session.rs`), `a_removal_page_for_bytes_the_node_has_names_no_cancel`, `a_stopped_broadcast_asks_the_node_nothing_more` (built: `service/tests/withdrawals.rs`) |
| 3b-5g | The service asks for the destination before a repeat broadcast too: to a wallet that is not `active` no bytes and no record, one page a tip that says what is known. A cancel stays exempt. A pause does not stop a repeat (3a-3, 6h, with the reason); a page, `paused_repeat`, says so with the txid. A pass reads `rail_state` once for all it keeps back and for that page, and once for each hand-over. Closes custody issue 124 | `a_removed_destination_gets_no_repeat_broadcast`, `a_repeat_on_a_paused_rail_goes_out_and_is_told`; the repeat of a cancel in `a_paused_rail_still_sends_a_cancel` and `a_cancel_still_goes_out_after_its_destination_was_removed` (built: `service/tests/withdrawals.rs`) |
| 3b-6 | The monitor loop, with `Service::new` no longer taking a whole `Lease`: it holds passes to `PASS_BOUND` by a budget between items, never by cutting an honest long pass each time (a backlog with the backup missing credits its whole batch again each pass); keeps each run's pages and reports outside the timed future; pages a verified run missing for a set time, which nothing does today; never runs beside an old, stuck monitor; and allows for an exchange whose `lease_ms` is not `FIRST_CALL_BOUND`, which the bounds and `PAUSE_AFTER_NO_PROGRESS` assume. It passes and reports every pass with a lease or without one (a loop that waited for `Held` first would wait for ever); pages from the counts of `Reader::runs`, since `changed` also fires on each standby retry: restarts above a threshold, not every one, with the checks missed, and an `Idle` that lasts past `PASS_BOUND` and two ticks; and on `Stopped` pages and exits the process | The real loop on the test clock, not a copy of its shape |
| 3c | Incomplete passes, fenced pause, takeover | `an_overrun_never_pauses_under_a_lost_lease`, `a_second_holder_acquires_while_the_device_is_blocked` |
| 4a | Serialized authorization, first-write restriction, one-use offers. The snapshot is only a veto: `Missing` or `NewGeneration`, a difference that is not zero, a standing refusal that matters to the act, a passed deadline, or no complete round yet in the run (`last_round`). Then `Gate::check_all(&[])` at admission and the act's own gate check right before it; a new `Gate` answers `NewGeneration` first and must be primed | `a_reconnect_or_replacement_invalidates_the_old_offer` |
| 4b | Signed reply checks, bounded preparation, unknown outcomes | `a_lost_lease_discards_a_laptops_reply` |
| 4c | Sole relay owner, receipt transfer, matching transaction | `only_the_verified_posted_transaction_reaches_relay` |
| 5a | Framed stdio protocol, cancellation, signer status | `a_disconnected_offer_cannot_be_used`, `a_waiting_withdrawal_has_one_current_signer_status` |
| 5b | Forced command, socket isolation, hosted SSH smoke | `only_the_owner_channel_can_deliver_one_reply` |

Slice 2b ships both binaries closed: S6c opens the daemon and S6f1 the laptop. A closed binary
proves the build boundary only: nothing of what an open one will link or do. The release graph check
runs again when each binary opens, and in S7a, which adds Ethereum. It builds for
`x86_64-unknown-linux-gnu`; Linux evidence does not certify a laptop on another platform, whose own
check is owed before it ships. The keyless daemon keeps `FBX_BITCOIN_FEE_CAP`: it plans each attempt
under that cap (`Session::new`), though only the hot pass has `Service::fee_cap`.

The window slice 3a closes is small. A renewal's call is cut at the time left on the old lease, so
an answer is late only if the call's timer and the boot clock disagree (a suspended host) or its
task runs late after the answer came. Before 3a such an answer was published, and the session
dropped it a moment later.

Two points slice 3b-1 leaves as they are. The hot service's `Lease::renew`, answered after a drop,
still clears a hold a clone took since (only the hot service calls it, from one task). And
`NotHeld::Over` still names both an ended epoch and a passed deadline: 3a's owner asserts it for both.

What slices 3b-2a and 3b-3 count as progress. A pass or a reconciliation is complete only when it
ended `Clean`, and its age counts from its start. A pass that found no verified run is complete too:
a stopped monitor would also stop recording reorgs, which need no backup. No value of the backup's
state opens signing; `Missing` and `NewGeneration` close it; for the others the act asks the gate.
A step the exchange refused still ends `Clean`: the monitor works, and it pages when the refusal
repeats. Nothing in the snapshot is permission to sign. No userspace
watchdog runs while the whole machine is suspended. The boot clock counts that time, so every
absolute deadline is checked again on resume, before anything is published. The pass still drops the
lease without naming its epoch on a 409 `lease`, and compares tokens, not epochs: 3c.

The bounds of slice 3b-3 assume that one call of the pass, all rails included, takes at most
`PASS_BOUND`, one lease. Slice 3b-6 enforces that, and no binary may rely on the bounds before. They
outlast one skipped reconciliation, not an exchange restart: slice 3b-4b's next run covers that.
When the supervisor's thread cannot run, the epoch may outlive the progress deadline by at most one
lease, 30 s: with nobody to renew it, it lapses. S6c, which opens the daemon, needs slices 3b-4b,
3b-4c, 3b-5a, 3b-5b, 3b-5e, 3b-5g and 3b-6.

Slice 3b-5a leaves four points open. A journaled attempt that is not its row's bytes still ends the
pass, before the withdrawals after it. While an asset is short, each pass still plans and signs every
requested send, and the exchange refuses each. The coins of a refused send stay taken for the rest of
the pass, so a later send may find too few, and that node error ends the pass. A send that completed
without its `sent` and was then reopened is refused `sent` until it is final again, and is not bumped
meanwhile. The client also withholds any reason with an apostrophe in it, the shortage's among them:
two such refusals of one write count as the same.

Slice 3b-5b leaves three points open, on a pilot journal at the pinned exchange. The hot pass never
authorizes a send or a bump, so the writer refuses each it prepares, signed again each pass. A stale
fence on `prepared` answers `refused`, not `lease`, and so does not end the pass. An attempt prepared
after its authorization expired is never taken as broadcast, and `watch` does not tell it apart: if a
reorganisation takes out its block and its recovery completion is reopened, its bytes would go once
at each new tip (custody issue 113).

Every place where a payment's bytes can leave, after slice 3b-5g. All signing calls answer to memory,
and no program prints a signed transaction.

| Place | Pause read right before | Destination checked right before | Left between the check and the node |
| --- | --- | --- | --- |
| Service, `Run::broadcast`, a first broadcast: from `settle`, `retry` and `after_dead` | yes | yes | the lease left, checked in memory; then the node call |
| Service, the same call, an attempt with a `broadcast` result | yes, and it goes out all the same (3a-3, 6h) | yes | the same |
| Service, the same call, a cancel: from the same steps, `cancel_ambiguous` and `ambiguous_cancel` | no: it pays the house | no: the same | the same |
| Manual adapter, `Run::broadcast`, one call per session: from `fresh` (`withdraw`) and `resume` | yes | yes | the fence and the lease left, checked in memory; then the node call |
| Drill, `Drill::broadcast`: from `send`, `bump` and `rebroadcast` | no | no | it has no exchange, journal or rail, and its node may not be a mainnet one |

A pause or a removal journaled in that last gap is missed: the accepted limit of 3a-3, 6d. Slices
3b-5d and 3b-5e leave three points open. A sweep or a top-up on an Ethereum rail pays our own address, which is no
owner wallet, so the check keeps it. S6f0 refuses both on the money journal; any other pilot journal
needs an exemption before the service runs that rail. Slice 3b-5g stops the repeats: until then a pass
handed a payment the node had dropped to the removed wallet again, once at each new block, or at each
pass while its newest result was `unknown`. The adapter never repeats such an attempt. Bitcoin Core
also sends its wallet's own unconfirmed transactions again by itself, and asks nobody. And the device is still asked to sign when the destination was removed after the
authorization; by its code the writer then refuses `prepared`, so nothing is journaled or sent.

Slice 3b-5f leaves three points open. The adapter still refuses a request on a closing rail, and an
authorization when the rail closes before the device is asked. Spec 1m section 5 and 3a-3, 6h let both
go on, and closing the pilot needs them: custody owes this before the pilot closes. A session cut
between the `broadcast` record and `sent` leaves an attempt the adapter does not take again; the
service's pass gives it its `sent`. And the adapter refuses for good an attempt with a recorded
`unknown` or `refused` result. After `unknown` the payment may never have gone out, and no command
sends it or says so: until the service runs on this journal, a person must look up the transaction.

Recovery, decided 2026-12-28: a run may start again by itself only after the monitor has reported a
pass that started after the last run ended. Without a lease a pass returns before any read, so such
a report proves only that the loop runs. A person is told, and nobody has to restart it.
At the end of a run the exchange still holds the lease for this holder, and would give it back. So
after the monitor's own failure the pause is one lease and two ticks, 40 s, whatever the run did
before. A healthy standby asks one tick after its last request, or at its next pass if none started
since: at most 5 s and one pass without a lease apart. It then has the lease first, if the exchange
answers within about 5 s and does not restart during those 40 s.

**Can start now against today's exchange:** S5a, S5b, S5c, S6-18 (review in parts), S6a0,
S6a (transport and lease; explicit profile and journal read for money launch waits in S6f1),
S6b (import; binding waits on old H10 and H11), S6c, S6d (after S6c), S6e0, S6e1, S6e (emulator and
transaction checks), S7a (public import), S7b, S7c (feed integration; binding read for money),
S8a, S8b, S9a, S10d (existing checkout routes; S2 launch preflight for money).

**Slices that wait, each with what it waits for:**
- S6f0: manual journal read (old H10).
- S6f1, S6f2, S6f3: S1c (G6 body and per-attempt high-water), manual journal read (old H10), S1b
  for the money profile proof; S6f1 on S6f0, S6f2 on S6f1 and S6f3 on S6f2.
- S8c: S1c (watch carrying the withdrawal's full attempt history, including dead attempts), S1b
  for mainnet; S6f3, S7c and S8b in custody.
- S9b: S1c and the positioned reconciliation view where complete outcome ancestry is needed; S6c
  and S7c in custody. Can start on the fixture parts meanwhile.
- S9c: S1c for live unsigned terms and time (per-attempt high-water); S6f2 and S6f3 in custody.
- S9d: S1c, the V11/V12 and V19.4 amendments (s1r6); S8c and S9c in custody.
- S9e1 to S9e5: S1c watch and time, the pinned checkout R1x route; the custody dependencies in the
  table.
- S9f: S1c watch and time, the pinned checkout recovery and failed execution routes, the V19.4
  one-payment-nonce amendment (s1r6); its custody dependencies in the table.
- S9g1, S9g2: the agreed V11/V12 amendment and pinned reopening and outcome routes; S8c, S9b,
  S9d and S9f in custody.
- S10a: the positioned reconciliation view; S6c, S9e1 and S9e2 in custody.
- S10b: the positioned reconciliation view; S10a and S9f in custody.
- S10c: S9b, including S9b's S1c and positioned-view needs where complete outcome ancestry is
  required.
- S10e: the positioned view, S1b and S1c; S10b, S10c, S9e1 to S9e5 and S9f in custody.
- S10f1 to S10f4: the closing write fence; S10e in custody, and S10f4 also waits on S9g2.

## 5. Gates on the complete journey

Use 1zzh section 5 as the gate table. Exercise the full ordinary path, refusal paths, manual
replacement race, expiry and high-fee stall, reorganisation and signed reversal, restore and
closing. For the fee exception, include exact excess, one unit short, above the cap ceiling and
missing second signature. For BTC and USDT include a crash at each V19.6 boundary, lost replies
and a new daemon holder. Restore after the device window but before writer expiry and check that
the hold stays, the device is never asked and the recovery cancel becomes eligible at proved
expiry, including on an idle paused journal where the writer's reconciliation record supplies writer
time (not the custody clock).
On each chain, authorize that cancel, crash before its first device call and restart
65 minutes after the cancel's authorization. Sign the same verified cancel under the new lease,
prepare and broadcast it through the usual gates, finalize it, reconcile and resume with both
keys. Also persist a writer timestamp beyond send or bump expiry, roll back the clock, and
prove a fresh verifier timestamp cannot re-enable signing. For closing cover an unattempted
request, a blocked live withdrawal, both customer obligations and exchange accounts, and a
late arrival after the final cut. Rehearse the mixed-nonce receipt and gas evidence through
the signed manual closing inventory.

On the real host image, prove legacy journal replay, refusal of an upgrade adding a mainnet
rail, clock rollback, lease takeover, and the interrupted closing race with concurrent requests
before the fence and after the inventory is signed (V18, S6a, S9e1 to S9e5, S9f, S10f1 to S10f4).
The two-chain dress rehearsal uses testnet4 and Sepolia, the exact release and the money custody
path. Prove replacement relay at each rail's send headroom ceiling (Ethereum 0.8 F; Bitcoin a
6-input, two-output send plan — the house holds exactly six unspent outputs at the cut, spent to
the destination and house change, with its bump on the same six inputs and two outputs — at the
launch cap and `FEE_RATE` 2, the largest whose bump and later cancel fit the cap), the V19.7
higher-fee cancel when the stall needs a fee above the cap, agreement at the finalized cut on both
providers, the physical device screens and all six Suite recovery sends (V6, V8, V10, V12, V21).
The independent verification, zero-funded clean period and explicit per-transfer go remain V2's
funding gates.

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
test service. Spec 3b supplies the provider and token details where consistent with 1zzh.
Its internal operations, records, acceptance rows and wind-down steps for moving funds from a
deposit address are deferred by 1zzh section 3. Use V4, V17 and this spec's build order for Money v0.

## 9. Not verified

The new authorization and positioned reads, the launch and rehearsal profile, the mainnet
reversal integration, and the kept release's writer witness refusals need build proofs.
Device screens, Suite recovery sends, live sources, the production-shaped restore and
closing, and the funding gates need their named rehearsals. Nothing in this plan records
a pass on those gates.

Open P3 from the cross-family review. The inventory counts a successful device test that
returned early, and a device binary still satisfies `--require` when another test in it passes
(`check/test_inventory.py:34-45`, `:66-84`). Run each device proof in its own binary or require the
named test, and track a deliberate missing-tool failure run and positive screen evidence for each
signer.

## 10. Review history

| Round | Findings carried into this draft |
| --- | --- |
| 1 (Codex and Opus) | Check before and after the device, use independently derived addresses and node-read parents, preserve the hot test path, keep outcomes and monitoring running, check fee headroom before authorization, and rehearse the device and backup. |
| 2 | Bind signing to verified journal terms and lease generation, include even prepared-but-unbroadcast attempts when judging a replacement, verify the correct input and change paths, and have the owner compare the full screen address with an independent packet. |
| 3 | Derive the house from ceremony keys on both sides, recheck the current lease before effects, keep test-only signing out of the manual release, reject malformed legacy journal replies and distinguish healthy monitor progress from device activity. |
| 4 | Use the existing lease room check, bound startup and incomplete monitoring, require the explicit preparation gate for all sends and resumed broadcasts, and prove the writer witness checks on the kept release. |
| Money v0 amendment | Replaces the old address allocator and account-1 paths (V21), the old partial authorization and resume planner (V19), the old funding and operation scope (V4, V5, V15–V17), and automatic outcome reversal (V6, V7). Section 4 supersedes the old H1–H11 and 19–24 build schedule. |
| Cross-family review | Restores cancel recovery without an age limit, requires writer high-water time, specifies the V11/V12 amendment for reopened Ethereum nonces, recovers pending BTC inputs from reservations, and persists the send prohibition before the final inventory. |
| Cross-family follow-up | Fences obligation writes before fixing the closing position and tests the race across takeover. Mixed Ethereum outcomes with unbooked gas keep both rails paused and use V17 manual closing. |
| Whole-document review and follow-up | One payment resource with journal-held conflicts failing and paying sends or bumps completing; unexplained house spends stop the rail; fee headroom checked from the plan with V19.7 exits; exchange writer time and closing admitted set; S6f0 before S6f1, S6f3 before S9c, S8c enforcing the rule without waiting on the amendment, and duplicate proofs removed. |
| Cross-family review of draft 8 | Check unknown house and deposit spends at mempool and shallow depths on every planning pass and before resume; refuse a bump whose later cancel would pass the cap on both chains; state the fee arithmetic from the plan's actual fee and sizes, with the 80 percent BTC ceiling tested as a fee bound; prove the mempool and one-confirmation cases and both bump refusals. |
| Cross-family review of draft 8, round 2 | Require the daemon to prove the restored snapshot is the newest backup in V14's sequence before the two-key resume, since a replacement node's empty mempool hides a lost attempt; prove a stale-snapshot restore on a node with an empty mempool in S10e. |
| Cross-family review of draft 8, round 3 | Drop the unprovable backup-newness proof and make a lost attempt harmless by construction: every new send spends all unspent house outputs at the finalized cut on Bitcoin and every Ethereum payment uses the house nonce at the finalized cut. Give the closing wait V17.2's signed-acknowledgement exit, label the 4,000/4,001 sat check as a control, name `FBX_BITCOIN_FEE_CAP` and that 5,000 sat is proposed, and state the bump-relay rehearsal's 6-input, two-output plan. |

The full round-by-round answers are in draft 5 at `82436a7`, section 10.
