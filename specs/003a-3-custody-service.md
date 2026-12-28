# Spec 3a-3: the custody service

Status: draft 2, 2026-11-14, after adversarial review round 1 (18 findings, each taken or answered
in the text). Risk tier A (it moves money). Pilot slice 5. It builds spec 3's "The custody service"
under spec 1m's rules (approved 2026-11-13) and the service rules its grammar review settled on
2026-11-14 (section 6d), on spec 1o's internal API and spec 1c's records. Every call or method it
needs that no spec has yet is marked **new**. Section 10 lists what this spec decides, what the
owner signs off before launch (the body marks each "(owner: point N)"), and what other specs must
add. Draft 3, 2026-11-17: the node backend runs on a pruned node with block filters and no
transaction index (section 3; row 46; spec 3a-2, "The node: pruned, with block filters").
**Amended 2026-12-23 by spec 6.** The custody interface this service uses is replaced by spec
6's target API (decision 8, hidden work H1); spec 3b's interface amendment is not adopted. Every
pilot-rules journal, mainnet or rehearsal, runs Variant M: the manual adapter serves it, and this
service's binary refuses to start (spec 6, decision 1). Section 6g's mainnet watches and funding
stop, and section 6's outcome legs, run in the adapter's daemon (spec 6, decision 7).

## 1. Why, and what is in and out

The `Custody` interface, the Bitcoin Core backend and a hand-driven drill exist (3a-1, 3a-2, 3a-D).
The daemon that loops does not. Spec 3 gives it one section, spec 1m adds the mainnet rules, spec
1o gives the calls. Nothing says how it is built: its order, its memory, what it does after a kill
at each point, and the test for each rule. This spec does.

- **In.** One daemon for Bitcoin on regtest (CI), testnet4 (certification) and mainnet (the pilot).
  It reaches a chain only through `fbx-custody-api`, so spec 3b's Ethereum backend plugs in.
- **Out.** The Ethereum backend, sweeps and gas top-ups (3b). Host setup, secrets and the failover
  procedure (slice 9). The exchange's side: the routes (1o) and the writer's mainnet rules (1m's
  Rust). The grammar of records (1c).

## 2. Build or buy

| Need | Existing tool | Choice | Why |
|---|---|---|---|
| HTTP client with mutual TLS | `reqwest` 0.13 with rustls (`Identity::from_pem`, `Certificate::from_pem`, `add_root_certificate`); `hyper` alone | **`reqwest`** | already this repo's RPC transport, and the exchange's side is rustls (1o section 3). `hyper` alone means writing the connection handling ourselves |
| A second view of the Bitcoin chain (1m section 4, "The Bitcoin node") | Esplora's REST routes (`/api/blocks/tip/height`, `/api/blocks/tip/hash`, `/api/block-height/:height`), served by mempool.space and by blockstream.info | **both, as two settings** | two operators, one route shape. mempool.space publishes no limit, answers 429 and bans repeat offenders; Blockstream's free tier is rate limited, numbers not found. The service sends each at most 2 requests a minute; a 429 counts as unreachable. A self-hosted Esplora is not a second operator |
| Prices (1m section 3) | Kraken's public OHLC route (pair `XBTUSD`; no key; limited per IP and pair, about one call a second); Coinbase Exchange's public product candles (3,600-second candles; its limits page not read) | **both, as two settings** | two operators, no key. 1m's rule already says what a disagreement and an outage mean: the higher price is used, and one source missing or older than 5 minutes is no price, so funding stops |
| Signing; BIP-322 | Bitcoin Core's wallet (`walletprocesspsbt`), as 3a-2 | **keep Core** | the service holds no key. BIP-322 proofs are the operators' evidence (1m section 2, "Evidence"); the service never makes or checks one. Core's own BIP-322 work (pull request 24058) was found only as a pull request; nothing here relies on it |
| Each input's previous address | Core's `getrawtransaction` at verbosity 2: `vin[].prevout.scriptPubKey.address` (documented for 31.0; `prevout` is omitted without block undo data, `address` when the script has none) | **use it** | one call per deposit, by the deposit's block, so it needs no `-txindex` and works on a pruned node while that block is kept; no walk of our own |
| A coin's spender on a pruned node | `-txindex` (Core 30.2 refuses it with `-prune`); an Electrum server such as electrs (a second index and service to run and keep in step); BIP 158 block filters (`-blockfilterindex` and `scanblocks`) | **Core's block filters** | built into the node we run, and kept on a pruned node. `scanblocks` names the blocks that touch a script, and a filter holds the scripts a block's inputs spend, so a spend is found by the spent coin's script (3a-2, measured 2026-11-17) |
| Retry and backoff | `backon` 1.6.0 (`backoff` is unmaintained, RUSTSEC-2025-0012, which names `backon`) | **a plain loop** | every step is safe to repeat and runs again at the next tick (section 6); a retry inside a pass would hide a failure from the lease clock and from the order of the passes |
| A custody daemon or wallet service | BTCPay Server (payouts through its own store and Payouts tab; 3a-D already set it aside); Blockonomics `wallet_service` (REST sends over Electrum's library, a small project); Fystack Ignite with `mpcium` (open-core MPC custody with its own database); BitGo, Fireblocks (hosted) | **none: build the loop, buy the chain work** | each keeps its own durable record of withdrawals and decides them itself. Here the exchange's journal is the only record and the writer decides every one (authorize before signing, the fence, the verified run), so a second store is a second truth. BitGo stays spec 3's later backend behind the interface |
| Test certificates, a real node, a real exchange | `rcgen` (1o); `corepc-node` and `check/bitcoind.sh` (3a-1); fbx-exchange's server | **use them** | section 9 |

Searched on 2026-11-14: "reqwest rustls client certificate Identity::from_pem mutual TLS",
"mempool.space REST API rate limits Esplora blockstream.info", "Blockstream Esplora public API rate
limit 429", "public API BTC USD hourly candles Coinbase Exchange Kraken OHLC rate limit", "Bitcoin
Core getrawtransaction verbosity 2 prevout", "Rust retry backoff crate backon RUSTSEC", "open
source self-hosted Bitcoin custody daemon wallet service", "BTCPay Server payouts Greenfield API",
"Bitcoin Core BIP-322 pull request 24058". Searched on 2026-11-17: "Bitcoin Core scanblocks
blockfilterindex pruned node find transaction spending outpoint without txindex".

## 3. The process

One binary, `fbx-custody-service`, in a new crate `crates/fbx-custody-service` (a library and the
binary). The hot pass (`Service::pass` and `tick`) is generic over `CustodySign`, which adds to
`CustodyWrite` the methods that make a signature (`prepare`, `bump`, `cancel`, `sign`,
`sign_reserving`); the outcome pass (`Service::pass_outcomes`, spec 6 S5c) is generic over
`CustodyWrite` alone. The traits return `impl Future`, so there is no `dyn`; the binary holds one
arm per backend built. Settings come from the environment, as the
drill's do. A missing or empty setting, or one refused below, exits 2 naming it.

| Setting | Meaning | Refused when |
|---|---|---|
| `FBX_CUSTODY_JOURNAL` | the launch hash of the one journal it serves (1m section 1, "Only one") | not 64 lower-case hex; `GET journal` (**new**) gives another hash |
| `FBX_CUSTODY_INTERNAL_URL` | the exchange's custody listener | not `https`; there is no plain mode (1o section 3) |
| `FBX_CUSTODY_CA` | the CA of the exchange's `internal_cert`; the only root trusted for that URL | unreadable; holds no certificate |
| `FBX_CUSTODY_CERT`, `FBX_CUSTODY_KEY` | the client certificate `custody_ca` issued, and its key | the key file is readable by others; the certificate file holds more than one certificate (1o refuses a client that sends an intermediate) |
| `FBX_CUSTODY_RAILS` | the rail ids it runs, comma-separated, as spec 1c names them | empty; a rail the journal does not have; a rail with no backend in this build |
| `FBX_BITCOIN_RPC_URL`, `FBX_BITCOIN_RPC_COOKIE`, `FBX_BITCOIN_WALLET` | the node, as the drill's | a host other than `127.0.0.1`, `[::1]` or `localhost`; a chain that is not the rail's; no `-blockfilterindex`; a wallet born below the node's `pruneheight` (3a-2, "The node: pruned, with block filters") |
| `FBX_BITCOIN_PASSPHRASE_FILE` | mainnet, and a test rail under the backend's pilot flag (section 6): the wallet's passphrase (slice 9 fills it) | missing on a mainnet rail or under the pilot flag; set on a test rail without the flag; readable by others |
| `FBX_BITCOIN_FEE_CAP` | the most one attempt may pay the network, in satoshis (6d, "The fee cap") | not a whole number above 0 |
| `FBX_CUSTODY_EXPLORERS` | mainnet only: two Esplora base URLs | fewer than two; two on one host |
| `FBX_CUSTODY_PRICES` | mainnet only: the two price sources | fewer than two; two on one host |
| `FBX_CUSTODY_WATCH_BLOCKS` | the watch window in blocks past finality (spec 3, "The `Custody` interface": a day, and a setting) | on a mainnet journal, below a day of blocks (144 on Bitcoin) |

It also refuses to start, exit 2 naming the cause, when: the journal is mainnet and the node's
chain is not `main`, or the reverse (1m section 4, "The node backend on mainnet"); a mainnet wallet
is missing, unencrypted or not a descriptor wallet (1m section 4, "Bitcoin wallet"); or the
backend's `house()` address is not the rail's one journaled house address (`rail_state`, **new**),
in which case it prints that address for the operator's `house_address` call. While the exchange
cannot be reached it waits and does nothing else: the journal check comes before the first `lease`
call. So does each rail's node: until `connect` answers for every rail it runs, it pages each try
and does not ask for the lease, so a service that cannot reach its node never keeps a healthy
standby out (slice 2 review round 1). A node lost once the lease is held is section 7's row "The
node is down or over its bound": the pass ends and the lease is kept. A **page** is one line on standard error, `page rail=… cause=… detail=…`, never carrying
signed bytes; carrying it to a person is slice 9's. The node may be pruned, and the backend needs
no transaction index. The page and pause about a month of blocks before `pruneheight` reaches the
wallet's birth height (the operating rule for the pilot's node) is not built here: slice 7 adds it
to 6g's watches.

**Memory only.** The service writes no file. The journal is its only durable state, read through
`watch`, `withdrawals` and `cursors`. It holds in memory: its `holder` id (a random 128-bit value
made at each start), the lease's token and deadline, the active generation and the positions
learned under it (section 5), the signed bytes of the attempt in hand (6d, "Signed bytes leave
memory only through `prepared`"), the blocks each unconfirmed attempt has waited, the outstanding
cut, and the timers and last readings of section 6g. After a kill each loop step is rebuilt so:

| Step | What it needs | Where it comes from again |
|---|---|---|
| Removals (6a) | every disposition, completion, paid-twice record and failure proof, with its block | `watch` |
| Addresses (6b) | the accounts waiting | `address_requests`; the backend finds an account's address by its label (3a-1) |
| Deposits (6c) | where the feed stood | `cursors`, journaled only once its dispositions were inside the verified run; a repeated `credit` answers the live record |
| Withdrawals (6d, 6e) | every attempt: its terms, bytes, results | `withdrawals` and `watch`; Core's coin locks from `relock(live)` |
| A wait for the verified run | the record's position | `watch` for an authorization; otherwise the repeat of the write, which "answers the first record" (1o section 3) |
| Patience (6d) | blocks an attempt has waited | nothing: the count starts again, so a restart delays a bump and never hastens one |
| Reconciliation (6f) | the outstanding cut | nothing: a new `cut` replaces it |
| Watches (6g) | the timers | the chain: 6g's start rule counts a condition seen at the first check as already its full age, so a restart brings a pause forward and never puts it back |

## 4. The lease and the clocks

The service is the caller of spec 1o section 4. Its clock is monotonic and injected, so a test can
move it; production passes the system's monotonic clock.

- **Taking and renewing.** A task of its own sends `POST lease {holder}` every tick, whatever the
  passes do. It notes the monotonic time `t0` before it sends. An answer that arrives at or after
  `t0 + lease_ms` is dropped. An answer in time sets the deadline to `t0 + lease_ms` and the token
  to the answer's. `lease_ms` is read from the answer, never assumed. The exchange's expiry is then
  never before the deadline. An answer that arrives after the lease was dropped while it was on
  its way (a 409 `lease` in a pass) is discarded and holds nothing: the lease counts its drops,
  the renewal reads that count when it sends, and an answer under another count is not kept
  (slice 2 review round 1). Searched on 2026-11-24, "lease renewal stale response epoch
  generation counter discard late reply distributed lock client": the published pattern is the
  fencing token, which the writer already checks (1o); no library keeps a client's own view of a
  lease, so the count is a field of `Lease`.
- **Holding** means the clock is before the deadline. A token that differs from the one held (the
  lease was lost and taken again) abandons the pass in progress; the next starts from `watch`.
- **Not holding** (409 `held`, no answer, a deadline passed, or a 409 `lease` on any write, which
  drops the lease at once): the service makes no fenced call, and calls no backend method that
  signs, sends or changes the node's locks. It only asks for the lease again each tick.
- **Backend calls that sign, send or change locks** start only when the deadline is at least as
  far away as the call's own bound, and are abandoned at that bound, the method as a whole. `sign`
  (1m section 1, "Fencing") needs 10 s left and is abandoned 5 s after it starts; whatever it
  returns later is discarded, never journaled, never broadcast, and a result in time is used only
  if the token is still the one held when it began. `plan`, `plan_bump`, `plan_cancel`, `relock`
  and `broadcast` need `RPC_BOUND` (10 s) left and are abandoned `RPC_BOUND` after they start. So
  the service has given up on every such call before its deadline, on every journal.
- **Every internal call** is abandoned at the deadline held when it was sent (`lease_ms` after it
  was sent when none is held). An abandoned write is treated as a lost answer (section 7).

**A call the node runs late.** An abandoned call can still reach the node, or finish there, after
the deadline and after another service took the lease: the node knows nothing of leases.

| Call | Run late, it can | Why that is safe |
|---|---|---|
| `broadcast` | send bytes whose `withdrawal_prepared` is journaled and was inside the verified run, to a destination active and on a rail unpaused at the pre-broadcast read | the next holder sends the same bytes and journals what `status` finds (6d); it can outrun a removal or a pause journaled after that read (6d, "Before every broadcast"; owner: point 11). A funding stop does not stop broadcasts (1m section 5) |
| `plan`, `plan_bump`, `plan_cancel`, `relock` | change the node's in-memory coin locks | **a lock is a convenience, never the safety**: every `plan` starts with `relock(live)` from the journal, and 6d's "No shared coin" reads `watch`, not the locks |
| `sign` | finish a signature | its answer returns to no one, and Core neither sends nor stores it (6d) |

**Two services, one node.** Two services may share one node (a standby beside the holder): no rule
above or in 6d relies on which process locked a coin, so they hold either way.

| Duration | Value | Source |
|---|---|---|
| Lease length | `lease_ms` of the answer (30 s) | 1o section 4 |
| Tick: a renewal, then one pass per rail | 5 s | this spec (section 10, decided 1) |
| Least lease left to start signing | 10 s | 1m section 1, "Fencing" |
| Signing call abandoned after | 5 s | 1m section 1, "Fencing" |
| Node RPC bound; the least lease left to start, and the bound of, a call that sends or changes locks | 10 s (`RPC_BOUND`) | 3a-1; this spec |
| Verified position too old | 5 min, enforced by the exchange (503 `backup`) | 1o section 1; 1m section 5 |
| Finality; patience before a bump | 6 confirmations; 6 blocks | spec 3, "Finality", "The custody service" |
| `pending` report dropped by the exchange | 5 min; the service sends one each pass | 1o section 3 |
| Reconciliation; holdings; node and explorer comparison | every minute | spec 3 step 4; 1m sections 3, 4 |
| Node behind; explorers unreachable; tip unmoved | 10 min; 30 min; 90 min, counted from the start as 6g says | 1m section 4, "The Bitcoin node"; 6g (owner: point 4) |
| A price too old | 5 min | 1m section 3 |

## 5. The verified-run gate

Two of the service's acts wait for a record to be inside the verified run (spec 3, "The backup
rule"; 1m section 5, "The backup rule stays per record"). On a mainnet journal signing is a third
(1m section 2, "The signing boundary"). The last row is the exchange's own act.

| Act | Waits for |
|---|---|
| The backend `broadcast` of an attempt, first or repeated | its `withdrawal_prepared` |
| `POST cursor` to a position | every disposition of the batch the cursor passes |
| `sign` (mainnet journal) | its `attempt_authorized`, and the rail's `house_address` record, whose position `rail_state` gives: change and a cancel's destination pay that address |
| Showing an address | its `deposit_address`: the exchange's own act (1o section 2); the service does nothing |

**The active generation.** The service notes one generation: the `generation` of the last 200
answer of `GET verified_run` (1o answers 503 for a position of another generation than the active
chain's: section 1, "Inside", and its Done-when 24). Each position it learns, from a write's answer
or from `watch` or `rail_state`, is tagged with the generation noted when the call that gave it was
sent, so an answer that crossed a recovery carries the old tag. A position is usable only while
its tag is the noted generation.

**The check.** Just before the act the service calls `GET verified_run`. The record is inside only
if the call answers 200, its `generation` equals the noted one and the position's tag, and the
record's `seq` is at or below its `seq`. The record's own `generation` field is not compared: a
record that survives a recovery keeps the generation it was written under, and a repeat answers that
original position (1o section 3; 1o section 1, "Inside", compares the verified position's generation
with the active chain's, and the record's `seq`). One read serves one act, begun at once; it is
never kept for a later act. The service trusts its clock only for prices (6g), so it leaves the
5-minute bound to the exchange: 503 `backup` means nothing is inside, which stops all three acts on
every rail (1m section 5, "a verified position older than 5 minutes stops all of them"). Removals,
credits, `pending`, completions and reconciliation do not wait and go on.

**A new generation.** When `verified_run` answers a generation other than the noted one, the
service notes it, forgets every position, ends the pass and starts again from `watch`. It learns
positions again by repeating the write: a record that survived answers its original position with
`first` false; one the recovery orphaned is written anew. `seq` is never compared with a position
learned under another noted generation: sequence numbers continue across generations (1c section
4, `segment_confirmed`), so an orphaned record's `seq` can be below the new chain's verified `seq`.

A recovery before the write gives a position tagged with the old generation, so the next check
sees a new one and the write is repeated. One between the write and the check is seen by the
check; the repeat answers the surviving record or writes the orphaned one anew. One between two
checks is seen by the second, and the first's positions are forgotten. In no order is an orphaned
record's old position compared with a verified `seq` of the new chain.

**Between the check and the act** no fence is needed. A record inside the verified run survives
every recovery, because a recovery's cut is never before the backup's verified run. Spec 1c states
this (section 4, mainnet "Authorization", and "What replay cannot check", which names it the
recovery procedure's rule); 1m and 1o do not, so section 10 lists it as an invariant this spec
needs (needs 17). A recovery between the check and the act cannot orphan the record the act relied
on; it can only make the next check fail.

## 6. The loop, per rail

Each tick, while it holds the lease, the service runs one pass per rail, in this order: read
`rail_state` (**new**), `watch`, `withdrawals` and `cursors`; removals (a); `watch` again;
addresses (b); deposits (c); safety cancels (e); withdrawals (d); `pending`. Once a minute it also
runs reconciliation (f). The lease renewal (section 4) and the watches and funding stop (g) are
tasks of their own: a pass that fails at an earlier step never skips them. A backend error, a
malformed answer or a refusal ends that rail's pass at that step; nothing is guessed, and the next
tick starts from the journal. Every call below except the reads carries `holder` and `token`.

- **The tip rule.** A step that writes from chain reads (removals, deposits, the withdrawal
  verdicts of `status` and `spenders`, reconciliation) reads `tip()` before its first chain read
  and again after its last, before its first write. If the two differ, the step's chain readings
  are discarded, no write is made from them, and the step ends; the next tick reads again.
- **Fresh flags.** The pass's first `rail_state` read decides 6h's steps. Immediately before every
  `sign` and every `broadcast` the service reads `rail_state` once more; one read serves this rule
  and 6d point 7's destination check. `address` and `plan` need no fresh read: an address is the
  same every time, a plan signs nothing, and the writer refuses the write that follows. A pause
  journaled after the read is the same as one journaled just after the act; the writer enforces
  every flag at every write (1c, "What each flag refuses").

**New calls**, in spec 1o's form, each to be added to spec 1o and 1m's Rust:

| Call | Request | A second call | Extra in the answer |
|---|---|---|---|
| `GET journal` | | read | `launch` (the launch hash), `mainnet` (bool), `rails`; since fbx-exchange plan 1z, `limits` and `markets`, the launch terms' in their wire form, `null` on a journal launched with no terms |
| `GET rail_state?rail=` | | read | `paused` (the causes of the current pause, empty when not paused: each `rail_paused`'s `cause` since the last `rail_resumed`, and `reconciliation` or `region_loss` when those set the flag), `closing`, `funding_stop` (empty and false on a test journal); `house` (`{address, position}`: the rail's one journaled house address and the position of its `house_address` record); `wallets` (`[{address, state}]`, the owner inventory of 1m section 2; empty on a test journal) |
| `POST authorize` | `{id, attempt, kind, destination, amount, inputs_or_nonce}` | matched on those six fields, not on the call's token: answers the first record; other terms for a journaled `(id, attempt)` are 409 `refused` | `fence` (the first record's) |
| `POST rail_pause` | `{rail, cause}` | atomic in the writer: journals `rail_paused` for a cause not live on the rail (1c takes one while paused already), and answers the live record otherwise. The service reads nothing first: each watch round calls it for every condition that holds | |
| `POST funding_stop` | `{rail, on}` | 409 `refused` (spec 1c takes it only when `on` changes the flag), so the service reads `rail_state` first | |
| `GET reference_price?asset=` | | read | `price` (US dollars for one whole unit, a decimal string); 503 when the exchange has none |
| `POST credit` (changed) | gains `origin` (1c, "Origin") on a mainnet journal | as now | |
| `POST prepared` (changed) | no new field: the writer records the call's `token` as `fence` (1c, "Fence"). After a takeover it carries the current token; 1c's fencing rule (no fence below the highest journaled) holds because tokens only rise | as now | |
| `GET watch` (changed) | | read | each attempt's `attempt_authorized` terms with the record's position and `fence`, also for an attempt never prepared |

**New in `fbx-custody-api` and the node backend** (the built `prepare`, `bump` and `cancel` choose
coins and sign in one call, so the terms cannot be authorized before a signature exists):

| Addition | What it does | In the node backend |
|---|---|---|
| `Network::BitcoinMainnet` | the rail `BTC/bitcoin` | `chain_network` takes `main` only when told the journal is mainnet, and a test chain only when it is not. On mainnet, and under the backend's pilot flag on a test chain (the mode of 1m Done-when 33), `connect` and `house()` create nothing and refuse what 1m section 4 "Bitcoin wallet" lists: no wallet is made, and no house address either (the operator labels one `house` when the wallet is made, slice 9); `address` still makes an account's address while the wallet is locked. Bitcoin Core 30.2 neither makes nor loads a legacy wallet: the 30.0 release notes say "BDB legacy wallets can no longer be created or loaded" (https://bitcoincore.org/en/releases/30.0/), `createwallet` with `descriptors` false answers -4, and a legacy wallet made by Core 28.1 is refused by 30.2's `loadwallet` with -18, "The wallet appears to be a Legacy wallet, please use the wallet migration tool" (both measured 2026-11-16). The backend's refusal of a wallet whose `getwalletinfo` has `descriptors` false is so a second guard behind Core's own, and no test reaches it; tests do not mock the node. The rail's records name the network `bitcoin` |
| `Custody::origin(deposit)` | the addresses the deposit came from, sorted and distinct | `getrawtransaction(txid, 2, block)`: each `vin[].prevout.scriptPubKey.address`. A missing `prevout`, a coinbase input or an input with no address is an error, never left out (section 10, decided 3). It reads the deposit's own block, so it needs no transaction index; once that block is pruned it is an error (Core: -1 "Block not available"). It reads under one pinned tip (3a-2), and a deposit whose block is not in the chain is an `Origin` error |
| `Custody::holdings()` | everything the keys control, unconfirmed included (1m section 3) | the wallet's trusted, pending and immature balances |
| `Custody::tip()` | the node's best block, as a `Tip`: a `BlockRef` and its header time in Unix seconds | `getblockchaininfo`, then `getblockheader` |
| `Terms {withdrawal, attempt, kind, to, amount, reserved}` | an unsigned attempt: 1c's `attempt_authorized` body. `reserved` is an enum with one arm today, `Outpoints`, sorted; 3b adds a nonce arm | |
| `CustodyWrite::plan(withdrawal, attempt, to, amount, live)` | `relock(live)`, chooses and locks final coins, signs nothing | `walletcreatefundedpsbt` as `prepare` does today, stopped before `walletprocesspsbt` |
| `plan_bump(attempt, next)`, `plan_cancel(live_terms, next)` | the same coins, the next attempt number; a cancel takes terms, so an attempt never prepared can be cancelled; it pays the house and has amount 0 | as `bump` and `cancel` today, unsigned |
| `CustodySign::sign(terms, replaces, fee_cap)` | signs exactly `terms`: its inputs and no other, `to` paid exactly `amount`, any other output to `house()`, a fee above each of `replaces` by the BIP 125 minimum and at or below `fee_cap`, else an error before any signature; never sends | fixed inputs (`add_inputs: false`), Core's `changeAddress` set to `house()` as now; the fee is the inputs' total minus the outputs' total, read from the unsigned transaction; on mainnet `walletpassphrase` with a 5-second timeout opens the wallet for this call, and `walletlock` closes it at once. Until slice 3 builds `sign`, the signing calls of `prepare`, `bump` and `cancel` open and close it so, and so does the pilot flag on a test chain, one signing call at a time. That exclusion is the wallet's, not one backend value's: every backend in the process on the same wallet name, compared case by case and whatever its RPC URL, shares it, so two nodes whose wallets share a name are serialised needlessly, never the reverse; the process forgets a name once no backend holds it. A backend without the pilot flag never opens the wallet, but its signing calls take the same exclusion in a task of their own, which keeps it until the call answers or passes its bound, also when the caller gives up, and first lock and confirm the wallet on each quarantined node. So it never signs while a pilot backend has that wallet open, even on a wallet encrypted after it connected. The bound that remains is the pilot's own: a request that reaches Core after its client's bound, whose answer no one reads, so nothing it signs is sent; it also refuses a wallet already encrypted at connect. Across processes the lease is the guard (section 4), and a stalled old process is the case 1m's decision 10 accepts. A signing call takes the exclusion, then hands it to a supervising task of its own, which a caller that gives up does not stop. The supervisor marks the wallet quarantined, starts a task that opens the wallet, runs the call in a further task and locks the wallet again, and clears the mark only when `walletlock` answered and `getwalletinfo` shows `unlocked_until` 0. So a lock not confirmed, or a task that ends abnormally (a panic: Tokio's mutex does not poison), leaves the wallet quarantined on that node: every later signing call on the wallet name first locks and confirms it on each node where it is quarantined, holding the exclusion while it tries, and refuses with `Quarantined` until that succeeds, so another node's lock never clears it. The process keeps a quarantined node until its lock there is confirmed, also once no backend holds the wallet name, and forgets only a name with no quarantine and no backend. A quarantined node that can no longer be reached (a retired proxy, rotated credentials) keeps every signing call on the name refused, fail closed: the service pages on `Quarantined`, and the recovery is a restart of the process, since the quarantine is in memory only and `connect_pilot` locks and confirms the wallet before it answers. After an opening that fails or passes its bound, the task keeps the exclusion for the unlock timeout before it locks and confirms. The bound that remains: an unlock request that reaches Core after the final lock (a node that held it past the client's bound) leaves the wallet open at most Core's own relock, the unlock timeout, with no signing call running; one that reaches it before the lock is closed by the lock, or quarantines the wallet. The unlock timeout is 5 s (decided 14). Only a build with the crate's `test-util` feature can shorten it, to no less than 1 s, never on a mainnet journal, and nothing lengthens it. The same feature gives tests three hooks that change no decision: a panic inside the opening task once the wallet is open, a count of the calls waiting for the wallet's exclusion, which a test awaits instead of sleeping, and whether the exclusion is held. `connect_pilot` locks the wallet and confirms it before it answers, so a wallet left open by another client is closed first. Bitcoin Core 30.2's `psbtbumpfee` also refuses a locked wallet (-13, measured), though it signs nothing, so `bump` opens the wallet for it the same way; slice 3's `plan_bump` must do the same or build the replacement without the wallet |
| `pays(spender, to, amount)` | whether the final transaction `spender` pays `to` exactly `amount` in one output: 6d's test-journal rule for a stranger's spend ("Spenders first"); added in slice 3 (ruling of 2026-11-24) | `getrawtransaction(txid, 1, block)` of the spender's own block, so no transaction index; an output whose `scriptPubKey.address` is `to` and whose value is `amount` |
| `payment(signed)` | the address and amount a send or a bump pays: its one output beside the change; `paid_twice`'s amount (added in slice 3, part 5) | decoded from the journal's bytes with the `bitcoin` crate, as `restore` does; no RPC |
| `spenders(reserved)` | every final transaction that spends one of these coins: the input to 6d's "Spenders first", and a `Dead` proof for an attempt authorized and never prepared. A spend in the mempool or under 6 confirmations is not one | the outpoint scan `status` already has, excluding no transaction: by the coin's script in the block filters (3a-2). A block it needs that is pruned is an error, never "no spender" |

`prepare`, `bump` and `cancel` stay as `plan` then `sign`, so a test journal runs the same code
with no authorization between. They, `sign` and `sign_reserving` are `CustodySign`'s; every other method
in the table is `CustodyWrite`'s or `Custody`'s (spec 6 S5c part 2a).

### a. Removals first

For each entry of `watch` inside the watch window: a live disposition whose `in_chain(block)` is
false is reported with `POST removed`; a live paid-twice record with `POST paid_twice_reversed`; a
live completion with `POST reopened`; a live failure whose proof has a block gone and whose attempts
`status` no longer finds `Dead` (3a-2, "A verdict can be undone") with `POST failure_reversed`. The
order within a withdrawal is spec 1c section 5's: every `paid_twice_reversed` before any `reopened`,
and `watch` is read again after each reopening. A repeat of any of the four answers the first
record. Each report also pages: an entry inside the window was final, so its loss is a
reorganisation deeper than finality. A kill between two of them loses nothing: the next pass reads
`watch` and reports what is still live and gone. Nothing below runs on a rail until this step has
ended clean.

### b. Addresses

`GET address_requests`, then for each account the backend's `address(account)`, then `POST
address`. A repeat answers the first record; the backend gives an account the same address every
time, so a kill between the two calls changes nothing. The step is skipped while any flag of the
rail is set (1c, "What each flag refuses").

### c. Deposits

1. `deposits(cursor)` from the cursor `GET cursors` gave: the final receives and the next cursor.
2. **Own change is not a deposit.** A receive whose `txid` is a journaled attempt's (`watch`) and
   whose address is the rail's house address is left out here and in `pending` (3a-D: "the
   house's change is not a deposit"; section 10, decided 2).
3. On a mainnet journal, `origin(deposit)`.
4. `POST credit {rail, identity, block}` with `origin` on a mainnet journal. Any `kind` in the
   answer is a disposition; the service keeps its position. A repeat answers the live record. A
   paused or closing mainnet rail does not stop the step: the writer classifies (1c, "Origin":
   `rail_stopped` suspense). A 409 `refused` (a live disposition in another block whose removal
   is not journaled yet; on a test journal, an asset paused by a shortage, 1c section 4) ends the
   step: the cursor stays, and the deposit waits.
5. When every receive of the batch has a disposition and all are inside the verified run (section
   5), `POST cursor {rail, feed: "deposits", position}`. Otherwise the cursor stays and the next
   pass reads the same batch, where each repeated `credit` gives the same record.

A kill anywhere leaves the journaled cursor at or before every receive not yet disposed of, so the
next start reads them again and each is credited once (`credit`'s occurrence rule, spec 3 step 2).
At the end of the pass `POST pending` sends `pending()` and the confirmations of attempts in
flight, the 1,000 deepest of each when there are more.

### d. Withdrawals

**Live** is every journaled attempt, prepared or only authorized, that `status` (or `spenders`,
when it was never prepared) does not find `Final` or `Dead`. Their coins are the `live` passed to
`plan`, and a status error stops the step (3a-D, "Live coins"). The service plans only where
`withdrawals` says `may_prepare`.

**Spenders first.** Before any plan for a withdrawal, the service classifies every final spender
of the coins of every journaled attempt of that withdrawal: by `status` for a prepared attempt, by
`spenders` for one only authorized. The chain read comes first, then a fresh `watch`: a
`withdrawal_prepared` is journaled and verified before its bytes are broadcast, so a final spender
that is ours is in any `watch` read after it was seen final. A spender that is a journaled attempt
of the same withdrawal is the usual case: a completion, a paid twice, or a final cancel. One that
is a journaled attempt of another withdrawal on the rail makes the attempt `Dead` ("After
`Dead`"). Any other final spender is **a stranger's spend, whatever it pays**. On a mainnet
journal the service pages, calls `rail_pause` with `uncertain_send`, and never fails, replaces or
re-sends that withdrawal; the hold stays (owner: point 6). On a test journal one that pays the
destination its amount (`pays`) has paid: it is never failed or replaced, and pages; any other makes the
attempt `Dead` as spec 3 has it. No spender is unattributable: an attempt only authorized has no
transaction anywhere (below, "Signed bytes leave memory only through `prepared`"), so every
spender of its coins is a journaled prepared attempt or a stranger.

`Dead` rests on a final spender: a spender "with fewer than 6 confirmations, or in the mempool,
proves nothing" (3a-2). A coin comes back only through a reorganisation deeper than finality, which
spec 3 handles, not excludes ("`removed` catches one at any depth"). No verdict is kept (next
paragraph); 6a pages for every removal; 1m pauses for none (section 6, "A chain reorganisation").

**One view per act.** The five rules below, "Live" and "Spenders first" are evaluated from reads
made in the same step, immediately before `authorize` and again immediately before `sign`:
`tip()`; `status` or `spenders` of every journaled attempt on the rail; `watch`; the rules; then
`tip()` again. If the tip moved the step ends (section 6, the tip rule). Equal tips mean one
chain: Bitcoin Core moves its tip only to a chain with more work, so after leaving tip A for a fork
it returns to a descendant of A, never to A itself, unless an operator runs `invalidateblock`,
`reconsiderblock` or `preciousblock` (or a heavier branch fails validation part-way, which needs a
block with valid proof of work and invalid contents). Those three calls are never run on the
service's node while it runs: stop it first, and its next start reads every verdict again (owner:
point 12). Tests make their reorganisations with them only at a stop point, between steps, never
inside one view. One rule that fails stops the step for that withdrawal, with a page; the attempt
stays as the journal has it.

- **No second send.** On a mainnet Bitcoin rail there is **one `send` per withdrawal** (owner:
  point 7): attempt 1 is the send, and every later attempt is a `bump` (the same inputs) or a
  `cancel` (the inputs of the live attempts), so every attempt shares coins with every earlier one.
  On a test journal a new `send` is planned only when every earlier attempt is `Dead`. On a rail
  with nonces (3b) a `send` at a new nonce waits for a live `not_paid` resolution (1m's
  `attempt_resolved`), read from `watch`.
- **Conflict.** Every attempt after a withdrawal's first conflicts with every live earlier
  attempt. On Bitcoin its outpoints include at least one outpoint of each; on a rail with nonces a
  bump or a cancel reuses a live attempt's nonce. `plan_bump` keeps the attempt's inputs and
  `plan_cancel` spends every unspent input of every live attempt, so no two attempts can both
  confirm. On a test journal, where two live attempts share no coin (a `Dead` verdict undone by a
  reorganisation), only a cancel over both is planned ("One cancel for sends apart"). On Bitcoin a
  pilot journal cannot get there: the exchange takes an authorization only if it shares an
  outpoint with every earlier one of its withdrawal (`authorize` in `ledgers.rs`), and a
  `prepared` only for its authorization's exact inputs (`bitcoin_terms`). On a rail with nonces
  this does not hold: there a new `send` must take a nonce no earlier one has, so a reorganisation
  can leave two sends live at two nonces, on a pilot journal too (3b owes that case). If
  `plan_cancel` cannot build a transaction that meets the chain and 1c's conflict rule (needs 10;
  a needed input already spent), it stops that withdrawal and pages; it never builds a different
  transaction (owner: point 7).
- **The house.** Change, and all a cancel pays, go to the rail's one journaled house address
  through Core's `changeAddress`, never to a fresh internal address (1c, "Preparation"). On a
  mainnet journal that address's `house_address` record is inside the verified run before any
  signature (section 5).
- **The fee cap.** `sign` refuses, before the wallet signs, a transaction whose fee is above
  `FBX_BITCOIN_FEE_CAP` (owner: point 1), and the service compares `Signed.fee` once more before
  `POST prepared`. Replay cannot check a Bitcoin fee, so no later check exists. A bump or a cancel
  the cap refuses is not made.
- **No shared coin.** Planned terms share no outpoint with a live attempt of another withdrawal,
  checked against `watch`, never against the node's locks (section 4: a lock is a convenience).
  The writer should refuse such an authorization too (needs 11).

**Signed bytes leave memory only through `prepared`.** Before `POST prepared` signed bytes exist
in two places: Bitcoin Core's RPC answer and the service's memory. Core's `walletprocesspsbt` and
`finalizepsbt` neither send nor store the transaction; the service never writes the bytes to disk,
to a log, to a page or to any call but `POST prepared`. A party able to read either place can read
the wallet passphrase too: that is key compromise, outside this spec (1m section 6, "The custody
host is broken into"). So bytes not journaled are gone at a kill or a timeout, and signing the
journaled terms again is safe: both signatures spend the same inputs, so at most one confirms.
- The bytes the service broadcasts are **the journal's**. When `POST prepared` answers `first`
  false, the service drops its own bytes and takes the journaled ones from `watch`.
- A late signing answer, and one under a token no longer held, is dropped (section 4).
- On a test journal the same holds: after a kill at point 4 no bytes survive, so planning again
  with other coins cannot pay twice.

The points, for a send, a bump or a cancel alike (on a test journal 2 and 3 are absent):

| # | Point | Internal call | Backend call | A repeat | Killed after it, the next start |
|---|---|---|---|---|---|
| 1 | choose coins | | `plan` (or `plan_bump`, `plan_cancel`) | new terms; nothing was signed | finds nothing journaled; `relock(live)` frees the coins; plans again |
| 2 | authorize (mainnet journal only) | "One view per act", then `POST authorize` | | answers the first record, its position and `fence`, whatever the token | `watch` shows the terms, their position and no `prepared`: plans nothing; waits at 3 on that position |
| 3 | wait | `GET verified_run` (section 5) | | read | as 2 |
| 4 | sign | "One view per act"; `GET rail_state` (fresh flags; on a mainnet journal a `send` or `bump` whose destination is not `active` is not signed: 6e) | `sign(terms, replaces)` inside section 4's window | a second signature over the same terms: the same inputs, so at most one confirms | nothing new is journaled and the bytes are gone. Mainnet journal: as 2, and it signs the journaled terms again. Test journal: as 1, safe because no bytes survived, so other coins cannot pay twice |
| 5 | journal | `POST prepared` | | answers the first record; `first` false: the journal's bytes are used | `watch` shows the attempt: never signs again; repeats `prepared` with the journaled fields for the position |
| 6 | wait | `GET verified_run` | | read | as 5 |
| 7 | broadcast | `GET verified_run`, then `GET rail_state` | `broadcast(the journal's bytes)` | the same bytes answer `Broadcast` (3a-2) | the table below |
| 8 | record the result | `GET watch`, then `POST broadcast` only when the result in hand differs from the newest journaled | | **writes another record**, so it is never sent without the `watch` read | the table below |
| 9 | sent | `POST sent`, for the newest prepared attempt with no `sent` (1c) | | answers the first record | `watch` shows no `sent`: calls `sent` |
| 10 | complete | `POST completed` once `Final` | `status(signed)` each pass | answers the live record | `watch` shows `sent`: `status` again |

**Before every broadcast** of a `send` or a `bump`, first or repeated, the `rail_state` read of
point 7 decides: a destination not `active` is not broadcast and goes to the safety cancel (6e),
which the service does not do yet (below); a paused rail stops a first broadcast (1c, "What each
flag refuses": a `withdrawal_broadcast` other than a cancel's or one for an attempt with an earlier `broadcast` result is refused while paused).
That is the guarantee: no broadcast **starts** after the service has read a removal or a pause. A
call already handed to the node may still land, with or without a change of lease, when the
removal or pause is journaled between the read and the node call: 1m section 2's "Left over" for
a removal, an accepted limit for a pause (owner: point 11). It stays bounded: journaled bytes,
inside the verified run, to a destination active and on a rail unpaused at the read. The node is
reached over loopback only (section 3), one connection per call, closed at the bound, so a call
that lands later than `RPC_BOUND` needs the node itself stalled, which 6g watches. A new holder's
first act on each rail, before any plan or broadcast, is `status` of every prepared attempt with
no live `completed` or `failed`, so a late broadcast is seen and journaled, never unknown.

Spec 6 slice 3b-5b builds the pause half. The service reads `rail_state` last before the node call,
for every broadcast but a cancel's; a pause stops only a first one, with no `broadcast` among the
attempt's results. A failed read ends the pass. A pause between that read and the node call makes the writer refuse the record. One
page then says that the bytes are on the network, not recorded. They go no more at that tip or while
the rail is paused; at the next tip after the resume they go once more and are recorded. The tip is
in memory only: a restart in that window costs at most one more send of the same bytes, and only if
the rail is resumed at that same tip.

The destination half is built for a first broadcast in the manual adapter by spec 6 slice 3b-5d and in
the service by slice 3b-5e, and for a repeat in the service by slice 3b-5g; the adapter makes no
repeat. A removed wallet stays in `wallets` as
`removed`, so being listed is not enough: the address the bytes pay must be there as `active`, letter
for letter, since the writer keeps one spelling. The bytes stay, one page a tip names the withdrawal,
and the pass goes on. Bytes that the node has by another way still get their `sent` and completion,
and then the page names no cancel. For a payment the network once had, the page also says that nothing
takes it back and that the network may still have it.

A state the pass has read may keep bytes back; only a read right before the node call lets them go. So
a pass reads `rail_state` once for all it keeps back, and once for each hand-over.

A test journal has no owner wallets, so there an empty `wallets` stops nothing. The service takes a
journal for a test one only when two answers of the pass agree: no withdrawal in `watch` has the field
`authorizations`, and `wallets` is empty. A pilot journal that has a withdrawal gives neither. Before
its first one it may give both, and then there are no bytes to send. The writer names
`authorizations`, if only as `[]`, on every withdrawal of a pilot journal and of no other. And it takes
a user's withdrawal request only to an `active` owner wallet, which no later record deletes. So if one
of the two answers is wrong or cut short, the other still stops the payment. An answer with no `wallets`
field, or with an unknown state, ends the pass on either journal.

**After `withdrawal_prepared` is inside the verified run**, each pass runs `status` on the attempt
and acts by the journal's newest result for it. Two uncertainties are kept apart. *Did the node take
it?* (`Unknown` from the backend) is settled by `status` each pass, never by a bump or a cancel;
`NotSent` sends the same bytes again. *Did the journal take my record?* is settled by reading
`watch`: the service calls `POST broadcast` only when the result in hand differs from the attempt's
newest journaled one (none counts as different; 1c's matching rule is needs 23). 1o is unchanged:
each call writes a record; this is the service's rule for when to call. So a kill between the node
call and the record, and a lost `POST broadcast` answer, both end with one record: the next pass
broadcasts the same bytes (the node answers `Broadcast` for bytes it has, 3a-2), reads `watch`, and
writes only if needed. "Broadcast" below is points 7 and 8. "`sent`" is called only where 1c takes
it: for the newest prepared attempt with no `sent`. A final paying attempt is completed directly (1c
takes a completion from `sending`); a final cancel is "Giving up".

| Newest result | `NotSent` | `InFlight` | `Final` | `Dead` |
|---|---|---|---|---|
| none | broadcast | broadcast (the node answers `Broadcast`); `sent` | `completed`, or `paid_twice` | "After `Dead`" |
| `broadcast` | broadcast the same bytes at each new block | `sent`; patience (below) | as for none | "After `Dead`" |
| `refused` | broadcast at each new block; after 6 blocks of refusals, give up (owner: point 10) | as for none | as for none | "After `Dead`" |
| `unknown` | broadcast the same bytes; nothing is planned (1c section 5, `withdrawals`) | as for none | as for none | "After `Dead`" |

On a paused rail a broadcast of an attempt with no earlier `broadcast` result is not made, a
cancel's excepted; an attempt `InFlight` then gets `sent` alone, one `Final` its completion (1c
takes both under every flag). 1c prepares a next attempt from `in_flight`, or from `sending` only
after `refused`: never after none or `unknown`.

- **Giving up after refusals.** The count of blocks with `Refused` and `NotSent` is memory only and
  starts again at zero after a start: a single restart adds at most 6 blocks, restarts repeated
  before the sixth block can put the give-up off without bound, and none hastens it; the hold stays
  meanwhile. The rail pages at the first `Refused` and again at each new block while refusals go on,
  so an operator sees a service that keeps restarting. Refused, then unknown, then refused: the
  `unknown` differs and is recorded; `status` finds `NotSent`; the bytes go again; the node's
  `Refused` differs and is recorded, so the newest is `refused` and 1c takes the cancel. Unknown,
  then refused: the same from its second step. An `InFlight` reading ends the count.
- **After `Dead`.** The spenders are classified first ("Spenders first"). On a test journal an
  attempt dead by another withdrawal's attempt, or by a stranger that did not pay, lets a new
  `send` follow (spec 3) once 1c takes one: from `in_flight`, or from `sending` after a `refused`,
  which the dead attempt's bytes broadcast once more give. On a mainnet journal there is no new
  `send`: once every attempt is `Dead` by journaled attempts of other withdrawals, `POST failed`
  with the proof when the withdrawal is `sending` or `in_flight`, and the user asks again under a
  new id (owner: point 7). When its attempts were only authorized, see "Giving up". A final cancel
  of the same withdrawal is "Giving up".
- **Patience.** An attempt unconfirmed for 6 blocks is bumped through the same ten points. One with
  1 to 5 confirmations is left (3a-2, `status`).
- **Paid twice.** Each pass runs `attempts_final` over every attempt of every withdrawal in the
  window. The first final paying attempt is `completed`; a second is `POST paid_twice`, and pages;
  on a mainnet journal it also calls `rail_pause` with `uncertain_send` (owner: point 8).
- **One cancel for sends apart** (custody issue 109). Where two live attempts share no coin,
  giving up makes one cancel over both. While the newest attempt is a live cancel that shares a
  coin with every other live attempt, each pass waits for it by the table above: its bytes go
  again at each new block, and nothing replaces one the node has. A new cancel over every live
  attempt is made only when that one is dead, when a reorganisation brings back an attempt it
  shares no coin with, or when the node refused it for its fee. `give_up` pages once a tip. When
  the chain has spent every coin of a live attempt, no cancel can conflict with it: the withdrawal
  pages `cancel_blocked`, once a tip, and waits; the pass goes on.
- **What a cancel to give up pays.** The replaced attempts' sum plus its own size. While two live
  sends share no coin, it pays what the node needs to drop all its mempool holds over the coins,
  descendants included (`cancel_needs`), if that is more: those two can both pay, so a child the
  recipient adds must not hold the cancel off. A waiting cancel that the node refused, at this tip
  too, is then replaced when that fee is above its own, by at most one at a tip (in memory only: a
  restart may add one). An `unknown` result replaces nothing.
- **Why a single send's cancel does not pay more.** One send, or sends that all share a coin, pay
  once at most, so waiting is safe. A recipient can hang a large, slow child on the send, which
  makes the node refuse the bump and then the cancel. Paying for that child would cost the house
  up to the cap, and the recipient nothing: the child is dropped and the hold refunded, and they
  can do it again. So the cancel stays at its own price and waits, with the node's `refused` page
  once a tip.
- **The cap on a cancel.** Above the cap nothing is signed: the withdrawal pages once a tip and
  waits, and the pass goes on. The page is `cancel_stuck` for a cancel the node refused, with its
  txid, its fee, the blocks at which it was refused, the fee needed and the cap; and
  `cancel_blocked` when there is no cancel yet. The cap is per attempt; repeated withdrawals have
  no total limit.
- **Limits of that price.** The node refuses any cancel that would drop more than 100
  transactions, and one below a mempool minimum above 3 sat/vB, which the price does not see when
  nothing is over the coins. An active bidder can still win: they evict the cancel just after it
  was signed and get the last word before each block, and a bid above the cap beats any version.
  Accepted, because a pilot journal on Bitcoin cannot hold two sends apart.
- **A send left alone.** When the newest attempt can no longer confirm and another send or bump is
  live, the pass acts on that one as on any single one: it is sent again, bumped or given up,
  under the next free attempt number. It gets no `sent`, which 1c takes for the newest only; its
  completion needs none.
- **What is left for sends apart.** (1) A send mined before the cancel is in cannot be cancelled.
  If the other is on the network too, both can confirm; the second is recorded as `paid_twice`.
  (2) After one completes the withdrawal, the other stays live and its coin reserved, without
  limit. No pass looks at it, so custody never sends it again; Bitcoin Core may, until the node
  runs with `walletbroadcast=0` (fbx-exchange issue 618). (3) A bump above the cap still ends the
  pass.
- **What the operator does on `cancel_stuck`, or on `cancel_blocked` with a fee above the cap:**
  1. Look up the txid and the withdrawal's sends in the node's mempool, with their children.
  2. If both sends are there, both may confirm, so act now. Set `FBX_BITCOIN_FEE_CAP` a little
     above the fee the page names and start the service again: it reads the cap only at its start.
     The next passes sign one cancel at that fee. The cap holds for every attempt, so set the old
     one again once the cancel is in a block.
  3. Waiting is safe only when the withdrawal's live sends share a coin, or all but one of them
     are final or dead: then at most one can pay. Otherwise the other send may be in other
     mempools or be published later, though this node does not show it. Look up the txid of each
     send, and whether its coins are spent, on another node or an explorer. If both confirm, the
     second is recorded as `paid_twice`.
  4. If the page stays with the cap raised, the node's words are in its `refused` page: escalate
     to the owner.
- **Giving up.** `plan_cancel` over the live attempts, through the ten points with kind `cancel`.
  Only when the cancel is `Final` and every other attempt is `Dead`: `POST failed` (spec 3, "The
  custody service" step 3; 1c fixes `network_fee`). On a mainnet journal its proof has an entry
  for every authorized send or bump, prepared or not: the spenders `status` gives for a prepared
  one, and those `spenders(reserved)` gives for one never prepared. 1c takes `withdrawal_failed`
  only from `sending` or `in_flight`, so a withdrawal whose attempts were only authorized has no
  record that ends it: the hold stays, the service pages and calls nothing for it (needs 12, which
  blocks the pilot's start). No operator record ends it either: `house_adjusted` moves the house,
  not a user's hold.

### e. The safety cancel

Not built (slice 6). Where a removed destination stops a broadcast, first or repeated, the hold stays, and so do
the attempt's whole coins (custody issue 117): nothing
makes the cancel below yet.

On a mainnet journal, a withdrawal whose destination `rail_state` shows `removed` and which has a
live attempt gets a cancel (1m section 2, "After a removal"). The service pages, takes the terms
of every live attempt from `watch`, an attempt authorized and never prepared included, and runs
`plan_cancel` and the ten points. Such an attempt is never signed again (point 4 of the table) and
its coins stay live until `spenders` shows a final spend. When the cancel is `Final` the
withdrawal is `failed` with the proof of 6d's "Giving up", that attempt's entry included; if an
attempt is `Final` instead, it is `completed` (1m's "Left over"). On a paused rail the cancel
starts only after the node and at least one reachable explorer gave the same hash at the node's
height within the last minute; otherwise it waits, the attempts stay live, and the service pages
each minute (1m section 5, "Safety cancels during a pause"). After a start it also waits for
6g's first round. A wallet that is `pending` or
`suspended` gets no cancel and no new attempt (owner: point 9). 1c must take the cancel's
`withdrawal_prepared` from `requested` and from `sending` before any `refused` (needs 13).

### f. Reconciliation

Every minute, per asset, with no other custody write between its first read and its last:
`watch`; `POST cut {asset}`; per rail `deposits(cursor)` (its next cursor is the block at the
final height `H`), `balance(H)`, `attempts_final`; all between two `tip()` reads (the tip rule).
If the tip moved the reads start over, three times at most, then the minute is skipped with a page
(3a-D, "The reconciliation"). `POST reconcile` sends the heights, the balances as `holdings`, the
final deposits with no live disposition as `final_unjournaled_in`, the final attempts with no
completion as `final_unjournaled_out`, and no `foreign` on Bitcoin. A lost answer is not repeated
(1o: a second call is refused); the next minute takes a new cut. A `difference` other than `"0"`
pages. The pause it causes is the writer's own (1c, "Rail flags"; spec 3 step 4 on a test journal):
the service calls no `rail_pause` for it and sees the flag in `rail_state`.

### g. The mainnet watches and the funding stop

A task of its own on a mainnet journal, every minute, apart from the passes: a pass that fails
never skips it. Its reads need no lease; its writes (`rail_pause`, `funding_stop`) are fenced.

- **The node** (1m section 4, "The Bitcoin node"). `tip()`, then from each explorer (owner: point
  2) the hash at the node's height and the explorer's tip height. An explorer is reachable when it
  answers 200 with a well-formed body inside the RPC bound. Each round calls `rail_pause` with
  cause `node` while any condition holds: at once when a reachable explorer gives another hash at
  the node's height; when the node has been more than 2 blocks behind the higher explorer tip for
  10 minutes; when both explorers have been unreachable for 30 minutes; when the node's tip hash
  has not changed for 90 minutes (a `tip()` that fails or passes its bound counts as unmoved).
  Each timer runs only while its condition holds at every reading, and starts again when one
  fails. After the operators resume (1m: their statement that the cause is clear), the next round,
  at most a minute later, pauses again if a condition still holds.
- **After a start** the timers do not begin at zero (owner: point 4). The node behind, or both
  explorers unreachable, at the first check of this process counts as having lasted its full
  period: the pause is called at once. The tip's stall is timed from its header time against the
  system clock (a header in the future counts as now), so a tip whose header is 90 minutes old
  pauses at once. A restart can bring a pause forward, never put it back. Besides prices (below),
  the system clock is used for nothing else; a wrong one delays the stall pause by at most 90
  minutes of this process.
- **The first round.** After a start the first round is complete only when every watch has run
  once (every pause it called answered) and one valuation has been journaled or confirmed: the
  funding stop set, found set, or found not needed with every rail priced. Until then, on a
  mainnet journal, the service signs nothing, makes no first broadcast and answers no
  `address_requests`; removals, credits, `pending`, completions and reconciliation go on. A safety
  cancel also waits for it, clean or not; it then runs on a paused rail as 1m section 5 allows,
  bypassing only the pause. Stricter than 1m (owner: point 4).
- **The funding stop** (1m section 3). One valuation: the sum over every rail of the journal (1m
  section 3, "Holdings", and its opening: "the total"), each asset priced as 1m says. For BTC the
  price is the highest of `GET reference_price` and each source's high (owner: point 3). Each
  round asks each source for its one-minute candles of the last hour (Coinbase always with `start`
  and `end`) and for its last trade (table below). **Now** is the service's UTC clock when an
  answer arrives, never the source's `Date`; a host whose clock is not synchronised does not
  price (owner: point 13). A source's reading is **fresh** only when all hold:
  1. both answers arrived at most 5 minutes after the earlier of the two sends, on the monotonic
     clock;
  2. each answer's `Date` is within 60 seconds of now, either side, and its `Age` header, where
     present, is at most 60 (a cached answer carries a current `Date`, so `Date` alone proves
     nothing);
  3. the newest candle began at most 300 seconds before now, and none begins after now + 5 s;
  4. the last trade's time is at most 300 seconds before now and not after now + 5 s.

  The source's **high** is the largest `high` among its candles that began within the 3,600
  seconds before now, or its last trade's price if that is larger. What is left: trades after the
  newest candle's last update are not in the high. Test 3 bounds that edge at 300 seconds, which
  is 1m section 3's own tolerance ("A price older than 5 minutes … counts as no price"); every
  polled reading has such an edge. A source not fresh, or whose answer does not parse or is an
  error, is down for the round: no price (1m section 3, "one source missing"). A rail of the
  journal this process does not run has unpriced holdings. The value is rounded up, in integers.
  Above US$100, or any rail unpriced: `funding_stop {on: true}` on every rail whose flag is off,
  and a page. Under US$90 with every rail priced: `{on: false}` on every rail whose flag is on.
  Between the two nothing changes (owner: point 5).

  Seen 2026-11-14; no API key needed:

  | Call | Answer |
  |---|---|
  | Coinbase `GET https://api.exchange.coinbase.com/products/BTC-USD/candles?granularity=60&start=S&end=E` (E the service's clock, S an hour before, as `2026-11-13T22:41:40Z`) | 60 entries, newest first, each `[time, low, high, open, close, volume]`, `time` in seconds; the minute in progress included; a minute with no trade has no entry. Answered fresh; the same call without `start` and `end` came from a shared cache (`max-age=300`, `Age: 152`) under a current `Date` |
  | Coinbase `GET https://api.exchange.coinbase.com/products/BTC-USD/ticker` | `{price, time, trade_id, bid, ask, size, volume}`: the last trade, `time` RFC 3339; `max-age=1` |
  | Kraken `GET https://api.kraken.com/0/public/OHLC?pair=XBTUSD&interval=1` | `{error: [], result: {XXBTZUSD: [[time, open, high, low, close, vwap, volume, count], …], last}}`, 721 entries (12 hours), oldest first, the minute in progress last; `max-age=2` |
  | Kraken `GET https://api.kraken.com/0/public/Trades?pair=XBTUSD&count=1` | `{error: [], result: {XXBTZUSD: [[price, volume, time, side, type, misc, trade_id], …], last}}`, `time` a float in seconds |

### h. What each rail state stops

The service follows 1m section 5's table and stops a step itself rather than send a call the
writer would refuse. A test journal has no flags: there `may_prepare` and a 409 `refused` carry
spec 3's pause.

| Loop step | Funding stop | Closing | Paused |
|---|---|---|---|
| a. removals and reversals | runs | runs | runs |
| b. addresses | stops | stops | stops |
| c. `credit`, cursor | runs | runs: the writer classifies | runs: the writer classifies (`rail_stopped`); the cursor advances once inside |
| c. `pending` | runs | runs | runs |
| d. points 1 to 5 of a send or a bump | runs | runs | stops |
| d. a first broadcast: no earlier `broadcast` result | runs | runs | stops |
| d. a broadcast with an earlier `broadcast` result (the same bytes) | runs | runs | runs |
| d. `status`, `sent`, `completed`, `paid_twice`, `failed` | runs | runs | runs |
| d. a cancel to give up | runs | runs | stops (section 10, decided 10) |
| e. the safety cancel, all ten points | runs | runs | runs when the node and an explorer agree |
| f. reconciliation; g. watches | runs | runs | runs |

**Why a repeat runs on a paused rail** (decided 2026-12-29; 1m section 5, "Paused", keeps it). The
payment was authorized, inside the verified run and published before the pause. Whoever saw it can
publish it again, and it can confirm at any time. Holding our copy back would not stop it: it would
only make its state less certain and keep its coins and the hold locked. A pause stops new payments.

A removed destination is different. The owner says that this wallet must not be paid, so custody does
nothing that helps the payment along: no first broadcast and no repeat, whatever the rail's flags,
although it cannot take back what the network still holds.

So a pause does not stop everything, and whoever paused must not think so. While a rail is paused, each
send or bump with a `broadcast` result that is neither final nor dead gets a page, `paused_repeat`, when
new and then once at each new tip: that it may be sent again and may confirm, and its txid. Where no
state was read in the pass, this takes one `rail_state` read, on a pilot journal only.

## 7. Failure table

| Failure | The service | It never |
|---|---|---|
| The exchange is unreachable | keeps asking for the lease; at its deadline it holds none | signs, broadcasts or relocks without a lease |
| 503 `backup` | goes on with removals, credits, statuses, reconciliation | signs on a mainnet journal, broadcasts, or moves a cursor |
| A new generation from `verified_run` | forgets every position, ends the pass, learns positions again by repeating writes | compares `seq` across generations |
| 409 `lease` | drops the lease at once, ends the pass, asks again | repeats the write under the old token |
| 409 `held` | stands by | calls the backend |
| 409 `refused` on `address`, `credit`, `removed`, `cursor` | ends that step only, and the pass goes on with the next step; pages if the next pass is refused the same way (ruling of 2026-11-24, part 6) | moves the cursor past it, or tries another address |
| 409 `refused` on `authorize` | drops the terms; `relock` frees the coins | signs |
| 409 `refused` on `prepared` | discards the signed bytes, pages | broadcasts them |
| `prepared` answers `first` false | drops its own bytes, takes the journal's from `watch` | broadcasts bytes the journal does not hold |
| 409 `refused` on `broadcast`, `sent`, `completed`, `reopened`, `paid_twice`, `failed` and the reversals | leaves that withdrawal and goes on with the next; the next pass reads `watch` again and decides from it; pages when the refusal is new, then once at each new tip. After a `broadcast` refused, the page says that the bytes are out, and they do not go again at that tip (spec 6, slices 3b-5a and 3b-5b) | writes a different record to get past it |
| The node is down or over its bound | ends the rail's pass; the lease is kept, other rails run | treats no answer as `NotSent`, `Dead` or not in chain |
| The node's answer does not decode | the same, and pages | uses part of the answer |
| The tip moves during a step's reads | discards the step's readings, ends the step | writes from them |
| A rule of 6d fails before `sign`: a fee above the cap, terms that do not conflict, a shared coin, a `house_address` record not inside | signs nothing; the attempt stays as journaled; pages | raises the cap, or changes the terms of a journaled attempt |
| A stranger's spend (6d) | pages; on a mainnet journal `rail_pause` with `uncertain_send`; the hold stays | fails, replaces or re-sends the withdrawal |
| A signing call passes 5 seconds | abandons it; the attempt stays as the journal has it; the next pass starts at point 2 (mainnet) or 1 (test) | uses a late signature |
| A `plan`, `relock` or `broadcast` passes `RPC_BOUND` | abandons it, ends the pass; the node may still run it (section 4) | assumes it did not run |
| A broadcast's answer is lost (`Unknown`) | records `unknown` unless `watch` holds it; `status` each pass | plans, bumps or cancels before `status` settles it |
| A `POST broadcast` answer is lost | reads `watch` before the next one; writes only a result that differs | writes a second record for one result |
| Killed after point 1, 2 or 3 of 6d | plans again, or waits on the journaled terms | signs terms the journal does not hold (mainnet) |
| Killed after point 4 | on a mainnet journal signs the journaled terms again; on a test journal plans again | broadcasts bytes not journaled |
| Killed after point 5 or 6 | repeats `prepared`, waits, broadcasts the journaled bytes | signs again |
| Killed before the node call of point 7 | `status` `NotSent`: broadcasts the journaled bytes | broadcasts other bytes |
| Killed after the node call, before the record | `status` `InFlight`: broadcasts the same bytes, reads `watch`, records once | records a result twice |
| Killed after `POST broadcast` was sent, before its answer | `watch` shows the result: writes no second one | writes a second record for one result |
| Killed after the record | acts by the after-prepared table of 6d | repeats the record |
| Killed after point 9 or 10 | `status`, then `completed` | completes an attempt that is not `Final` |

## 8. Slices

Each merges alone, tests first, with the rows of section 9 it lists as its Done-when. Slices are
cumulative: each has every capability of those before it, and a row belongs to the first slice
that has all it uses. 1o's routes are being built now; each slice pins the first fbx-exchange
commit with the calls it needs. "Needs N" is section 10's list; a slice's blockers also block the
pilot's start, which is further blocked by the last column.

| Slice | Builds | Needs from the exchange | Test harness | Rows | Blocks the slice | Blocks the pilot's start |
|---|---|---|---|---|---|---|
| 1 | the crate, settings, the mutual-TLS client, the lease task and its clock, the gate (section 5), standby | 1o: `lease`, `verified_run`; `journal` (**new**); 1z: a test journal launched with rails | `check/exchange.sh`; `rcgen`; the injected clock | 1, 2, 3, 4 (the lease) | none since fbx-exchange 7db13dcb (part b below) | |
| 2 | removals of deposits, addresses, deposits, the cursor, `pending`, the tip rule, on a test journal | 1o: `address_requests`, `address`, `credit`, `removed`, `pending`, `watch`, `cursors`, `cursor` | as 1; the exchange proxy; a second node for reorganisations | 4 (no fenced call), 5 (the cursor), 6, 8, 9, 10 (the address), 24 (deposits), 28 (the renewal) | 19 done (fbx-exchange b4330885) | needs 17 |
| 3 | `plan`, `sign`, `spenders`, `tip` in the interface and the node backend; withdrawals on a test journal: the ten points, the after-prepared table, spenders first, the five rules, bumps, paid twice, failure, reversals; the late-call bounds | 1o: `withdrawals`, `prepared`, `broadcast`, `sent`, `completed`, `reopened`, `paid_twice`, `paid_twice_reversed`, `failed`, `failure_reversed` | as 2; the node RPC proxy; the stop points | 5 (the broadcast), 7, 11 to 23, 25 to 27 | none since fbx-exchange b4330885: 19 done; 23 met on mainnet, and a test journal relies on the service's rule (slice 3 plan below) | needs 17 |
| 4 | reconciliation | 1o: `cut`, `reconcile` | as 2 | 24 (reconciliation) | | |
| 5 | the backend parts regtest can exercise: `origin`, `holdings`, `tip`, `spenders`; the wallet rules (no wallet created; a missing, unencrypted or legacy wallet refused; unlocked for one signing call) under the backend's pilot flag, the mode certification uses on testnet4 (1m Done-when 33); `chain_network`'s refusal of a test chain for a mainnet journal | nothing: it can start today | bitcoind on regtest with an encrypted descriptor wallet | 29, 30, 46 | | taking `main` itself: no CI or certification node runs on `main`, so the pilot's start check is its first run |
| 6 | the mainnet journal: `authorize`, the `house_address` gate, `origin` on `credit`, `rail_state`, fresh flags, section 6h, the safety cancel, the mainnet spender rule, one `send`, proofs for attempts never prepared | 1o: `authorize`, `rail_state`, `credit` and `prepared` (changed), `watch` (changed); 1m's Rust (flags, authorization) | as 3; pilot rules on regtest | 10 (the flags), 13 and 26 (mainnet), 31 to 39, 44 | needs 2, 3, 7, 8, 9, 13, 16, 18 (row 38) | needs 10, 11, 12 |
| 7 | the watches, the start rule, the first round, the funding stop | 1o: `rail_pause`, `funding_stop`, `reference_price` (**new**); 1m's Rust | a second regtest node behind Esplora's three routes; recorded price bodies; the injected clock | 28 (the watches), 40 to 43 | needs 4, 5, 6, 16 | |

### Slice 1 plan, measured 2026-11-23

**The pinned exchange.** `check/exchange.sh` clones fbx-exchange at
`8a996579a59fe98aeeddbece658af4284b7ea8d7` (main on 2026-11-23; part b moves the pin to
`7db13dcbd93ff00cbd862b206f2dda71cef02330`) into its own cache folder,
`~/.cache/fbx/fbx-exchange-<commit>`, with its own `CARGO_TARGET_DIR` there, builds the
`fbx-exchange` binary, starts that clone's `check/test_env.sh` (PostgreSQL in docker, MinIO) and
exports `FBX_EXCHANGE_EXE` with the test environment. `check/exchange.sh stop` stops it. It
refuses a clone at another commit or with changes. `FBX_EXCHANGE_REPO` names another clone source;
the default is the GitHub repository, which is private, so CI needs a read token (below).

**What that commit answers**, spiked by hand on 2026-11-23 against the built binary (`install`,
then serve with `FBX_BACKUP_POSITION=primary`, a custody listener, and `curl` with the client
certificate):

| Call | Answer |
|---|---|
| `GET journal` | 200 `{"launch":"<64 hex>","mainnet":false,"rails":[]}` |
| `GET verified_run`, 3 s after the start | 200 `{bucket, generation, seq, hash, verified_at}` |
| `POST lease`, holder 1, then holder 2, then holder 1 | 200 `{"lease_ms":30000,"token":1}`; 409 `{"code":"held"}`; 200, token 1 again |
| `POST lease`, holder 2, 31 s after holder 1's last | 200, token 2; then holder 1: 409 `held` |
| any call with a client that trusts another CA | no answer: curl exit 60 (the server certificate is refused) |

The exchange also serves with `FBX_FEED_URL` pointing at a closed port: it prints
`feed_read_failed` and keeps serving, so the tests run no feed server.

**A launched journal has no rails.** The binary always launches a record format 1 journal with no
custody terms: `main.rs:1259` calls `Writer::start_stamped`, which passes `custody: None`
(`crates/fbx-server/src/writer.rs:358`), so `writer.rs:428` takes `Chain::launch`, not
`launch_format_2`; `git grep -n start_format_2 8a996579 -- 'crates/*/src'` finds only its
definition. So `GET journal` answers `"rails":[]`, and the service refuses every rail of
`FBX_CUSTODY_RAILS` ("a rail the journal does not have"). Against this commit the binary never
gets past its start. That blocks nothing in rows 1 to 3: row 1's binary cases all stop before or
at the launch-hash check, which comes before the rails check. Rows 3 and 4 run the service
library's lease against the real exchange, which is all slice 1 holds. Slice 2's binary tests need
an exchange that launches a test journal with a rail (fbx-exchange: **new**, a setting or an
`install` option that writes format 2 custody terms).

**What slice 1 builds**, in `crates/fbx-custody-service`:

- **Settings** (section 3): every rule the table states that needs no node and no answer, and,
  after `GET journal`, the launch hash, the rails, and on a mainnet journal the passphrase file, two
  explorers and two prices on distinct hosts, and at least 144 watch blocks. A rail with no backend
  in this build is any but `BTC/bitcoin`, `BTC/bitcoin-regtest` and `BTC/bitcoin-testnet4`.
  `FBX_CUSTODY_WATCH_BLOCKS` defaults to 144. A file "readable by others" is one whose mode has any
  group or other bit, as the exchange's own rule for its key files. The node's checks (its chain,
  `-blockfilterindex`, the wallet's birth, the house address) and the pilot flag's passphrase rule
  come with slice 2, the first slice that connects the node.
- **The client**: `reqwest` 0.13 with a `rustls` 0.23 `ClientConfig` built by the service
  (`tls_backend_preconfigured`): its only roots are `FBX_CUSTODY_CA`'s, its identity the one
  certificate and key. Its provider is `aws-lc-rs`, as the exchange's: Cargo unifies reqwest's
  features across the workspace, and with `rustls-no-provider` (to use `ring`) every other crate's
  plain `reqwest::Client` panics for want of a provider (the drill's unit tests did, 2026-11-23).
  `aws-lc-rs` brings `untrusted` 0.7 beside `rustls-webpki`'s 0.9, which `deny.toml` skips with
  that reason.
- **The lease** on an injected monotonic clock, as section 4 says; the binary renews every tick and
  prints `lease held`, `lease standby` or `lease lost` when the state changes.
- **The gate** of section 5. No row of section 9 in slice 1 covers it, so this slice adds one
  test: `the_gate_passes_only_a_record_inside_the_verified_run` (the real exchange's
  `verified_run`: a position at its `seq` and tag passes; one past it, or tagged with another
  generation, does not; the first check notes the generation and ends the pass).

**The tests.** Row 1 runs the binary; rows 2 to 4 and the gate run the library against the real
exchange binary, its PostgreSQL and MinIO. Certificates come from `rcgen`; databases from
`tokio-postgres`; row 3's held answer from a TCP proxy in front of the custody listener, which holds
the bytes the exchange sends back until the test releases them. Searched on 2026-11-23: "toxiproxy
hold response until released TCP proxy test Rust crate pause connection". Toxiproxy's `timeout`
toxic with timeout 0 holds data until the toxic is removed, but it is a second daemon (Go) to pin,
download and drive over HTTP; its Rust clients (`toxiproxy_rust` 0.1.6, 2021) and the Rust port
`noxious` add nothing a hold needs. A hold of one direction is about 40 lines of tokio in the test
crate, so the test owns it. Row 4's freeze is the first
service not renewing for longer than the lease, which the exchange measures on its own clock.

**Review round 1 (2026-11-23), five changes:**

- **No redirect, https only.** The client follows no redirect (`redirect::Policy::none()`) and
  sends nothing but `https` (`https_only`). A 307 is an answer like any other non-200, never a
  hop. Test: `a_redirect_to_plain_http_is_not_followed` (a TLS server the client trusts answers
  307 to a plain listener; the call fails with 307 and the plain listener gets no connection).
- **A clock that counts suspended time.** `SystemClock` reads Linux `CLOCK_BOOTTIME`, not
  `Instant` (`CLOCK_MONOTONIC`, which stops while the host is suspended, so a lease deadline could
  outlive the exchange's expiry). Searched on 2026-11-23: "Rust CLOCK_BOOTTIME monotonic clock
  including suspend crate rustix clock_gettime Boottime". The standard library keeps `Instant` on
  `CLOCK_MONOTONIC` (rust-lang/rust pull request 87907, and 88714 closed); `rustix` 1.1.6, already
  in `Cargo.lock` under `tempfile`, has `clock_gettime(ClockId::Boottime)` behind its `time`
  feature, and `nix` and `zeitstempel` would be new crates, so the service uses `rustix`. The
  service builds for Linux only (`deny.toml` names `x86_64-unknown-linux-gnu`); elsewhere the
  crate stops the build with `compile_error!`.
- **Round 2: a test of the boot clock.** `SystemClock` has no origin of its own: its reading is
  `CLOCK_BOOTTIME` itself (the lease uses only differences). A Linux time namespace takes separate
  offsets for `CLOCK_BOOTTIME` and `CLOCK_MONOTONIC`; spiked on 2026-11-23 (util-linux 2.42.2,
  `custody-s1-r2-spike-timens.txt`): `unshare --user --map-root-user --time --boottime 1000
  --monotonic 0 python3 -c ...` printed boot time minus monotonic time as `1000.0000010759977`,
  exit 0. Test: `the_lease_clock_counts_suspended_time` runs its own test binary inside such a
  namespace; there `SystemClock`'s reading less `CLOCK_MONOTONIC` is 1000 s more than outside, as
  suspended time would make it. A clock on `Instant` or `CLOCK_MONOTONIC` reads no such gap. The
  test fails, naming the cause, where `unshare` or user and time namespaces are missing.
- **No answer, no lease.** Any renewal without a usable answer (no connection, abandoned, a
  non-200 other than `held`, a body that does not decode, or a late answer) drops the lease at
  once, as section 4's "Not holding" says. Test: `a_failed_renewal_drops_the_lease` (taken, then a
  renewal that reaches no exchange, well before the deadline: not holding). The binary's word for
  it is `lease lost` (round 2: accepted). The binary-level case,
  `a_lost_exchange_makes_the_binary_say_lease_lost` (taken, then the exchange unreachable: the
  binary prints `lease lost` and never `lease held` after it), was blocked on fbx-exchange plan
  1z, as the binary never reaches its lease loop against a journal with no rails; part b writes it.
- **The rail refusal is stated.** `another_journals_launch_hash_is_refused` asserts that the
  journal's own launch hash passes that check and then exits 2 at `FBX_CUSTODY_RAILS`, the pinned
  exchange's journal having no rails. The positive case,
  `a_matching_launch_hash_reaches_the_lease_loop` (a journal with a rail: the binary prints
  `lease held`), was blocked on fbx-exchange plan 1z (test journal rails); part b writes it, and
  row 1 closes when it runs. It was not added as an ignored test, which `check/test_inventory.py`
  fails.
- **The harness cleans up.** The test server drops its two databases and its writer role when it
  is dropped, also after a failed setup. Test: `a_server_leaves_no_database_or_role_behind` (its
  own test binary, so no other test runs beside it: the counts of `fbx_custody_%` databases and
  `fbx_writer_%` roles are the same before and after), and, round 2,
  `a_failed_setup_leaves_no_database_or_role_behind` (the exchange is started with a setting it
  refuses after `install` made the databases and the role; the setup fails, and none are left).
  The bucket stays: it is made with S3 Object Lock in compliance mode for a day, so neither its
  objects nor it can be deleted; it lives in the test MinIO's data folder, and `check/exchange.sh
  stop` now fails unless that folder is gone after the exchange's own `test_env.sh stop`.

**CI.** The `check` job reads fbx-exchange over SSH with a read-only deploy key, the secret
`FBX_EXCHANGE_DEPLOY_KEY` (the owner makes the key and the secret). Review round 3 changed how
(below): the secret is in one step's environment, the step that only fetches, and no key file is
ever written. A step under `if: always()` runs `check/exchange.sh stop`. The runner needs docker,
OpenSSH's `ssh-agent` and `ssh-add`, the pinned MinIO at `~/.local/bin/minio`, and unprivileged
user and time namespaces.

**Review round 3 (2026-11-23), four changes:**

- **Who can run code on the runner (standing precondition).** The runner is persistent, so a
  secret on it is safe only while no fork pull request can run a workflow there. Checked on
  2026-11-23, and to be checked again before any secret is added to this runner:
  `gh api repos/rahulgurjar1983/fbx-custody -q '[.private,.allow_forking]'` gives `[true,false]`;
  `gh api repos/rahulgurjar1983/fbx-custody/actions/permissions/fork-pr-workflows-private-repos`
  gives `run_workflows_from_fork_pull_requests` false and `send_secrets_and_variables` false;
  `gh api orgs/rahulgurjar1983 -q .members_can_fork_private_repositories` gives `false`. If any of
  the three changes, the secret leaves this runner first.
- **The secret reaches the fetch alone.** `check/exchange.sh fetch` only clones the pinned
  commit; `check/exchange.sh` (build and start) then needs that clone, and unsets
  `FBX_EXCHANGE_DEPLOY_KEY` before it builds or starts anything. In CI the secret is in the
  environment of the one step whose whole `run` is `check/exchange.sh fetch`; build and start are
  a later step that never sees it. `check/ci_jobs.py` fails a workflow with a secret anywhere but
  in such a step's `env`: in the workflow's or a job's `env`, in a `with`, in `run` text, or in the
  `env` of a step that runs anything else. Tests: `check/ci_jobs_selftest.py` plants each of
  those; `check/exchange_selftest.sh` starts the exchange with a throwaway key in
  `FBX_EXCHANGE_DEPLOY_KEY`, and the started MinIO's `/proc/<pid>/environ` holds neither that
  name nor the key.
- **No key file; an agent that dies with the step.** `fetch` pipes the key on stdin to
  `ssh-agent -t 300 check/exchange.sh fetch-with-agent`; the inner command loads it with
  `ssh-add -t 300 -`, makes `git clone` use only that agent's key and GitHub's pinned host key
  (`ssh -F none -o IdentitiesOnly=yes -o IdentityFile=<the agent's public key> -o
  IdentityAgent=$SSH_AUTH_SOCK -o UserKnownHostsFile=<pinned> -o StrictHostKeyChecking=yes`), and
  kills the agent on exit. In this mode the agent exits when its command dies, so a hard kill of
  the step leaves no key behind, and `-t 300` drops the key in any case. Searched on 2026-11-23:
  "ssh-agent key lifetime stdin ssh-add GitHub Actions deploy key without file"; the known action,
  `webfactory/ssh-agent`, keeps its agent for the rest of the job (later steps are meant to use
  it) with no key lifetime, and is a third-party action, so the script uses OpenSSH itself. Spiked on 2026-11-23 (OpenSSH 9.6p1,
  `custody-s1-r3-spike-agent.txt`): after `kill -KILL` of the command, the agent was gone 10 s
  later; with those `ssh` options against `git@github.com` the only key offered was the agent's
  (`explicit agent`). Tests, `check/exchange_selftest.sh` with a key it makes and deletes: a fetch
  from a local clone succeeds and leaves no new `ssh-agent`, no file holding the key, and nothing
  in its temporary folder; a fetch hard-killed while its `ssh` waits on a listener that never
  answers leaves no new `ssh-agent` 15 s later.
- **The clock test's child is chosen by its argv.** The probe runs when the test binary's
  arguments carry the extra filter `fbx-custody-clock-probe` (which matches no test), never by an
  environment variable. Test: `a_preset_probe_variable_does_not_skip_the_check` runs the clock test
  with the old `FBX_CUSTODY_CLOCK_PROBE=1` preset; it must still measure the gap (it prints the
  `added_ns=` line its assertion checks).

### Slice 1, part b: the exchange's rails, measured 2026-11-24

**The new pin.** fbx-exchange main is `7db13dcbd93ff00cbd862b206f2dda71cef02330` (PR #186, its plan
`specs/001z-test-journal-rails.md`): `git -C <a clone> fetch origin main && git -C <a clone>
rev-parse origin/main`. `check/exchange.sh` and `check/exchange_selftest.sh` move to it; the new
commit is a cold build in `check/exchange.sh`'s own cache folder, `fbx-exchange-<commit>`.

**What that commit adds.** With `FBX_LAUNCH_TERMS` naming an owner-only regular file of custody
terms, an empty journal is launched at format 2 with those rails
(`crates/fbx-api/src/main.rs:1252`, `leased`, and `:1284`, `start_writer`, which calls
`Writer::start_format_2_stamped`); a mainnet rail in the file is refused. The file is `{"operators": [two rising 64-hex Ed25519 keys], "rails":
[{"minimum", "rail", "token"}]}`, with `limits` and `markets` optional together; without them the
journal takes certification's limits (1z section 2). `GET journal` gains `limits` and `markets`,
the generation's launch terms in their wire form, `null` for a journal launched with no terms
(`crates/fbx-api/src/internal_protocol.rs:1726`, `journal_answer`). Spiked by hand on 2026-11-24
against the built binary, a regtest-rail file and no limits (`custody-s1b-spike.txt`):

| Start | `GET journal` |
|---|---|
| no `FBX_LAUNCH_TERMS` | 200 `{"launch":"<64 hex>","limits":null,"mainnet":false,"markets":null,"rails":[]}` |
| `FBX_LAUNCH_TERMS`: the regtest rail at `10000`, no limits | 200 with `"mainnet":false`, `"rails":[{"minimum":"10000","rail":"BTC/bitcoin-regtest","token":null}]`, `limits` `BTC` `{"ceiling":"2100000000000000","day":"5000000","exchange_day":null,"net":null}`, `ETH` and `TRX` with only their ceilings (10^27 and 10^18), `USDT` ceiling 10^18 and `day` `"5000000000"`; `markets` `{"BTC-USDT":{"max_lots":10000,"max_open":200,"max_price":10000000000,"max_value":"1000000000000","min_price":1}}` |

The spike used `curl --insecure` with the client certificate: rcgen's default subject name is the
same on the test CA and its leaf, so OpenSSL takes the leaf for self-signed (curl exit 60). The
service's own client, rustls, checks the chain and is not affected.

**So row 1's blocked tests are buildable.** A journal with the regtest rail passes the service's
start check and reaches its lease loop.

**What part b builds.**
- **The harness** gains a start of the exchange on a journal with rails: it writes the terms file
  (two fresh Ed25519 keys from `aws-lc-rs`, already a dev dependency; the given rails at their 1c
  minimums; no limits) owner-only and passes it as `FBX_LAUNCH_TERMS`.
- **The parser.** `Journal` gains `limits` (by asset: `ceiling`, `day`, `exchange_day`, `net`, each a
  decimal string or `null`) and `markets` (by market: `max_lots`, `max_open`, `max_price`,
  `max_value`, `min_price`), each `None` when the answer gives `null`. Their inner objects refuse
  unknown fields, as the exchange's wire form does. No rule of slice 1 reads them; the pilot's
  deploy check (1z section 5) and later slices do. The rails check is unchanged: a rail of
  `FBX_CUSTODY_RAILS` the journal does not have stops the start, exit 2.
- **Both keys or the answer is refused** (review of part b). The answer must carry both `limits`
  and `markets`, and they are both `null` or both given: a missing key, or only one of them given,
  does not decode, as any malformed journal answer does, so the binary keeps waiting for the
  exchange and never reaches its lease loop. The pinned exchange always sends both keys
  (`journal_answer`, `crates/fbx-api/src/internal_protocol.rs:1726`).
- **Values are validated at the point a later slice first uses them.** The parser checks no decimal
  syntax, bound or asset and market name: no rule of slice 1 reads them, the exchange owns the
  rules and refuses bad terms at launch (plan 1z), and a second copy of those rules here would
  drift.
- **The binary** needs no change: the tests run it as it is.
- **Build or buy.** Nothing new is hand-rolled: the terms file and the answer are fbx-exchange's
  own forms (plan 1z), written with `serde_json` and decoded with serde's derive.

**The tests**, each red against the old pin (its journal has no rails, so the binary exits 2 at
`FBX_CUSTODY_RAILS`) and against a parser that drops `limits` and `markets`:
- `a_rails_journal_answer_parses_and_another_rail_is_refused`: a journal with no terms answers no
  rails, limits or markets; a regtest-rail journal answers that rail at `10000`, not mainnet, and
  certification's limits and markets; `FBX_CUSTODY_RAILS=BTC/bitcoin-testnet4`, alone and beside
  the regtest rail, exits 2 naming `BTC/bitcoin-testnet4`.
- `a_matching_launch_hash_reaches_the_lease_loop`: the journal's own launch hash and its rail: the
  binary's first word is `lease held`.
- `a_lost_exchange_makes_the_binary_say_lease_lost`: held, then the exchange killed: the binary
  says `lease lost` within three ticks, and nothing more in the three ticks after (never `lease
  held`), and the binary is still running through those three ticks and at their end.
- `a_journal_answer_without_both_limits_and_markets_is_refused`: a TLS server the client trusts
  answers the pinned form with a key missing, or with only one of the two given: the client's
  `journal` is a decode error, and the binary, given the answer's own launch hash and rail, says
  nothing on stdout (no lease loop) and keeps waiting; both `null` and both given decode.

The tests commit holds the new types with `limits` and `markets` skipped by the decoder (always
`None`), so the tests build and fail at their assertions, as fbx-exchange plan 1z's stub did; the
code commit decodes them and moves the pin.

### Slice 2 plan, measured 2026-11-24

**The pin stays** at fbx-exchange `7db13dcbd93ff00cbd862b206f2dda71cef02330`: it routes every call
slice 2 needs (`crates/fbx-api/src/internal.rs:134-161`).

**What that commit answers**, spiked on 2026-11-24 against the built binary on a regtest-rail
journal, through the service's own client certificate (`custody-s2-spike.txt`; a throwaway test
file, not committed):

| Call | Answer |
|---|---|
| `GET /v1/deposit-address?asset=BTC&network=bitcoin-regtest`, signed, account never opened | 400 `rail` |
| `POST /v1/faucet`, signed with a `trade` key, on a journal with no house funds | 409 `faucet_empty`; it opens the account first (fbx-exchange's own binary test says so) |
| the deposit address, after that | 200 `{"state":"pending"}`, twice; then `GET address_requests?rail=` gives `{"accounts":["<32 hex>"]}` |
| `POST address {holder, token, account, rail, address}` | 200 `{position: {generation, seq}, first: true}`; the repeat `first: false` at the same position; another address for the account 409 `refused` "a second address for (account, rail)"; an account not queued 409 `refused` |
| the deposit address, then | 200 `{"address":…, "state":"ready"}`; `address_requests` is empty again |
| `POST credit {holder, token, rail, identity, block}` | 200 `{position, first, kind, occurrence}` (`kind` `credited`, or `suspense` with `reason` `unassigned_address`); the repeat gives the same position with `first: false`; the same identity in another block while the first is live: 409 `refused` "a transfer with a live disposition in another block, until its removal" |
| `GET watch?rail=` | `{dispositions: [{identity, occurrence, kind, block: {hash, height}, live, credited_to}], withdrawals: []}`; `identity` is `{amount, k, network, to, token, txid}`, `amount` a decimal string |
| `GET cursors?rail=` | `{"cursors":[]}`, then `[{feed: "deposits", position: {hash, height}}]` |
| `POST cursor {holder, token, rail, feed: "deposits", position: {hash, height}}` | 200 `{position, first}`; the repeat `first: false`; a lower block 409 `refused` "a cursor below the rail's last" |
| `POST pending {holder, token, rail, deposits: [{identity, confirmations}], attempts: []}` | 200 `{}`; the account's `GET /v1/deposits` then lists it under `pending` with its confirmations, only for an address the account holds |
| `POST removed {holder, token, identity, occurrence}` | 200 `{position, first}`, the repeat `first: false`; the account's deposit shows `removed` and its BTC balance goes back to 0; a credit of the identity in another block is then occurrence 2, and from then on `watch` and `/v1/deposits` show only that latest occurrence (measured by the first run of `reorg_removes_and_recredits`) |
| a write with another token, or another holder | 409 `lease` |
| `GET verified_run`, exchange started with `FBX_BACKUP_POSITION=verifier` and an empty `FBX_BACKUP_BUCKET` | 503 `backup` |

**What slice 2 builds**, in `crates/fbx-custody-service`:

- **The calls** above, in the client, each bounded as section 4 says.
- **One lease, two users.** The lease task renews it; each pass reads it. A clone of `Lease`
  shares the one lease, so a 409 `lease` in a pass drops it at once for the task too. A pass
  takes the token it starts with; a different token, or none, before any fenced call ends the
  pass there.
- **The pass of section 6 on a test journal**: `watch` and `cursors`; removals (6a), deposits'
  dispositions only; `watch` again after a removal; addresses (6b); deposits (6c); `pending`. A
  backend error, a refused or malformed answer ends the rail's pass at that step and pages. The
  tip rule holds for removals and deposits. Removals look at live dispositions inside the watch
  window: a block whose depth is at most 6 plus `FBX_CUSTODY_WATCH_BLOCKS`. `pending` sends the
  1,000 deepest. The cursor moves only after one gate check finds every disposition of the batch
  inside the verified run; with an empty batch it still needs a 200 of the noted generation. The
  Bitcoin backend's cursor is `height:hash`, the journal's `{hash, height}`.
- **The binary**: after the journal check it connects each rail's node, again each tick until
  it answers (cookie read again each time), paging each failure and asking for no lease; then it
  starts the lease task and runs one pass per rail each tick (review round 1: a binary that took
  the lease before its node kept a healthy standby out). A node lost later is a pass that fails at
  its node step: it pages, and the lease task goes on (section 7). Rows of section 3 about the node (its chain, its filter index, the wallet's birth,
  the house address, the pilot flag's passphrase) are not built here: they need `rail_state`
  (slice 6) or come with slice 5's backend.
- **Not built here**: own change (slice 3, row 11), flags (slice 6), withdrawals in `pending`.

**The test harness.** An account is made as fbx-exchange's own tests make one: `fbx-exchange key
create --account new --scope trade`, a signed `POST /v1/faucet` (409 `faucet_empty`, the account
opened), then a signed `GET /v1/deposit-address`. Requests are signed with HMAC-SHA256 from
`aws-lc-rs`, already a dev dependency. The node is `check/bitcoind.sh`'s Bitcoin Core 30.2 through
the node crate's own test harness and node RPC proxy (`tests/common` of `fbx-custody-node`,
included by path, not copied). **A reorganisation** is a second regtest node: it takes the first's
blocks up to the fork with `submitblock`, mines the competing chain with `generateblock` (the
deposit re-mined at another height), and hands it back with `submitblock`, so the service's node
reorganises as it would from a peer; nothing runs `invalidateblock` on the service's node (owner:
point 12). Searched on 2026-11-24: "Bitcoin Core regtest reorg test second node submitblock
generateblock without p2p": Bitcoin Core's own functional tests move from `invalidateblock` to
fork-based reorganisations fed with `submitblock` (bitcoin/bitcoin issue 32531, pull requests
32587 and 33959), so the harness does the same. **A kill between `credit` and `cursor`** needs no
stop point: a new process's first gate check notes the generation and ends the pass (section 5),
so a process dropped after its first pass has credited and not moved the cursor. **No verified
position** is the exchange started with `FBX_BACKUP_POSITION=verifier` and a bucket no verifier
writes.

**The tests**, each red without slice 2's code:
- row 10, `an_account_gets_one_address_across_restarts`: an account asks; the service journals
  the backend's address; a second account's address made by the backend before a kill (the only
  thing a kill between the two calls leaves) is the one the next service journals; after a
  restart of the service every account's address is the same and nothing more is journaled.
- row 8, `deposits_credit_once`: a deposit at 5 confirmations is not credited; at 6 it is, once,
  and later passes credit nothing more; the account's balance is the amount, once.
  `a_kill_between_credit_and_cursor_credits_once`: the first service's only pass credits and
  leaves the cursor; it is dropped; the next takes the lease after it runs out, its credit
  answers `first: false`, the cursor passes the deposit, and the account is credited once.
- row 5 (the cursor), `no_verified_position_stops_broadcasts_and_cursors`: with 503 `backup` the
  deposit is credited and, after a reorganisation, removed and credited again at its new block,
  and `cursors` stays empty. Such an exchange shows no address to the account (showing one waits
  for the verified run, section 5), so the test takes the address from the wallet.
- row 9, `reorg_removes_and_recredits`: the credited block is replaced; the next pass journals
  `removed` (it pages) and credits the re-mined deposit as occurrence 2 at its new block, which
  the writer takes only after the removal; the account is credited once.
- row 24 (the tip rule), `a_moving_tip_discards_the_steps_reads`: the node RPC proxy holds
  `listsinceblock`; a block is mined; released, the pass credits nothing and moves no cursor; the
  next pass credits.
- row 4 (no fenced call), `a_woken_service_makes_no_fenced_call`: the first service holds, then
  passes the lease's length without renewing while an address request waits; the second takes
  over; the first's pass sends no byte to the exchange (a counting proxy in front of it), and the
  second's pass journals the address.
- row 28 (the renewal), `a_failing_pass_skips_no_watch_and_no_renewal`: the binary runs against
  the real node through the node RPC proxy, and a real pass journals an account's address; then
  the proxy drops every `getblockchaininfo` (the backend's `tip`), so each later pass fails at its
  node step and pages. Counted by the proxy's dropped calls, not by a timer: once more passes have
  failed than fit in the lease's length, the binary has said only `lease held` and a second
  holder is `held`. The watches are slice 7's.
- row 4 (no lease without the node), `a_service_without_its_node_leaves_the_lease_free`: the
  binary's node proxy drops `getblockchaininfo` from the start; after two dropped connects a
  second holder takes the free lease; once the proxy forwards again, the binary's first word is
  `lease standby`.
- row 3 (a renewal after a drop), `a_renewal_answered_after_a_drop_holds_nothing`: a held lease's
  renewal answer is held in the exchange proxy; the lease is dropped as a 409 `lease` drops it;
  the released answer holds nothing, and the next renewal is taken.
- `pending_deposits_are_shown` (no row; the `pending` of slice 2): a deposit at 2 confirmations
  is in the account's `pending` with 2 confirmations.

### Row 6, measured 2026-11-24

**The pin moves** to fbx-exchange `b43308851f279b8b2454e571bca50d306b1fc6b3` (main, PR #188, its
plan 1y), which adds the test fixture `fbx-recover-at` behind the feature `test-util`. Plan 1y
section 3 says how custody gets it: `check/exchange.sh` builds `cargo build --locked -p fbx-api
--features test-util --bins` into its own cache and exports `FBX_RECOVER_AT_EXE` beside
`FBX_EXCHANGE_EXE`. Every test that starts the exchange runs again at the new pin
(`custody-s2r1-pin-test.log`: `cargo test -p fbx-custody-service`, exit 0).

**What that commit answers**, spiked on 2026-11-24 with the two tests below before their
assertions were final (`custody-s2r1-spike.txt`):

| Step | Answer |
|---|---|
| the exchange under `FBX_BACKUP_POSITION=verifier`, `FBX_BACKUP_BUCKET`, `FBX_VERIFIER_LISTEN`, `FBX_VERIFIER_CA`, `FBX_VERIFIER_LEAF_KEYS` | serves; prints `listening FBX_VERIFIER_LISTEN <address>`; `verified_run` is 503 `backup` until a checkpoint is posted |
| `fbx-exchange check-records` with `FBX_BUCKET` | `end: <generation>:<seq> <hash>`, the end of the run the bucket holds |
| `POST /internal/v1/verified_run {bucket, generation, seq, hash, verified_at}` over the verifier listener with the verifier's certificate, that end | 200; the custody `verified_run` then answers it |
| SIGTERM | the exchange exits 0 and gives its writer lease back |
| `fbx-recover-at --at <end> --generation <32 hex> --verified <gen>:<seq>:<hash>` with `FBX_JOURNAL_URL`, `FBX_ADMIN_URL`, `FBX_BUCKET`, `FBX_BACKUP_POSITION=verifier` | exit 0; standard error `fbx-recover-at: test fixture, not a recovery procedure`; stdout `{"generation", "orphaned": [{"first", "gen"}…], "parent": {"gen", "hash", "seq"}, "recovery_seq"}`, `recovery_seq` the cut + 1; stored segments past the cut are in `orphaned` |
| the exchange started again with the same settings but `FBX_LAUNCH_TERMS` (a launched journal needs none) | serves on new ports; the custody lease row keeps its token, and a holder cleared on the row (`UPDATE public.custody_lease SET holder = NULL`, plan 1y section 3, while the exchange is stopped) is granted at once |
| the repeat of an `address` journaled at or below the cut | 200 `first: false` at its own position in the old generation |
| the repeat of an `address` journaled past the cut | 409 `refused`: the account's request is gone with the record |
| an API key's nonce | kept in the key store, not the journal: a nonce used before the recovery is 401 `nonce` after it |

**The tests**, in `tests/recovery.rs`, run the library's lease, client and gate; the test posts
checkpoints as the verifier, which plan 1y section 3 names as the way to hold a record outside the
verified run. Before the recovery: an account's address is journaled, the run is stored through
it and verified at the stored end, and its repeat passes the gate; a second account's address is
journaled after that end and is `Outside`. The recovery cuts at the verified end, and the stored
end of the new generation is posted.
- row 6, `a_surviving_record_passes_after_the_repeat`: the first check after the restart is
  `NewGeneration`; the old position is `Outside`; the repeat answers `first: false` at the same
  position, and that answer, learned under the new generation, is `Inside`.
- row 6, `an_orphaned_record_never_passes_on_its_old_position`: the repeat of the orphaned write
  is 409 `refused`; a new account's address is journaled; once the verified run of the new
  generation is past both that record's and the orphaned record's sequence numbers, the orphaned
  position is still `Outside` and the new record is `Inside`.

Each is red without the code commit (`check/exchange.sh` exporting no `FBX_RECOVER_AT_EXE`).
Row 7 stays slice 3's.

### Slice 3 plan, measured 2026-11-24

**The pin stays** at fbx-exchange `b43308851f279b8b2454e571bca50d306b1fc6b3`: it routes every call
slice 3 needs (`crates/fbx-api/src/internal.rs:134-161`: `withdrawals`, `prepared`, `broadcast`,
`sent`, `completed`, `reopened`, `paid_twice`, `paid_twice_reversed`, `failed`,
`failure_reversed`).

**What that commit answers**, spiked on 2026-11-24 with a throwaway test against the built binary
on a regtest-rail journal and Bitcoin Core 30.2 (`custody-s3-spike.txt`, its source
`custody-s3-spike-test.rs`; not committed):

| Call | Answer |
|---|---|
| `fbx-exchange key create --scope withdraw` | exit 1, "--scope must be trade or read"; `GET /v1/keys` is 404 (the key routes need sessions, which the test exchange has not) |
| `POST /v1/withdrawals` with a trade key | 403 `scope`, "this key lacks the withdraw permission" |
| the same, after the test sets the key's `permissions` to `{read,trade,withdraw}` and `ranges` to `{127.0.0.1/32}` in the key store (`public.api_key`) | 201 `{id}`; `GET /v1/withdrawals` shows it `requested` |
| `GET withdrawals?rail=` | `{withdrawals: [{id, account, to, amount, fee, state, may_prepare, attempts, outcomes, failures}]}`, `amount` in satoshis as a decimal string; a `completed` withdrawal is no longer listed |
| `POST prepared {holder, token, id, attempt, kind, tx, txid, network_fee, change, expiry}` | 200 `{position, first: true}`; a repeat, also with another `network_fee`, `first: false` at the first position (a test journal checks no terms); `change` is the change output's index, as `Signed.change` |
| `POST broadcast {holder, token, id, attempt, result, reason}`, the same result twice | two records, each `first: true` at its own position: on a test journal every call is a record (need 23 below) |
| `GET watch?rail=`, withdrawals | `{id, state, attempts: [{attempt, kind, tx, txid, network_fee, change, expiry, sent, broadcasts: [{result, reason}]}], outcomes: [{paid_twice, attempt, occurrence, txid, block, network_fee, live}], failures}`; no attempt carries its inputs |
| `POST completed {holder, token, id, attempt, txid, block, network_fee}` from `sending`, no `sent` | 200 `{position, first, occurrence}`; the writer reads no chain: the block is the service's word |
| `POST sent` once completed | 409 `refused` "a sent from sending naming the newest prepared attempt not yet sent" |
| `POST completed` again with another block | 409 `refused` "a completion while another is live" |
| `GET rail_state?rail=` | `{closing: false, funding_stop: false, house: null, paused: [], wallets: []}` |
| the backend's `deposits(None)` after the withdrawal is final | the deposit and the withdrawal's change to `house()` (row 11's case, measured) |
| Core: `walletcreatefundedpsbt` with a locked coin as its only preset input, `add_inputs` false | funds; the coin stays locked (by hand, `bitcoin-cli`) |

**Need 23 at the pin: met on a mainnet journal only.** The writer answers a repeat of an attempt's
newest result with its record only when the journal is mainnet (`broadcast_retry`,
`crates/fbx-server/src/ledgers.rs:2963`, `self.is_mainnet().then(…)`), as 1c section 4 now says
("This holds in a mainnet journal only"). On a test journal every `POST broadcast` is a record, so
there the service's own rule (6d: call `broadcast` only when the result in hand differs from the
newest in `watch`) is the one guard, and the rows that count results read `watch`'s `broadcasts`.
Slice 3 runs on a test journal, so need 23 blocks nothing here; it stays open for slice 6 only in
that the mainnet answer is the writer's.

**The withdraw key is a fixture.** At the pin nothing a test can run makes a key with the
withdraw permission: `key create` takes `trade` and `read` only, and the key routes need a
session. The harness makes a trade key with `key create`, then sets `permissions` and `ranges` in
the exchange's key store with one `UPDATE`, as plan 1y's harness clears the lease row; the
exchange then takes the withdrawal as any. Nothing the exchange decides is replaced: it still
checks the key, the range, the balance, the minimum and the rail. Owner question: a
`key create --scope withdraw --range <CIDR>` outside production in fbx-exchange would replace it.

**The house on a test journal.** `rail_state` gives no house on a test journal (no
`house_address` record). Change and cancels pay the backend's `house()`, the address labelled
`house` in the wallet. Row 23's `change_pays_the_journaled_house_address` checks on a test journal
that the change pays `house()` and no other address of the wallet; the comparison with
`rail_state`'s `house` is slice 6's (the mainnet start check of section 3).

**The interface, as built in step 2** (`fbx-custody-api`, the node backend):
- `Terms {withdrawal, attempt, kind, to, amount, reserved}` as section 6 says.
- `plan(withdrawal, attempt, to, amount, live)`: `relock(live)`, then `walletcreatefundedpsbt` as
  `prepare` does (`lockUnspents`), and the PSBT's inputs as `reserved`; nothing is signed. On an
  error the locks become `live` again.
- `sign(terms, replaces, fee_cap)`: `walletcreatefundedpsbt` over exactly the reserved coins
  (`add_inputs` false, `changeAddress` `house()`), or for a cancel `createrawtransaction` paying
  all to `house()`; then, before any signature: the inputs are the reserved coins, `to` is paid
  exactly `amount` once, any other output pays `house()`, the fee is at most `fee_cap` and above
  each of `replaces`' by the BIP 125 minimum (1 sat/vB of the new size). Only then
  `walletprocesspsbt` (through the backend's signing exclusion) and `finalizepsbt`.
- `restore(withdrawal, attempt, kind, tx, network_fee, change)`: the journal's attempt as a
  `Signed`, its inputs and `txid` decoded from `tx` with the `bitcoin` crate, which the backend
  already uses; no RPC. **New**: `watch` gives no inputs, and `status` needs them.
- `tip` and `spenders` are built and tested since slice 5 (`tip_is_the_best_block_and_its_header_time`,
  `spenders_are_only_final_spends`); step 2 adds nothing to them.
- `prepare`, `bump` and `cancel` keep their 3a-2 code: the pilot tests count their signing calls
  (`the_wallet_locks_after_one_signature`), and the service calls `plan` and `sign` only.
  `plan_bump` and `plan_cancel` come with step 6 (bumps and failure), with the cancel's fee rule
  of `cancel` (the replaced fees' sum plus the new size at `FEE_RATE + 1`).

**The harness, added in this slice.** The node RPC proxy of `fbx-custody-node/tests/common`
(hold, release or drop a named call) is used as slice 2 uses it. **The stop points**: under the
crate's `test-util` feature, `Service::stop_after(point)` ends the rail's pass right after the
numbered point of 6d's table (1, 4, 5, 6, 7 before the node call, 7 after it, 8, 9, 10), as a
kill there leaves it, since the service keeps nothing on disk; the next service is a new value.
**A withdrawal** is a funded account (a credited deposit, as slice 2's tests make one), the
fixture key above and a signed `POST /v1/withdrawals`.

**The tests**, each red without its step's code:
- step 2 (node, `fbx-custody-node/tests/plan.rs`): `plan_signs_nothing_and_locks_its_coins`;
  row 23 `sign_spends_exactly_its_terms`, `change_pays_the_journaled_house_address` (test journal:
  `house()`), `a_fee_above_the_cap_is_not_signed` (the proxy counts no `walletprocesspsbt`); row 22
  `two_signatures_of_one_terms_share_every_input`; `a_replacement_pays_more_than_each_it_replaces`;
  `restore_gives_back_the_signed_attempt`.
- step 3 (service, `tests/withdrawals.rs`): row 12 `withdrawal_pays_once_and_completes`; row 11
  `own_change_is_not_a_deposit`; row 5's broadcast half in `no_verified_position_stops_broadcasts_and_cursors`'s
  withdrawal twin `no_verified_position_broadcasts_nothing`.
- step 4: row 13 `kill_at_every_point_pays_once`; row 14 `a_killed_binary_resumes_and_pays_once`;
  row 15's six; row 7 `a_recovery_between_check_and_act_keeps_the_record`.
- step 5: rows 25 to 27: `no_new_send_while_an_attempt_is_live`,
  `no_coin_is_shared_with_another_withdrawal`, `spenders_are_classified_before_any_plan`,
  `a_revived_coin_is_live_at_the_next_act`; and in the node crate `pays_is_one_exact_output`.
  Row 25's `a_later_attempt_conflicts_with_every_live_attempt` moves to step 6: its bump needs
  `plan_bump`.
- owed from step 4, in the node crate: `plan_cancel_takes_every_live_coin_and_signs_nothing`,
  `a_cancel_signs_exactly_its_terms_and_replaces_the_send`.
- step 6: rows 16 to 19: `stuck_send_is_bumped`, `a_second_final_attempt_is_paid_twice`,
  `fail_needs_a_final_cancel`, `a_replaced_spender_reverses_the_failure`,
  `reorg_reopens_then_settles`.
- step 7: rows 20 and 21: `no_signing_with_under_10_seconds_of_lease`,
  `no_lock_or_send_call_with_under_rpc_bound_left`, `a_slow_signature_is_discarded`,
  `a_held_broadcast_across_a_takeover_sends_journaled_bytes`, `a_held_relock_shares_no_coin`;
  and `a_refusal_pages_only_when_the_next_pass_is_refused_the_same_way`.
- part 7: row 22 `a_lost_prepared_race_broadcasts_the_journaled_bytes`. The node RPC proxy holds
  the service's `finalizepsbt`, the call after its signature (the wallet's exclusion is free
  again, so the test can sign). The test reads the held PSBT's coins, signs the same terms
  itself with the change at the other output (so its bytes and `txid` differ from the
  service's), and journals that attempt under the service's lease; then the proxy lets
  `finalizepsbt` through. The service's `prepared` is answered `first: false` at the test's
  position, and the bytes handed to the node are the journal's only: the service's own
  signature is never broadcast, nothing is signed again, and the address is paid once.

**Step 5, how the tests make each case** (plan of 2026-11-24, part 4):
- *Spenders first.* Each pass reads every journaled attempt's `status`, then a fresh `watch`,
  and names each final spender of a `Dead` attempt: an attempt of the same withdrawal, an
  attempt of another withdrawal on the rail (its `txid` in `watch`), or a stranger, which on a
  test journal is asked `pays(spender, to, amount)`. A stranger that pays holds the withdrawal
  with a page (`stranger_paid`) every pass; nothing is planned or broadcast for it again. When
  every attempt is `Dead` by others or by strangers that did not pay, the newest dead attempt's
  bytes are broadcast once more where `withdrawals` does not yet say `may_prepare` (the node
  answers `Refused`, missing inputs, which 1c needs before a new `send` from `sending`), then a
  new `send` is planned as the next attempt.
- The test makes a spend by *another withdrawal's attempt* by journaling, under the service's
  lease, a second withdrawal's attempt that spends the first's coin and pays the same address
  and amount (as row 22's test journals terms itself): a build that took it for a stranger would
  hold the first withdrawal as paid.
- *No shared coin* is checked against `watch`, never the locks. The test makes a node that lost
  its locks (Core keeps them in memory only: a restart drops them): the node RPC proxy holds the
  second withdrawal's `walletcreatefundedpsbt`, the test unlocks the first's only coin by hand,
  then releases it; Core funds the second over the first's coin, and the service signs nothing.
- *A revived coin.* At a stop point the test runs `invalidateblock` on the block of the final
  stranger spend that made attempt 1 `Dead` after attempt 2, a new `send`, was journaled: the
  next act finds two live attempts with no shared coin and plans one cancel over both.
- *Build or buy for `pays`.* Searched on 2026-11-24, "bitcoin core getrawtransaction blockhash
  verbose check output pays address amount without txindex": Core's `getrawtransaction` with the
  block hash reads a transaction with no index (https://bitcoincore.org/en/doc/28.0.0/rpc/rawtransactions/getrawtransaction/),
  and its verbose `vout[].scriptPubKey.address` and `value` are the comparison; no library
  decides it, so `pays` is that read, as `pays_like` already is.
- *One view per act* on a test journal: immediately before each `sign` the service reads
  `tip()`, the `status` of every journaled attempt on the rail, `watch`, checks the rules, and
  reads `tip()` again; a moved tip ends the step.

**Rulings of 2026-11-24, part 5:**
- *Two live attempts apart while 1c takes no cancel.* On a test journal two live attempts that
  share no coin (a `Dead` verdict undone by a reorganisation) get one cancel over both only once
  `withdrawals` says `may_prepare`. Until then (the newest attempt `sending` with no `refused`,
  need 13) the service pages `conflict` each pass and holds: nothing is planned, signed or
  broadcast for the withdrawal. Test: `two_live_attempts_apart_page_and_hold`.
- *The pre-signature check order.* One view per act reads `tip()`, `watch`, the `status` of every
  journaled attempt, then `tip()` again. That order stays while the service is the only writer of
  custody records under its lease: nothing it reads in `watch` can change between the read and
  the statuses but by its own writes. Slice 6 adds a second `watch` read with `authorize`, after
  the statuses, so that 6d's order (chain first, then a fresh `watch`) holds on a mainnet journal.

**Step 6, how it is built** (plan of 2026-11-24, part 5):
- `plan_bump(live, next)` takes one live attempt's terms and gives the same coins, `to` and
  `amount` as attempt `next` of kind `bump`; an attempt whose every coin is spent in the chain is
  an error. It reads the chain only (`gettxout`) and signs nothing.
- `sign` builds a bump without the wallet, as it builds a cancel: `createpsbt` over exactly the
  reserved coins, `to` paid `amount` and the rest less the fee to `house()`, the fee the replaced
  fees' sum plus the size estimate at `FEE_RATE` + 1, then the checks of `terms_met` before any
  signature. Not `psbtbumpfee`: Core's own bump may add inputs ("adding inputs when necessary",
  https://bitcoincore.org/en/doc/29.0.0/rpc/wallet/bumpfee/), so the coins would not be the
  terms', and it refuses a locked wallet (-13, measured; section 6). Searched on 2026-11-24,
  "bitcoin core psbtbumpfee locked wallet createpsbt replacement same inputs BIP 125 fee rule":
  no tool builds a replacement over fixed coins at a fixed fee, so the bump is that one RPC.
- **New** `payment(signed)`: the address and amount a send or a bump pays, its one output beside
  the change, decoded from the journal's bytes with no RPC, as `restore` decodes. `watch` gives no
  amount and a completed withdrawal leaves `withdrawals`, so `paid_twice` takes its amount from
  the attempt's own bytes, also after a restart.
- *Patience.* The height at which a pass first finds the newest attempt `InFlight` with 0
  confirmations is memory only, as the count of refusals: a start begins again. Once the tip is 6
  blocks above it, and `withdrawals` says `may_prepare`, `plan_bump` over that attempt, one view
  per act, `sign` replacing every live attempt of the withdrawal, then points 5 to 10.
- *Paid twice.* Each pass, after the listed withdrawals, every `watch` withdrawal with a live
  completion: each other send or bump whose `status` is `Final` and that has no live paid-twice
  record gets `POST paid_twice {id, attempt, txid, block, amount, network_fee}` and a page.
- *Failure.* When a cancel is `Final` and every send and bump of the withdrawal is `Dead`: `POST
  failed {id, proof, network_fee}`, the proof one entry per send and bump, by attempt rising, each
  with its spenders by txid rising; `network_fee` the fees of the journal's attempts among the
  spenders, which is what 1c checks (fbx-exchange `fail_check`, `crates/fbx-server/src/ledgers.rs`).
- *Reversals*, in 6a's step under its tip rule, for each `watch` withdrawal inside the window: a
  live paid-twice record whose block is not in the chain gets `paid_twice_reversed`; then a live
  completion so gets `reopened`, and the step ends, so the next pass reads `watch` again; a live
  failure with a proof block not in the chain, whose sends and bumps `status` no longer finds all
  `Dead`, gets `failure_reversed`. Each pages `reversed`.
- *Attempts in `pending`.* `POST pending` carries every attempt `InFlight`, with its
  confirmations, the 1,000 deepest.
- Tests: in the node crate `plan_bump_keeps_every_coin_and_signs_nothing`,
  `payment_is_the_output_beside_the_change`; in the service, rows 16 to 19 and 25 by the names
  above, and `pending_shows_each_attempt_in_flight` (the account's `GET /v1/withdrawals` shows the
  attempt's confirmations).

**Step 7, how it is built** (plan of 2026-11-24, part 6):
- *The late-call bounds* (section 4). Before `plan`, `plan_bump`, `plan_cancel` and `broadcast` the
  pass reads the lease left (`Lease::left`: the deadline less the clock, `None` when not held) and
  starts the call only with at least `RPC_BOUND` (10 s, `fbx_custody_node::RPC_BOUND`) left; before
  `sign`, only with at least 10 s left. With less the pass ends `End::ShortLease` naming the call,
  with no page (the failing renewals that cause it are their own sign). Each call is bounded as a
  whole with `tokio::time::timeout`: `sign` at 5 s, the others at `RPC_BOUND`. An abandoned call
  pages `node` and ends the pass; the service assumes nothing about whether the node ran it. A
  signature in time is used only while the token it began under is still held. Searched on
  2026-11-24, "tokio::time::timeout abandon future deadline cancel rust": Tokio's `timeout`
  abandons a future by dropping it (https://docs.rs/tokio/latest/src/tokio/time/timeout.rs.html),
  which is the bound; nothing is hand-rolled. The node backend's own signing exclusion keeps the
  wallet's call running to its answer after the drop (section 6), so a late signature returns to no one.
- *A refusal pages only when the next pass is refused the same way* (failure table). In memory,
  per rail and step, the reason of the step's last refusal. A 409 `refused` on `address`, `credit`,
  `removed` or `cursor` ends that step only; it pages `refused` when the step's previous run was
  refused with the same reason, else it notes the reason. A step that runs without a refusal
  forgets it; a pass that ends before a step leaves that step's note. A start begins with none.
- *Pages carry the exchange's reason.* `CallError::Answer` gains `reason`, the error body's
  `reason` field (measured: `{"code": "refused", "reason": "an address another account or the
  house holds on the network"}`, `custody-s3f-spike.txt`), and shows it, so every page from an
  exchange answer names why. **Ruling of part 7 (review round 3):** the reason is kept only
  when it has a strict shape: 1 to 120 characters, each a lower-case letter, a digit, a space or
  one of `. _ : -`. Any other reason is read as `reason withheld`, so no page, log line or report
  carries the exchange's free text (signed bytes it echoes run past 120 characters; a key or URL
  holds upper-case letters or `/ + =`). Test, in `tests/service.rs`:
  `an_odd_exchange_reason_is_withheld` (a real exchange reason, and one of exactly 120
  characters, still show; hex bytes, a key-like string, 121 characters and a line break are
  withheld, in the error's text and its debug form).
- *How the tests make each case.* A service on `TestClock` under the holder that funded the account
  (the same-holder ruling) has the lease to `t0 + 30 s` of its own clock; moving that clock 21 s
  leaves 9 s. `no_signing_with_under_10_seconds_of_lease`: the node RPC proxy holds the plan's
  `walletcreatefundedpsbt`, the clock moves, the proxy releases it: no `walletprocesspsbt` reaches
  the node and nothing is journaled; renewed, the next pass signs. `no_lock_or_send_call_with_under_rpc_bound_left`:
  with 9 s left no `lockunspent` or `walletcreatefundedpsbt` reaches the node; then, for an
  attempt stopped after point 6, no `sendrawtransaction`; renewed, each runs. `a_slow_signature_is_discarded`:
  the proxy holds `walletprocesspsbt`; the pass ends within 8 s, nothing is journaled, the held
  call is then released and answered at the node, and the next pass's attempt is the only one
  journaled, broadcast and paid. `a_held_broadcast_across_a_takeover_sends_journaled_bytes`: the
  first holder's `sendrawtransaction` is held until a new holder has the lease (once the first's
  has run out), then lands; the new holder signs nothing and every byte string handed to the node
  is the journal's. `a_held_relock_shares_no_coin`: on an exchange with no verified position, the
  first holder's release of a lock (`lockunspent`, inside `plan`'s relock) is held across the
  takeover and lands between the new holder's relock and its funding of a second withdrawal; Core
  funds it over the first's live coin, and nothing is signed (6d, "No shared coin", by `watch`).
  The two takeover tests check rules built in steps 4 and 5; each is proven by a wrong build.
  `a_refusal_pages_only_when_the_next_pass_is_refused_the_same_way`: the test journals, under the
  service's lease, the address the backend gives account B as account A's; B's address is then
  refused every pass (the writer's `owners` check): the first pass pages nothing and runs every
  later step, the second pages once with the reason.

**Review round 2, finding 1 (HIGH, accepted 2026-11-24): one tip per decision.** Each `status`
pins its own chain view, so two attempts' statuses could be read on two chains: an older send
`Dead` before a reorganisation, a cancel `Final` after it, which together pass the failure check
while the send can still confirm. So each pass reads the tip, every journaled attempt's `status`,
then the tip again, and once more after each withdrawal's spenders are classified (`pays`); a
moved tip ends the step (`TipMoved(Withdrawals)`) and nothing is decided from those reads. A
completion and a failure are decided from those pinned statuses; paid twice reads each completed
withdrawal's other attempts between two tip reads of its own; reversals already read under the
tip rule (6a). Test: `a_moving_tip_between_status_reads_fails_nothing` (the node RPC proxy holds the
cancel's `gettransaction` after the send's status was read, a block is mined, then the read goes
on): no `failed` in that pass; the next pass fails it on one tip. Paid twice's own pin (part 7):
`a_reorg_between_paid_twice_reads_writes_nothing`. With one attempt completed and the other
`Final` too (as `a_second_final_attempt_is_paid_twice` makes them), the proxy holds the tip read
that follows the other attempt's `status` in that pass; the test replaces the tip block with
another at the same height, then lets the read go on: the pass ends `TipMoved(Withdrawals)` and
writes no `paid_twice`; the next pass writes it once. Wrong build: paid twice without its second
tip read.

**Build or buy.** Searched on 2026-11-24, "Bitcoin Core walletcreatefundedpsbt preset inputs
add_inputs false locked coin", "rust bitcoin crate consensus deserialize transaction txid": Core
funds preset inputs itself (the spike above), and `bitcoin` 0.32's `consensus::deserialize` and
`Transaction::compute_txid` decode a journaled transaction; nothing is hand-rolled.

### Slice 4 plan, measured 2026-11-24

**The pin stays** at fbx-exchange `b43308851f279b8b2454e571bca50d306b1fc6b3`: it routes `cut` and
`reconcile` (`crates/fbx-api/src/internal.rs:142`, `:154`).

**What that commit answers**, spiked on 2026-11-24 with a throwaway test against the built binary
on a regtest-rail journal and Bitcoin Core 30.2 (`custody-s4-spike.txt`, its source
`custody-s4-spike.rs`; not committed):

| Call | Answer |
|---|---|
| `POST cut {holder, token, asset}` | 200 `{cut: {generation, seq}, owed}`, `owed` a signed decimal string; another token 409 `lease`; a second `cut` replaces the first |
| `POST reconcile {holder, token, asset, cut: {gen, seq}, heights: [{block: {hash, height}, rail}], holdings, final_unjournaled_in, final_unjournaled_out: [{amount, attempt, id}], foreign}` | 200 `{position, first, difference}`; note `cut` is sent as `{gen, seq}` though `cut` answers `{generation, seq}` |
| `reconcile` again on the same cut, or with no cut | 409 `refused`, "no_cut: no cut is outstanding for the asset" |
| `reconcile` naming a cut a second `cut` replaced | 409 `refused`, "a cut other than the asset's outstanding one" |
| a final deposit not yet credited, listed in `final_unjournaled_in` | `"0"`; once credited, `"0"` with the list empty |
| a coin to a wallet address of no account | the pass credits it to suspense (`kind` `suspense`); `"0"` |
| a send in the mempool | `"0"`: `balance(H)` counts blocks at or below `H` only |
| that send final and not yet completed, listed with `amount` = what it pays + its `network_fee` | `"0"`; with `amount` alone `"-282"` (its fee); left out `"-100282"` |
| that send completed | `"0"`; listed again, `"100282"` |
| a coin the wallet spends outside the journal (`sendtoaddress` of the service's wallet, 30,000 + a fee of 1,410) | `"-31410"`; on a test journal the next passes still run (no pause) |
| the send's own change to the house address | in the deposit feed with no disposition; `"0"` only when it is left out of `final_unjournaled_in` |

So row 24's "a coin outside any address" is measured: a coin to an address of no account is
credited to suspense and keeps `"0"`; the difference comes from a coin that leaves outside the
journal. Row 24 says so now.

**What slice 4 builds**, in `crates/fbx-custody-service`:

- **The calls** `cut` and `reconcile` in the client, each bounded as section 4 says.
- **`Service::reconcile`**, one reconciliation per asset of the rails it runs (the rail id's part
  before `/`), in 6f's order: per rail `watch` and `cursors`; `POST cut`; per rail, between two
  `tip()` reads, `deposits(cursor)` (its next cursor's block is `H`), `balance(H)` and
  `attempts_final` of every journaled withdrawal's attempts. A moved tip starts the reads over from
  `watch`, three tries at most; then the minute is skipped with a page (`cause=reconciliation`),
  and nothing is sent. Then `POST reconcile`: `heights` the block `H` of every rail, by rail;
  `holdings` the sum of `balance(H)`; `final_unjournaled_in` the feed's deposits with no live
  disposition, own change left out (6c point 2), by canonical identity JSON; `final_unjournaled_out`
  each `Final` attempt with no live completion or paid-twice record, a cancel only while its
  withdrawal has no live failure, by `id` then `attempt`, with `amount` what it pays (`payment`) plus
  its `network_fee` for a send or a bump and its `network_fee` for a cancel (1c section 4, "Money
  moves"); `foreign` empty. A difference other than `"0"` pages with the figures; a refusal pages; a
  409 `lease` drops the lease; a lost answer is not repeated. It returns, per asset, a
  `Reconciliation`: how it ended, what it sent, and the exchange's `difference`.
- **Once a minute**: `Service::reconcile_due` runs `reconcile` when no reconciliation started in
  the last 60 s of the injected clock (the first call runs it). The binary calls it after each
  tick's passes and prints its pages.
- **No other custody write between**: the passes and the reconciliation run one after the other in
  one task; the lease task writes only the lease.

**Tests** (`tests/reconciliation.rs`, required in CI), each against the real exchange and node, the
figures read from the journal's own `reconciliation` records (`public.journal`'s lines):
`reconciliation_differences` (row 24: `"0"` on an empty wallet, after a deposit, with a deposit
final and not yet credited listed in `final_unjournaled_in`, after a coin to an address of no
account; `"-(amount + fee)"` and one page after a coin spent outside the journal);
`reconciliation_is_zero_through_a_send_and_a_bump` (row 24: `"0"` with the send in the mempool,
final and not completed with its out entry, completed; the same for a bump);
`a_moving_tip_starts_reconciliation_over` (the node RPC proxy holds `listsinceblock`, a block is
mined, the read goes on: a second try sends `"0"`; three such moves: no `reconcile` call, one
page); `a_lost_reconcile_answer_is_not_repeated` (the exchange proxy loses the answer: one record,
and the next call takes a new cut); `reconciliation_runs_once_a_minute` (the test clock: a run at
the first call, none 59 s later, one at 60 s); `a_credited_deposit_past_the_cursor_is_not_listed`
(row 24: a deposit credited by a pass a new process's first gate check ended before its cursor
moved is not listed in `final_unjournaled_in`, and the answer is `"0"`).

**Build or buy.** Searched on 2026-11-24, "Bitcoin Core RPC wallet balance at a block height":
Core has no balance-at-height call (`getbalances` gives the balances at the wallet's last
processed block only, https://bitcoincore.org/en/doc/29.0.0/rpc/wallet/getbalances/); the backend's
`balance(at)` (3a-1, from `listsinceblock`) is the reading the drill already reconciles with
(3a-D), and the equation and the cut are the exchange's (1c section 4). Nothing new is
hand-rolled.

### Deployment needs, planned 2026-11-24

fbx-exchange plan 1zb (`specs/001zb-pilot-custody-deploy.md` section 5, "Dependencies") runs this
binary on the certification host on testnet4 and needs three things of it. Each is planned here,
then tested, then built.

**B1, the pilot flag.** A new setting `FBX_BITCOIN_PILOT`, exactly `1` or unset (any other value
exits 2 naming it), puts a test rail's backend under the pilot's wallet rules: the binary connects
with `BitcoinNode::connect_pilot` (slice 5) on the test journal instead of `connect`, so it opens the
operator's encrypted descriptor wallet, makes no wallet and no house address, and unlocks the
wallet for one signing call at a time, locking it again whatever the call answers (the node
crate's rule, row 29). `FBX_BITCOIN_PASSPHRASE_FILE` follows section 3's table: under the flag it
must be set (exit 2 naming it), owner-only (exit 2, "readable by others"), and not empty; on a test
journal without the flag it is refused, exit 2. The file is read once, at the start, before any
call to the exchange or the node: one trailing newline is dropped, and the text is kept in memory
as the node crate's `Passphrase`, whose `Debug` shows `Passphrase(..)`. It never reaches argv, the
environment (which holds only the path), standard output or standard error. A wrong passphrase
fails the signing call: the pass pages its `page rail=… cause=node detail=…` line, nothing is
journaled `prepared`, nothing is broadcast, and the wallet stays locked. A mainnet journal is
unchanged here: it still connects with `connect`, which refuses the main chain, so the binary does
not run on mainnet until slices 6 and 7 build its watches (fail closed). Build or buy: searched on
2026-11-24, "docker secrets _FILE environment variable convention read password from file": the
published pattern is a setting that names a file the runtime mounts
(https://docs.docker.com/compose/how-tos/use-secrets/, the official images' `*_FILE` settings);
plan 1zb already mounts `/run/fbx-custody/passphrase` so, and no library is needed to read one
file. Tests (`tests/pilot_wallet.rs`, required in CI), with a real encrypted descriptor wallet the
test makes as the operator would (`createwallet` with a passphrase, one address labelled `house`):
`the_pilot_settings_are_refused_naming_them`, `the_pilot_flag_signs_with_the_operators_wallet`
(a withdrawal through the binary pays once; the wallet is locked after; the passphrase is in no
output line, no argv and no environment of the process), `a_wrong_passphrase_pages_and_sends_nothing`,
`the_pilot_flag_makes_no_wallet` (a missing wallet pages and stays missing; an unencrypted one is
refused).

**B2, a fresh lease line.** Plan 1zb's health check needs a `lease held` line at most 90 s old
while the lease is held. The lease task prints each change of state as now (`lease held`,
`lease standby`, `lease lost`), and also `lease held` again while held, so that two lines are
never more than 60 s apart (review round 1 R4 below has the rule); `lease standby` and
`lease lost` print on change only. Build or buy: nothing to buy; it is one comparison of two
clock readings beside the existing change rule. Tests: R4's.

**B3, the image.** A `Dockerfile` at the root, on fbx-exchange's pinned base images
(`Dockerfile:1`, `:10` at the pin: `rust:1.96.0-slim-trixie@sha256:c37af730…` to build,
`debian:trixie-slim@sha256:a72b4433…` to run), builds `fbx-custody-service --release --locked` and
copies the binary alone into the run stage, which runs as `USER 65532:65532` with the binary as
its entrypoint. Unlike the exchange's it installs no Debian package, no system CA store among
them: each of the service's HTTP clients names its own trust ("The image's trust" below; the
first image, at e3faec8, could not build its node client without one), and aws-lc-sys builds with
the image's own C compiler. `.dockerignore` keeps out `target`, `.git` and every file named like a secret. No secret is
a build argument: the image takes its settings, files and passphrase at `docker run` (plan 1zb's
unit). Spiked on 2026-11-24 with Docker 29.10.0 (`custody-s4-b3-spike.txt`): the build exits 0 in
3 min 22 s of cargo at 2 jobs; the image's user is `65532:65532`; run with no settings,
`--network none --read-only --cap-drop ALL`, it exits 2 with `FBX_CUSTODY_JOURNAL: must be set`;
its 3,277 files hold none named like a secret; its history holds the base, the one `COPY`, `USER`
and `ENTRYPOINT`. Checks: `check/ci_jobs.py` (the repo's pinned-image rule) also reads the root
`Dockerfile`: every `FROM` and `COPY --from` that names an image, not an earlier stage, is pinned
by digest; the last stage sets a `USER` other than root or 0; no `ARG` or `ENV` is named like a
secret (passphrase, password, secret, token, key); its selftest plants each. `check/docker_build.sh`,
a CI step, builds the image and fails, never skips, when `docker` or its daemon is missing or the
build fails; then it checks the built image's user, the exit 2 with no settings, the file names
and the history as the spike did. `check/docker_build_selftest.sh` proves the hard failure with no
`docker` on the path and with a daemon that does not answer. CI's runner already runs Docker for
the exchange's test PostgreSQL, so the image builds there. Build or buy: searched on 2026-11-24,
"hadolint pin base image digest rule Dockerfile FROM sha256": hadolint's rules (DL3006, DL3007)
want a tag, not a digest, so the pin rule stays in `ci_jobs.py`, which already enforces digests on
workflow images; `docker build` itself is the build check.

### Code review round 1, planned 2026-11-24

The five findings of the first code review of slice 4 and the deployment needs, as the owner
ruled them (all accepted).

**R1, the pilot flag on a mainnet journal.** The pilot runs on a test chain only, and the binary
opens its node as a test-chain node under the flag. So `FBX_BITCOIN_PILOT=1` on a mainnet journal
is refused: after `GET journal`, before any node connection and before any lease call, the
binary exits 2 naming `FBX_BITCOIN_PILOT`, even with every other setting a mainnet journal needs
present. Test (`tests/service.rs`): `the_pilot_flag_is_refused_on_a_mainnet_journal` (a mainnet
journal answer: exit 2 naming the flag; the node's port gets no connection; the exchange gets no
request but `journal`).

**R2, no core dump holds the passphrase.** First thing at its start, before it reads any setting
and so before the passphrase file, the binary makes itself not dumpable (`prctl(PR_SET_DUMPABLE,
0)`) and sets its core size limit to 0, soft and hard (`setrlimit(RLIMIT_CORE, 0)`), through
`rustix` (already a dependency; its `process` feature). If either call fails it exits 2 naming
it. Not dumpable, the kernel also refuses the process's own user its `/proc/<pid>/environ` and
`mem`. Plan 1zb's unit sets `LimitCORE=0` too. Build or buy: searched on 2026-11-24, "Rust
secrecy zeroize crate keep secret out of core dump prctl PR_SET_DUMPABLE": `zeroize` clears a
value when it is dropped and leaves `mlock` and the like out of scope
(https://docs.rs/crate/zeroize), and `secrecy` wraps it; neither keeps a core dump from holding
a secret the process keeps until it ends, and the text is copied into each `walletpassphrase`
request body anyway. So neither is used: the dump bar covers every copy, and `Passphrase`'s
`Debug` already hides the value. Test (`tests/pilot_wallet.rs`):
`the_binary_can_dump_no_core` (the binary under the pilot flag, holding the lease: its
`/proc/<pid>/limits` gives a core size of 0 soft and hard, and its `/proc/<pid>/environ` refuses
its owner); `the_pilot_flag_signs_with_the_operators_wallet` reads the argv only, the environment
being the test's own.

**R3, a reconciliation cannot hold the payment passes.** The passes and the reconciliation run one
after the other in one task, so that no custody write comes between a reconciliation's first read
and its last; a reconciliation that waits on many slow node calls would keep the next pass
waiting. So one call of `Service::reconcile`, every asset in it, has a total bound on the
service's injected clock, `RECONCILE_BOUND` in `pass.rs`, two node RPC bounds (`2 × RPC_BOUND`,
20 s): long enough for two slow node calls, and shorter than the 30 s lease, so a pass waits at
most that long after its tick. Past the bound the reconciliation in hand is dropped where it is
(its `cut` is replaced by the next minute's, and a `reconcile` in flight is a lost answer, never
repeated), the assets not yet reached are not started, each ends `OverBound`, and nothing more is
sent for that minute. The first such minute does not page; the next reconciliation of the asset
that is also dropped pages (`cause=reconciliation`), as the failure table's "a refusal pages only
when the next pass is refused the same way"; one that ends any other way forgets it. The clock
gives the wait (`Clock::until`): the system clock sleeps, the test clock wakes its waiters when a
test moves it. Build or buy: `tokio::select!` on the reads and the clock's wait, nothing
hand-rolled. Test (`tests/reconciliation.rs`): `a_reconciliation_over_its_bound_is_dropped`
(the node RPC proxy holds `listsinceblock`; the test clock moves by `RECONCILE_BOUND`: the call
returns `OverBound` with no page and no `reconciliation` record while the node call is still held;
a second such call pages once; released, the next one answers `"0"` with one record).

**R4, the lease line is fresh and on time.** A `lease held` line is decided only from the lease's
shared state, read with its lock held: the lease held there, before
its deadline on the service's clock, and with the token the renewal took. A lease another task
dropped after a renewal answered, or one past its deadline, prints no `lease held`. The line
record (`LeaseLines`) is shared by every clone under a lock of its own, held while a line is
written, so lines come out in the order decided. The lease's own lock is released first (spec 6
slice S6a part 3b-1), so a line can come out just after a drop and the next one corrects it. Two
calls print through it:
`Lease::say(renewal, out)` after each renewal (each change of state, and `lease held` again when
due), and `Lease::say_held(out)` on its own timer every tick (5 s), which does not wait for a
renewal in flight. `lease held` is due again 45 s (`HELD_LINE_EVERY`) after the last line, so with
the timer's tick two lines while held are at most 50 s apart, under the 60 s the ruling sets and
the 90 s of plan 1zb. Tests (`tests/service.rs`): `held_lease_lines_are_never_a_minute_apart`
(a `TestClock` and the real exchange; renewals 25 s apart, the timer every 5 s: `lease held` at
0, 45, 90, 135 and 180 s and at no other time; a second holder's `lease standby` is said once),
`a_dropped_lease_says_no_held_line` (a renewal answered, then another clone drops the lease: no
`lease held`, not from the renewal and not from the timer), and
`the_binary_says_lease_held_each_minute` (the real binary prints a second `lease held` 40 to 60 s
after its first, nothing between).

**R5, no Dockerfile is a failure.** In its repository scan (no files named on its command line)
`check/ci_jobs.py` requires the root `Dockerfile`: without one it fails naming it, where it passed
with "0 Dockerfile(s)". Its selftest plants a tree with no `Dockerfile` and expects the failure;
its other planted trees carry the good `Dockerfile`, so each still fails for its own plant only.
Check: `check/ci_jobs_selftest.py` (the missing-file plant).

**R6, no RPC call on a connection the node may be closing.** Found while running the gates of this
round: `a_credited_deposit_past_the_cursor_is_not_listed` failed about one run in two with
`getblockchaininfo did not complete: error sending request`. Bitcoin Core closes an RPC
connection idle for 30 s (its default `-rpcservertimeout`); the node backend's HTTP client keeps
idle connections for reqwest's default 90 s, so a call after 30 to 90 s of quiet can go out on a
connection Core is closing. The test waits out the old holder's 30 s lease, so its backend sits
idle about 30 s; in production a standby taking over after 30 s idle would fail its first node
call. Spiked on 2026-11-24 against Bitcoin Core 30.2 on regtest (`custody-s4r1-spike-idle.txt`):
one keep-alive connection answers again after 25 s idle and fails with a broken pipe after 31 s.
Fix: the backend's client drops a connection idle for `POOL_IDLE` (20 s, in
`crates/fbx-custody-node`), below Core's 30 s, so every call after a longer quiet opens a new
connection. Build or buy: reqwest's own `pool_idle_timeout`; nothing hand-rolled. Test
(`crates/fbx-custody-node/tests/read.rs`): `a_connection_idle_past_the_pool_bound_is_not_reused`
(through the node RPC proxy, which counts the connections it accepts: a call right after another
reuses its connection; a call after `POOL_IDLE` and a second of quiet opens a new one). It waits
21 s of real time, the one test that does: the pool's idle bound runs on the client's own
`Instant`, which no test clock moves.

### The image's trust, planned 2026-11-24

Found by plan 1zb's deployment build (spike 19, item 5): in the image built at e3faec8 every pass
pages `page rail=BTC/bitcoin-regtest cause=node detail=connect did not complete: builder error`
and `lease held` never follows. Reproduced on 2026-11-24 (`custody-img-spike.txt`): a binary built
in this repo's `Dockerfile` with reqwest 0.13.5 and the service's features (`json`, `rustls`)
builds `reqwest::Client::builder().build()`, as the node backend does, and in the run stage, which
has no `/etc/ssl/certs`, gets `builder error: unexpected error: No CA certificates were loaded
from the system`; with the host's `/etc/ssl/certs` mounted it builds; `tls_certs_only` with no
root builds in both. Cause: the service enables reqwest's `rustls` feature, which unifies into the
node crate's reqwest, and a client with no roots of its own then builds rustls-platform-verifier,
which loads the platform's root store at `build()` and fails when there is none. The exchange
client is not affected: it hands reqwest a preconfigured rustls config whose only roots are
`FBX_CUSTODY_CA` (`Exchange::connect`), so reqwest builds no verifier of its own.

Rule (owner, 2026-11-24): no system CA store is added to the image for a client that speaks plain
HTTP to a node on its own host. Each HTTP client says what it trusts:

- The node client (`crates/fbx-custody-node`) speaks plain HTTP to Bitcoin Core on this host and
  trusts no TLS root: its reqwest client is built with `tls_certs_only` and no certificate, so it
  loads no platform root and no built-in one, and an `https` server could never be verified by
  it. So `BitcoinNode::connect` and `connect_pilot` refuse an `Rpc::url` whose scheme is not
  `http` before any request, a transport error of `connect` naming the scheme, and the service
  refuses `FBX_BITCOIN_RPC_URL` that is not `http` (exit 2 naming it, beside its existing
  this-host rule). The node crate's reqwest gains the `rustls` feature to name that option; the
  service already builds it, so no new crate enters the lock file.
- The exchange client keeps its pinned trust: only the roots in `FBX_CUSTODY_CA`, through
  reqwest's `tls_backend_preconfigured`; `https_only`, no proxy, no redirect. The image test below
  proves it builds and connects with no platform root, since the image has none.

Build or buy: searched on 2026-11-24, "reqwest 0.13 rustls-platform-verifier tls_certs_only
webpki-roots No CA certificates were loaded from the system". reqwest 0.13 made the platform
verifier its default and dropped its webpki-roots and native-roots features
(https://seanmonstar.com/blog/reqwest-v013-rustls-default/); the verifier failing in images with
no `ca-certificates` is a known report, and its workaround is `tls_certs_only` with no
certificate. The options were: the platform's roots (needs a CA store in the image: refused by
the rule); webpki-roots, Mozilla's roots compiled in, through `tls_certs_only` (trusts every
public CA for a server that speaks no TLS: wider than needed); or none beyond what settings name.
Chosen: none beyond what settings name, reqwest's own `tls_certs_only` and
`tls_backend_preconfigured`; nothing hand-rolled.

Checks. `check/image_run.sh`, a CI step after the workspace tests while the exchange's test
environment runs: it fails, never skips, without `docker`, a daemon that answers, `cargo` or
`python3`; it builds the image from the root `Dockerfile` (the layers `check/docker_build.sh`
built are reused) and runs the test binary `tests/image.rs` of `fbx-custody-service`, built only
with its feature `image-run` so the workspace tests do not need Docker, with
`FBX_CUSTODY_IMAGE` naming the built image (unset, the test fails naming it), then requires that
binary in the test inventory and removes the image. Test: `the_image_holds_the_lease_and_passes`
(a real Bitcoin Core 30.2 on regtest and the test exchange at the pin; the image run as plan 1zb's
unit runs it, `--pull never --read-only --cap-drop ALL --security-opt no-new-privileges`, on the
host's network so that its node and exchange URLs stay on this host, and as the test's own user
so that it reads the owner-only key and cookie the test made; the settings only as environment
and read-only mounts: it says `lease held` within a minute; a pass journals the address of an
account that asked for one; no `cause=node` page is said). `check/docker_build_selftest.sh` also
runs `check/image_run.sh` with no `docker` and with a daemon that does not answer, and expects
each to fail. Tests (`an_https_node_url_is_refused`): in `crates/fbx-custody-node/tests/service.rs`,
`connect` to `https://127.0.0.1:<port>` of a listener fails naming the scheme and the listener
accepts no connection; in `crates/fbx-custody-service/tests/service.rs`, the binary with
`FBX_BITCOIN_RPC_URL=https://127.0.0.1:18443` exits 2 naming it. Wrong build: the node client
built again with no `tls_certs_only` turns `the_image_holds_the_lease_and_passes` red.

### The image's trust, review round 1, planned 2026-11-24

Four findings, all accepted by the owner.

**T1, the node client follows no redirect.** reqwest follows up to ten redirects by default, and a
307 or 308 repeats the request body, so a node URL that answered with a redirect would send the
next RPC body, a `walletpassphrase` call among them, to whatever host the answer names. The node
client is built with `redirect(Policy::none())`, as the exchange client already is: a redirect
answer is the call's answer, which does not decode as JSON-RPC, so the call fails. The other
reqwest clients in the workspace: the exchange client (`Exchange::connect`) already sets
`Policy::none()`; the drill's and the Ethereum harness's clients do not ship in the image (the
image holds `fbx-custody-service` alone) and are left as they are. Tests
(`crates/fbx-custody-node/tests/service.rs`): `a_node_redirect_is_not_followed` (a listener
answers `getblockchaininfo` with a 307 to a second plain listener and with a 308 to an `https`
one: `connect` fails, and neither target accepts a connection).

**T2, the image holds no CA store.** `check/image_run.sh` lists the built image's files
(`docker create`, `docker export | tar -t`; the image has no shell to run a command in) and fails
when any file is under `etc/ssl/certs`, `etc/pki`, `usr/share/ca-certificates`, or is
`etc/ssl/cert.pem`. Wrong build: `ca-certificates` installed in the run stage turns the check red.

**T3, the image test reads every stderr line.** `the_image_holds_the_lease_and_passes` kills the
container after the pass, waits for the stderr reader to reach the end of the stream, and only
then looks for a `cause=node` page, so no line still in flight is missed.

**T4, the pool test asserts what the client guarantees.** `a_connection_idle_past_the_pool_bound_is_not_reused`
failed about one run in five with rustls built in (also at e3faec8). Cause, measured on
2026-11-24 (`custody-img-pool-fix.txt`): hyper-util's client puts an HTTP/1 connection back in
its pool from a task it spawns when the response head arrives (`client/legacy/client.rs`, the
`on_idle` future), and a request that finds the pool empty starts a new connection beside its
checkout (`select(checkout, connect)`); on a multi-thread runtime the next call can check out
before that task has run, so "a call right after another reuses its connection" is a race (300
back-to-back `tip`s opened 1 extra connection). The test drops that claim. It now says only what
`POOL_IDLE` makes certain: after a quiet of `POOL_IDLE` and a second, every request of the next
call goes out on a connection the proxy accepted after the quiet, none on an older one. The node
RPC proxy records, with each event, the connection it came on. Wrong build: without
`pool_idle_timeout(POOL_IDLE)` the call after the quiet reuses an older connection and the test
is red. Proof: 30 runs in a row green with rustls on.

### The image's trust, review round 2, planned 2026-11-24

Three findings, all accepted by the owner (round 1's redirect fix confirmed).

**U1, every standard CA store place.** The image's file list is matched by one function,
`ca_store_files` in `check/ca_store.sh`, which `check/image_run.sh` sources. It names any file
under `etc/ssl/certs/`, `etc/pki/`, `etc/ca-certificates/`, `usr/share/ca-certificates/`,
`usr/local/share/ca-certificates/`, `usr/share/pki/`, `var/lib/ca-certificates/` or
`etc/openssl/certs/`, and the files `etc/ssl/cert.pem`, `etc/ssl/ca-bundle.pem`, any
`etc/ssl/*.pem` and `etc/ca-certificates.conf`. `check/ca_store_selftest.sh` (a CI step beside
the image checks) feeds it, from a table, a listing with one file at each place and expects each
named, and a clean listing (directories alone, the binary, `etc/ssl/openssl.cnf`) expecting none.

**U2, the pool test proves a reusable connection first.** Before the quiet,
`a_connection_idle_past_the_pool_bound_is_not_reused` makes calls, each after a `yield_now`, until
one goes out on a connection an earlier call used (at most 20 calls; none fails the test), so the
new connection after the quiet can only be the eviction. `pool_idle_is_below_cores_keep_alive`
asserts `POOL_IDLE` under Bitcoin Core's 30 s `-rpcservertimeout`. Wrong builds: no
`pool_idle_timeout` and `POOL_IDLE` of 30 s each turn a test red.

**U3, a stderr read error fails the image test.** The test reads the container's stderr as raw
bytes to its end, decodes them lossily to look for pages, and fails on a read error instead of
taking it as the end.

### The pin to 29649ea4 and plan 1zb's check C.5, planned 2026-11-26

**The pin moves** to fbx-exchange `29649ea4037364c863f654496cb5be905f7dac60` (main on 2026-11-26:
`gh api repos/rahulgurjar1983/fbx-exchange/commits/main -q .sha`). Since `b4330885` the exchange
gained an optional `expect_account` on a withdrawal's POST and cancel, an `account` field in
withdrawals, deposits and deposit-address answers, and `GET /v1/rails` (plans 1zb, 1zc, 1zd). The
service sends none of the new fields and reads none, so every test that starts the exchange runs
again at the new pin, unchanged; a test the exchange's change turns red stops the move.

**Check C.5 moves here** (owner ruling: into fbx-custody CI once `deploy/pilot-cert/cert-ca.sh` is
on exchange main, which it is at the new pin). Plan 1zb slice 3 words it
`the_custody_binary_trusts_only_the_server_ca`, red "one CA for both". The test
(`tests/pilot_certs.rs`) runs the pinned exchange's own `cert-ca.sh`: `init` in a fresh
`FBX_PILOT_CONFIG`, P-256 keys and CSRs made with `openssl` as plan 1zb's C.1 makes them, `sign
server` and `sign custody`, and `ca server|custody|operator`. The real exchange takes the server
leaf as `FBX_INTERNAL_CERT`/`FBX_INTERNAL_KEY`, the custody CA as `FBX_CUSTODY_CA` and the printed
custody SPKI as `FBX_CUSTODY_LEAF_KEYS`. The service's client (`Exchange::connect`) with the server
CA and the custody leaf reads the journal at `https://127.0.0.1` (the server leaf's only local
SAN); the binary with those files reads it and refuses a wrong launch hash (exit 2); the binary
given the custody CA or the operator CA as `FBX_CUSTODY_CA` keeps waiting on a certificate error
and never reads the journal. Review round 1 (Codex, three findings, all taken): one CA per
purpose is proven in both directions. With the server CA configured, the binary is refused a
server leaf of the custody CA, of the operator CA, and of a CA outside `cert-ca.sh` that
`SSL_CERT_FILE` and `SSL_CERT_DIR` name for its process (the platform's root route); each leaf has
the server profile's names and `serverAuth`, signed with `openssl` by that CA's key, and a client
trusting its own CA reads the journal through it. The custody listener, with every leaf's SPKI in
`FBX_CUSTODY_LEAF_KEYS` so only the CA check decides, takes the custody leaf and refuses the
operator leaf and a client leaf of the server CA. Each new case is red on a wrong build
(`custody-c5-wrong-builds.txt`). `check/exchange.sh` exports `FBX_PILOT_CERT_CA`, the script's path in
the pinned checkout, and fails hard when the script is not there or `openssl` is missing; the test
fails naming `FBX_PILOT_CERT_CA` when it is not set (its red before the code commit).

Build or buy: no tool to search for. The check runs the exchange's own `cert-ca.sh` (openssl) and
this repo's own client and binary; nothing is hand-rolled.

### The pin to 1e431f8c, planned 2026-11-27

**The pin moves** to fbx-exchange `1e431f8c5dfdccbc0901af0c1aa334351397554c` (main on 2026-11-27,
PR #217: `gh api repos/rahulgurjar1983/fbx-exchange/commits/main -q .sha`). At the old pin
`key create --account new` could draw an account starting with `ff`, the ledgers' prefix, so a
test's faucet claim was refused `ledger_id` (fbx-exchange issues #193 and #206); on the 16-thread
runner that turned 2 of 5 full runs red. Since `29649ea4` the exchange's Rust changed only there
(`crates/fbx-api/src/main.rs`, `keys.rs`: `gh api
repos/rahulgurjar1983/fbx-exchange/compare/29649ea4...1e431f8c -q '.files[].filename'`); its
answers and CLI output keep their form. The service changes nothing, so every test that starts
the exchange runs again at the new pin, unchanged; a test the exchange's change turns red stops
the move.

## 9. Done when

Every test runs the real service library, or the binary where the outcome is a start or an exit,
against a real Bitcoin Core 30.2 on regtest (`check/bitcoind.sh`) and, wherever the journal
matters, a real fbx-exchange server with its PostgreSQL and MinIO (spec 3, "How to check it"). A new
`check/exchange.sh` builds that server at a pinned commit and exports `FBX_EXCHANGE_EXE`; a test
that needs it fails naming it when it is missing, as node tests do for `BITCOIND_EXE`. Nothing
decides in the exchange's place. Four test tools change no decision: a pass-through proxy between
the service and the exchange that holds or drops one chosen answer; a TCP proxy in front of
bitcoind's RPC port that holds one chosen request and releases it later (bitcoind decides every
answer, except that one test of 3a-2 marks a real `scanblocks` answer incomplete); the injected clock; and the library's stop point, which ends a pass after a numbered
point of 6d. Explorers in tests are a second regtest node behind Esplora's three routes; price
sources are a local server replaying recorded Kraken and Coinbase bodies. No test sleeps to wait:
it polls for the record or block it needs. Seeds are pinned. A row marked "blocked" names what it
waits for (section 8) and counts as not done until then.

| # | Outcome | Test | Slice |
|---|---|---|---|
| 1 | A missing setting, a key others can read, a plain URL, another journal's launch hash and a rail the journal does not have each stop the start, exit 2, naming the cause; the journal's own launch hash and rail reach the lease loop | `a_bad_setting_exits_2_naming_it`, `another_journals_launch_hash_is_refused`, `a_rails_journal_answer_parses_and_another_rail_is_refused`, `a_matching_launch_hash_reaches_the_lease_loop` | 1 |
| 2 | An exchange whose certificate another CA issued is not spoken to | `an_exchange_from_another_ca_is_refused` | 1 |
| 3 | A lease answer held past `t0 + lease_ms` is dropped, and the service writes nothing; an answer that arrives after the lease was dropped holds nothing | `a_late_lease_answer_is_dropped`, `a_renewal_answered_after_a_drop_holds_nothing` | 1, 2 (after a drop) |
| 4 | Two services, one exchange: the second is `held`; when the first is frozen past its lease the second takes over; the first, woken, makes no fenced call after its deadline (observed at the exchange: none arrives). A service that cannot reach its node does not take the lease. The writer refusing a stale token is the exchange's own test (1o Done-when 17) | `second_service_is_fenced`, `a_woken_service_makes_no_fenced_call`, `a_service_without_its_node_leaves_the_lease_free` | 1 (the lease), 2 (no fenced call; no lease without the node) |
| 5 | With no verified position (503 `backup`) no cursor moves and nothing is broadcast, while credits and removals go on | `no_verified_position_stops_broadcasts_and_cursors` | 2 (the cursor), 3 (the broadcast) |
| 6 | After a recovery, a record that survived passes the gate again once its write is repeated; an orphaned one never passes on its old position | `a_surviving_record_passes_after_the_repeat`, `an_orphaned_record_never_passes_on_its_old_position` | 2 |
| 7 | A recovery between the check and the act leaves the record the act relied on on the active chain | `a_recovery_between_check_and_act_keeps_the_record` | 3 |
| 8 | A deposit is credited once at 6 confirmations, also when the service is killed between `credit` and `cursor` | `deposits_credit_once`, `a_kill_between_credit_and_cursor_credits_once` | 2 |
| 9 | A replaced block removes its credit, and the re-mined deposit is credited as a new occurrence | `reorg_removes_and_recredits` | 2 |
| 10 | An account gets one address across restarts; no address is asked for while a flag is set | `an_account_gets_one_address_across_restarts` | 2, 6 |
| 11 | A withdrawal's change, 6 blocks deep, is not credited and not shown pending; a real deposit in the same block is | `own_change_is_not_a_deposit` | 3 |
| 12 | A withdrawal pays its address once and completes at 6 confirmations | `withdrawal_pays_once_and_completes` | 3 |
| 13 | Killed after each of the ten points, inside `sign` and inside `broadcast` (the request held at the node proxy, released after the kill), and before and after the node call and the record of point 7 and 8, with each answer kept and lost: the next start pays the address exactly once, journals one result per result change, and never signs once `prepared` is journaled | `kill_at_every_point_pays_once` | 3, 6 |
| 14 | The real binary, killed with SIGKILL once `withdrawal_prepared` is journaled, is started again and pays once | `a_killed_binary_resumes_and_pays_once` | 3 |
| 15 | Each cell of 6d's after-prepared table does what it says; a lost broadcast answer is recorded `unknown`, held, then sent once `status` finds it; a refused one is broadcast again as the same bytes; a lost `POST broadcast` answer, and a kill between the node call and the record, each leave one result record; an older final attempt is completed with no `sent`; refused, unknown, refused ends in a give-up cancel 1c takes | `each_result_and_status_acts_as_the_table_says`, `unknown_is_held`, `refused_is_retried`, `a_lost_result_answer_writes_one_record`, `an_older_final_attempt_completes_without_sent`, `refused_unknown_refused_gives_up` | 3 |
| 16 | A stuck send is bumped over the same coins after 6 blocks, and exactly one of the two becomes final | `stuck_send_is_bumped` | 3 |
| 17 | Two final paying attempts are reported once as paid twice; the row fails unless `paid_twice` is journaled exactly once. On a test journal: attempt 1 spends coin A; a conflicting spend of A is mined with `generateblock` and buried 6 deep (attempt 1 `Dead`); attempt 2, a new `send` over coin B, is mined and final (`completed`); `invalidateblock` on the conflict's block (which disconnects attempt 2's block too); one `generateblock` naming attempt 1's and attempt 2's raw transactions, then 5 more blocks. The sequence is pinned by the slice's first test run | `a_second_final_attempt_is_paid_twice` | 3 |
| 18 | A withdrawal fails only after its cancel is final, with the spenders as proof; a replaced spender reverses the failure | `fail_needs_a_final_cancel`, `a_replaced_spender_reverses_the_failure` | 3 |
| 19 | A completion whose block is replaced is reopened, then settles again | `reorg_reopens_then_settles` | 3 |
| 20 | No signing starts with under 10 seconds of lease, and no `plan`, `relock` or `broadcast` with under `RPC_BOUND`. A `sign` held at the node proxy past 5 s completes at the node after the service gave up: nothing is journaled or broadcast from it, and the next attempt's bytes are the only ones on the chain | `no_signing_with_under_10_seconds_of_lease`, `no_lock_or_send_call_with_under_rpc_bound_left`, `a_slow_signature_is_discarded` | 3 |
| 21 | A `broadcast` held at the node proxy across a takeover sends only journaled bytes; a `relock` held across a takeover and then the new holder's plan: no shared coin is authorized or signed | `a_held_broadcast_across_a_takeover_sends_journaled_bytes`, `a_held_relock_shares_no_coin` | 3 |
| 22 | Two signatures over the same terms share every input; a `prepared` that loses the race (the test journals a second signature of the same terms first, under the service's lease, at a stop point after point 4) is answered with the first record, and the service broadcasts the first bytes | `two_signatures_of_one_terms_share_every_input`, `a_lost_prepared_race_broadcasts_the_journaled_bytes` | 3 |
| 23 | `sign` spends exactly its terms; change pays the rail's journaled house address and no other address of the wallet; a fee above the cap is refused before the wallet signs, and nothing is journaled or broadcast | `sign_spends_exactly_its_terms`, `change_pays_the_journaled_house_address`, `a_fee_above_the_cap_is_not_signed` | 3 |
| 24 | A tip that moves during a step's reads discards them and writes nothing; reconciliation answers `"0"` after deposits (a coin to an address of no account among them, which goes to suspense), a send and a bump, and a coin that leaves outside the journal gives a difference (measured, slice 4 plan); a reconciliation past `RECONCILE_BOUND` is dropped, paging the second time in a row | `a_moving_tip_discards_the_steps_reads`, `reconciliation_differences`, `reconciliation_is_zero_through_a_send_and_a_bump`, `a_credited_deposit_past_the_cursor_is_not_listed`, `a_reconciliation_over_its_bound_is_dropped` | 2, 4 |
| 25 | A bump and a cancel each share a coin with every live earlier attempt; no new `send` is planned while an earlier attempt is live; on a test journal a reorganisation that leaves two live attempts with no shared coin gets one cancel over both | `a_later_attempt_conflicts_with_every_live_attempt`, `no_new_send_while_an_attempt_is_live` | 3 |
| 26 | Terms that share an outpoint with another withdrawal's live attempt are not signed | `no_coin_is_shared_with_another_withdrawal` | 3, 6 |
| 27 | An attempt spent by another withdrawal's journaled attempt is `Dead`; on a test journal a stranger's spend that pays the destination is never failed and pages; a coin revived by a reorganisation between two acts is live at the next act | `spenders_are_classified_before_any_plan`, `a_revived_coin_is_live_at_the_next_act` | 3 |
| 28 | The watches and the lease renewal run while every pass fails at its first step | `a_failing_pass_skips_no_watch_and_no_renewal` | 2, 7 |
| 29 | `chain_network` takes `main` only for a mainnet journal (the decision, over every chain name) and refuses regtest for one; the backend creates nothing under the pilot flag and refuses a missing, unencrypted or legacy wallet (the legacy case is Bitcoin Core 30.2's own refusal, which the backend's `descriptors` check backs untested: section 6); the wallet is locked again after each signing call of a send, a bump and a cancel, and a wrong passphrase signs nothing; an address is made while it is locked. Two backends on one wallet never open it over each other's signing; a caller abandoned at any point leaves the wallet locked before the next call starts; a failed unlock holds the next call for the unlock timeout and leaves the wallet locked; a lock not confirmed, or a panic in the opening task, quarantines the wallet until a later lock is, also after every backend on it is gone and a new one connects through another node; a mainnet journal never shortens the unlock timeout; a wallet found open at connect is locked; a backend without the pilot flag refuses an encrypted wallet at connect, and its signing call waits while a pilot backend has the wallet open, and keeps the exclusion after its caller gives up; the process forgets a wallet no backend holds. The orderings are shown with the node RPC proxy, which holds or drops a named call, and the count of waiting calls; no test sleeps to prove a call is pending | `main_only_for_a_mainnet_journal`, `the_wallet_fails_closed`, `the_wallet_locks_after_one_signature`, `two_backends_on_one_wallet_never_overlap`, `an_abandoned_signing_call_still_locks_the_wallet`, `a_failed_unlock_holds_the_wallet_until_its_timeout`, `an_open_wallet_is_locked_at_connect`, `a_test_backend_refuses_an_encrypted_wallet`, `a_test_backend_waits_for_the_pilots_opening`, `an_abandoned_test_signing_call_keeps_the_exclusion`, `a_lock_not_confirmed_quarantines_the_wallet`, `the_process_forgets_a_wallet_no_backend_holds`, `a_quarantine_outlives_every_backend`, `a_panic_in_the_opening_quarantines_the_wallet`, `mainnet_never_shortens_the_unlock` | 5 |
| 30 | `origin` lists every input's address; an input with none, and a coinbase input, are errors. `holdings` counts unconfirmed, immature and locked coins; `tip` is the best block and its header time, and follows a replaced block; `spenders` gives only final spends of the coins | `origin_lists_every_inputs_address`, `an_input_without_an_address_is_an_error`, `holdings_count_every_coin_the_keys_control`, `tip_is_the_best_block_and_its_header_time`, `spenders_are_only_final_spends` | 5 |
| 31 | A removal journaled before `authorize` leaves the node with no signing call; one after it is cancelled over the same coins, also when the attempt was never prepared | `authorization_comes_before_any_signature`, `an_authorized_attempt_is_cancelled_over_its_coins` | 6, blocked |
| 32 | A removal journaled after `prepared` and before the broadcast withholds the broadcast and starts the safety cancel | `a_removal_after_prepared_withholds_the_broadcast` | 6, blocked |
| 33 | A pause or a removal committed between the pass's first read and each `sign` and `broadcast` stops that act | `a_flag_set_before_an_act_stops_it` | 6, blocked |
| 34 | A deposit with one input outside the inventory goes to suspense, also after a restart | `a_strangers_deposit_goes_to_suspense` | 6, blocked |
| 35 | In each rail state every step of 6h's table stops or runs as listed; on a paused or closing rail a deposit is disposed of by the writer and the cursor passes it | `each_rail_state_stops_and_keeps_its_steps` | 6, blocked |
| 36 | `authorize` repeated after a takeover answers the first record and its `fence`; the `prepared` that follows under the new token is taken | `an_authorization_survives_a_takeover` | 6, blocked |
| 37 | On a mainnet journal: a stranger's spend pauses the rail whatever it pays, and the withdrawal is never failed or re-sent; there is one `send` per withdrawal; attempts all dead by other withdrawals end in `failed`; a cancel that cannot be built stops and pages | `a_strangers_spend_pauses_whatever_it_pays`, `one_send_per_withdrawal`, `an_unbuildable_cancel_stops_and_pages` | 6, blocked |
| 38 | On a mainnet journal nothing is signed while the rail's `house_address` record is outside the verified run: with no position, and with a fresh but behind one | `no_signature_before_the_house_address_is_inside` | 6, blocked (behind: needs 18) |
| 39 | A mainnet `withdrawal_failed` carries a proof entry for every authorized send and bump, one never prepared included; a withdrawal whose attempts were only authorized, their coins spent by another withdrawal, keeps its hold, pages and gets no call | `a_failure_proves_every_authorized_attempt_dead`, `an_authorized_only_withdrawal_keeps_its_hold` | 6, blocked |
| 40 | On a paused rail the safety cancel runs when node and explorer agree, and waits and pages when they do not | `a_safety_cancel_follows_the_chain_view` | 7, blocked |
| 41 | A different hash pauses at once; behind, both explorers down and a stalled tip pause at 10, 30 and 90 minutes of the injected clock, not before; one explorer down changes nothing; a crash loop does not postpone any of them; until the first round is complete nothing is signed, no first broadcast is made, no address is answered and no safety cancel starts | `the_node_rules_pause_the_rail`, `a_crash_loop_does_not_postpone_a_pause`, `nothing_starts_before_the_first_round` | 7, blocked |
| 42 | Holdings summed over every rail and priced over US$100, a missing source and a rail not run each turn the funding stop on for every rail; under US$90 with every rail priced turns it off; withdrawals run throughout. A source is down when (a) its answer is cached: current `Date`, `Age: 152`; (b) its `Date` is a day old with a trade 10 seconds before it; (c) its newest candle is 301 seconds old; (d) its last trade is 301 seconds old. (e) A high in a candle 59 minutes old counts, one 61 minutes old does not; (f) a last trade above every candle high is the price | `holdings_stop_and_resume_funding`, `a_stale_or_cached_source_is_down`, `the_high_spans_the_last_hour`, `a_last_trade_above_the_highs_is_the_price` | 7, blocked |
| 43 | Each round calls `rail_pause` for every condition that holds and the writer answers a repeat with the live record; after a resume with the condition still holding, the next round pauses again | `a_pause_is_renewed_after_resume_while_its_cause_holds` | 7, blocked |
| 44 | A `broadcast` held at the node proxy past a pause lands; the next pass journals it (`sent`), and nothing else is broadcast on the paused rail | `a_refused_broadcast_leaves_the_other_withdrawals` | built: spec 6 slice 3b-5b |
| 45 | With 3b's backend in place of the node's: a bump or a cancel reuses a live attempt's nonce, and a `send` at a new nonce is asked for only after a live `not_paid` resolution | `a_new_nonce_waits_for_not_paid` | none here: it runs when 3b's backend and 1m's Rust land |
| 46 | Every node test runs on a pruned node with `-blockfilterindex` and no `-txindex`. The backend refuses a node without the filter index, and a wallet born before the pruned blocks. Once a block they need is pruned, `origin` and `spenders` are errors naming the call and Core's "Block not available", never an empty answer (pruned while the read waits at the node RPC proxy, after the birth check passed). `origin` refuses a deposit whose block left the chain, also when it leaves while `origin` reads (the node RPC proxy holds `getrawtransaction`) | `a_node_without_a_block_filter_index_is_refused`, `a_wallet_born_before_the_pruned_blocks_is_refused`, `a_pruned_block_is_an_error_for_origin_and_spenders`, `origin_refuses_a_deposit_block_that_left_the_chain` | 5 |
| 47 | Under `FBX_BITCOIN_PILOT` the binary opens the operator's encrypted wallet, creates none, signs with the passphrase file's text unlocked for one call, and keeps that text out of every output, argv and environment and out of any core dump (not dumpable, core limit 0); a wrong passphrase pages and sends nothing; a bad flag or passphrase file exits 2 naming it, and so does the flag on a mainnet journal, before any node or lease call | `the_pilot_settings_are_refused_naming_them`, `the_pilot_flag_is_refused_on_a_mainnet_journal`, `the_binary_can_dump_no_core`, `the_pilot_flag_signs_with_the_operators_wallet`, `a_wrong_passphrase_pages_and_sends_nothing`, `the_pilot_flag_makes_no_wallet` | deployment needs (B1) |
| 48 | While the lease is held the binary says `lease held` at least once a minute of its clock, two lines never more than 60 s apart, beside each change of state; a lease dropped after its renewal answered says no `lease held` | `held_lease_lines_are_never_a_minute_apart`, `a_dropped_lease_says_no_held_line`, `the_binary_says_lease_held_each_minute` | deployment needs (B2) |
| 49 | The service's image builds in CI on digest-pinned bases, runs as a user other than root, holds no file named like a secret and no secret argument, and its binary answers; a repository with no Dockerfile fails the rules; the check fails hard without Docker | `check/ci_jobs.py` and `check/ci_jobs_selftest.py` (the Dockerfile rules, a missing Dockerfile among them), `check/docker_build.sh`, `check/docker_build_selftest.sh` | deployment needs (B3) |
| 50 | The image as built, with no system CA store, run against a real regtest node and the test exchange, says `lease held` and completes a pass with no `cause=node` page; the node client loads no platform roots and refuses a node URL other than `http`; the check fails hard without Docker | `the_image_holds_the_lease_and_passes` (`check/image_run.sh`), `an_https_node_url_is_refused` (both crates), `check/docker_build_selftest.sh` | the image's trust |
| 51 | The node client follows no redirect, so no RPC body reaches another host; the image's file list holds no CA store file | `a_node_redirect_is_not_followed`, `check/image_run.sh` (the file list) | the image's trust, review round 1 |
| 52 | The certificates the pinned exchange's `cert-ca.sh` makes are taken by the service's client and binary and by the exchange's custody listener; one CA per purpose both ways: the binary trusts only the server CA (not the custody, the operator or a platform root's CA, configured or serving), and the listener only the custody CA, SPKIs listed (plan 1zb C.5) | `the_custody_binary_trusts_only_the_server_ca`, `a_server_leaf_of_another_pilot_ca_is_refused`, `a_server_leaf_of_a_platform_root_is_refused`, `the_custody_listener_takes_only_the_custody_ca` | the pin to 29649ea4 and C.5 |

Verify: `eval "$(check/bitcoind.sh)" && eval "$(check/exchange.sh)"`, then `cargo test --workspace
--locked > test.log 2>&1 && python3 check/test_inventory.py test.log`: `PASS`, with the service's
test binaries in the inventory. Without either tool every test that needs it fails naming it.

## 10. Decisions and dependencies

### Decided here

Engineering choices inside this spec's reach; the body states each as a rule.

1. **The tick, 5 s**: no source gives one; three lost renewals leave 15 s, above the 10 s margin.
2. **Own change is not a deposit** (6c): as house funding it would count twice (needs 14).
3. **An input with no address stops the feed** and pages: fail closed until 1c can write it
   (needs 15); such a deposit can never come from the inventory.
4. **Signing the journaled terms again** after a kill at point 4: safe by 6d's "Signed bytes leave
   memory only through `prepared`"; 1m section 1 and its decision 10 accept a stalled signature.
5. **Reconciliation every minute**, as spec 3 says; what the writer journals is needs 22.
6. **`watch` unbounded for the pilot**; its bound is needs 21.
7. **One house address per rail**, closing 3a-2's "or a rotating one"; section 3's start check.
8. **The passphrase file**, filled by slice 9 from SSM, so the service holds no cloud credential.
9. **Causes**: an explorer outage pauses with `node` (1m lists explorers under "The Bitcoin
   node"); a stranger's spend and a mainnet paid twice with `uncertain_send`.
10. **Give-up cancels wait while paused**: 1c takes any cancel, 1m's table keeps only safety
    cancels; the body follows the stricter 1m.
11. **The tip rule** (6): the one consistency rule for chain readings, reconciliation's included.
12. **Bounded backend calls** (section 4): bounded as a whole and started only with that much lease
    left; a lock is never the safety, so two services may share one node.
13. **`rail_pause` each round for every holding condition**, the writer answering a live cause
    (needs 4): no read-then-write race, and a resume with the cause still there lasts a minute.
14. **`walletpassphrase` with a 5-second timeout**: an abandoned signing call leaves the wallet
    open at most that long.
15. **A plain loop, no retry crate** (section 2).
16. **A `tip()` that fails counts as unmoved** (6g), so a stalled node, which a late call needs,
    is a watched condition.

### For the owner before launch

Money and risk. The body uses each recommended value, marked "(owner: point N)". Launch is blocked
until each is signed off.

1. **The fee cap and the fee rate** (`FEE_RATE` 2 sat/vB; 3a-2 left it open): Rahul chooses
   both; a safety cancel the cap refuses waits and pages until he raises it.
2. **Explorers**: mempool.space and blockstream.info; neither publishes a limit.
3. **Prices**: proposed, Kraken and Coinbase Exchange, each read as its one-minute candles over
   the last hour plus its last trade, judged by the service's own clock (6g); no bound on how far
   two may differ (the higher is used).
4. **The start rule** (6g): a condition seen at the first check counts as its full period; no
   signature, first broadcast, address or safety cancel before the first round. Stricter than 1m.
5. **One valuation** (6g) over every rail, the stop on every rail; a rail this process does not
   run is unpriced, so every rail is in funding stop until 3b's backend runs (1m gate 2 waits too).
6. **A stranger's spend pauses, whatever it pays** (6d); the hold stays until the operators act.
7. **One `send` per withdrawal on mainnet** (6d): attempts all dead by other withdrawals end in
   `failed` and the user asks again; a cancel that cannot be built stops and pages.
8. **A mainnet paid twice pauses** the rail with `uncertain_send` (6d).
9. **A pending or suspended wallet** gets no new attempt and no cancel (6e); 1m has no rule.
10. **When to give up**: after 6 blocks of refusals with `status` `NotSent` (6d).
11. **A broadcast handed to the node before a pause can land after it** (6d, "Before every
    broadcast"): Bitcoin Core has no fence. Bounded to journaled, verified bytes, to a destination
    active and a rail unpaused at the read, and journaled by the next pass. Accept it as a limit.
12. **Runbook rule for slice 9**: never run `invalidateblock`, `reconsiderblock` or
    `preciousblock` on the service's node while the service runs (6d, "One view per act").
13. **The host's clock for prices** (6g): slice 9 disciplines and watches it; neither 3a-3 nor 1m
    gives the service a clock rule, so the service reads the clock-health signal the exchange
    reads for spec 1's clock rule, and does not price while it says unsynchronised.

### Needs another spec

Items 1 to 13, 16 to 19 and 23 block the pilot's start (section 8 says which slice each blocks).

1. 1o: `GET journal` (launch hash, mainnet, rails). **Done**: fbx-exchange 7db13dcb answers it, with
   `limits` and `markets`, and launches a test journal with rails (plan 1z); slice 1 part b.
2. 1o and 1m's Rust: `GET rail_state` (causes, closing, funding stop, house and position, wallets).
3. 1o: `POST authorize`, its repeat matched on the six terms, answering position and `fence`.
4. 1o: `POST rail_pause`, atomic: journals a cause not live on the rail, else answers the live one.
5. 1o: `POST funding_stop`.
6. 1o: `GET reference_price`, with its unit.
7. 1o: `POST credit` gains `origin`.
8. 1o: `POST prepared` records the call's token as `fence`.
9. 1o and 1c section 5: `GET watch` gains each authorization's terms, position and `fence`.
10. 1c: the conflict rule as amended (on `BTC/bitcoin` every authorized attempt after a
    withdrawal's first shares an outpoint with every earlier one); 6d's mainnet rules rely on it.
11. 1c: refuse an `attempt_authorized` sharing an outpoint with a live attempt of another
    withdrawal (6d, "No shared coin"); it does not today.
12. 1c: a record that ends a mainnet withdrawal whose attempts were only authorized, once others
    spent their coins; `withdrawal_failed` needs `sending` or `in_flight`. **Blocks launch**; until
    then the hold stays, the service pages and calls nothing for it.
13. 1c: take a cancel's `withdrawal_prepared` wherever its `attempt_authorized` is taken (from
    `requested`; from `sending` before any `refused`); today 6e's cancel cannot be journaled there.
    On a test journal it also holds two live attempts that share no coin while the newest has no
    `refused`: the service pages `conflict` and holds (ruling of 2026-11-24, "Slice 3 plan").
14. 1c: refuse a `credit` for a receive whose `txid` is a journaled attempt's, to the house.
15. 1c "Origin": a marker for an input with no address, always `unknown_origin`.
16. 1m's Rust: pilot rules on a test journal, regtest and testnet4 (1m Done-when 33): slices 6, 7.
17. The recovery procedure: a recovery's cut is never before the verified run (1c states it as
    that procedure's rule; 1m and 1o do not); section 5 relies on it.
18. 1n: a controllable verifier, so a test can hold a fresh but behind position (row 38).
19. fbx-exchange's test harness: a recovery at a chosen cut that a test can run (rows 6, 7).
    **Done**: fbx-exchange b4330885, `fbx-recover-at` (plan 1y); rows 6 and 7 run it (row 7 since
    slice 3 step 4, `a_recovery_between_check_and_act_keeps_the_record`).
20. 1o's user route and screen: no cancel once an attempt is authorized (1c, "Withdrawals").
21. 1c section 8: bounding `watch`. Paid twice reads, each pass, the `status` of every other send
    and bump of each completed withdrawal in `watch` with more than one paying attempt; that cost
    grows with `watch` and is accepted for the pilot (ruling of 2026-11-24, part 6).
22. 1c open item 5: what the writer journals of a reconciliation every minute.
23. 1c section 4 (owner: spec 1m step 0): "`withdrawal_broadcast` is not once per key: one record
    per broadcast" becomes "one record per change of result: a broadcast of an attempt whose
    result equals the attempt's newest journaled result writes no record" (6d). Spec 3, "Records",
    changes with it: "Every broadcast and its result (…), so a restart knows what was tried"
    becomes "Every change of an attempt's broadcast result …"; a restart still knows the newest
    result of every attempt, which is all it reads. **Met on a mainnet journal** at fbx-exchange
    b4330885 (1c section 4 keeps "one record per broadcast" on a test journal); slice 3, on a test
    journal, relies on the service's own rule ("Slice 3 plan, measured 2026-11-24").
