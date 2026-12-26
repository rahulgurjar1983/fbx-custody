# Spec 6: the Variant M custody chain (slices 19 to 24)

Status: plan, draft 5, 2026-12-23, after review rounds 1 to 4 (Codex and Opus; section 10
answers every finding). Class A (custody, keys, money). Spec only: nothing here is built. It is
the single source of truth for queue slices 19 to 24 and the hidden work H1 to H11 that
fbx-custody issue #37 and the reviews found. Where it differs from custody specs 3a-3 and 3b, or
from fbx-exchange specs 1m, 1zr and 1zs, this spec wins, and each of those carries a pointer here.
Facts about code are read at fbx-custody `origin/main` fd0ad79, the branches `q/18` (a16ebcd),
`q/zzc-d` and `q/h4-token` (8e8ee26), and fbx-exchange `origin/main` 1e088cd3, unless a line says
otherwise. Nothing was compiled or run.

The first real-money phase is **Variant M** (exchange plan 1zs section 1, owner decision 1 of
2026-12-04): one human owner signs every withdrawal, sweep, top-up and cancel on a hardware
wallet. An operator-run adapter, `fbx-custody-manual`, holds the custody lease and posts to the
exchange's custody listener. There is no automated signing and no seed on any server. Several
specs were written before that decision and still describe automated custody. This spec settles
each place where they disagree, so no builder has to guess.

**Summary for the owner.**
- **Keys.** The exchange's keys live on a hardware wallet used for nothing else. The servers hold
  only public keys. You check every address on the device against what your operator tool is
  about to sign, never against the adapter's screen.
- **What the adapter checks.** Before the device is asked, the adapter decodes the whole
  transaction itself and refuses anything but the authorized terms. After the device answers, it
  checks every signature. A hostile node or host cannot make the device sign something else.
- **Decisions waiting on you** (section 7): the device vendor, chosen after a display test on a
  real device; a dedicated seed and three devices; the Bitcoin fee cap; the backup model; the
  top-up cap; the test-token display on Sepolia.
- **The cost.** About 38 to 46 agent-days for slices 19 to 24 with the hidden work (issue #37
  priced 33 to 40; the reviews added H10, H11, the sealed checks and the exchange's
  witness-and-sighash check).

## 1. Today's code

Each row was read, not assumed. Custody lines are at fd0ad79 unless marked with a branch.

| Claim | Where |
| --- | --- |
| The shared `Network` has three Bitcoin variants and no Ethereum one | `crates/fbx-custody-api/src/lib.rs:11-18` |
| Ledger amounts are `u64`: `Identity.amount`, `balance`, `holdings`, `Terms.amount`, `Signed.fee`, `Status::Final.network_fee`, `plan`'s and `prepare`'s `amount`, `sign`'s `fee_cap`, `pays`'s `amount` | `crates/fbx-custody-api/src/lib.rs:120`, `:262`, `:273`, `:329`, `:350`, `:401`, `:421`, `:448`, `:487`, `:535` |
| A reservation is outpoints only, and the type is named `Reserved` (spec 3b calls it `Reservation`) | `crates/fbx-custody-api/src/lib.rs:288-303` |
| `Terms` names a `withdrawal`, not an operation | `crates/fbx-custody-api/src/lib.rs:318-332` |
| `CustodyWrite::sign` assumes the backend holds the keys | `crates/fbx-custody-api/src/lib.rs:480-488` |
| `final_height` returns a bare height; `in_chain` takes a hash only | `crates/fbx-custody-api/src/lib.rs:255-259` |
| The node backend takes `main` only for a mainnet journal | `crates/fbx-custody-node/src/lib.rs:67-74` (`chain_network`) |
| `connect_pilot` opens an existing encrypted descriptor wallet with a passphrase, for 5 s per signing call | `crates/fbx-custody-node/src/lib.rs:52-54`, `:527-533` |
| Under pilot rules it refuses a missing wallet, a legacy wallet and an **unencrypted** wallet, then locks and confirms | `crates/fbx-custody-node/src/lib.rs:621-627`, `:637-642`, `:643-648`, `:649-652` |
| Without pilot rules it creates a missing wallet and refuses an encrypted one | `crates/fbx-custody-node/src/lib.rs:628-631`, `:654-660` |
| The wallet hands out deposit addresses itself (`getnewaddress`, label = account hex) | `crates/fbx-custody-node/src/lib.rs:874-887`, `:1012-1018` |
| The house address is the wallet's address labelled `house`; under pilot rules none is made | `crates/fbx-custody-node/src/write.rs:1733-1744` |
| `plan` funds a PSBT with `walletcreatefundedpsbt`, change to the house, at a constant fee rate, and keeps only the outpoints | `crates/fbx-custody-node/src/write.rs:850-887` |
| `plan_bump` and `plan_cancel` build no transaction; bump and cancel transactions are made only at sign time (`createpsbt`) | `crates/fbx-custody-node/src/write.rs:1425-1492`, `:1032`, `:1140` |
| **The pre-sign check is `terms_met`** (exact coins, one payment, change only to the house, fee cap, BIP 125 minimum), on the node's `decodepsbt`, called only inside `sign` and `sign_bump`; `sign_cancel` has its own copy | `crates/fbx-custody-node/src/write.rs:912-988`, `:1155`, `:1583`, `:1040-1069` |
| No check reads a sighash type, `nLockTime` or `nSequence`; the exchange's Bitcoin parser skips witnesses and checks neither version nor lock time | `write.rs:912-988`, `:340-375`; exchange `crates/fbx-server/src/ledgers.rs:4502-4557` (`bitcoin_terms`), `crates/fbx-journal/src/transaction.rs:103-178` |
| The fee rate is the constant 2 sat/vB | `crates/fbx-custody-node/src/write.rs:17` (`FEE_RATE`) |
| A bump pays the sum of every replaced fee plus 3 sat/vB of its size; a cancel the same | `crates/fbx-custody-node/src/write.rs:1123-1129`, `:1176-1193` (`cancel_fee`) |
| `sign` re-funds a PSBT over exactly the authorized outpoints (`add_inputs` false) | `crates/fbx-custody-node/src/write.rs:1553-1571` |
| `restore` makes a `Signed` from any journaled bytes with no check | `crates/fbx-custody-node/src/write.rs:1596-1635` |
| Signing is the node wallet's own `walletprocesspsbt` with `sign` true, then the node's `finalizepsbt` | `crates/fbx-custody-node/src/write.rs:318-338` |
| Broadcast is the node's `sendrawtransaction` | `crates/fbx-custody-node/src/write.rs:1674` |
| The deployed certification pilot and the staging stack run the service with `connect_pilot` on testnet4, on a test-rules journal | fbx-exchange `deploy/pilot-cert/ansible/service.env.j2:11` (`FBX_BITCOIN_PILOT=1`); `crates/fbx-custody-service/src/main.rs:126-129` |
| The service's 10 s and 5 s signing bounds | `crates/fbx-custody-service/src/pass.rs:32-36` (`SIGN_LEFT`, `SIGN_BOUND`) |
| The backed-up-preparation gate (points 6 to 8) before a broadcast | `crates/fbx-custody-service/src/pass.rs:2322-2345` (`broadcast`) |
| The listener client has no `authorize`, `rail_state`, `sweep`, `top_up`, `execution_failed`, `funding_stop`, `rail_pause` or `reference_price` call on main | `crates/fbx-custody-service/src/lib.rs:768-2202` (every `/internal/v1/` path it calls) |
| Slice 18 adds `authorize` and `rail_state` to that client | `q/18:crates/fbx-custody-service/src/lib.rs:2320-2360` |
| Slice 18's adapter is one-shot: `reach` or `withdraw <id>`, then exit | `q/18:crates/fbx-custody-manual/src/main.rs:41-107` |
| Slice 18's `Device::sign(terms, fee_cap: u64) -> Signed` is Bitcoin-shaped | `q/18:crates/fbx-custody-manual/src/session.rs:35-47` |
| PR D (custody #35, the ambiguous cancel) specifies the custody client of `recovered` and `recovered_executed` | `q/zzc-d:specs/003a-4-ambiguous-cancel.md:237-241` |
| The Ethereum crate does not depend on `fbx-custody-api`; `bip39` is a normal dependency | `crates/fbx-custody-ethereum/Cargo.toml:12-20` |
| It sends only through an unlocked node account (`eth_sendTransaction`) and calls only at `latest` | `crates/fbx-custody-ethereum/src/lib.rs:275-285` |
| `account_xpub` takes a mnemonic; `derive_address` already derives from an `Xpub` alone | `crates/fbx-custody-ethereum/src/lib.rs:324-356`, `:363-375` |
| The paired reader's startup checks that the two providers **agree** on chain id and block 0; it pins no expected value | `crates/fbx-custody-ethereum/src/providers.rs:191-202`, `:372-376` |
| The paired finality reader | `crates/fbx-custody-ethereum/src/providers.rs:330-337` |
| The test token on main returns `bool` and has no controls; H4 adds `UsdtShapedToken.sol` and keeps `TestUsdt.sol` | `contracts/TestUsdt.sol:12-50`; `q/h4-token:contracts/UsdtShapedToken.sol` |
| Exchange custody routes, including `sweep`, `top_up`, `execution_failed`, `funding_stop`, `rail_pause`, `rail_state`, `reference_price` | fbx-exchange `crates/fbx-api/src/internal.rs:132-164` |
| `reference_price` answers BTC only | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:1953-1969` |
| The writer's `attempt_age` answers 0 when it holds no time for an authorization | fbx-exchange `crates/fbx-server/src/ledgers.rs:4080-4085` |
| `verified_run` answers the trusted time of its verification (`verified_at`) | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:2292-2321` |
| Exchange signed address: `index`, `nonce`, `operators`, all three or none; `address_requests` answers the next index | fbx-exchange `crates/fbx-api/src/internal.rs:256-289`, `:426-428` |
| No custody route lists the rail's journaled seat addresses | fbx-exchange `crates/fbx-api/src/internal.rs:132-164` |
| Exchange `watch` names house operations by `kind`, failed executions, and authorizations **without a time** | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:2134-2146`, `:2216-2233`, `:2260-2262` |
| Exchange `GET journal` answers `mainnet`, not whether pilot rules hold | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:1928-1950` |
| The writer caps outstanding top-ups **per source address** across sweeps, net of completed sweeps' fees | fbx-exchange `specs/001zr-usdt-ethereum-format-gate.md:592-603` |
| The operator tool prints the body it is about to sign (`describe`) before it signs | fbx-exchange `crates/fbx-operator/src/main.rs:112-113`, `lib.rs:651` |
| Exchange EIP-1559 parser and sender recovery, with `bitcoin::secp256k1`'s recoverable signatures and `sha3` | fbx-exchange `crates/fbx-journal/src/transaction.rs:215`, `:236-256`, `:261` |
| The writer's recovery functions exist; no route calls them on main | fbx-exchange `crates/fbx-server/src/writer.rs:2324`, `:2343`, `:2366`; `internal.rs:132-164` has no `recovered` |

### References in issue #37 and the briefs that were off

| Where | Said | Is |
| --- | --- | --- |
| Issue #37 | address derivation takes a mnemonic, not a device xpub | Only `account_xpub` does (`lib.rs:324`). `derive_address` takes an `Xpub` (`lib.rs:363`). What is missing is importing the device's xpub, not public derivation |
| Issue #37 | the secp256k1 recovery feature is not verified | The exchange already recovers Ethereum senders with `bitcoin::secp256k1` from a plain `bitcoin = "0.32"` dependency (`transaction.rs:236-256`; `crates/fbx-journal/Cargo.toml:13`). Custody declares the same dependency. Expected to work unchanged; H5's first build confirms it |
| Issue #37 | 1zr:151-156 refuses an ETH-rail `deposit_address` | The rule is at 1zr:150-153; 154-157 is the house pair |
| Issue #37 | names spec 3b's type `Reservation` as if built | The built type is `Reserved` (`lib.rs:290`) |
| Spec 3b:123 | anvil serves the `ethereum-sepolia` rails under chain id 31,337 | Plan 1zr section 3 gives anvil its own rails, `ETH/ethereum-anvil` and `USDT/ethereum-anvil`, network `ethereum-anvil` |
| Spec 1m:318-321 | Ethereum signing uses "Alloy's primitives and RLP" | Spec 3b:129 already ruled out `alloy-primitives`. A fourth voice in the encoding question (decision 4) |
| Brief 18 | the backed-up-preparation check is at `pass.rs:2039` | `pass.rs:2322-2345` (`broadcast`); 2039 is inside `refuse` |
| Brief 24 | the funding-stop route is at `internal.rs:145` | `internal.rs:146`; 145 is `failure_reversed` |

## 2. Decisions

Each decision gives its reason and the lines it supersedes. A choice that needs Rahul is written
as an owner decision in section 7, with its numbers.

### D1. Bitcoin is a watch-only wallet, and every pilot-rules journal uses it

**The invariant.** Nothing in this chain changes what the automated service does on a test-rules
journal: the live testnet4 pilot and the staging stack keep signing, bumping and re-broadcasting
exactly as today, with `connect_pilot` or `connect`, keys from the hot wallet's own descriptor,
`FEE_RATE` and today's bump cadence (`PATIENCE_BLOCKS`, `pass.rs:48`). A regression test proves it
(`the_pilots_service_still_signs_bumps_and_rebroadcasts_as_before`, row H1b), including a pass that
takes longer than 10 s before `prepared`. D5's fee rules and
D15's account rule do not apply there.

**The wallet.** The node holds one watch-only descriptor wallet with exactly one descriptor:

`wpkh([F/84h/C/Ah]XPUB/0/*)`

- `F` is the device's master fingerprint. `XPUB` is the account key exported from the device.
- `C` is `0h` on mainnet and `1h` on testnet4 and regtest. `A` is the dedicated account (D15).
- The descriptor has `active` true, `internal` false, and a range that covers every journaled
  index. Its original birth `timestamp` is kept in the backups (D17). It matters only for a
  restore: a fresh pruned node must import the descriptor with that timestamp **before** its
  initial sync passes the birth block, or the rescan would need pruned blocks.
- There is no internal (`/1/*`) branch: change goes to the house through `changeAddress`.
- Index 0 is the house. Seat addresses take indices 1, 2, and so on.

**Allocation is the adapter's, not the wallet's.** The adapter derives every address itself, with
rust-bitcoin, from the configured `XPUB`. It never calls `getnewaddress`. At start, and before
every new binding, it:

1. reads every journaled Bitcoin `deposit_address` and `house_address` of the rail (H10 adds the
   read);
2. finds each one's index by deriving `/0/i` for `i` up to the descriptor's range, and stops the
   start if any journaled address is not derived from the descriptor;
3. takes the next index as one past the highest journaled one, and widens the descriptor's range
   with `importdescriptors` when needed, with `timestamp` `"now"`: new indices have no history,
   and the original timestamp would ask a pruned node for blocks it no longer has;
4. refuses, before the device shows it, any address that equals a journaled one.

So a wallet restored with an old next index cannot hand out an address that is already bound.
The adapter passes the index it chose to `address(account, index)` (D8); the backend derives and
checks it and chooses nothing. The journal's Bitcoin `deposit_address` keeps `index` null (1zr).

**What every PSBT carries.** For every PSBT (`plan`, `plan_bump`, `plan_cancel`, `plan_resume`),
the adapter itself inserts each input's full parent transaction, read from the node's
`gettransaction` and checked against the outpoint's txid, and each input's key path, which it
knows because it derived the address. It adds an output key path for the house change only.
It does not rely on Core's `walletprocesspsbt` to fill them, so the result does not depend on the
Core version, and the `createpsbt`-built bumps and cancels get the same fields.

**What `connect_watch_only(rpc, journal, keys)` checks**, against today's `connect_pilot`:

| Today's check (`lib.rs`) | Under `connect_watch_only` |
| --- | --- |
| Chain per journal (`:603-605`) | Kept |
| Block filter index (`:606-612`) | Kept |
| A missing wallet is refused, none created (`:621-627`) | Kept |
| A legacy wallet is refused (`:637-642`) | Kept |
| An **unencrypted** wallet is refused (`:643-648`) | **Inverted.** Refuse a wallet with private keys enabled (`getwalletinfo.private_keys_enabled` true) and refuse an encrypted one (`unlocked_until` present) |
| Lock and confirm (`:649-652`), the passphrase, `UNLOCK_SECONDS` | **Removed.** Nothing is ever unlocked |
| — | **New.** `listdescriptors` returns exactly the one descriptor above, with the configured `F`, `C`, `A` and `XPUB`. Any other descriptor, active or not (an `addr(...)` one included), is refused |
| — | **New.** The address labelled `house` is `/0/0` of that descriptor and is the rail's journaled, two-key `house_address` |
| Wallet born after the pruned blocks (`:662`) | Kept |

**Where the node runs, and what it is trusted for.** The node stays where spec 1p puts it, on the
custody host. The adapter trusts it only for chain reads (confirmations, spends, the mempool) and
as the broadcast channel. It never trusts it for what is signed. Input amounts are read from each
input's full previous transaction in the PSBT, whose txid the adapter checks against the outpoint
(D4). Where the node runs is also an owner input (section 7).

**Fees** are D5's.

**Which journals take which path.** Every pilot-rules journal, the rehearsal journals included,
uses `fbx-custody-manual`, this wallet and the device. The encrypted hot wallet is only for
test-rules journals. The binary enforces this:

- `fbx-custody-service`'s `main` reads `GET journal` and refuses to start on a mainnet or
  pilot-rules journal. It decides pilot rules so: when the `pilot_rules` field (H10) is present,
  it decides; when it is absent, a non-null `deposit_day` for any asset in the journal's `limits`
  means pilot rules (custody parses it at `lib.rs:508-524`), and null limits or limits without it
  mean test rules; when the answer cannot be parsed, it refuses to start. Absence is never read as
  "false". The rule holds because the writer refuses to **launch** any pilot-rules journal,
  rehearsal included, whose limits lack `deposit_day` (`check_pilot_launch` calls
  `check_pilot_caps(limits, true)`, exchange `ledgers.rs:1623-1676`; test
  `a_four_key_pilot_rules_launch_is_refused`, `ledgers/tests/deposit_day.rs:641`), and test-rules
  terms refuse the key; only the journal crate's `with_pilot_rules` (`custody.rs:605`) does not
  require it. So the live test-rules pilot starts in every rollout order, and a rehearsal journal
  is refused in every order. **The limit:** the answer comes from the exchange, which is not a
  trust anchor. A lying host can make the automated service stop, or let the hot wallet sign
  test-chain coins on a test chain; it cannot make it sign mainnet coins, because `connect_pilot`
  refuses the main chain from the node's own answer.
- `fbx-custody-manual` has only `connect_watch_only`, which refuses a test-rules journal.
- `connect_pilot` refuses only a mainnet journal and the main chain. It keeps serving test-rules
  journals on any test chain: the deployed certification pilot and the staging stack run it on
  testnet4 today (fbx-exchange `deploy/pilot-cert/ansible/service.env.j2:11`; `main.rs:126-129`).
  It also keeps working on regtest pilot-rules journals inside library tests: the service's
  pilot-rules tests and slice 18's test emulator need it, and the daemon reuses that logic (D7).
  Only the service **binary** refuses pilot-rules journals.
- The testnet4 and Sepolia runs that gate the first mainnet send (1m section 4) count only when
  `fbx-custody-manual` made them with this wallet and the physical device. Their record says so.

The journal cannot carry the variant itself: a mainnet journal gains no key after launch (1zr
section 2), and replay cannot see where keys live.

**Reason.** 1zs section 1: no spending key on any server. Bitcoin Core's external-signer design is
the same split. If rehearsals used the hot wallet, the device path would first meet a real chain
on mainnet.

**Supersedes.** 1m section 4 "Bitcoin wallet" (1m:311-317) for Variant M; it now applies to the
automated variant on test-rules journals only.

### D2. Ethereum keys never touch a server

**Decision.** The adapter holds the account extended public key at `m/44'/60'/A'/0` of the
dedicated seed (D15), exported from the device at the ceremony with its fingerprint. It derives
every address by public derivation (`derive_address`, which exists). Index 0 is the house.
Before an address is journaled, the owner checks it on the device as D13 says, and only then do
both operators sign it. Signing is on the device only.

`account_xpub`, `bip39` and the `Anvil` harness move behind a `fixtures` feature that only tests
enable. CI checks that `cargo tree -e normal -p fbx-custody-manual` lists no `bip39`.

**Reason.** 1zs section 1, and 1zr:158-162 ("both operators sign every seat address after the
owner has seen the address on the device's screen"). The xpub links all seat addresses; it stays
on the adapter host and in the backups, never in the journal (1zr open question 2).

**Supersedes.** 3b:15 (seed in SSM, local signing) and 1m:318-321. Their text now applies to the
automated variant.

### D3. Deposit addresses are bound on the USDT rail only

**Decision.** One `deposit_address` per seat per Ethereum network, on the `USDT/*` rail, with
`index`, `nonce` and both operators' signatures. The `ETH/*` rail takes none; ETH is house gas
only. A top-up's destination is checked against the USDT binding. The house has two
`house_address` records at index 0, one per rail.

**Reason.** The exchange refuses the ETH binding and will keep doing so (1zr:150-153).

**Supersedes.** 3b:19.

### D4. Sign what you see: the adapter checks before and after the device

**The rule.** The adapter enforces what is signed, in its own process, with its own decoders
(rust-bitcoin; the codec below for Ethereum). It never relies on the node or the device alone.
Every attempt kind on both rails passes two checks: one before the device is asked, one after.

**When each check runs.** The full check runs **before** `authorize`, on the planned terms, so a
bad PSBT from the node (a sighash field, a lock time above the tip after a reorganisation, a
missing parent) is refused before any authorization exists to strand. After `authorize`, and
again just before the device is asked, the adapter binds the checked value to the journaled
authorization, the current lease token and the verified position (D8's `Checked`). After the
device answers, the signed bytes are checked again on their own (D8's `Verified`). Only a
`Verified` reaches `prepared` or `broadcast`.

**The rules (Bitcoin).** The adapter decodes the complete PSBT and its unsigned transaction and
refuses it unless all of these hold:

- the inputs are exactly the authorized outpoints;
- each input carries its full parent transaction, whose txid matches the outpoint; the amount is
  read from it, never from `witness_utxo` alone, and the two must agree;
- each parent output's `scriptPubKey` is exactly `OP_0 <hash160(key)>`, where the key is the one
  the adapter derives from the configured `XPUB` at that input's path, under the dedicated account;
- outputs are compared as `scriptPubKey` bytes, never as address strings. By kind: a `send` or
  `bump` has one output paying exactly `amount` to the destination's script and at most one more,
  to the house's script; a `cancel` has exactly one output, to the house's script;
- the fee (inputs minus outputs) is at most the request's cap, and meets D5's replacement rule;
- `nVersion` is 2; every `nSequence` is `0xfffffffd`; `nLockTime` is 0 or a block height below
  500,000,000 and not above the node's tip at the check. The node is trusted for the tip only; a
  lying tip can make a transaction non-final, which costs liveness, not money;
- no input carries a sighash-type field other than `ALL` (0x01);
- no global, input or output map carries an unknown or proprietary key, a redeem script or a
  witness script; a global xpub is stripped unless it is ours; output key paths are the house's
  only;
- after `authorize`, the terms equal the journaled authorization (destination, amount,
  outpoints), and, for a resumed attempt, the journaled preparation.

**After the device (Bitcoin).** The device returns a signed PSBT. The adapter:

- decodes the signed PSBT and its transaction afresh and runs every rule above on **them**, not
  only a byte comparison;
- checks the unsigned transaction is byte for byte the one it checked;
- requires, for every input, exactly one signature, from the key it derives at that input's path;
  strict DER, low-S, ending in sighash byte 0x01; valid against the BIP 143 sighash for
  `SIGHASH_ALL`, computed by rust-bitcoin with the checked amounts;
- finalizes in its own process (witness `[signature, public key]`, a 33-byte compressed key) and
  checks that the transaction without witnesses is byte for byte the checked one.

The node's `finalizepsbt` is not used. Signed bytes leave the adapter host only in the `prepared`
call to the journal, and reach the node only at `broadcast`, after the backup gate. A resumed
broadcast of the journal's bytes runs both checks again (D8's `verify_journaled`), with parent
transactions from the node's `gettransaction`, each checked by txid.

**The exchange's own layer.** The writer and replay will also refuse a Bitcoin preparation whose
witnesses are not `[strict-DER low-S signature ending 0x01, 33-byte compressed key]`, whose
scriptSigs are not empty, whose version is not 2, whose sequences are not `0xfffffffd` or whose
lock time is 500,000,000 or more: **exchange issue #503**. It changes replay acceptance, so it
lands before gate G5 and before the first kept rehearsal journal (section 4). The adapter's checks
stay regardless.

**Before and after the device (Ethereum).** The adapter builds every unsigned type 2 transaction
itself, with every field explicit: chain id, nonce, max priority fee, max fee, gas limit, `to`,
value, data, and an empty access list. Before the device it checks them against the authorization
and the rail: the chain id and token (1zr section 3), the nonce, the sender's path, `to`, value
and data by kind (1zs 2.3 item 4; 1zr check 4), the gas limit (D5), and the fee bound against the
cap. After the device it decodes the signed bytes and refuses them unless the unsigned part is
byte for byte the one it built, `s` is low, the y-parity is 0 or 1, and the recovered sender is
the reservation's sender. The key path the device signs with is not a separate argument: the
check derives it from the reservation's sender (Ethereum) or the PSBT's input paths (Bitcoin) and
carries it inside `Checked` (D8). The exchange writer decodes the same bytes again with its own
parser and recovers the signer at `prepared` (1zr check 5a), so there are two independent decoders.

**The codec.** A short codec written here, in the check crate (D8): RLP through `alloy-rlp`
0.3.17, Keccak-256 through `sha3`, as 3b:129 measured. Not Alloy: it failed this workspace's audit (`paste`,
RUSTSEC-2024-0436) and brings 163 crates.

**The device tool.** The tool that drives the device is chosen **per the H3 spike**. It must:

1. sign exactly the PSBT or the type 2 fields the adapter gives, filling none from a provider;
2. sign from the dedicated account's paths (D15) for index 0 and any seat index, with no
   non-standard-path warning, or H3 records the warning;
3. hand the signed PSBT or signed transaction back to the adapter's memory; write no file; never
   broadcast; need no RPC URL;
4. take nothing secret on its command line or in its environment;
5. show destination, amount and fee on the device (D14);
6. drive the vendor's emulator headless in CI, with the screen readable and the confirmation
   pressed by the test, through the same code path the physical device uses;
7. export the account xpub and show an address for a path;
8. be pinned by version and SHA-256, as `check/anvil.sh` pins Foundry.

**Reason.** 1zs 2.3 item 4 already requires the full decode before the device. Code review found
that a device can show the true outputs while signing with `SIGHASH_NONE`, and a hostile relay
can then redirect the inputs. Only checks in the adapter close that.

**Supersedes.** 1zs:135 ("Alloy for Ethereum"), 1zs:2300 (`cast mktx` as the choice; it is one H3
candidate), 1m:320-321. 3b:129 stands.

### D5. Fees, caps and the top-up formula

**The cap is checked before authorization.** `PlanRequest` carries the fee cap. `plan`,
`plan_bump` and `plan_cancel` refuse a plan over it, so no authorization is journaled for an
attempt that could never be signed.

**Bitcoin, pilot-rules journals: sizes.** These rules apply to pilot-rules journals only;
test-rules journals keep today's rules (D1's invariant). Sizes come from the transaction's real outputs and a conservative
signed weight: each P2WPKH input counts 272 weight units (a worst-case 72-byte signature, 68
vB), the overhead 42, a P2WPKH output 124 (31 vB) and a P2TR output 172 (43 vB). Size =
`ceil(weight / 4)`. The pilot allows P2WPKH and P2TR destinations (1m section 2), so a one-input
send is 141 vB to a P2WPKH destination and 153 vB to a P2TR one; a one-input cancel is 110 vB.
The incremental relay fee is taken as 1 sat/vB. That is a deliberate, conservative choice: Bitcoin
Core 30's default may be lower (general knowledge, not measured). The rate is the node's
`estimatesmartfee` for 6 blocks, conservative; an estimator error refuses the plan, with no
fallback. Regtest keeps `FEE_RATE` as its rate.

The rules, all checked at plan time:

1. **At most one bump per withdrawal.** After that, the way on is a cancel.
2. **A cancel always fits.** A send may pay at most `cap − cancel size − send size`; a bump at
   most `cap − cancel size`.
3. **A replacement pays against what can be in a mempool, not the sum.** Our attempts conflict,
   so only one is in any mempool. The floor is the highest fee among **every prepared attempt**,
   with or without a broadcast record, since a crash can fall between `sendrawtransaction` and
   that record. A bump pays `max(rate × size, floor + size)`; a cancel pays
   `max(rate × size, floor + size)`. A cancel of an attempt that was never prepared pays
   `rate × size`, never 3 sat/vB. `plan_bump` and `plan_cancel` therefore take the prepared
   attempts (`replaces: &[Signed]`) as well as the live terms (D8).
4. A plan that breaks a rule is refused and reported. Nothing is signed.

Worked through for one input, a P2WPKH destination and the 5,000 sat cap of 1m section 4:

| Step | Fee |
| --- | --- |
| Send at 25 sat/vB | 25 × 141 = 3,525 sat |
| Bump: at least 3,525 + 141 = 3,666, at most 5,000 − 110 = 4,890 | up to 4,890 sat (34 sat/vB) |
| Cancel after the largest bump | 4,890 + 110 = 5,000 sat, inside the cap |
| Cancel of a never-prepared attempt at 25 sat/vB | 25 × 110 = 2,750 sat |

With a P2TR destination the same send is 25 × 153 = 3,825 sat and its bump at least 3,825 + 153
= 3,978 sat. Today's code would charge 3,948 for the P2WPKH bump and 7,803 for the cancel
(`cancel_fee`, the sum of every replaced fee plus 3 sat/vB), over the cap. D8 replaces it.

**The highest rates the cap allows** (send, bump, lone cancel, in sat/vB). The table illustrates;
the implementation enforces both replacement rules (an absolute fee at least the replaced fee plus
the incremental fee times its own size, and a higher fee rate) on the actual signed sizes and
fees:

| Inputs, destination | Send / cancel size | 5,000 sat cap | 10,000 sat cap |
| --- | --- | --- | --- |
| 1, P2WPKH | 141 / 110 vB | 33, 34, 45 | 69, 70, 90 |
| 1, P2TR | 153 / 110 vB | 30, 31, 45 | 63, 64, 90 |
| 2, P2WPKH | 209 / 178 vB | 22, 23, 28 | 45, 46, 56 |
| 2, P2TR | 221 / 178 vB | 20, 21, 28 | 43, 44, 56 |

Each row is `send = (cap − c − s) // s`, `bump = (cap − c) // s`, `cancel = cap // c`, with `s`
and `c` the send and cancel sizes:

```text
python3 -c "
for cap in (5000,10000):
  for n,d in ((1,31),(1,43),(2,31),(2,43)):
    s=-(-(42+272*n+4*d+124)//4); c=-(-(42+272*n+124)//4)
    print(cap,n,d,s,c,(cap-c-s)//s,(cap-c)//s,cap//c)"
```

**What it means in practice** (general knowledge, not a measurement). 5,000 sat works in calm fee
markets. During multi-day fee spikes it strands withdrawals, safely: a new one is refused, and one
already broadcast waits for rates to fall. A transaction broadcast near the ceiling has about 1
sat/vB of bump room (34 against 33). The certification withdrawal of 10,000 sat may need two
inputs, which puts its ceiling at 20 to 22 sat/vB. Owner decision 5 is whether to keep 5,000.

**An owner rule.** He never spends an unconfirmed withdrawal output from his own wallet before it
confirms. A child transaction would pin our replacement (BIP 125 rule 3).

**Ethereum.** Nodes take a replacement only when both the max fee and the priority fee rise by at
least 10%. So:

- a send or sweep is planned with `F ≤ F_max × 100 / 121`;
- a bump with `F ≥ 1.1 × previous` and `F ≤ F_max × 10 / 11`;
- a cancel with `F ≥ 1.1 × previous` and `F ≤ F_max`;
- a sweep's bump or cancel, sent by the seat, must also fit the seat's final ETH balance (its fee
  bound at most that balance). If it does not, the planner asks for a top-up first, under both
  caps below, or the attempt waits.

At the certification profile's `F_max` = 11,235,955,056 wei: sends up to 9,285,913,269 wei, bumps
up to 10,214,504,596 wei, cancels up to `F_max`. The house reserve, `111,000 × F_max` =
1,247,191,011,216,000 wei, covers a withdrawal bumped to its ceiling plus a cancel at `F_max`
(1,155,260,469,816,000 wei). The 1m section 3 inequality `267,000 × F_max ≤` the committed budget
is unchanged. If the base fee passes `F_max`, nothing of ours can be mined. The hold stays, the
rail pages, and raising the budget is the owner's call.

**Choosing F.** `F = 2 × base fee + p`, where the base fee is the higher of the two providers'
latest blocks and `p` is the higher of their `eth_maxPriorityFeePerGas`, at most `F / 2`. A plan
whose `F` passes its ceiling above is refused. (A reviewer suggested planning at the ceiling while
it still covers two base-fee rises; not adopted for the pilot, to keep one rule.)

**The top-up formula.** For a sweep of seat address `s`:

- `G_token` = 90,000 gas, the limit of every token transfer (a sweep or a USDT withdrawal).
  `G_eth` = 21,000, the limit of a top-up and of a cancel. These are 1m section 3's numbers. The
  planner asks both providers for `eth_estimateGas` of the actual call and refuses to plan when
  either answer is above the limit. The estimate is a check, not the limit.
- `B = G_token × F`, the sweep's fee bound.
- `S` = the seat's final ETH balance at the agreed cut.
- **Top-up = max(0, ceil(3 × B / 2) − S)**, in wei. Zero means no top-up.
- The 1.5 factor also pays for a bump of the sweep (`1.1 × B`) or a cancel by the seat.

**The two caps the writer enforces, both checked by the adapter first:**

1. **Per sweep** (1zr check 2): this top-up plus every other top-up of the same sweep that is open
   or has a live completion, at most 10^16 wei.
2. **Per source address** (1zr:592-603): this top-up plus every top-up of any sweep from that seat
   that is open or has a live completion, less the `network_fee` of every live completion of a
   sweep from that seat, at most 10^16 wei. A reopened completion is no longer live: its top-up
   stops counting only if the top-up itself is reopened, and its fee stops being subtracted.

When the formula asks for more than the source cap admits, the adapter asks for `cap − outstanding`
if the seat can then pay `B`; otherwise it plans no sweep, pages `top_up_capped`, and the tokens
wait. It never asks the writer for an amount it knows the writer refuses.

**Planner rules.** One live operation per sender: the planner is stricter than the writer, which
allows several at different nonces (1zr check 5). No new sweep or top-up for a seat while one of
the same kind is open. A `client_id` is deterministic, and its lowest bit names the kind, because
sweeps and top-ups share one `client_id` space (1zr section 4): a sweep's is
`2 × (seat index × 2^20 + the count of sweeps from that seat in the journal)`, a top-up's
`2 × (sweep id × 16 + ordinal) + 1`. A crash
after the call and a retry then repeat the same request instead of funding the seat twice. The
house reserve subtracts the fee bounds of live house attempts. `F_max` is checked at start: a value
that fails the 1m inequality stops the daemon.

**Reason.** 1m section 3 (2026-12-13) gives the formula with `S` = 0; the `− S` term from 3b:57 and
brief 22 makes an already funded seat cost nothing. 3b's separate launch cap duplicated the format
constant and is dropped.

**Supersedes.** 3b:57, 3b:217 and 1m:212-213.

### D6. R1x and recovery use the exchange's two recovery routes

**Decision.** A mined attempt the journal holds no preparation for is recorded by:

- `POST /internal/v1/recovered`: form (a), the preparation with its final completion in one
  writer transaction (with receipt gas on Ethereum). It covers 1zs R1x and plan 1zzc's recovery
  from `ambiguous`.
- `POST /internal/v1/recovered_executed`: form (b), Ethereum only, the preparation with its final
  `attempt_execution_failed`.

Neither is on exchange main 1e088cd3. Both are in plan 1zzc section 15 (exchange commit 9acd5aa1),
being built as PR E (H6). Their custody client calls belong to custody PR D (#35,
`q/zzc-d:specs/003a-4-ambiguous-cancel.md:237-241`); H2 does not add them, and the daemon reuses
them. Bitcoin's recovery test is slice 19b, after PR E merges; Ethereum's is in slice 23.

**Reason.** 1zs:191-199: R1x bytes enter the journal only with their final inclusion.

### D7. One adapter daemon holds the lease, runs the monitor and records outcomes

**One process.** `fbx-custody-manual run` is one process with a fresh holder id per start (1zs
2.3 item 1). It takes the lease and renews every 10 s from one renewal task for its whole life.

**The monitor** runs in the same process every minute: provider and node checks, token checks, the
deposit feed and cursor, reconciliation, holdings and the funding stop, explorer checks, expiry
pages at 30 and 60 minutes, and the stale-backup stop. Every one of these writes is fenced, so the
writer of them must be the lease holder. That is why monitor and signer are one process.

**Outcomes.** The daemon runs 3a-3 section 6's outcome legs for Bitcoin from slice 19 and for
Ethereum from slice 23: removals (6a), status, `completed` at finality, `failed` with proof,
`paid_twice`, `reopened`, `failure_reversed`, `paid_twice_reversed`, and the broadcast of journaled
bytes. It uses the service's `Pass` code. H1 splits `Pass` so its outcome legs need only a
`CustodyWrite` backend, and the new-attempt legs (plan, authorize, sign) take a signing step that
is injected: the hot `Signer` for the service, the device session for the daemon (D8).

**Device sessions** are sub-tasks:

- Operator commands (`withdraw`, `cancel`, `bump`, `sweep`, `top-up`, `bind`, `recover`) are thin
  clients of a local Unix socket. A client sends only an operation id. `recover` decides from the
  daemon's own chain reads, never from a txid or block a client gives.
- The daemon runs as a dedicated system user. The socket sits in a 0700 directory, and the daemon
  checks each client's uid with `SO_PEERCRED`. A lock file stops a second daemon from taking the
  socket.
- At most one device session runs at a time. The device is attached only during a session (1zs
  owner ruling 2). Device calls run off the async runtime (a child process or `spawn_blocking`),
  so they cannot starve renewals. `KillMode=control-group` ends an orphaned tool child.
- Authorization happens inside the session, just before the device is asked, so queued requests
  do not age.
- Killing a client ends its session; the daemon drops every unjournaled signature of it. The
  monitor keeps running.

**Lease loss** (a renewal refused, failed, late, or answered with another token): the daemon drops
every unjournaled signature, stops every task, pages `lease_lost`, and exits with slice 18's
"start again" code. systemd restarts it as a new holder; the token rises and the writer's fence
refuses anything the old process might still send.

**Fences.** The lease handle carries a generation that rises on every loss; each `Checked` and
`Verified` records the generation it was made under and is refused under any other (D8). The
**live lease check** is: the same token, and time left on the lease (from the last grant's
deadline, on the monotonic clock) at least the call's bound, `RPC_BOUND` (10 s). That is today's
`room()` (`pass.rs:786-794`), so the automated service on the live pilot behaves exactly as
today. It runs immediately before `prepared` and immediately before the node's
`sendrawtransaction` or provider broadcast, with no other await between the check and the call.
When it fails, the caller waits for the next renewal and checks again; it never drops a signature
or a prepared transaction for that reason. **The residual:** a process that loses its lease
inside that window can still hand bytes to the node. Those bytes are journaled and inside the
verified run, because the broadcast follows `prepared` and the gate, so they are the attempt the
new holder would broadcast anyway; the new holder's pass reads their status, and the writer's
fence refuses any record the old process sends. An unjournaled signature never reaches a node.

**Resume, not cancel.** After a restart the daemon resumes an inherited attempt under its own,
higher token, as 1zs 2.4 says. The inherited authorization's own `fence` is the older token: it is
recorded in the `Checked`, not required to equal the current one. What `bind_pilot` requires
instead is that the current `watch`, read under the current token and covered by the current
verified run, still lists the authorization as live. It resumes:

- a prepared attempt from the journal's bytes, after D4's after-check;
- an authorized `send` or `bump` by asking the device again for the same terms, when its age is
  under the limit. The age is `verified_at` (from a `verified_run` read just before the device is
  asked) minus the authorization's `time` (H10). The daemon refuses when that passes 45 minutes:
  the 50-minute rule less the 5 minutes by which `verified_at` can be old. It refuses to resume a
  `send` or `bump` whose `time` is absent. On Bitcoin the PSBT comes from
  `plan_resume(authorization, fee_cap)`, funded over exactly the authorized outpoints with
  `add_inputs` false, as today's `sign` does (`write.rs:1553-1571`); `plan` would let the node pick
  other coins;
- a cancel, a sweep or a top-up with no age limit: R1 to R3 apply to withdrawal sends and bumps
  only (1zs R1; 1zs section 0).

**Nothing stops silently.**
- The daemon pages on every start (with the token it took) and every loss.
- **Monitor progress is its own signal.** Only a completed monitor run feeds systemd's watchdog;
  a device session and the lease renewal never do.
  - A run starts every 60 s (1m section 3 reads holdings every minute) and has a 50 s deadline.
    Each outside call inside it is bounded (the node's `RPC_BOUND` of 10 s, node `lib.rs:29`; the
    providers' own timeouts).
  - A run is **completed** when it returns within its deadline, whatever its verdict. A provider or
    explorer error is a completed run that reports a fault: it pauses the rail and pages as 1m
    section 5 says, and the lease holds. A run **cut off** by its deadline also counts for
    liveness, so the lease holds and a pause can be written, but it is a fault too: it pages and
    pauses every rail whose checks did not finish.
  - Long scans advance in bounded chunks (3b's 10-block log pages; the node's `SCAN_CHUNK`),
    posting the cursor after each, so no single run needs more than its deadline.
  - **Start-up is one bounded state.** From lease acquisition the first run has a fixed 10-minute
    allowance, never extended a second time. Renewal continues during it. `EXTEND_TIMEOUT_USEC` is
    sent once, for those 10 minutes; `READY=1` only after the first run completes. If it misses
    the allowance, the daemon stops renewing and exits, and the exchange's outside page fires. No
    device session starts before the first run completes. After it, the steady-state numbers
    below apply, with the 180 s clock starting at that completion.
  - The watchdog (`WatchdogSec=180`) and the renewal task both stop being fed once the last
    completed run is more than 180 s old: two missed starts plus one deadline (60 + 60 + 50 s,
    rounded up). The lease (30 s, renewed every 10 s; 1zs 2.3 item 1) then lapses within 30 s,
    and the outside page below fires. A hung or panicked monitor is never masked by a session.
- A device session waits for the device at most 20 minutes; then it ends and drops its
  unjournaled signatures. It does not cancel a `prepared` call already in flight; if that lands,
  the next pass resumes from the journal's bytes.
- **Outside the host:** the exchange pages when the custody lease has gone unrenewed for 5
  minutes. It already holds the lease state. This is the minimum this chain needs from the paging
  work (queue slice 28), and it is a condition for mainnet funding. Its test belongs to slice 28:
  `an_unrenewed_custody_lease_pages_from_outside_the_adapter_host`.

**How slice 18 becomes the daemon (H8).** The renewal task moves from the session to the process.
`Session::withdraw(self, id)` becomes a sub-task that borrows the daemon's lease handle, and
slice 18's `Device` becomes the device driver's `Signer`. `reach`
stays a one-shot command. `withdraw <id>` becomes a client of the socket. Slice 18's tests keep
their names and run through the daemon.

### D8. The target interface (H1)

This replaces spec 3b's "Interface amendment" (3b:104-123), which was never adopted, and 3a-3's
shape of the interface. Names follow the built crate where 3b and the crate differ.

**The shared types and traits** (`fbx-custody-api`):

```rust
pub enum Network {
    BitcoinRegtest, BitcoinTestnet4, BitcoinMainnet,
    EthereumAnvil,   // "ethereum-anvil", chain id 31,337
    EthereumSepolia, // "ethereum-sepolia", chain id 11,155,111
    EthereumMainnet, // "ethereum", chain id 1
}
impl Network {
    pub const fn name(self) -> &'static str;
    pub const fn chain_id(self) -> Option<u64>; // None for Bitcoin
}

pub struct BlockRef { pub hash: String, pub height: u64 } // 64 lower-case hex, no 0x, on every chain
pub struct Identity { pub network: Network, pub txid: String, pub token: Option<String>,
                      pub to: Address, pub amount: u128, pub k: u32 }
pub struct Holdings { pub cut: BlockRef, pub by_address: Vec<(Address, u128)>, pub pending: u128 }
pub struct KeyOrigin { pub fingerprint: [u8; 4], pub path: Vec<u32> } // hardened bit as in BIP 32
pub struct Gas { pub used: u64, pub effective_price: u128 }

pub enum Reservation {
    Outpoints { outpoints: Vec<Outpoint>, fee: u128 },       // sorted, each once
    Nonce { sender: Address, nonce: u64, fee_bound: u128 },  // fee_bound = gas_limit × max_fee
}
pub enum Operation { Withdrawal, Sweep { source: Address }, TopUp { sweep: String } }
pub struct Eip1559 { pub chain_id: u64, pub nonce: u64, pub max_priority_fee_per_gas: u128,
                     pub max_fee_per_gas: u128, pub gas_limit: u64, pub to: Address,
                     pub value: u128, pub data: Vec<u8> }
pub enum Unsigned { Psbt(Vec<u8>), Eip1559(Eip1559) }
pub enum SignedBytes { Psbt(Zeroizing<Vec<u8>>), Eip1559(Zeroizing<Vec<u8>>) } // memory only
pub struct Terms { pub operation: String, pub attempt: u32, pub kind: AttemptKind,
                   pub to: Address, pub amount: u128, pub reserved: Reservation,
                   pub unsigned: Unsigned }
/// Journal data: what `withdrawals` and `watch` answer. Plain data; checks only.
pub struct Authorization { pub operation: String, pub attempt: u32, pub kind: AttemptKind,
                           pub destination: Address, pub amount: u128,
                           pub inputs_or_nonce: Reservation, pub fence: i64,
                           pub position: Position, pub time: Option<UtcMicros> }
pub struct Signed { pub operation: String, pub attempt: u32, pub kind: AttemptKind,
                    pub tx: String, pub txid: String, pub reserved: Reservation,
                    pub fee: u128, pub change: Option<u32> }
pub enum Outcome { Succeeded, Reverted }
pub enum Status {
    NotSent,
    InFlight { txid: String, confirmations: u64 },
    Final { txid: String, block: BlockRef, network_fee: u128, outcome: Outcome, gas: Option<Gas> },
    Dead { spenders: Vec<Spender> },
}
pub struct Spender { pub txid: String, pub block: BlockRef, pub gas: Option<Gas> }
pub struct PlanRequest { pub operation: String, pub attempt: u32, pub of: Operation,
                         pub to: Address, pub amount: u128, pub fee_cap: u128,
                         pub next_nonce: Option<u64> }

pub trait Custody {
    fn network(&self) -> Network;
    fn address(&self, account: AccountId, index: u32) -> impl Future<Output = Result<Address, CustodyError>> + Send;
    fn validate(&self, address: &str) -> impl Future<Output = Result<bool, CustodyError>> + Send;
    fn deposits(&self, after: Option<&Cursor>) -> impl Future<Output = Result<(Vec<Deposit>, Cursor), CustodyError>> + Send;
    fn pending(&self) -> impl Future<Output = Result<Vec<Pending>, CustodyError>> + Send;
    fn in_chain(&self, block: &BlockRef) -> impl Future<Output = Result<bool, CustodyError>> + Send;
    fn final_height(&self) -> impl Future<Output = Result<BlockRef, CustodyError>> + Send;
    fn balance(&self, at: &BlockRef) -> impl Future<Output = Result<u128, CustodyError>> + Send;
    fn origin(&self, deposit: &Deposit) -> impl Future<Output = Result<Vec<Address>, CustodyError>> + Send;
    fn holdings(&self) -> impl Future<Output = Result<Holdings, CustodyError>> + Send;
    fn tip(&self) -> impl Future<Output = Result<Tip, CustodyError>> + Send;
}

pub trait CustodyWrite: Custody {
    fn plan(&self, request: &PlanRequest, live: &[Terms]) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    fn plan_bump(&self, live: &Terms, replaces: &[Signed], next: u32, fee_cap: u128) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    fn plan_cancel(&self, live: &[Terms], replaces: &[Signed], next: u32, fee_cap: u128) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    /// Rebuilds an inherited authorization's unsigned transaction over exactly its outpoints or nonce.
    fn plan_resume(&self, authorized: &Authorization, replaces: &[Signed], fee_cap: u128) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    fn payment(&self, signed: &Signed) -> Result<(Address, u128), CustodyError>;
    /// Journal bytes as data. A `Signed` can be read and watched, never posted or broadcast.
    fn restore(&self, operation: &str, attempt: u32, kind: AttemptKind, tx: &str, network_fee: u128, change: Option<u32>) -> Result<Signed, CustodyError>;
    fn relock(&self, live: &[Reservation]) -> impl Future<Output = Result<(), CustodyError>> + Send;
    fn status(&self, signed: &Signed) -> impl Future<Output = Result<Status, CustodyError>> + Send;
    fn attempts_final(&self, attempts: &[Signed]) -> impl Future<Output = Result<Vec<(u32, Status)>, CustodyError>> + Send;
    fn house(&self) -> impl Future<Output = Result<Address, CustodyError>> + Send;
    fn pays(&self, spender: &Spender, to: &Address, amount: u128) -> impl Future<Output = Result<bool, CustodyError>> + Send;
    fn spenders(&self, reserved: &Reservation) -> impl Future<Output = Result<Vec<Spender>, CustodyError>> + Send;
    /// Supplies facts for the check crate; makes no verdict.
    fn facts(&self) -> &dyn ChainFacts;
}
```

**The sealed check boundary** (a new crate, `fbx-custody-check`). Rust's privacy rules allow a
private constructor only inside the module that owns the type, so the check logic lives where the
types live:

```rust
// fbx-custody-check: owns the Bitcoin rules (rust-bitcoin), the Ethereum codec and rules.
pub struct Planned { /* private */ }   // checked before authorize
pub struct Checked { /* private */ }   // checked and bound
pub struct Verified { /* private */ }  // the signed bytes, checked again on their own
pub struct Gated { /* private */ }     // a Verified whose preparation is backed up
pub struct SignRequest<'a> { /* private: borrows a Checked's unsigned bytes and key paths */ }

/// Facts that cannot hurt when wrong: a parent is checked here by txid; the tip only affects liveness.
pub trait ChainFacts {
    fn parent(&self, txid: &str) -> Result<Vec<u8>, CustodyError>;
    fn tip_height(&self) -> Result<u64, CustodyError>;
}
pub struct Keys { /* ceremony xpubs (pilot rules) or the hot wallet's own descriptor (test rules) */ }

pub fn check_planned(terms: Terms, replaces: &[Signed], fee_cap: u128, keys: &Keys,
                     journal: &JournalFacts, facts: &dyn ChainFacts) -> Result<Planned, CheckError>;
pub fn bind_pilot(planned: Planned, authorization: &Authorization, lease: &LeaseHandle,
                  verified: &VerifiedRun) -> Result<Checked, CheckError>;
#[cfg(feature = "test-rules")]
pub fn bind_test_rules(planned: Planned, request: &RequestTerms, cap: &TestRulesCapability,
                       lease: &LeaseHandle) -> Result<Checked, CheckError>;
/// Made only after the backed-up-and-verified gate: the prepared position inside a fresh verified run.
pub fn gate(verified: Verified, prepared: &Position, run: &VerifiedRun) -> Result<Gated, CheckError>;
/// The only way to sign: keeps the Checked, asks the signer, verifies, returns Verified.
pub async fn sign(checked: Checked, signer: &impl Signer, keys: &Keys, facts: &dyn ChainFacts,
                  lease: &LeaseHandle) -> Result<Verified, CheckError>;
pub fn verify_journaled(binding: Binding<'_>, signed: &Signed, keys: &Keys,
                        facts: &dyn ChainFacts, lease: &LeaseHandle) -> Result<Verified, CheckError>;

pub trait Signer { fn sign(&self, request: &SignRequest<'_>) -> impl Future<Output = Result<SignedBytes, CustodyError>> + Send; }
pub trait Broadcaster { fn broadcast(&self, gated: &Gated, lease: &LeaseHandle) -> impl Future<Output = Result<Broadcast, CustodyError>> + Send; }
```

- The types have only `pub(crate)` constructors and derive no `Clone`, `Copy`, `Default`,
  `Serialize` or `Deserialize`. They cannot cross a restart. Each records the lease generation it
  was made under and is refused under another (D7).
- `sign` is the only signing path. It keeps the `Checked`, hands the signer a borrowed
  `SignRequest` (the unsigned bytes and the key paths the check derived), verifies what comes
  back (D4) and returns a `Verified` only then. No caller holds both halves. The device driver
  and the hot wallet both implement `Signer`.
- **Two bindings.** `bind_pilot` needs the journaled `Authorization` (D7 for an inherited one).
  `bind_test_rules` builds the binding from the journal's request terms exactly as today's
  `terms_met` uses them, because a test-rules journal never holds an authorization (the writer
  refuses one, exchange `ledgers.rs:2842-2843`; `watch` lists none, `:1406-1409`, `:5281-5283`;
  the service signs without `authorize`, custody `pass.rs:2163-2198`). `verify_journaled` takes the
  same two forms (`Binding::Pilot(&Authorization)` or `Binding::TestRules(&RequestTerms,
  &TestRulesCapability)`). Both test-rules forms require a `TestRulesCapability`, which only
  `BitcoinNode<Hot>` can create, and only after it has checked the journal's launch hash against
  its configuration and that the journal is test rules (D1). The manual adapter cannot reach it:
  the check crate's `test-rules` feature is forwarded by a `test-rules` feature of
  `fbx-custody-service`, which the service binary's build turns on; `fbx-custody-manual` depends on
  the service with `default-features = false`; the adapter's release is built with
  `-p fbx-custody-manual` only; CI runs `cargo tree -e features` on that release build graph; and
  the manual crate's `clippy.toml` lists `bind_test_rules`, `BitcoinNode::connect` and
  `connect_pilot` under `disallowed-methods`. A workspace-wide test build unifies features across
  members, which is why the check inspects the release build, not the workspace build.
- `bind_pilot` refuses unless the authorization's operation, attempt, kind, destination, amount
  and outpoints or nonce equal the planned terms, and the verified run covers its position. It
  trusts the authorization and verified run it is given: the sealed types prove the rules ran on
  these bytes against these stated facts, not that the gate passed; slice 18's
  `asks_the_device_only_after_the_authorization_is_verified` stays the guard for that.
- **The broadcast gate is a type.** `Broadcaster::broadcast` takes only a `Gated`, which only
  `gate` makes, from a `Verified`, the `prepared` answer's position and a fresh verified run that
  covers it. A session kind that forgets the gate does not compile. Slice 18's two ordering tests
  still run for every session kind (send, bump, cancel, sweep, top-up), on both rails and both
  resume paths, in the slice that adds each kind.
- `Exchange::prepared` takes only a `&Verified` and `Broadcaster::broadcast` only a `&Gated`, each
  after D7's live lease check. `restore` makes only a `Signed`, which is data. A resumed broadcast gets its
  `Verified` from `verify_journaled`, which re-runs both checks on the journal's bytes.

**Every fact the rules use, and where it comes from:**

| Fact | Trusted source |
| --- | --- |
| Destination, amount, outpoints or nonce | The journaled authorization (pilot rules) or request terms (test rules) |
| House script | Derived in the check crate from the ceremony xpub (`/0/0`) and compared with the journaled two-key `house_address`; on test rules, the hot wallet's labelled house, as today |
| Ethereum sender and its path | The journaled binding: the house at index 0, or the sweep source's `deposit_address` index; the derived address must equal it |
| Chain id and token | The journal's network and rail pins (1zr section 3; 1m section 1) |
| Input keys and paths | Derived from `Keys` |
| Input amounts | The parent transaction, from `ChainFacts`, checked by txid |
| Tip height | `ChainFacts`; a wrong tip affects only whether a lock time is final |

**Where today's `terms_met` lives after H1.** In `fbx-custody-check`'s Bitcoin rules, rewritten on
rust-bitcoin, with `sign_cancel`'s copy merged in. On test-rules journals it runs today's terms
only; D4's added checks run on pilot-rules journals. No path can skip it, because signing goes only
through `sign`.

**Two node types.** `BitcoinNode<Hot>` (from `connect` and `connect_pilot`) implements `Signer`.
`BitcoinNode<WatchOnly>` (from `connect_watch_only`) does not.

**`Pass` is split.** Its outcome legs are generic over `B: CustodyWrite`. Its new-attempt legs
take an injected signing step: the service passes its `Signer`. The daemon runs only the outcome
legs in its loop; new attempts happen in device sessions (D7).

`prepare`, `bump` and `cancel` (the old sign-without-authorization calls) leave the traits.
`CustodyError` gains `Evidence(String)`: two providers disagree, one is stale, or one names a
finalized block its own chain does not hold. It pauses the rail. The Ethereum crate maps its
`PairError` so: timeouts and unavailable answers to `Transport`, malformed answers to `Decode`,
the rest to `Evidence`. Rules carried from 3b: Bitcoin widens `u64` losslessly; Ethereum converts
256-bit values with checked arithmetic; a value above the journal's 2^126 bound is refused, never
truncated. `address(account, index: Option<u32>)`: the watch-only and Ethereum backends require
`Some(i)`, the index the adapter chose (D1), `i ≥ 1` for a seat; `BitcoinNode<Hot>` takes `None`
and keeps today's label allocation. On Bitcoin the journal's `index` field stays null (1zr).

**H1 lands in three parts, each alone.** No other custody change merges while a part is open, and
every open custody branch rebases onto it before its next push.

| Part | Holds | Behaviour |
| --- | --- | --- |
| H1a | Type widening (`u128`, `Network`, `BlockRef` shapes, `Reservation`, `Holdings`, `address(account, index)` with today's allocation for `None`); the Ethereum crate's `fbx-custody-api` dependency, error mapping and `fixtures` feature | New shapes for `Holdings` and `balance`, nothing else |
| H1b | `fbx-custody-check` with both bindings and `sign`; transaction building moved into `plan*` with `plan_resume`; `Hot` and `WatchOnly`. **Before it merges, every existing `Pass` preparation, broadcast and restore path goes through `sign` or `verify_journaled`**, proved end to end by `a_resumed_broadcast_goes_through_the_verified_boundary` and D1's regression test | Pilot-rules journals gain D4's checks and D5's fees; test-rules journals are unchanged |
| H1c | The `Pass` split | None |

**Tests H1 may change.** In the node crate, `tests/write.rs`, `tests/plan.rs` and `tests/pilot.rs`
change call shapes; a fee assertion changes only where D5's new bump and cancel fees replace the
old sums. Service, drill and manual tests change types only. Every other assertion stays.

**Order.** H1a opens only after custody PR D (#35, the ambiguous cancel; it waits on exchange PR E
and the pin move), slice 18 (`q/18`) and H4 (`q/h4-token`) have merged. Then H1a, H1b, H1c.

### D9. The listener-client calls (H2)

Each call is a method on `fbx_custody_service::Exchange`. Each route was checked on exchange main
1e088cd3 unless marked.

| Call | Route | Exchange code |
| --- | --- | --- |
| `authorize` | `POST /internal/v1/authorize` | `internal.rs:136` (client added by slice 18) |
| `rail_state` | `GET /internal/v1/rail_state` | `internal.rs:154` (client added by slice 18) |
| `sweep {rail, source, amount, client_id}` | `POST /internal/v1/sweep` | `internal.rs:160`; body `internal_protocol.rs:509` |
| `top_up {rail, destination, amount, client_id, sweep}` | `POST /internal/v1/top_up` | `internal.rs:161`; body `:546` |
| `execution_failed {id, attempt, txid, block, gas}` | `POST /internal/v1/execution_failed` | `internal.rs:143`; body `:586` |
| `funding_stop {rail, on}` | `POST /internal/v1/funding_stop` | `internal.rs:146`; body `:1560` |
| `rail_pause {rail, cause}` | `POST /internal/v1/rail_pause` | `internal.rs:153`; body `:1546` |
| `reference_price {asset}` | `GET /internal/v1/reference_price` | `internal.rs:156`, handler `:933-951`. **BTC only** (`internal_protocol.rs:1953-1969`); ETH's price comes from the two public sources (1m section 3) |
| `completed` and `paid_twice` with `gas` | existing routes | `internal.rs:138`, `:149`; `Completed.gas` at `internal_protocol.rs:1380-1399` |
| `failed` with each spender's `gas` | existing route | `internal.rs:144` (1zr section 6, S6 amendment) |
| `address` with `index`, `nonce`, `operators` | `POST /internal/v1/address` | `internal.rs:256-289` |
| `address_requests` with the next `index` | `GET /internal/v1/address_requests` | `internal.rs:410-428` |
| `watch` parsing: house operations (`kind`, `source`, `sweep`), `executions`, authorizations (with `time` after H10) | `GET /internal/v1/watch` | `internal_protocol.rs:2134-2146`, `:2216-2233`, `:2260-2262` |
| `reconcile` on the ETH asset: each unjournaled final execution's gas is a `final_unjournaled_out` entry whose `amount` is that gas (1zr check 12); no new field | `POST /internal/v1/reconcile` | `internal.rs:155`; body `:1586`, entry `:1036-1045` |
| The rail's journaled bindings | **H10** | — |
| `recovered`, `recovered_executed` | **Not on main.** PR E (H6); client in custody PR D | — |

### D10. The Ethereum reader pins the chain, and a wrong pin cannot ship quietly

**Decision.** Two providers agreeing with each other is not enough: two endpoints of the wrong
chain agree. The paired reader takes an expected chain id and genesis hash from the journal's
network, and refuses to start, and pauses, unless both providers return exactly those.

| Network | Chain id | Genesis hash |
| --- | --- | --- |
| `ethereum` | 1 | `0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3` |
| `ethereum-sepolia` | 11,155,111 | `0x25a5cc106eea7138acab33231d7160d69cb777ee0c2c553fcddf5138993e6dd9` |
| `ethereum-anvil` | 31,337 | Read by the harness from its own anvil process at start, not through the two endpoints under test or the fault proxy |

**Provenance.** The two hashes above are from general knowledge; one reviewer's recall agrees,
which is still not a measurement. Slice 20 records each pin with three independent sources: the
owner's two providers and a third that is not a provider (a local client's built-in genesis or
the client's published source). For each source it records the command and the answer.

**An offline test.** Slice 20 adds a test that rebuilds each genesis header from the chain's
published genesis definition (its fields and their source written in the test), RLP-encodes it,
and checks its Keccak-256 against the pin. A typo cannot match any header.

**A mismatch is a stop.** If the providers answer something else, the reader stops and reports.
That is never a reason to change the pin. A pin changes only with a new three-source record and a
review.

**When it runs.** At start, on every reconnect, every minute with the token checks, before the
device is asked for a send, and again before its broadcast.

**Supersedes.** 3b:29 gains "and equal the pinned values".

### D11. The test token is H4's Tether-shaped token

**Decision.** The token is `contracts/UsdtShapedToken.sol` from the H4 branch (`q/h4-token`,
8e8ee26); `TestUsdt.sol` stays for the capped public mint (`mint_stops_at_the_cap`). Names below
are the branch's; if its PR changes them, the PR's names hold.

| Behaviour (H4 test) | Why our code needs it |
| --- | --- |
| `transfer` and `transferFrom` return nothing (`a_no_return_transfer_is_read_as_a_transfer`, `a_caller_expecting_a_bool_reverts_against_it`) | Tether's do not; code that decodes a `bool` fails on mainnet only |
| Six decimals and the standard `Transfer` log (`a_transfer_log_has_the_standard_shape_and_six_decimals`) | The evidence rule reads that log |
| Every control reads off at start (`a_fresh_token_reads_every_control_off`) | The token check's baseline |
| `basisPointsRate` and `maximumFee`; a fee sends a second `Transfer` to the owner first (`a_fee_on_transfer_credits_what_arrived`, `a_transfer_fee_stops_at_its_cap`) | The check stops sends on a non-zero fee; an extra log makes a receipt uncertain |
| `paused`, `pause()`; a paused token reverts with gas used (`a_paused_token_reverts_with_gas_used`) | A revert books as a failed execution, not a payment |
| `isBlackListed`, `getBlackListStatus`; a blacklisted sender reverts (`a_blacklisted_sender_reverts`) | The check must find any controlled address on the list |
| `destroyBlackFunds` zeroes a balance with no `Transfer` log (`a_blacklisted_address_funds_can_be_destroyed`); `issue` and `redeem` also emit none | A balance change with no log must make reconciliation and the evidence rule uncertain, not silently agree |
| `deprecated`, `upgradedAddress`; a deprecated token forwards (`a_deprecated_token_is_detected`, `a_deprecated_token_forwards_to_its_upgrade`, `a_deprecated_token_without_an_upgrade_reverts`) | Logs would come from another contract; the check stops sends |
| Only the owner switches the controls (`only_the_owner_switches_the_controls`) | The test's own integrity |

The H4 branch also edits 3b's build-or-buy and tests tables; this spec's 3b edits touch other
paragraphs, so the two merge without overlap. Deploying and pinning on Sepolia needs the owner's
Sepolia ETH.

**Supersedes.** 3b:63's "Test contracts expose equivalent controls" now names this contract.

### D12. The records are plan 1zr's

3b's records table (3b:85-100) was a request to the exchange. Plan 1zr section 4 is what the
exchange built, and it wins: one id space for withdrawals and house operations (no `operation`
field), `client_id` on house requests, no `destination` or `token` on `sweep_requested`, `gas
{used, effective_price}` on outcomes, and no ETH-rail binding.

### D13. What the owner compares against: never the adapter's screen

**Binding an address: a machine check first.** At the ceremony the production device is
connected once to the operator machine, and the account xpubs (Bitcoin and Ethereum) are exported
there directly, never through the adapter host. From then on `fbx-operator` derives the address
of every `deposit_address` and `house_address` body itself (Ethereum at the body's `index`;
Bitcoin by searching the descriptor's range) and refuses to sign a body whose address it did not
derive (H11). A hostile adapter host can then not slip in a look-alike address.

**H11's trust anchor.** Each operator machine receives the xpubs, fingerprints and Bitcoin
descriptor parameters straight from the device at the ceremony and keeps them in an
operator-controlled file outside any repository (`~/.config/fbx-operator/ceremony-keys.json`,
readable only by the operator's user). The SHA-256 of that file's canonical form is written on the
printed ceremony card, and `fbx-operator` prints it at every signing; the owner compares it with
the card and signs nothing on a mismatch. Replacing the file needs both operators to repeat the
device comparison and write a new card. The Bitcoin search is bounded to the journaled count plus
20. One operator machine's refusal already blocks a forged body, since the writer needs both
signatures.

**Then the owner's eye.** The owner compares the address the device shows for its path with the
address in the body `fbx-operator` prints (`describe`) before it signs (exchange
`crates/fbx-operator/src/main.rs:112-113`). He compares **every character group**, as the device
shows them in groups, not only the start and the end: an attacker can grind an address whose ends
match. If any group differs, he signs nothing. The adapter host's screen is never the reference.

**Where the operator tool runs.** `fbx-operator` and the ssh-agent that holds the operator keys
(`main.rs:110-125` signs through the agent) run only on the operator's own machine. They never
run on the adapter host, and the agent is never forwarded to it.

**The ceremony card.** At the ceremony the owner writes a printed card: the Bitcoin and Ethereum
house addresses and every bound seat address, each with its path, each checked group by group on
the device and against the body `fbx-operator` derived. He keeps it with his operator device. A new seat binding adds a line,
checked the same way.

**Signing.** What the owner checks the device's screen against:

| Operation | Reference |
| --- | --- |
| Withdrawal | His own wallet's address, which is an active owner-inventory address |
| Sweep | The card: the token transfer's destination is the house |
| Top-up | The card: the destination is that seat's address |
| Cancel | The card: Bitcoin pays only the house (a device may show it as change and show only the fee); Ethereum is a zero-value send from the sender to itself |
| Bump | The same as the attempt it replaces, with a higher fee |
| Owner wallet (`owner_wallet_added`) | Not derivable from the dedicated seed: the owner makes the body himself on the operator machine and compares every group with his own wallet app's screen |

**Reason.** A hostile adapter host can show the true address on its own screen and hand the
operators a body with another one. The device and the operator tool are the two places the host
cannot write to.

**Supersedes.** Round 1's D2 sentence "the owner compares it with the adapter's".

### D14. What the device shows is tested, and a display proof chooses the device

- **In CI.** H3, slice 19 and slice 22 assert the emulator's screen text (Trezor's debug link or
  Speculos' screen API) for every kind: send (destination, amount, fee), bump, cancel, sweep and
  top-up.
- **Mainnet display, without mainnet.** A chain-id-1 Tether transfer is signed on the emulator and
  never broadcast. The test asserts the screen shows `USDT`, the amount and the recipient.
- **On the physical device, at the ceremony.** The owner signs, on the production device, three
  transactions that cannot be mined, and confirms the screen shows destination, amount and fee:
  - a Bitcoin send spending an output of a made-up parent transaction that spends no real coin,
    so the outpoint can never exist on chain, with a house change output, so the record also shows
    how the device presents change;
  - an ETH transfer and a chain-id-1 Tether transfer at nonce `current + 2^32`, which the account
    cannot reach.
  The bytes are discarded in memory and never broadcast. The record says what the screen showed.
- **Blind signing is off** on the production device.
- **Firmware and token data are pinned.** The production device runs the same firmware version
  as the emulator image CI pins. After any firmware update, the ceremony display proof is repeated
  before the next mainnet signature, and the owner never updates while an attempt is live. The
  vendor's signed token data that makes Tether show in clear (Trezor's external definitions,
  Ledger's ERC-20 descriptor) is supplied by the tool, pinned and hashed like the tool itself.
- **The owner's refusal rule.** On a mainnet journal he refuses any screen that shows an unknown
  token, blind-sign data, a non-default-sighash warning, or a destination that is neither on the
  card nor an owner-inventory address.
- **Rehearsal.** The Sepolia test token appears as raw contract data. That is accepted for
  rehearsal only, because the emulator test and the ceremony prove the mainnet display.
- **The owner's selection criterion** (owner decision 1): a vendor is chosen only after a physical
  device of that model passes the ceremony display proof above, refuses or warns on any sighash
  but `ALL` (H3 records which), lets CI read its emulator's screen, and signs from D15's paths.

### D15. The exchange's keys are on a dedicated seed and dedicated devices

**Decision.** A new BIP-39 seed used for nothing else, on a device used for nothing else. Not a
passphrase wallet on the owner's personal device: anyone who types the passphrase into a personal
wallet app opens the exchange's wallet there, and the device would still be plugged into personal
use every day. Account paths are not the defaults either: Bitcoin `m/84'/C/1'`, Ethereum
`m/44'/60'/1'/0/<i>`. That is defence in depth: a personal app opened on that seed by mistake
shows account 0, which is empty. H3 confirms the device signs from account 1 without a warning;
if it warns, account 0 of the dedicated seed is used and the record says why.

**Reason.** On default accounts, the owner's everyday wallet apps would show exchange coins as his
balance, could spend them, and could take a house nonce, which pauses the rail.

**Devices.**

| Device | Seed | Use |
| --- | --- | --- |
| Production | The dedicated seed | Every mainnet signature; the ceremony display proof |
| Recovery | Uninitialized, same model, sealed | Loaded from the seed words only for a real recovery |
| Test | A test seed | H3 on hardware, testnet4 and Sepolia rehearsals, and the recovery-signer rehearsal |

**What the owner does.** Buys three devices of the chosen model. Makes the dedicated seed on the
production device and writes it down as D17 says. Never opens that device in a personal wallet
app. Turns blind signing off. Checks at the ceremony that no owner-inventory address derives from
the dedicated seed.

### D16. Recorded, not changed: the deposit identity's `k`

A deposit's identity is `(network, txid, token, to, amount, k)`, where `k` counts identical
transfers earlier in the same transaction (custody spec 3:104; exchange 1c:83). This is by design.
One rule serves both chains. A Bitcoin txid fixes its outputs, so on Bitcoin `k` and the output
index name the same transfers. On Ethereum a log's position can change when a transaction is
re-executed in another block after a reorganisation, and the identity must survive that. An audit
suggested the output index instead. Its concern is real but small: with `k`, an identity's meaning
depends on the other transfers in its transaction, and a person cannot read it straight off a
block explorer, so a cross-check with outside tools must count again. The pilot keeps `k`.

### D17. The backup model (proposed; owner decision 6)

Under Variant M no private key exists off the hardware wallet. The proposal:

| What | Where | Why |
| --- | --- | --- |
| The dedicated seed's words | Two copies, on paper or steel, in two separate places the owner controls; or SLIP-39 shares (2 of 3) if the device supports them | One fire or theft does not lose the only copy |
| The account xpubs, fingerprints and descriptors with their birth `timestamp`, the journaled address list, the ceremony card's content | `age`-encrypted to two `age` keys, in S3 (versioned, Object Lock) and on one offline device, as 1m section 7 has it | No secret, but private: the xpubs link every address |

**The drill**, before funding and whenever the descriptor range grows: import the descriptors with
their timestamps into a fresh watch-only wallet on a fresh node; check every journaled address
derives the same and the wallet sees the same coins; sign a transaction that cannot be mined (D14)
on the **production** device. The recovery signer (seed words into a second device) is rehearsed
once, on the test seed and the test device, never with the production seed. Once a quarter the
owner opens each `age` key and sees that both seed copies are where he left them, without typing
them anywhere.

**What it changes in 1m, once approved.** The threat row "Lost wallet keys" (1m section 6) becomes:
stops it — the device plus two seed copies in separate places; left — losing the device and both
copies together, or a copy stolen, which loses up to the holdings. Done-when 19 becomes: "the
public backups restore to a fresh node's watch-only wallet that derives every journaled address
and sees the same coins, and the production device signs a transaction that cannot be mined".
These 1m edits wait for the owner's approval; until then 1m section 7 only points here.

## 3. The hidden work

| ID | Work | Repo | Owner input |
| --- | --- | --- | --- |
| H1a, H1b, H1c | The target API (D8), in three parts, each landing alone, after PR D, slice 18 and H4 | custody | — |
| H2 | The listener calls (D9), without the recovery calls (PR D's) | custody | — |
| H3 | Device spike: pinned HWI and vendor emulator harness with a readable screen; which tool meets D4's requirement; sighash behaviour; account-1 paths | custody | Vendor choice |
| H4 | Tether-shaped test token (D11); Sepolia deploy and pin | custody | Sepolia ETH |
| H5 | The codec (D4), in `fbx-custody-check`: encode, decode, signing hash, txid, sender recovery; raw broadcast to both providers; paired reads of nonce, balance, code, logs, receipts, fee history and gas estimate | custody | — |
| H6 | The recovery routes (D6), plan 1zzc PR E | exchange | — |
| H7 | This spec and its pointers | both | — |
| H8 | The daemon and lease topology (D7) | custody | — |
| H9 | Mainnet Bitcoin fees (D5); device xpub export with an on-screen address check (D1, D2, D13) | custody | A test device |
| H10 | Exchange, class B: `time` on each `watch` authorization, `null` where the writer holds none, never a default (the writer's `attempt_age` answers 0 then, `ledgers.rs:4080-4085`); `pilot_rules` in `GET journal`; a custody read of the rail's journaled `deposit_address` and `house_address` bindings | exchange | — |
| H11 | Exchange, class B: `fbx-operator` takes the ceremony's account xpubs, derives the address of every `deposit_address` and `house_address` body, and refuses a body whose address it did not derive (D13) | exchange | The xpub export at the ceremony |
| #503 | Exchange, class A: the writer, replay and `check/journal_lines.py` refuse a Bitcoin preparation whose witness shape, scriptSigs, version, sequences, lock time or sighash byte break D4's rules (exchange issue #503). Plants: a `SIGHASH_NONE` witness, a three-item witness, a non-empty scriptSig, a legacy transaction, another sequence | exchange | — |

## 4. Order

| Step | Starts after | May run beside |
| --- | --- | --- |
| H7, H3, H4, H6, H10, H11, #503 | now | slice 18 and each other |
| PR D (#35) | H6 merged and custody's exchange pin moved | slice 18, H4 |
| H1a | PR D, slice 18 and H4 merged; H7 | nothing in custody |
| H1b | H1a | nothing in custody |
| H1c | H1b | nothing in custody |
| H2 | H1a | Built beside H1b and H1c; merges only while no H1 part is open |
| H8 | H1c, H10 | H2 |
| H9 | H1b, H3 | H2, H8 |
| H5 | H1b | 19, 20 |
| 19 | H1c, H2, H3, H8, H9, H10 | 20, H5 |
| 19b (Bitcoin recovery) | 19, H6 merged and pinned | 20, 21 |
| 20 | H1c, H2, H3, H4, H8, H9, H10 | 19, H5 |
| 21 | 20, H5 | 19 |
| 22 | 21, H3, H4, H5 | — |
| 23 | 22, H6 merged and pinned, queue slices 14 and 17 | — |
| 24 | 19, 23 | — |
| The first kept rehearsal journal | #503 merged and in the release | — |
| Mainnet funding | 24, #503 (before gate G5), H11, the outside dead-man page (slice 28), the ceremony display proof (D14), owner decisions 1 to 7 | — |

- H2 and H8 may run together: H2 is the listener client (`fbx-custody-service/src/lib.rs`), H8 is
  the manual crate.
- 19, 20 and H5 may run together if H5 puts its code in new files (`codec.rs`, `reads.rs`) and 20
  owns `providers.rs` (D10) and `contract.rs`. 19 touches the node crate and the manual crate's
  Bitcoin module. 19 and 20 share only the manual crate's command dispatch; the second to land
  rebases.

## 5. Each slice's acceptance

Test names are outcomes. "Brief" tests are carried from the slice brief; the rest are what the
hidden work and this spec add. Every test fails without its slice's code.

| Slice | From the brief | Added here |
| --- | --- | --- |
| 18 (building) | `the_adapter_host_reaches_the_custody_listener`, `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes`, `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast`, `asks_the_device_only_after_the_authorization_is_verified`, `broadcasts_only_after_the_preparation_is_verified`, `never_writes_signed_bytes_to_disk` | `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` (in spec 5, prose only in the brief) |
| H1a | — | `an_ethereum_network_name_and_chain_id_match_its_rails`, `a_nonce_reservation_round_trips_through_terms_and_signed`, `a_final_status_carries_its_outcome_and_actual_fee`, `an_amount_above_the_journal_bound_is_refused_never_truncated` |
| H1b | — | `a_psbt_asking_for_a_non_default_sighash_is_refused_before_signing`, `an_unsigned_transaction_with_another_lock_time_or_sequence_is_refused`, `an_input_amount_is_read_from_its_checked_parent_transaction`, `a_parent_output_that_is_not_p2wpkh_of_the_derived_key_is_refused`, `a_foreign_global_xpub_is_refused`, `a_reservation_that_disagrees_with_the_unsigned_transaction_is_refused`, `a_fee_over_the_cap_is_refused_before_authorization`, `a_cancel_after_a_bump_fits_under_the_cap`, `a_p2tr_destination_is_sized_and_its_bump_relays`, `a_replacement_floor_counts_a_prepared_attempt_with_no_broadcast_record`, `checked_and_verified_cannot_be_built_outside_the_check_crate` (compile-fail), `a_checked_value_cannot_be_used_twice` (compile-fail), `a_checked_value_for_another_withdrawal_is_refused`, `a_checked_value_from_an_earlier_lease_generation_is_refused`, `the_pilots_service_still_signs_bumps_and_rebroadcasts_as_before`, `a_resumed_broadcast_goes_through_the_verified_boundary`, `the_manual_adapter_builds_without_the_test_rules_feature` (on the release build graph), `the_test_rules_forms_need_a_capability_only_the_hot_node_creates` (compile-fail and recovery), `a_broadcast_without_the_gate_does_not_compile` (compile-fail), `the_live_lease_check_matches_room_and_never_drops_on_a_due_renewal`, `a_house_script_not_derived_from_the_ceremony_xpub_is_refused`, `an_ethereum_sender_other_than_its_journaled_binding_is_refused`, `signed_bytes_that_break_a_rule_are_refused_even_when_signatures_verify`, `a_resumed_broadcast_is_rechecked_before_it_leaves_the_host` |
| H1c | — | The service's existing suites, unchanged, through the split `Pass` |
| H2 | — | `a_sweep_and_its_top_up_are_journaled_through_the_listener`, `a_failed_execution_is_journaled_with_its_gas`, `a_funding_stop_and_a_rail_pause_are_journaled_and_repeat_safely`, `the_reference_price_is_read_with_its_age`, `an_ethereum_completion_carries_its_gas`, `a_signed_seat_address_carries_its_index_nonce_and_both_signatures`, `watch_lists_house_operations_and_failed_executions` |
| H3 | — | A spike record: the pinned tool, emulator image and hashes; for each of D4's eight requirements, pass or fail with the command and output; the emulator screen text per kind; the device's answer to a non-`ALL` sighash; account-1 paths |
| H4 | `mint_stops_at_the_cap` (kept) | The branch's thirteen tests (D11) |
| H5 | — | `an_eip1559_transaction_round_trips_through_the_codec`, `the_signing_hash_and_txid_match_anvil`, `the_recovered_sender_is_the_signing_address`, `the_exchange_writer_takes_every_transaction_the_codec_makes`, `a_raw_broadcast_goes_to_both_providers_and_a_mixed_answer_is_unknown`, `nonce_balance_code_and_fee_reads_need_both_providers` |
| H8 | slice 18's tests, through the daemon | `one_process_holds_the_lease_and_runs_the_monitor`, `killing_a_device_session_leaves_the_monitor_running`, `a_lost_lease_ends_every_task_and_the_process_exits_to_restart`, `only_one_device_session_runs_at_a_time`, `a_client_with_another_uid_is_refused_by_the_socket`, `a_second_daemon_cannot_take_the_socket`, `every_start_pages_with_the_token_it_took`, `a_restart_resumes_the_same_terms_under_a_higher_token`, `an_inherited_authorization_older_than_45_minutes_is_not_signed`, `an_inherited_cancel_or_house_operation_resumes_at_any_age`, `a_restart_resumes_a_prepared_attempt_after_rechecking_its_signatures`, `an_inherited_send_with_no_time_is_not_resumed`, `a_bitcoin_authorization_resumes_over_exactly_its_outpoints`, `a_hung_monitor_during_a_device_session_trips_the_watchdog_and_stops_renewal`, `a_panicked_monitor_is_not_masked_by_a_renewing_session`, `a_device_session_ends_after_twenty_minutes`, `a_broadcast_delayed_past_a_lease_loss_is_not_sent`, `a_monitor_run_that_reports_a_fault_counts_as_completed`, `an_hour_long_outage_of_one_ethereum_provider_does_not_drop_the_lease`, `a_slow_healthy_run_during_a_device_session_keeps_the_lease`, `a_monitor_run_cut_by_its_deadline_pages_and_pauses_unfinished_rails`, `a_hung_first_run_stops_renewal_and_exits_at_ten_minutes`, `a_slow_successful_first_run_keeps_the_lease_and_then_sends_ready` |
| H9 | — | `a_mainnet_fee_rate_comes_from_the_node_estimate_and_an_estimator_error_refuses`, `the_device_xpub_derives_the_address_the_device_shows` |
| H10 | — | Exchange: `watch_authorizations_carry_their_time`, `an_authorization_with_no_time_answers_null_not_zero`, `a_four_key_rehearsal_launch_is_refused` (the rehearsal twin of `a_four_key_pilot_rules_launch_is_refused`), `the_journal_read_says_whether_pilot_rules_hold`, `the_bindings_read_lists_every_journaled_address_with_its_account` |
| H11 | — | Exchange: `the_operator_tool_refuses_a_binding_whose_address_it_did_not_derive`, `the_operator_tool_derives_the_ethereum_address_at_the_bodys_index`, `bitcoin_house_and_seat_bindings_are_derived_within_the_bounded_range`, `a_substituted_keys_file_prints_a_hash_that_differs_from_the_card` |
| #503 | — | Exchange: the five plants of section 3 refused by the writer, replay and the line checker, each after its valid control |
| 19 | `refuses_an_unsigned_transaction_with_an_extra_output_or_wrong_calldata`, `a_signed_transaction_with_other_terms_or_a_fee_above_the_cap_is_refused_before_posting`, `the_recovery_signer_from_seed_words_signs_a_cancel` | `a_watch_only_wallet_with_private_keys_or_encryption_is_refused`, `a_watch_only_wallet_with_any_other_descriptor_is_refused`, `the_house_must_derive_from_the_device_descriptor`, `a_restored_wallet_hands_out_no_journaled_address`, `a_journaled_address_outside_the_descriptor_stops_the_start`, `the_automated_service_refuses_a_mainnet_or_pilot_rules_journal`, `an_old_test_rules_journal_answer_without_the_flag_still_starts`, `an_old_pilot_rules_journal_answer_without_the_flag_is_refused`, `a_malformed_journal_answer_is_refused`, `connect_pilot_refuses_a_mainnet_journal`, `connect_pilot_still_serves_a_test_rules_journal`, `a_signature_with_a_sighash_other_than_all_is_refused_before_posting`, `the_adapter_finalizes_and_the_node_sees_no_signature_before_the_backup_gate`, `change_pays_only_the_journaled_house`, `a_seat_address_is_bound_only_after_device_display_and_two_signatures`, `a_widened_range_is_imported_with_timestamp_now`, `a_rehearsal_transaction_uses_the_network_chain_id_and_rail_token` (`tb`, `bcrt`), `signs_a_bitcoin_bump_and_cancel_on_the_device`, `the_emulator_screen_shows_destination_amount_and_fee_for_each_kind`, `a_mined_bitcoin_withdrawal_is_completed_by_the_daemon_at_six_confirmations`, `a_removed_completion_is_reopened_by_the_daemon` |
| 19b | — | `a_mined_expired_bitcoin_attempt_is_recorded_with_its_completion_in_one_call` |
| 20 | `addresses_survive_concurrency_and_restore`, `wrong_chain_or_contract_cannot_start`, `provider_pin_matches_spec_1m`, `unsafe_token_state_stops_sends` | `two_agreeing_providers_on_the_wrong_chain_cannot_start`, `each_genesis_pin_matches_its_rebuilt_header`, `the_chain_is_checked_before_the_device_and_before_broadcast`, `the_adapter_links_no_mnemonic_parser` (the `cargo tree` check), `the_eth_rail_takes_no_deposit_address`, `account_index_zero_and_gaps_are_refused` (3b, 7d) |
| 21 | `deposit_waits_for_finality`, `identical_transfers_keep_their_identities`, `failed_or_incomplete_receipts_do_not_advance_the_cursor`, `reorg_removes_and_recredits_deposit`, `eth_funding_requires_owner_top_level_transfer`, `internal_transfers_are_not_funding` | From 3b: `ethereum_origin_and_holdings`, `missing_history_stops_the_scan`, `balances_include_all_controlled_addresses_at_the_cut`, `block_balance_matches_transfer_log_sum`, `receipts_logs_and_balances_need_both_providers`. New: `a_balance_change_with_no_log_is_uncertain` |
| 22 | `top_up_formula_and_cap`, `one_live_operation_per_sender`, `unexplained_nonce_stops_sends`, `replacement_preserves_nonce_and_cancel_self_sends`, `signs_a_bitcoin_and_an_ethereum_cancel` | `top_up_then_sweep_preserves_principal` (3b), `authorization_precedes_signing` (3b), `uncertain_broadcast_keeps_the_hold` (3b), `a_rehearsal_transaction_uses_the_network_chain_id_and_rail_token` (Ethereum), `an_unsigned_ethereum_transaction_is_checked_before_the_device`, `signed_bytes_decode_to_the_authorized_terms_and_sender`, `a_top_up_that_leaves_no_withdrawal_and_cancel_reserve_is_refused`, `a_top_up_over_the_source_cap_is_never_requested`, `a_repeated_top_up_request_reuses_its_client_id`, `sweep_and_top_up_client_ids_never_collide`, `a_sweep_bump_beyond_the_seat_balance_waits_for_a_top_up`, `a_gas_estimate_above_the_limit_refuses_the_plan`, `an_attempt_at_the_highest_planned_fee_can_still_be_cancelled`, `f_max_over_the_budget_stops_the_start`, `the_emulator_screen_shows_each_ethereum_kind`, `a_mainnet_tether_transfer_shows_usdt_amount_and_recipient_on_the_emulator` |
| 23 | `token_payment_requires_chain_evidence`, `reverted_transfer_is_not_payment`, `uncertain_receipt_requires_resolution`, `reorg_reopens_and_recompletes`, `reconciliation_accounts_for_unjournaled_gas`, `restart_rebroadcasts_only_backed_up_bytes` | From 3b: `failed_execution_records_actual_fee`, `every_execution_charges_actual_gas_once`, `nonce_conflict_is_dead_only_when_final`, `reorg_reverses_nonce_failure`, `paid_twice_survives_reorgs`. New: `a_fee_log_makes_a_receipt_uncertain`, `a_mined_expired_ethereum_attempt_is_recorded_with_its_completion_in_one_call`, `a_mined_reverted_unprepared_attempt_is_recorded_with_its_failed_execution` |
| 24 | none named; the brief's outcomes become: | `a_one_unit_surplus_or_shortage_pauses_and_pages_for_each_asset`, `holdings_over_100_dollars_or_unpriced_stop_funding_and_lift_only_below_90_with_fresh_prices`, `the_btc_explorer_divergence_lag_stall_and_pruning_checks_pause`, `killing_the_device_session_leaves_the_watch_running`, `a_second_lease_holder_cannot_silently_displace_monitoring`, `a_clean_later_reading_does_not_resume_a_paused_rail`, `the_daily_report_lists_liabilities_and_holdings` |

### What is proven offline, and what needs the owner

| Slice | Offline (CI) | Needs the owner |
| --- | --- | --- |
| 18 | regtest, the pinned exchange, a software signer | The route from his small host to the listener |
| H1a to H1c, H2, H8, H10, H11, #503 | regtest, anvil, the pinned exchange, the line checker | — |
| H3 | Vendor emulators | The vendor choice; one physical device to repeat the record |
| H4 | anvil, pinned solc | Sepolia ETH for the deploy |
| H5 | anvil, the fault proxy, the pinned exchange | — |
| H9 | regtest `estimatesmartfee` with mined fee history; the emulator's xpub | The device's xpub at the ceremony |
| 19, 19b | Emulator on regtest | Test device on a synced testnet4 node |
| 20 | Emulator, anvil, fault proxy, the offline genesis test | Two Sepolia endpoints (his provider keys exist); a read-only mainnet pin check |
| 21 | anvil reorgs and truncated history | Sepolia: a test USDT deposit and ETH house funding |
| 22 | Emulator on anvil, including the chain-id-1 display test | Test device on Sepolia; a fee spike is simulated only |
| 23 | anvil block replacement | Sepolia: a replacement and a cancel |
| 24 | regtest, anvil, a fake price source and explorer behind the fault proxy | Two price sources and two explorers; the small host |
| Mainnet funding | — | The ceremony (D13 to D15, D17): production device, card, display proof |

## 6. Build or buy

From the specs (S) or general knowledge (G); no network was used.

| Option | What it gives | Use |
| --- | --- | --- |
| HWI (Bitcoin Core's Hardware Wallet Interface) | `signtx` on a PSBT, `getxpub`, `displayaddress`, `--emulators`; the interface Core's `-signer` uses (S: 1zs:2299, spec 5). Bitcoin only (G) | **Bitcoin signer**, per H3 |
| Bitcoin Core's external signer (`-signer`) | Core calls HWI itself (S) | Not used: the node would reach the device and the checks would leave the adapter |
| rust-bitcoin's PSBT, sighash and finalizer types | Decoding, BIP 143 sighash, signature checks and P2WPKH finalizing in our process (G); the crate is already a dependency | **Used** for D4 |
| Trezor emulator | Trezor firmware's emulator, headless, with a debug link that reads the screen and presses confirm; HWI's own tests use it (S: spec 5; G) | Candidate for H3 |
| Ledger Speculos | Ledger's emulator, with a screen API (S: 1zs:2260; G) | Candidate for H3 |
| `cast mktx --ledger` / `--trezor` (Foundry) | Builds and signs a transaction without broadcasting (S: 1zs:2300). Foundry 1.9.0 is pinned (S: 3b:196). Whether it takes every field without a provider is not known (G) | Candidate **tool** for H3; never the builder of the bytes |
| Vendor client libraries (`trezorlib`, Ledger's Ethereum app clients) | Direct device calls, including EIP-1559 signing and address display (G) | Candidates for H3 |
| Alloy (`alloy-consensus`, `alloy-signer-ledger`, `alloy-signer-trezor`) | Typed EIP-1559 and device signers (G) | Not used: fails this workspace's audit, 163 crates (S: 3b:129) |
| `alloy-rlp` alone | RLP, one new crate (S: 3b:129) | **Used** by the codec |
| ethers-rs | Unmaintained in favour of Alloy (S: 3b:129) | Not used |
| The exchange's `fbx_journal::ethereum_transaction` | A hand-written EIP-1559 parser with sender recovery (S) | Not linked: it is the independent second decoder |
| systemd `WatchdogSec`, `KillMode` | Liveness and child cleanup (G) | **Used** (D7) |

## 7. Decisions for the owner, and the overseer's answers

### Owner decisions

1. **Device vendor.** Chosen only after a physical device of that model passes D14's ceremony
   display proof, H3 records its answer to a non-`ALL` sighash, CI can read its emulator's screen,
   it signs from D15's paths, and its signed token data for Tether can be pinned (D14).
   Recommended: Trezor, if it passes: its emulator is open source and headless, and HWI's own tests
   use it. Ledger can pass too: the test token is used only on the test device, whose blind
   signing may be on, but its clear Tether display needs the tool to supply Ledger's signed ERC-20
   descriptor. Cost of waiting: slices 19, 20 and 22 cannot finish.
2. **A dedicated seed, three devices and the account-1 paths** (D15): production, recovery
   (sealed) and test; Bitcoin `m/84'/C/1'` and Ethereum `m/44'/60'/1'/0/<i>`. Recommended: yes.
   Until he decides, exchange 1m and 1zr name the account level only as a conditional pointer. Cost of no: the owner's personal apps can spend exchange coins and take house
   nonces.
3. **The top-up cap.** Confirm 1zr's open question 3: 10^16 wei, as a format constant, per sweep
   and per source address (D5). Recommended: yes. Cost of no: a format change before launch.
4. **The test token's display on Sepolia.** Accept raw contract data for rehearsal only, on the
   basis of the emulator's chain-id-1 test and the ceremony proof (D14). Recommended: yes. Cost of
   no: no device rehearsal of a token transfer.
5. **The Bitcoin fee cap** (D5), at most one bump. Highest send rate, in sat/vB:

   | Cap | 1 input, P2WPKH destination | 1 input, P2TR destination | 2 inputs, P2WPKH | 2 inputs, P2TR |
   | --- | --- | --- | --- | --- |
   | 5,000 sat (today, 1m section 4) | 33 | 30 | 22 | 20 |
   | 10,000 sat | 69 | 63 | 45 | 43 |

   D5 shows the arithmetic and the bump and cancel ceilings. In practice (general knowledge, not a
   measurement): 5,000 sat works in calm fee markets and strands withdrawals, safely, during
   multi-day spikes; a transaction broadcast near the ceiling has about 1 sat/vB of bump room; the
   certification withdrawal may need two inputs. Recommended: keep 5,000 for the certification
   profile, whose BTC fee allowance is 20,000 sat (1m section 3), and decide again before phase
   2. Cost of raising it: more of the fee allowance per transaction.
6. **The backup model** (D17): two separate seed copies (or SLIP-39 2 of 3), public backups in
   `age`, the drill signing on the production device, and the recovery signer rehearsed on the
   test seed only. Recommended: approve. Then 1m's threat row and done-when 19 change as D17 says.
7. **Inputs and places.** Where the Bitcoin node runs (recommended: the custody host, as spec 1p
   has it; the adapter trusts it only as D1 says); a synced testnet4 node; Sepolia ETH; two price
   sources and two explorers; the small adapter host; the printed card; blind signing off. A
   restore on a fresh pruned node needs the descriptors' original birth timestamps, which D17's
   backup keeps.

### The overseer's answers (round 1)

1. `time` on `watch` authorizations: yes, as H10, and slice 19 depends on it (D7).
2. Bitcoin's recovery test: slice 19b, after PR E merges (D6).
3. No shared codec crate (D4).
4. Briefs are corrected from section 9 before slice 19 starts.

5. The writer-and-replay witness and sighash check: yes, as exchange issue #503, before G5 and
   before the first kept rehearsal journal (D4, section 4).

### Still open, for the overseer

None.

## 8. Edits to other specs

| Spec | Edit | Round |
| --- | --- | --- |
| custody 3b, status | Amended by this spec; this spec wins | 1 |
| custody 3b:15 | Variant M keeps no seed on a server (D2) | 1 |
| custody 3b:19 | The binding is on the USDT rail only (D3) | 1 |
| custody 3b:29 | Chain id and genesis equal the pins (D10) | 1 |
| custody 3b:57 | The caps and terms are D5's | 1, 2 |
| custody 3b:63 | The test token is H4's (D11) | 1, 2 |
| custody 3b:83 | Plan 1zr's records win (D12) | 1 |
| custody 3b:104 | The interface amendment is not adopted; D8 replaces it | 1 |
| custody 3b:217 | The owner confirms 1zr's cap | 1 |
| custody 3a-3, status | Points to D1, D7 and D8; no longer says spec 6 adopts 3b's amendment | 1, 2 |
| exchange 1m:212-213 | The top-up formula (D5) | 1 |
| exchange 1m:262-266 | The stranded seat ETH is counted by the next top-up (D5) | 2 |
| exchange 1m section 4, "Bitcoin wallet" | Variant M per D1; every pilot-rules journal | 1, 2 |
| exchange 1m section 4, "Ethereum keys" | Device xpub (D2); the account level is now a pointer conditional on owner decision 2 (D15) | 1, 2, 3 |
| exchange 1m section 4, the certification profile's rails | The gating runs are the manual adapter's (D1) | 2 |
| exchange 1m section 7 | Round 1's backup rewrite reverted to a pointer to D17, pending the owner | 1, 2 |
| exchange 1m build or buy, "Ethereum signing" | Custody's codec (D4) | 2 |
| exchange 1m done-when 18 | The wallet rule depends on the variant (D1) | 2 |
| exchange 1zr:97-98 | The account level may move only if the owner approves D15 (owner decision 2) | 2, 3 |
| exchange 1zs:135 | The adapter's own codec, not Alloy (D4) | 1 |
| exchange 1zs:403 | One lease-holding process (D7) | 1 |
| exchange 1zs:2300 | The tool is chosen by the H3 spike against D4 | 1 |

## 9. Brief corrections

| Slice | The brief says | What is right |
| --- | --- | --- |
| 18 | Reuse the backed-up-preparation check at `pass.rs:2039` | `pass.rs:2322-2345` (`broadcast`, points 6 to 8) |
| 18 | The 50-minute rule in prose only | Name `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` (spec 5) |
| 18 | A one-shot process | Becomes a sub-task of the daemon in H8 (D7); the brief stands for slice 18 itself |
| 19 | Depends: 18 | 18, H1, H2, H3, H8, H9, H10 |
| 19 | Spec: 1m sections 2, 4-5 | Add this spec, D1, D4, D5, D13, D14. 1m's encrypted-wallet rule does not apply |
| 19 | (not in the brief) | `connect_pilot` keeps serving test-rules journals on testnet4, where the deployed pilot runs it; only mainnet is refused (D1) |
| 19 | Before device approval and after signing verify ... | D4's full list, in the adapter with rust-bitcoin: sighash `ALL` only, lock time, sequences, parent transactions, signatures against BIP 143; finalize in the adapter |
| 19 | Accept: three named tests | Add section 5's row 19 tests, including outcomes posted by the daemon and Bitcoin bump and cancel |
| 19 | Prove-on: the recovery case | Bitcoin recovery is slice 19b, after PR E |
| 20 | Depends: 16, 18 | 16, 18, H1, H2, H3, H4, H8, H9, H10 |
| 20 | Verify chain ID, genesis | Against the pins with provenance and the offline header test (D10) |
| 20 | Spec: 3b "Keys and addresses" | This spec, D2, D3, D13, D15: device xpub on a dedicated seed; no ETH-rail binding; the owner compares with the operator tool and the card |
| 21 | Depends: 20 | 20 and H5 |
| 21 | Use checked wei-width amounts; the common identity uses `u64` at `lib.rs:120` | After H1 the shared identity is `u128`; the check is at the RPC boundary only |
| 22 | Depends: 18, 21 | 18, 21, H3, H4, H5 |
| 22 | Estimate the actual call, reserve `gasLimit × maxFeePerGas` | Fixed gas limits; the estimate is a check; send `F ≤ F_max × 100/121`, replacements up to `F_max`; per-sweep and per-source caps; deterministic client ids (D5) |
| 22 | Hardware-sign with the device | The adapter builds and checks the bytes before and after; the tool is per H3 (D4); screens asserted (D14) |
| 22 | Accept: five named tests | Add section 5's row 22 tests |
| 23 | Depends: 14, 17, 22 | 14, 17, 22 and H6 merged and pinned |
| 23 | No recovery route | `recovered` and `recovered_executed` (D6); client calls from PR D |
| 24 | Depends: 19, 23 | 19, 23 and H8 |
| 24 | Funding-stop route at `internal.rs:145` | `internal.rs:146` |
| 24 | No named tests | Name them as in section 5 |
| #503 | (no brief yet) | It applies to pilot-rules journals only, in `bitcoin_terms`. Its tests commit regenerates the mainnet and pilot-eth Bitcoin preparations with real low-S signatures ending in 0x01 (the mainnet vector's today carries a dummy 71-byte signature ending in 0xa6), and every snapshot fixture that embeds those bytes, the encoding-4 mainnet fixtures included. The vectors change to fit the rule, never the rule to fit the vectors |
| 24 | Show that a second lease holder cannot silently displace monitoring | Also the outside page when the lease goes unrenewed (D7), from slice 28 |

### Where a builder would otherwise guess

| Question | Answer |
| --- | --- |
| Does the check run before or after `authorize`? | Both: `check_planned` before, so nothing is stranded; `bind_pilot` after, against the journaled authorization; `sign` verifies after the device (D4, D8) |
| How is an inherited Bitcoin authorization re-signed? | `plan_resume`, funded over exactly the authorized outpoints with `add_inputs` false; never `plan` (D7, D8) |
| Where do bump and cancel PSBTs get parent transactions and key paths? | The adapter inserts them for every PSBT: parents from `gettransaction`, checked by txid; paths from its own derivation; an output path only for the house (D1) |
| Who chooses a Bitcoin seat's index? | The adapter, from H10's bindings read; it passes the index to `address(account, index)`; the journal's Bitcoin `index` stays null (D1, D8) |
| Which timestamp widens the descriptor's range? | `"now"`. The original birth timestamp is only for a restore that imports before the initial sync passes the birth block (D1) |
| What do `plan_bump` and `plan_cancel` know about earlier fees? | They take the prepared attempts (`replaces: &[Signed]`); the floor is the highest prepared fee, broadcast record or not (D5) |
| Which key path does the device sign with? | The one in the `SignRequest`, derived by the check; the device driver takes no path argument (D4, D8) |
| Can a `Checked` or `Verified` be built, cloned or saved? | No: crate-private constructors, no `Clone` or serde, consumed by value; a restart re-runs both checks (D8) |
| Does a device session keep the daemon "alive"? | No. Only a completed monitor run feeds the watchdog and allows renewal (D7) |
| How does the automated service sign on a test-rules journal? | Through `bind_test_rules` and `sign`, exactly as today's terms; no authorization exists there (D1, D8) |
| What if `GET journal` has no `pilot_rules`? | Decide from `deposit_day` in the limits; refuse if that cannot decide; never read absence as false (D1) |
| What is a completed monitor run? | One that returns within its 50 s deadline, whatever its verdict (D7) |

## 10. Review round 1: findings and answers

Codex (`codex-spec-r1.txt`) and Opus (`opus-spec-r1.md`), both REWORK. Each finding was checked
against the code before it was answered. Later drafts split `check_unsigned` into `check_planned`, the bindings and `sign`
(round 2, below).

| Finding | Answer |
| --- | --- |
| Codex P1: H1 had no pre-sign check; `terms_met` runs before signing today | Fixed in D4 and D8: `check_unsigned` before, `verify_signed` after, a `Checked` type so no path skips it |
| Codex P2: a restored watch-only wallet can reissue a bound address | Fixed in D1: one exact descriptor, allocation by the adapter past every journaled index, duplicates refused before display; H10's bindings read; tests in row 19 |
| Codex P2: the per-source top-up cap was missing | Fixed in D5: both caps, open and reopened records, and what the adapter asks when the formula passes the cap |
| Opus P1-1: no sighash, lock-time or sequence check; a hostile relay steals inputs | Fixed in D4: every check listed, run in the adapter with rust-bitcoin, again before a resumed broadcast; writer layer as overseer question 5 |
| Opus P1-2: the owner compared against the adapter's own screen | Fixed in D13: the operator tool's printed body and the ceremony card; references for each kind |
| Opus P2-1: no place for the pre-sign check; H1 not buildable as "no behaviour" | Fixed in D8: `check_unsigned`; building moves into `plan*`; the tests H1 may change are listed |
| Opus P2-2: fee cap checked after authorization | Fixed in D5 and D8: `fee_cap` in `PlanRequest` and the plan calls |
| Opus P2-3: nothing records Bitcoin outcomes; H1 needed a `Signer` in the loop | Fixed in D7 and D8: the daemon runs `Pass`'s outcome legs over `CustodyWrite`; tests in row 19 |
| Opus P2-4: refusing inherited authorizations contradicts 1zs 2.4 | Fixed in D7 with H10: resume under a higher token; no age limit for cancels and house operations |
| Opus P2-5: bump and cancel fees summed; no cancel fits after a bump | Fixed in D5: one bump, cancel headroom, fees against what a mempool can hold; worked numbers; owner decision 5. Changed from the suggestion: the floor is our highest broadcast fee, not only what our node's mempool shows, since other mempools may hold the bump |
| Opus P2-6: an attempt at `F_max` cannot be replaced; reserve short | Fixed in D5: sends at `F_max × 100/121`, replacements up to `F_max`; reserve arithmetic shown |
| Opus P2-7: `finalizepsbt` puts the signature on the node before the gate | Fixed in D4: finalize in the adapter; where the node runs and what it is trusted for in D1 |
| Opus P2-8: default accounts collide with the owner's wallet apps | Fixed in D15: dedicated seed, account 1, three devices |
| Opus P2-9: gating evidence could come from the hot wallet | Fixed in D1: every pilot-rules journal uses the device path; the service refuses them; the gating runs count only from the adapter |
| Opus P2-10: no device-screen tests | Fixed in D14: emulator screens per kind, a chain-id-1 Tether display test, the ceremony proof, the selection criterion |
| Opus P2-11: the 1m section 7 edit changed the backup rule | Fixed: reverted to a pointer; the model is D17, owner decision 6 |
| Opus P2-12: nothing pages when the owner's host is down | Fixed in D7: the exchange pages on an unrenewed lease; slice 28; a mainnet funding condition |
| Opus P3-1: D11 did not match the H4 branch | Fixed in D11: the branch's contract and test names; no-log balance changes are uncertain |
| Opus P3-2: `bip39` is a normal dependency | Fixed in D2: a `fixtures` feature and a `cargo tree` check |
| Opus P3-3: descriptor check too loose; untested | Fixed in D1 and row 19 |
| Opus P3-4: estimator fallback and selection | Fixed in D5: an error refuses; chosen by the journal's network |
| Opus P3-5: socket and process rules thin | Fixed in D7 |
| Opus P3-6: pins' provenance; anvil's source; when the check runs | Fixed in D10 |
| Opus P3-7: the F policy, client ids, reserve and one-live-operation rules | Fixed in D5 |
| Opus P3-8: duplicated reservation data; device output; `Signer` typing; new shapes are behaviour | Fixed in D8 |
| Opus P3-9: reconcile wording; BTC-only price; owner of the recovery calls | Fixed in D9 and D6 |
| Opus P3-10: "H1 lands alone" against branches in flight | Fixed in D8 and section 4: PR D, slice 18 and H4 merge first |
| Opus P3-11: sections 4 and 9 disagreed; Bitcoin bump and cancel in 22 | Fixed in section 4 and row 19 |
| Opus P3-12: the 3a-3 pointer contradicted 3b | Fixed in the 3a-3 status pointer |
| Opus P3-13: stale 1m text | Fixed where it contradicts this spec: done-when 18, build-or-buy "Ethereum signing", the stranded-ETH sentence; the SSM row and the threat row wait for owner decision 6 |
| Opus P3-14: owner inputs understated | Fixed in owner decisions 2 and 7 |
| Opus P3-15: weak tests | Fixed: the socket test checks a peer's uid, plus tests for the start page, `F_max` and the chain check before sends |

### Round 2

Codex (`codex-spec-r2.txt`) and Opus (`opus-spec-r2.md`), both REWORK; both found the round 1
findings closed if built as written. Each new finding was checked against the code first.

| Finding | Answer |
| --- | --- |
| Codex P2-1: sizes assumed a P2WPKH destination; a P2TR bump can fail to relay | Fixed in D5: sizes from the real outputs with a conservative signed weight; table for both destination types and two inputs, recomputed (same figures as the reviewers) |
| Codex P2-2: a device session masked a dead monitor | Fixed in D7: only monitor runs feed the watchdog and allow renewal; tests in row H8 |
| Codex P2-3: `Checked` not implementable; not bound to the authorization | Fixed in D8: the sealed `fbx-custody-check` crate, `Planned` → `bind` → `Checked` → `Verified`, bound to the authorization, lease token and verified position, consumed by value; tests in row H1b |
| Opus P2-1: "`connect_pilot` regtest only" stops the live testnet4 pilot | Fixed in D1: `connect_pilot` refuses only mainnet; the service binary refuses pilot-rules journals; test renamed. Verified at `service.env.j2:11` and `main.rs:126-129` |
| Opus P2-2: `Checked` needs a public constructor; nothing forces `verify_signed` | Fixed in D8: as Codex P2-3; `prepared` and `Broadcaster` take only `Verified`; `restore` makes data only |
| Opus P2-3: a partial address comparison admits a vanity address | Fixed in D13: every group; `fbx-operator` derives the address itself (H11); it never runs on the adapter host |
| Opus P3-1: no fixed-outpoint call to resume a Bitcoin authorization | Fixed: `plan_resume` (D7, D8) |
| Opus P3-2: check before or after `authorize` | Fixed in D4: before, then `bind` after |
| Opus P3-3: `verify_journaled` took `Terms` | Fixed in D8: it takes the `Authorization` from `watch`; parents from `gettransaction`, checked by txid |
| Opus P3-4: PSBT parents and key paths | Fixed in D1: the adapter inserts them for every PSBT |
| Opus P3-5: the key path passed outside `Checked` | Fixed in D4 and D8 |
| Opus P3-6: `address(None)` against adapter allocation | Fixed in D1 and D8: the adapter passes the index |
| Opus P3-7: widening with the original timestamp on a pruned node | Fixed in D1: `"now"`; the original only for a restore before the sync passes it |
| Opus P3-8: the floor from broadcast records only; `plan_cancel` lacked fees; destination size | Fixed in D5 and D8 |
| Opus P3-9: sweep bump and cancel had no seat bound | Fixed in D5 |
| Opus P3-10: client ids could collide | Fixed in D5: the lowest bit names the kind |
| Opus P3-11: D14 proved one firmware and an honest tool; no owner rule | Fixed in D14: firmware pinned and the proof repeated after updates; signed token data pinned; the owner's refusal rule; house change in the Bitcoin proof |
| Opus P3-12: watchdog off during sessions; sessions unbounded | Fixed in D7: 20-minute sessions; watchdog stays on the monitor |
| Opus P3-13: H10's `time` can be missing | Fixed in section 3 and D7: `null`, never a default; no resume without it |
| Opus P3-14: the account level changed before the owner decided | Fixed: owner decision 2 names the paths; 1m and 1zr carry a conditional pointer |
| Opus P3-15: H1 too large to freeze custody | Fixed in D8: H1a, H1b, H1c, each alone |
| Opus P3-16: the reason against Ledger was wrong; the relay fee default; the owner's child-spend rule | Fixed in owner decision 1, D5 (1 sat/vB kept as a deliberate choice, labelled general knowledge) and D5's owner rule |
| Opus section 3 and Codex: the writer's witness and sighash check | Adopted as exchange issue #503, a prerequisite of the first kept rehearsal journal and of mainnet funding (D4, section 4) |
| Opus section 1f: plan at the ceiling while it covers two base-fee rises | Not adopted: optional, and one rule is simpler for the pilot (D5) |

### Round 3

Codex (`codex-spec-r3.txt`) and Opus (`opus-spec-r3.md`), both REWORK, narrowly; Opus found no P1.
Each finding was checked against the code first.

| Finding | Answer |
| --- | --- |
| Codex 1: the backend supplied the house script | Fixed in D8: derived from the ceremony xpub and compared with the journaled house; the trusted-source table covers the Ethereum sender, chain id, token and nonce; `ChainFacts` keeps only parents and the tip |
| Codex 2: signing consumed the value verification needs | Fixed in D8: one `sign` function keeps the `Checked` and returns `Verified` |
| Codex 3: inherited authorizations could not bind; a kept `Verified` could broadcast after lease loss | Fixed in D7 and D8: the inherited fence is recorded, liveness comes from the current `watch` and verified run; live lease checks before `prepared` and before the node broadcast; lease generations invalidate old values; the residual window is stated |
| Codex 4: an old `GET journal` could read as "not pilot rules" | Fixed in D1 as decided: the flag when present, else `deposit_day`, else refuse; three old-answer tests in row 19 |
| Codex 5: H11 had no trust anchor | Fixed in D13: the operator-controlled file, received from the device, its hash on the card and printed at every signing, a two-operator replacement; tests in row H11 |
| Codex 6: H1b could leave old `Pass` paths | Fixed in D8: H1b migrates every preparation, broadcast and restore path before it merges; H1a keeps today's allocation for `None` |
| Codex note: the table is not the rule; a slow run could stop renewal | Fixed in D5 (both replacement rules on actual sizes and fees) and D7 (the 50 s deadline, 180 s margin, chunked scans, first-run allowance) |
| Opus P2-1: H1b stops the live pilot's withdrawals | Fixed in D1 and D8: the invariant and its regression test; `bind_test_rules` behind a feature the manual crate cannot enable; test-rules journals keep `FEE_RATE` and today's bump cadence |
| Opus P2-2: no rule when the exchange predates H10 | Fixed in D1, as Codex 4 |
| Opus P2-3: "completed monitor run" undefined | Fixed in D7: completed means returned within the deadline, whatever the verdict; tests for a provider outage and a slow run |
| Opus P3-1: house script from the node; Ethereum sender from the plan | Fixed in D8's trusted-source table |
| Opus P3-2: `bind` trusts what it is told | Stated in D8; slice 18's ordering tests stay the guard |
| Opus P3-3: a `Verified` alone does not permit a broadcast | Stated in D8, with slice 18's test as the guard; no new type |
| Opus P3-4: where H11's xpubs live | Fixed in D13 |
| Opus P3-5: owner wallets are not derivable | Fixed in D13's table |
| Opus P3-6: what the 20-minute limit covers | Fixed in D7: it bounds waiting for the device, not a `prepared` call in flight |

### Round 4

Codex (`codex-spec-r4.txt`) and Opus (`opus-spec-r4.md`, final round: no P1, round 3 closed).

| Finding | Answer |
| --- | --- |
| Opus P2-1: "a renewal under 10 s ago" changes the live pilot | Fixed in D7: the check is time left at least the call's bound, today's `room()`; on failure wait for the next renewal; the D1 regression test gains a pass over 10 s before `prepared` |
| Opus P2-2: a run cut by its deadline could look healthy | Fixed in D7: it counts for liveness but pages and pauses every rail whose checks did not finish; test in row H8 |
| Codex 3 and Opus note 3: start-up deadline undefined | Fixed in D7: one bounded start-up state, 10 minutes from lease acquisition, one extension, `READY=1` after the first run, exit on a miss; tests in row H8 |
| Codex 1: absent `deposit_day` may not mean test rules | Kept as decided; justification corrected in D1: the writer refuses a four-key pilot-rules launch (`ledgers.rs:1623-1676`, `a_four_key_pilot_rules_launch_is_refused`); only `with_pilot_rules` does not require it; the trust limit stated; a rehearsal twin test in row H10 |
| Codex 2 and Opus note 1: the test-rules boundary not sealed | Fixed in D8: a `TestRulesCapability` on both test-rules forms, made only by the hot node after checking the journal; the Cargo, release-build and clippy rules; why the workspace build is not what is checked |
| Opus note 4: the broadcast gate rested on one test | Fixed in D8: `Gated`; the ordering tests run for every session kind, rail and resume path |
| Opus note 2: #503 and the vectors | Fixed in section 9's #503 row |
| Opus note 5: the fee table | No change needed |
