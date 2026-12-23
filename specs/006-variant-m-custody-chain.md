# Spec 6: the Variant M custody chain (slices 19 to 24)

Status: plan, draft 1, 2026-12-23. Class A (custody, keys, money). Spec only: nothing here is
built. It is the single source of truth for queue slices 19 to 24 and the hidden work H1 to H9
that fbx-custody issue #37 found. Where it differs from custody specs 3a-3 and 3b, or from
fbx-exchange specs 1m and 1zs, this spec wins, and each of those carries a pointer here. Facts
about code are read at fbx-custody `origin/main` fd0ad79, the slice 18 branch `q/18` (a16ebcd)
and fbx-exchange `origin/main` 1e088cd3, unless a line says otherwise. Nothing was compiled or run.

The first real-money phase is **Variant M** (exchange plan 1zs section 1, owner decision 1 of
2026-12-04): one human owner signs every withdrawal, sweep, top-up and cancel on a hardware
wallet. An operator-run adapter, `fbx-custody-manual`, holds the custody lease and posts to the
exchange's custody listener. There is no automated signing and no seed on any server. Several
specs were written before that decision and still describe automated custody. This spec settles
each place where they disagree, so no builder has to guess.

**Summary for the owner.**
- **Keys.** Bitcoin and Ethereum keys stay on your hardware wallet. The servers hold only public
  keys. Every address is checked on the device's screen before both operator keys sign it.
- **Two things wait on you:** the device vendor (and one physical test device), and a few
  testnet inputs (section 7, owner questions).
- **The cost.** About 33 to 40 agent-days for slices 19 to 24 with the hidden work, against about
  22 the six briefs implied (issue #37). The order is in section 4.

## 1. Today's code

Each row was read, not assumed. Custody lines are at fd0ad79 unless marked `q/18`.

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
| `plan` funds a PSBT with `walletcreatefundedpsbt`, change to the house, at a constant fee rate | `crates/fbx-custody-node/src/write.rs:850-887` |
| The fee rate is the constant 2 sat/vB | `crates/fbx-custody-node/src/write.rs:17` (`FEE_RATE`) |
| Signing is the node wallet's own `walletprocesspsbt` with `sign` true, then `finalizepsbt` | `crates/fbx-custody-node/src/write.rs:318-338` |
| The service's 10 s and 5 s signing bounds | `crates/fbx-custody-service/src/pass.rs:32-36` (`SIGN_LEFT`, `SIGN_BOUND`) |
| The backed-up-preparation gate (points 6 to 8) before a broadcast | `crates/fbx-custody-service/src/pass.rs:2322-2345` (`broadcast`) |
| The listener client has no `authorize`, `rail_state`, `sweep`, `top_up`, `execution_failed`, `funding_stop`, `rail_pause` or `reference_price` call on main | `crates/fbx-custody-service/src/lib.rs:768-2202` (every `/internal/v1/` path it calls) |
| Slice 18 adds `authorize` and `rail_state` to that client | `q/18:crates/fbx-custody-service/src/lib.rs:2320-2360` |
| Slice 18's adapter is one-shot: `reach` or `withdraw <id>`, then exit | `q/18:crates/fbx-custody-manual/src/main.rs:41-107` |
| Slice 18's `Device::sign(terms, fee_cap: u64) -> Signed` is Bitcoin-shaped | `q/18:crates/fbx-custody-manual/src/session.rs:35-47` |
| The Ethereum crate does not depend on `fbx-custody-api` | `crates/fbx-custody-ethereum/Cargo.toml:12-20` |
| It sends only through an unlocked node account (`eth_sendTransaction`) and calls only at `latest` | `crates/fbx-custody-ethereum/src/lib.rs:275-285` |
| `account_xpub` takes a mnemonic; `derive_address` already derives from an `Xpub` alone | `crates/fbx-custody-ethereum/src/lib.rs:324-356`, `:363-375` |
| The paired reader's startup checks that the two providers **agree** on chain id and block 0; it pins no expected value | `crates/fbx-custody-ethereum/src/providers.rs:191-202`, `:372-376` |
| The paired finality reader | `crates/fbx-custody-ethereum/src/providers.rs:330-337` |
| The test token's `transfer` returns `bool`; it has no fee, pause, deprecation or blacklist | `contracts/TestUsdt.sol:12-50` |
| Exchange custody routes, including `sweep`, `top_up`, `execution_failed`, `funding_stop`, `rail_pause`, `rail_state`, `reference_price` | fbx-exchange `crates/fbx-api/src/internal.rs:132-164` |
| Exchange signed address: `index`, `nonce`, `operators`, all three or none; `address_requests` answers the next index | fbx-exchange `crates/fbx-api/src/internal.rs:256-289`, `:426-428` |
| Exchange `watch` names house operations by `kind`, failed executions, and authorizations without a time | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:2134-2146`, `:2216-2233`, `:2260-2262` |
| Exchange `GET journal` answers `mainnet` | fbx-exchange `crates/fbx-api/src/internal_protocol.rs:1928-1950` |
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

Each decision gives its reason and the lines it supersedes. "Owner" marks a choice that needs
Rahul; those are in section 7 instead.

### D1. Bitcoin is a watch-only descriptor wallet and a hardware signer, through PSBTs

**Decision.** For Variant M the node holds a watch-only descriptor wallet: public, ranged
descriptors of the device's account key (`wpkh([fingerprint/84h/0h/0h]xpub/0/*)` on mainnet; coin
type `1h` on testnet4 and regtest), imported by the operators at the ceremony. The node never
holds a private key and has nothing to unlock. `plan` keeps building the funded PSBT
(`walletcreatefundedpsbt`, change to the journaled house address). The node then adds key
origins (`walletprocesspsbt` with `sign` false and `bip32derivs` true). The device signs the
PSBT. The adapter finalizes it on the node (`finalizepsbt`) and checks the result (1zs 2.3 item 4).

**What changes in the backend.** A new constructor, `BitcoinNode::connect_watch_only(rpc,
journal, keys)`, used only by `fbx-custody-manual`. Against today's `connect_pilot` checks:

| Today's check (`lib.rs`) | Under `connect_watch_only` |
| --- | --- |
| Chain per journal (`:603-605`) | Kept |
| Block filter index (`:606-612`) | Kept |
| A missing wallet is refused, none created (`:621-627`) | Kept |
| A legacy wallet is refused (`:637-642`) | Kept |
| An **unencrypted** wallet is refused (`:643-648`) | **Inverted.** Refuse a wallet with private keys enabled (`getwalletinfo.private_keys_enabled` true) and refuse an encrypted one (`unlocked_until` present). A watch-only wallet has nothing to encrypt |
| Lock and confirm after opening (`:649-652`), the passphrase and `UNLOCK_SECONDS` | **Removed.** Nothing is ever unlocked |
| — | **New.** Every active descriptor (`listdescriptors`, public form) names the configured device fingerprint and account xpub, and no other key |
| — | **New.** The address labelled `house` derives from those descriptors and is the rail's journaled, two-key `house_address` |
| Wallet born after the pruned blocks (`:662`) | Kept |

The fee rate stops being a constant on mainnet (H9): the node's `estimatesmartfee` for 6 blocks
in conservative mode, never below `FEE_RATE`, and refused before the device is asked when the
whole fee passes 5,000 sat (1m section 4). Regtest keeps `FEE_RATE`.

**How a mainnet journal selects the variant.** The journal does not, and cannot: a mainnet
journal gains no key after its launch (1zr section 2), and the variant is about where keys live,
which replay cannot see. The binary selects it. A mainnet journal is served only by
`fbx-custody-manual` with `connect_watch_only`. `fbx-custody-service` reads `mainnet` from
`GET journal` (exchange `internal_protocol.rs:1941`) and refuses to start when it is true, and
`connect_pilot` refuses `Journal::Mainnet`. The encrypted hot wallet stays for the automated
service on test journals, rehearsal journals included. A later amendment may lift the refusal.

**Reason.** 1zs section 1: no spending key on any server. An encrypted hot wallet is a spending
key on a server. Bitcoin Core's own external-signer design is exactly this split (watch-only
wallet, PSBT, HWI).

**Supersedes.** 1m section 4 "Bitcoin wallet" (1m:311-317) for Variant M; it now applies to the
automated variant only. Brief 19's "watch-only" was right.

### D2. Ethereum keys never touch a server

**Decision.** The adapter holds the account extended public key at `m/44'/60'/0'/0`, exported
from the device once at the ceremony, with its fingerprint. It derives every address by public
derivation (`derive_address`, which exists). Index 0 is the house, as today. Before an address
is journaled, the device shows the address for its path, the owner compares it with the
adapter's, and only then do both operators sign the `deposit_address` (or the `house_address`).
Signing is on the device only. `account_xpub(mnemonic)` stays for anvil fixtures and is never
called by the adapter; a test fails if the adapter binary links a mnemonic parser.

**Reason.** 1zs section 1, and 1zr's "both operators sign every seat address after the owner has
seen the address on the device's screen" (1zr:158-162). The xpub links all seat addresses; it is
kept on the adapter host and in the `age` backups, never in the journal (1zr open question 2).

**Supersedes.** 3b:15 (seed in SSM, local signing) and 1m:318-321 ("One BIP-39 seed in SSM").
Their text now applies to the automated variant.

### D3. Deposit addresses are bound on the USDT rail only

**Decision.** One `deposit_address` per seat per Ethereum network, on the `USDT/*` rail, with
`index`, `nonce` and both operators' signatures. The `ETH/*` rail takes none. ETH is house gas
only. A top-up's destination is checked against the USDT binding. The house has two
`house_address` records at index 0, one per rail.

**Reason.** The exchange refuses the ETH binding today and will keep doing so (1zr:150-153). The
exchange is the journal writer, so its format wins.

**Supersedes.** 3b:19 ("Both rails' `deposit_address` records bind that address").

### D4. Ethereum transactions are encoded and checked by our own codec; a device signs them

**Decision.** One approach. The adapter builds every unsigned EIP-1559 (type 2) transaction
itself, with every field explicit: chain id, nonce, max priority fee, max fee, gas limit, `to`,
value, data, and an empty access list. It encodes with a short codec written here (RLP through
`alloy-rlp` 0.3.17, Keccak-256 through `sha3`, as 3b:129 measured). The device signs. The adapter
then decodes the signed bytes with the same codec and refuses them unless the unsigned part is
byte for byte the one it built and the recovered sender is the operation's sender. The exchange
writer decodes the same bytes again with its own parser and recovers the signer at `prepared`
(1zr check 5a; exchange `transaction.rs:215-261`). That is the independent second decoder.

**The device tool's requirement.** The tool that drives the device is chosen **per the H3
spike**, which is running now. Whatever it is, it must:

1. Sign a type 2 transaction from exactly the fields the adapter gives, filling none from a
   provider and changing none.
2. Sign from `m/44'/60'/0'/0/<i>` for index 0 and any seat index.
3. Hand back the signed bytes, or y-parity, `r` and `s`, to the adapter's memory (standard output
   or a library call). It writes no file and never broadcasts. It needs no RPC URL.
4. Take nothing secret on its command line or in its environment.
5. Show on the device the destination, the amount and the maximum fee. For mainnet Tether it
   shows the token amount and destination in clear. For the test token it shows at least the
   contract and the data; the adapter shows its decoded terms beside it (owner question 3).
6. Drive the vendor's emulator headless in CI, with the confirmation pressed by the test, through
   the same code path the physical device uses.
7. Export the account xpub and show an address for a path.
8. Be pinned by version and SHA-256, as `check/anvil.sh` pins Foundry.

The same holds for Bitcoin with HWI's `signtx` (PSBT on standard input, spec 5), `getxpub` and
`displayaddress`.

**Reason, on the specs' own criteria.** Few dependencies: Alloy failed this workspace's audit
(3b:129, `paste`, RUSTSEC-2024-0436) and brings 163 crates; `alloy-rlp` adds one crate (`bytes`).
Bytes the adapter can check before and after the device: only bytes the adapter built can be
compared byte for byte; a tool that builds its own transaction from arguments (`cast mktx`) leaves
the adapter decoding someone else's choices. An emulator in CI: the codec is pure and runs
anywhere; the tool's emulator path is what H3 measures.

**Supersedes.** 1zs:135 ("Alloy for Ethereum"), 1zs:2300 (`cast mktx` as the choice; it becomes
one candidate for the H3 tool), and 1m:320-321 ("Alloy's primitives and RLP"). 3b:129 stands.

### D5. One top-up formula

**Decision.** For a sweep of seat address `s`:

- `G_token` = 90,000 gas, the gas limit of every token transfer (a sweep or a USDT withdrawal).
  `G_eth` = 21,000, the gas limit of a top-up and of a cancel. These are 1m section 3's numbers.
  The planner also asks both providers for `eth_estimateGas` of the actual call and refuses to
  plan when either answer is above the gas limit. The estimate is a check, not the limit.
- `F` is the max fee per gas of the sweep. It is at most `F_max`.
- `B = G_token × F`, the sweep's fee bound.
- `S` = the seat's final ETH balance at the agreed cut.
- **Top-up = max(0, ceil(3 × B / 2) − S)**, in wei. Zero means no top-up.
- The sweep is then planned with a fee bound at most the seat's final balance. If fees rose past
  `F`, the sweep waits or a second top-up of the same sweep follows.

Limits on a top-up, all checked before authorization:

| Limit | Value | Set where |
| --- | --- | --- |
| Top-ups of one sweep, summed | 10^16 wei (0.01 ETH) | Exchange format constant (1zr check 2), checked by the writer and replay; the adapter checks it first |
| `F_max` | The adapter's launch setting. It must satisfy `267,000 × F_max ≤` the committed ETH budget. For the certification profile's 0.003 ETH that is 11,235,955,056 wei (`python3 -c "print(3*10**15//267000)"`) | Adapter configuration; the start refuses a value that fails the inequality |
| House reserve | After a top-up, its value and its own gas, the house's final ETH must still cover one withdrawal and one cancel, `111,000 × F_max` | Adapter planner (1m section 3's per-sender reserve) |
| Profile budget | The committed funding (1m section 3) | The preflight |

The gas-limit constants and the 3/2 factor live in the new planner module
(`crates/fbx-custody-ethereum/src/plan.rs`). The cap constant mirrors the exchange's.

**Reason.** 1m section 3 (2026-12-13) is the newest and most exact text, and its formula
is this one with `S` = 0. The `− S` term from 3b:57 and brief 22 makes an already funded seat
cost nothing. 3b's separate "launch-configured per-top-up cap, default 0.01 ETH" duplicated the
format constant and is dropped.

**Supersedes.** 3b:57 (the launch-configured cap), 3b:217 (the owner approving that cap), and
1m:212-213 ("1.5 times the sweep's estimated fee", now the formula above). Brief 22's "estimate
the actual call" becomes a check against the fixed limit.

### D6. R1x and recovery use the exchange's two recovery routes

**Decision.** A mined attempt that the journal holds no preparation for is recorded by:

- `POST /internal/v1/recovered`: form (a), the preparation with its final completion in one
  writer transaction. On Ethereum it carries the receipt gas. This covers 1zs R1x (an expired
  attempt mined while the rail is paused) and plan 1zzc's recovery from `ambiguous`.
- `POST /internal/v1/recovered_executed`: form (b), Ethereum only, the preparation with its final
  `attempt_execution_failed`.

Neither is on exchange main 1e088cd3 (`internal.rs:132-164`). Both are specified in plan 1zzc
section 15 (exchange commit 9acd5aa1) and are being built as PR E (H6). Slice 23 uses both; slice
19 uses `recovered` for Bitcoin. Neither slice's recovery test starts before PR E merges and
custody's exchange pin moves to it.

**Reason.** 1zs:191-199: R1x bytes enter the journal only with their final inclusion, in one
writer call. Brief 23 left this out.

### D7. One long-running adapter daemon holds the lease and runs the monitor

**Decision.**

- `fbx-custody-manual run` is one process with a fresh holder id per start (1zs 2.3 item 1). It
  takes the lease and renews every 10 s from one renewal task, for the life of the process.
- The same process runs the **unattended monitor** every minute: provider and node checks, token
  checks, the deposit feed and cursor, reconciliation, holdings and the funding stop, explorer
  checks, pages for an expired attempt at 30 and 60 minutes, and the stale-backup stop. Every one
  of these writes is fenced, so the writer of them must be the lease holder. That is why monitor
  and signer are one process.
- A **device session** is a sub-task of the daemon. Operator commands (`withdraw <id>`,
  `cancel <id>`, `bump <id>`, `sweep`, `top-up`, `bind <account> <rail>`, `recover`) are thin
  clients of a local Unix socket the daemon owns (mode 0600, owner only). At most one device
  session runs at a time. The device is attached only during a session (1zs owner ruling 2).
- **Killing a client** ends its session: the daemon drops every unjournaled signature of it. The
  monitor keeps running.
- **Lease loss** (a renewal refused, failed, late, or answered with another token): the daemon
  drops every unjournaled signature, stops every task, pages `lease_lost`, and exits with slice
  18's "start again" code. systemd restarts it. The new process is a new holder, so the token
  rises and the writer's fence refuses anything the old one might still send.
- **No silent displacement.** The exchange refuses another holder while the lease is live (409
  `held`). A takeover is possible only after 30 s without renewal. The daemon pages on every
  start (the token it took) and every loss. systemd's watchdog (`WatchdogSec`) restarts and pages
  a daemon whose monitor misses two runs.
- **After a restart** the daemon resumes a prepared attempt from the journal's bytes (spec 5, gate
  8). It cannot resume an authorization an earlier process made, because `watch` gives no
  authorization time (exchange `internal_protocol.rs:2216-2233`); it pages and the operator
  cancels (1zs 2.4). Overseer question 1 asks whether to add that time.

**How slice 18 becomes the daemon (H8).** The renewal task moves from the session to the process.
`Session::withdraw(self, id)` becomes a sub-task that borrows the daemon's lease handle and
returns when the attempt is broadcast or refused. `reach` stays a one-shot command. `withdraw
<id>` becomes a client of the socket. Slice 18's tests keep their names and run through the
daemon.

**Supersedes.** Nothing in another spec says otherwise. 1zs:403 gains a sentence that names this
topology.

### D8. The interface amendment, written out (H1)

**Decision.** This is the target API. It replaces spec 3b's "Interface amendment" (3b:104-123),
which was never adopted, and spec 3a-3's shape of the interface. Names follow the built crate
where 3b and the crate differ.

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
pub struct KeyOrigin { pub fingerprint: [u8; 4], pub path: Vec<u32> } // hardened bit set as in BIP 32
pub struct Gas { pub used: u64, pub effective_price: u128 }

pub enum Reservation {
    Outpoints { outpoints: Vec<Outpoint>, fee: u128 },          // sorted, each once
    Nonce { sender: Address, nonce: u64, fee_bound: u128 },     // fee_bound = gas_limit × max_fee
}
pub enum Operation { Withdrawal, Sweep { source: Address }, TopUp { sweep: String } }
pub struct Eip1559 { pub chain_id: u64, pub nonce: u64, pub max_priority_fee_per_gas: u128,
                     pub max_fee_per_gas: u128, pub gas_limit: u64, pub to: Address,
                     pub value: u128, pub data: Vec<u8> }
pub enum Unsigned { Psbt(String), Eip1559(Eip1559) }
pub struct Terms { pub operation: String, pub attempt: u32, pub kind: AttemptKind,
                   pub to: Address, pub amount: u128, pub reserved: Reservation,
                   pub unsigned: Unsigned }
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
                         pub to: Address, pub amount: u128, pub next_nonce: Option<u64> }

pub trait Custody {
    fn network(&self) -> Network;
    fn address(&self, account: AccountId, index: Option<u32>) -> impl Future<Output = Result<Address, CustodyError>> + Send;
    fn key_origin(&self, address: &Address) -> impl Future<Output = Result<KeyOrigin, CustodyError>> + Send;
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
    fn plan_bump(&self, live: &Terms, next: u32) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    fn plan_cancel(&self, live: &[Terms], next: u32) -> impl Future<Output = Result<Terms, CustodyError>> + Send;
    fn verify_signed(&self, terms: &Terms, replaces: &[Signed], fee_cap: u128, signed: &[u8]) -> impl Future<Output = Result<Signed, CustodyError>> + Send;
    fn payment(&self, signed: &Signed) -> Result<(Address, u128), CustodyError>;
    fn restore(&self, operation: &str, attempt: u32, kind: AttemptKind, tx: &str, network_fee: u128, change: Option<u32>) -> Result<Signed, CustodyError>;
    fn relock(&self, live: &[Reservation]) -> impl Future<Output = Result<(), CustodyError>> + Send;
    fn broadcast(&self, signed: &Signed) -> impl Future<Output = Result<Broadcast, CustodyError>> + Send;
    fn status(&self, signed: &Signed) -> impl Future<Output = Result<Status, CustodyError>> + Send;
    fn attempts_final(&self, attempts: &[Signed]) -> impl Future<Output = Result<Vec<(u32, Status)>, CustodyError>> + Send;
    fn house(&self) -> impl Future<Output = Result<Address, CustodyError>> + Send;
    fn pays(&self, spender: &Spender, to: &Address, amount: u128) -> impl Future<Output = Result<bool, CustodyError>> + Send;
    fn spenders(&self, reserved: &Reservation) -> impl Future<Output = Result<Vec<Spender>, CustodyError>> + Send;
}

/// Keys the backend itself holds: the automated service on test journals only.
pub trait Signer: CustodyWrite {
    fn sign(&self, terms: &Terms, replaces: &[Signed], fee_cap: u128) -> impl Future<Output = Result<Signed, CustodyError>> + Send;
}
```

`prepare`, `bump` and `cancel` (the pre-authorization signing calls) leave `CustodyWrite`; they
were superseded by 3a-3's `plan` boundary and move to `Signer` as test conveniences or go.
`CustodyError` gains `Evidence(String)`: two providers disagree, one is stale or one names a
finalized block its own chain does not hold. It pauses the rail. The Ethereum crate maps its
`PairError` so: timeouts and unavailable answers to `Transport`, malformed answers to `Decode`,
the rest to `Evidence`.

Rules carried from 3b and kept: Bitcoin widens `u64` values losslessly; Ethereum converts 256-bit
values with checked arithmetic; a value above the journal's 2^126 bound is refused, never
truncated. `address` takes `None` on Bitcoin (1zr: `index` is null there) and `Some(i)` with
`i ≥ 1` on Ethereum, refusing anything else. `origin` stays sorted and distinct.

**What changes, crate by crate.** H1 changes signatures and moves code. It adds no behaviour.

| Crate | Change |
| --- | --- |
| `fbx-custody-api` | The types and traits above |
| `fbx-custody-node` | Implements them. `final_height`, `in_chain` and `balance` take and give `BlockRef`. `sign`, `prepare`, `bump` and `cancel` move to `impl Signer`, available only from `connect` and `connect_pilot`. `verify_signed` is today's post-sign checks, moved. `key_origin` reads `getaddressinfo` |
| `fbx-custody-service` | Takes `Signer`; amounts widen; `Reserved` becomes `Reservation`. Every existing test passes with type changes only |
| `fbx-custody-drill` | Amounts widen |
| `fbx-custody-manual` (slice 18) | `Device::sign(&self, terms: &Terms, origin: &KeyOrigin) -> Result<Zeroizing<Vec<u8>>, DeviceError>`; the adapter then calls `verify_signed`. The test emulator signs through `Signer` |
| `fbx-custody-ethereum` | Gains the `fbx-custody-api` dependency. The paired reader returns the shared `BlockRef` (hash without `0x`) and maps errors as above. It implements no trait yet; slices 20 to 23 fill it in |

**The landing rule.** H1 lands alone. No other custody change merges while it is open, and every
open custody branch rebases onto it before its next push. It touches every crate's signatures, so
a parallel change would conflict everywhere.

**Reason.** Issue #37's first finding: slices 19 to 24 all assume this API and none builds it.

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
| `reference_price {asset}` | `GET /internal/v1/reference_price` | `internal.rs:156`, handler `:933-951` |
| `completed` and `paid_twice` with `gas` | existing routes | `internal.rs:138`, `:149`; `Completed.gas` at `internal_protocol.rs:1380-1399` |
| `failed` with each spender's `gas` | existing route | `internal.rs:144` (1zr section 6, S6 amendment) |
| `address` with `index`, `nonce`, `operators` | `POST /internal/v1/address` | `internal.rs:256-289` |
| `address_requests` with the next `index` | `GET /internal/v1/address_requests` | `internal.rs:410-428` |
| `watch` parsing: house operations (`kind`, `source`, `sweep`), `executions`, authorizations | `GET /internal/v1/watch` | `internal_protocol.rs:2134-2146`, `:2216-2233`, `:2260-2262` |
| `reconcile` with an ETH gas entry and `u128` amounts | `POST /internal/v1/reconcile` | `internal.rs:155`; body `:1586` |
| `recovered` (form (a)) | `POST /internal/v1/recovered` | **Not on main.** Plan 1zzc section 15, PR E (H6) |
| `recovered_executed` (form (b)) | `POST /internal/v1/recovered_executed` | **Not on main.** Plan 1zzc section 15, PR E (H6) |

### D10. The Ethereum reader pins the chain, not only agreement

**Decision.** Two providers agreeing with each other is not enough: two endpoints of the wrong
chain agree. The paired reader takes an expected chain id and genesis hash from the journal's
network, and refuses to start, and pauses, unless both providers return exactly those.

| Network | Chain id | Genesis hash |
| --- | --- | --- |
| `ethereum` | 1 | `0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3` |
| `ethereum-sepolia` | 11,155,111 | `0x25a5cc106eea7138acab33231d7160d69cb777ee0c2c553fcddf5138993e6dd9` |
| `ethereum-anvil` | 31,337 | The harness's own anvil block 0, read once at start and passed in |

The two genesis hashes are from general knowledge, **not measured here**. The 2026-11-16 spike
found both providers agree on genesis (3b:27) but did not record the value. Slice 20 measures
both on the owner's two providers, records the read command and the answer, and pins them in code
beside the chain ids. The check runs at start, on every reconnect, every minute with the token
checks, and immediately before every send.

**Supersedes.** 3b:29's "both must agree on chain id, genesis hash ..." gains "and equal the
pinned values". Brief 20's "Verify chain ID, genesis" means against the pins.

### D11. The test token is Tether-shaped (H4)

**Decision.** `contracts/TestUsdt.sol` gains Tether's behaviours, each because our code must
survive it on mainnet and a test must prove that:

| Behaviour | Why |
| --- | --- |
| `transfer` and `transferFrom` return nothing | Tether's do not (1m section 4). Code that decodes a `bool` return would fail on mainnet only |
| `basisPointsRate` and `maximumFee`; a non-zero fee sends a second `Transfer` log to the owner | The token check must stop sends when either is non-zero, and the evidence rule must call a receipt with an extra log uncertain |
| `paused` and `pause()`/`unpause()`; a paused token reverts transfers | The check must stop sends; a revert must book as a failed execution, not a payment |
| `deprecated` and `upgradedAddress`; a deprecated token forwards calls | Logs would come from another contract. The check must stop sends |
| `isBlackListed(address)` and `addBlackList`; a blacklisted sender reverts | The check must find any controlled address on the list |
| The capped public mint and six decimals | Kept from slice 7a |

The checked-in artifact stays reproducible with the pinned solc (`check/token_artifact.sh`).
Deploying and pinning it on Sepolia needs the owner's Sepolia ETH.

**Supersedes.** 3b:63's "Test contracts expose equivalent controls" now names this contract; it
had none (`TestUsdt.sol:12-50`).

### D12. The records are plan 1zr's

**Decision.** 3b's records table (3b:85-100) was a request to the exchange. Plan 1zr section 4 is
what the exchange built, and it wins: one id space for withdrawals and house operations (no
`operation` field), `client_id` on house requests, no `destination` or `token` on
`sweep_requested`, `gas {used, effective_price}` on outcomes, and no ETH-rail binding.

### Recorded, not changed: the deposit identity's `k`

A deposit's identity is `(network, txid, token, to, amount, k)`, where `k` counts identical
transfers earlier in the same transaction (custody spec 3:104; exchange 1c:83). This is by design.
One rule serves both chains. A Bitcoin txid fixes its outputs, so on Bitcoin `k` and the output
index name the same transfers. On Ethereum a log's position can change when a transaction is
re-executed in another block after a reorganisation, and the identity must survive that. An audit
suggested the output index instead. Its concern is real but small: with `k`, an identity's meaning
depends on the other transfers in its transaction, and a person cannot read it straight off a
block explorer, so a cross-check with outside tools must count again. The pilot keeps `k`.

## 3. The hidden work

| ID | Work | Repo | Owner input |
| --- | --- | --- | --- |
| H1 | The target API (D8). Lands alone | custody | — |
| H2 | The listener calls (D9) | custody | — |
| H3 | Device spike: pinned HWI and vendor emulator harness; which tool meets D4's requirement | custody | Vendor choice |
| H4 | Tether-shaped test token (D11); Sepolia deploy and pin | custody | Sepolia ETH |
| H5 | The codec (D4): encode, decode, signing hash, txid, sender recovery; raw broadcast to both providers; paired reads of nonce, balance, code, logs, receipts, fee history and gas estimate | custody | — |
| H6 | The recovery routes (D6), plan 1zzc PR E | exchange | — |
| H7 | This spec and its pointers | both | — |
| H8 | The daemon and lease topology (D7) | custody | — |
| H9 | Mainnet Bitcoin fee estimation (D1); device xpub export with an on-screen address check (D1, D2) | custody | A test device |

## 4. Order

| Step | Starts after | May run beside |
| --- | --- | --- |
| H7 (this spec), H3, H4, H6 | now | slice 18 and each other |
| H1 | slice 18 merged, H7 | nothing in custody |
| H2 | H1 | H8 |
| H8 | H1 | H2 |
| H9 | H1, H3 | H2, H8 |
| H5 | H1 | 19, 20 |
| 19 | H2, H8, H9 (H6 for its recovery test) | 20, H5 |
| 20 | H2, H3, H4, H8, H9 | 19, H5 |
| 21 | 20, H5 | 19 |
| 22 | 21, H3, H4, H5 | — |
| 23 | 22, H6 merged and pinned, queue slices 14 and 17 | — |
| 24 | 19, 23 | — |

- H1 starts when slice 18 has merged and runs with nothing else in custody (D8).
- H2 and H8 may run together: H2 is the listener client (`fbx-custody-service/src/lib.rs`), H8 is
  the manual crate.
- 19, 20 and H5 may run together if H5 puts its code in new files (`codec.rs`, `reads.rs`) and 20
  owns `providers.rs` (D10) and `contract.rs`. 19 touches the node crate and the manual crate's
  Bitcoin module. 19 and 20 share only the manual crate's command dispatch; the second to land
  rebases.
- 21 needs H5's reads. 22 needs H5's codec, H3's tool and H4's token. 23 needs H6 merged and
  pinned. 24 needs 19 and 23.

## 5. Each slice's acceptance

Test names are outcomes. "Brief" tests are carried from the slice brief; the rest are what the
hidden work and this spec add. Every test fails without its slice's code.

| Slice | From the brief | Added here |
| --- | --- | --- |
| 18 (building) | `the_adapter_host_reaches_the_custody_listener`, `renews_every_ten_seconds_while_the_owner_signs_for_five_minutes`, `a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast`, `asks_the_device_only_after_the_authorization_is_verified`, `broadcasts_only_after_the_preparation_is_verified`, `never_writes_signed_bytes_to_disk` | `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` (in spec 5, prose only in the brief) |
| H1 | — | `an_ethereum_network_name_and_chain_id_match_its_rails`, `a_nonce_reservation_round_trips_through_terms_and_signed`, `a_final_status_carries_its_outcome_and_actual_fee`, `an_amount_above_the_journal_bound_is_refused_never_truncated`; and every existing test green with type changes only |
| H2 | — | `a_sweep_and_its_top_up_are_journaled_through_the_listener`, `a_failed_execution_is_journaled_with_its_gas`, `a_funding_stop_and_a_rail_pause_are_journaled_and_repeat_safely`, `the_reference_price_is_read_with_its_age`, `an_ethereum_completion_carries_its_gas`, `a_signed_seat_address_carries_its_index_nonce_and_both_signatures`, `watch_lists_house_operations_and_failed_executions`; after H6, `a_recovery_journals_its_preparation_and_outcome_in_one_call` |
| H3 | — | A spike, not a slice. Its record: the pinned tool, emulator image and hashes; for each of D4's eight requirements, pass or fail with the command and output |
| H4 | `mint_stops_at_the_cap` (kept) | `transfer_returns_nothing`, `a_nonzero_fee_adds_a_second_transfer_log`, `a_paused_token_reverts_transfers`, `a_deprecated_token_forwards_its_calls`, `a_blacklisted_sender_cannot_transfer` |
| H5 | — | `an_eip1559_transaction_round_trips_through_the_codec`, `the_signing_hash_and_txid_match_anvil`, `the_recovered_sender_is_the_signing_address`, `the_exchange_writer_takes_every_transaction_the_codec_makes`, `a_raw_broadcast_goes_to_both_providers_and_a_mixed_answer_is_unknown`, `nonce_balance_code_and_fee_reads_need_both_providers` |
| H8 | slice 18's tests, through the daemon | `one_process_holds_the_lease_and_runs_the_monitor`, `killing_a_device_session_leaves_the_monitor_running`, `a_lost_lease_ends_every_task_and_the_process_exits_to_restart`, `only_one_device_session_runs_at_a_time`, `the_control_socket_is_owner_only`, `a_restart_resumes_a_prepared_attempt_from_the_journals_bytes` |
| H9 | — | `a_mainnet_fee_rate_comes_from_the_node_estimate_and_passing_5000_sat_is_refused`, `the_device_xpub_derives_the_address_the_device_shows` |
| 19 | `refuses_an_unsigned_transaction_with_an_extra_output_or_wrong_calldata`, `a_signed_transaction_with_other_terms_or_a_fee_above_the_cap_is_refused_before_posting`, `the_recovery_signer_from_seed_words_signs_a_cancel` | `a_watch_only_wallet_with_private_keys_or_encryption_is_refused`, `the_automated_service_refuses_a_mainnet_journal`, `connect_pilot_refuses_a_mainnet_journal`, `a_psbt_input_value_is_read_from_our_node_not_the_psbt`, `change_pays_only_the_journaled_house`, `a_seat_address_is_bound_only_after_device_display_and_two_signatures`, `a_rehearsal_transaction_uses_the_network_chain_id_and_rail_token` (Bitcoin: `tb`, `bcrt`); after H6, `a_mined_expired_bitcoin_attempt_is_recorded_with_its_completion_in_one_call` |
| 20 | `addresses_survive_concurrency_and_restore`, `wrong_chain_or_contract_cannot_start`, `provider_pin_matches_spec_1m`, `unsafe_token_state_stops_sends` | `two_agreeing_providers_on_the_wrong_chain_cannot_start`, `the_adapter_derives_from_the_device_xpub_and_loads_no_mnemonic`, `the_eth_rail_takes_no_deposit_address`, `account_index_zero_and_gaps_are_refused` (3b, 7d) |
| 21 | `deposit_waits_for_finality`, `identical_transfers_keep_their_identities`, `failed_or_incomplete_receipts_do_not_advance_the_cursor`, `reorg_removes_and_recredits_deposit`, `eth_funding_requires_owner_top_level_transfer`, `internal_transfers_are_not_funding` | From 3b: `ethereum_origin_and_holdings`, `missing_history_stops_the_scan`, `balances_include_all_controlled_addresses_at_the_cut`, `block_balance_matches_transfer_log_sum`, `receipts_logs_and_balances_need_both_providers` |
| 22 | `top_up_formula_and_cap`, `one_live_operation_per_sender`, `unexplained_nonce_stops_sends`, `replacement_preserves_nonce_and_cancel_self_sends`, `signs_a_bitcoin_and_an_ethereum_cancel` | `top_up_then_sweep_preserves_principal` (3b), `authorization_precedes_signing` (3b), `uncertain_broadcast_keeps_the_hold` (3b), `a_rehearsal_transaction_uses_the_network_chain_id_and_rail_token` (Ethereum), `signed_bytes_decode_to_the_authorized_terms_and_sender`, `a_top_up_that_leaves_no_withdrawal_and_cancel_reserve_is_refused`, `a_gas_estimate_above_the_limit_refuses_the_plan` |
| 23 | `token_payment_requires_chain_evidence`, `reverted_transfer_is_not_payment`, `uncertain_receipt_requires_resolution`, `reorg_reopens_and_recompletes`, `reconciliation_accounts_for_unjournaled_gas`, `restart_rebroadcasts_only_backed_up_bytes` | From 3b: `failed_execution_records_actual_fee`, `every_execution_charges_actual_gas_once`, `nonce_conflict_is_dead_only_when_final`, `reorg_reverses_nonce_failure`, `paid_twice_survives_reorgs`. New: `a_fee_log_makes_a_receipt_uncertain`, `a_mined_expired_ethereum_attempt_is_recorded_with_its_completion_in_one_call`, `a_mined_reverted_unprepared_attempt_is_recorded_with_its_failed_execution` |
| 24 | none named; the brief's outcomes become: | `a_one_unit_surplus_or_shortage_pauses_and_pages_for_each_asset`, `holdings_over_100_dollars_or_unpriced_stop_funding_and_lift_only_below_90_with_fresh_prices`, `the_btc_explorer_divergence_lag_stall_and_pruning_checks_pause`, `killing_the_device_session_leaves_the_watch_running`, `a_second_lease_holder_cannot_silently_displace_monitoring`, `a_clean_later_reading_does_not_resume_a_paused_rail`, `the_daily_report_lists_liabilities_and_holdings` |

### What is proven offline, and what needs the owner

| Slice | Offline (CI) | Needs the owner |
| --- | --- | --- |
| 18 | regtest, the pinned exchange, a software signer | The route from his small host to the listener |
| H1, H2, H8 | regtest, anvil, the pinned exchange | — |
| H3 | Vendor emulators | The vendor choice; then one physical device to repeat the record |
| H4 | anvil, pinned solc | Sepolia ETH for the deploy |
| H5 | anvil, the fault proxy, the pinned exchange | — |
| H9 | regtest `estimatesmartfee` needs mined fee history; the emulator's xpub | The device's xpub at the ceremony |
| 19 | Emulator on regtest | Physical device on a synced testnet4 node |
| 20 | Emulator, anvil, fault proxy | Two Sepolia endpoints (his provider keys exist); a read-only mainnet pin check |
| 21 | anvil reorgs and truncated history | Sepolia: a test USDT deposit and ETH house funding |
| 22 | Emulator on anvil | Physical device on Sepolia; a fee spike is simulated only |
| 23 | anvil block replacement | Sepolia: a replacement and a cancel |
| 24 | regtest, anvil, a fake price source and explorer behind the fault proxy | Two price sources and two explorers; the small host |

## 6. Build or buy

From the specs (S) or general knowledge (G); no network was used.

| Option | What it gives | Use |
| --- | --- | --- |
| HWI (Bitcoin Core's Hardware Wallet Interface) | `signtx` on a PSBT, `getxpub`, `displayaddress`, `--emulators`; the interface Core's `-signer` uses (S: 1zs:2299, spec 5). Bitcoin only (G) | **Bitcoin signer**, per H3 |
| Bitcoin Core's external signer (`-signer`) | Core calls HWI itself (S) | Not used: it would let the node reach the device. The adapter drives HWI so the gates stay in the adapter |
| Trezor emulator | Trezor firmware's emulator, headless, with a debug link that presses confirm; HWI's own tests use it (S: spec 5; G) | Candidate for H3 |
| Ledger Speculos | Ledger's emulator for its apps (S: 1zs:2260) | Candidate for H3 |
| `cast mktx --ledger` / `--trezor` (Foundry) | Builds and signs a transaction without broadcasting (S: 1zs:2300). Foundry 1.9.0 is already pinned (S: 3b:196). Whether it takes every field without a provider is not known (G) | Candidate **tool** for H3 under D4; never the builder of the bytes |
| Vendor client libraries (`trezorlib`, Ledger's Ethereum app clients) | Direct device calls, including Ethereum EIP-1559 signing and address display (G) | Candidates for H3 |
| Alloy (`alloy-consensus`, `alloy-signer-ledger`, `alloy-signer-trezor`) | Typed EIP-1559 and device signers (G) | Not used: fails this workspace's audit and brings 163 crates (S: 3b:129) |
| `alloy-rlp` alone | RLP, one new crate (S: 3b:129) | **Used** by the codec |
| ethers-rs | Unmaintained in favour of Alloy (S: 3b:129) | Not used |
| The exchange's `fbx_journal::ethereum_transaction` | A hand-written EIP-1559 parser with sender recovery (S: exchange `transaction.rs:215-261`) | Not linked: it is the independent second decoder, at `prepared` and in tests |
| Python `eth-account` and similar | Reference vectors (G) | Not needed: EIP-1559's vectors and anvil suffice, and the exchange checker has its own parser |

## 7. Open questions

### For the overseer

1. **Authorization time in `watch`.** A restarted daemon cannot prove an earlier authorization's
   age, so it cannot resume it and must cancel (D7). Recommended: a class B exchange change adds
   `time` to each `watch` authorization (encoding 4 already keeps it, 1zs 2.4). Cost: one small
   exchange PR and a custody pin move. Without it: every crash mid-signature costs a cancel, its
   fee and a device session.
2. **Where 19's Bitcoin R1x test lands.** Recommended: in 19, started once H6 merges. Cost of the
   other choice (moving it to 23): Bitcoin recovery waits for the Ethereum chain.
3. **A shared codec crate later.** Recommended: no for the pilot. Sharing the exchange's parser
   would remove the second, independent decoder that D4 relies on.
4. **Briefs.** Section 9 lists the corrections; the briefs should change before slice 19 starts.

### For the owner

1. **Device vendor and one test device.** Recommended: decide after the H3 spike reports. Trezor
   is the likely choice: its emulator is open source, headless, and the one HWI's own tests use.
   Ledger works through Speculos but needs blind signing turned on for the test token's data.
   Cost of waiting: slices 19, 20 and 22 cannot finish without it.
2. **The top-up cap.** Confirm plan 1zr's open question 3: 10^16 wei per sweep as a format
   constant, with no separate launch setting (D5). Recommended: yes. Cost of no: a format change
   before launch.
3. **How the test token looks on the device.** On Sepolia the device shows the test token's
   transfer as raw contract data, not an amount. Recommended: accept that for rehearsal only, with
   the adapter's decoded terms on the host screen beside it; on mainnet, refuse to sign unless the
   device shows Tether's amount and destination in clear. Cost of refusing it for rehearsal too:
   no device rehearsal of a token transfer at all.
4. **Inputs.** A synced testnet4 node; Sepolia ETH for the token deploy and the rehearsal; two
   price sources and two explorers; the small adapter host. These are inputs, not choices.

## 8. Edits to other specs in the same change

| Spec | Edit |
| --- | --- |
| custody 3b, status | Amended by this spec; this spec wins |
| custody 3b:15 | Variant M keeps no seed on a server (D2); the paragraph describes the automated variant |
| custody 3b:19 | The binding is on the USDT rail only (D3) |
| custody 3b:29 | Chain id and genesis equal the pins (D10) |
| custody 3b:57 | The cap is 1zr's format constant; the formula's terms are D5's |
| custody 3b:63 | The test token gains the controls (D11) |
| custody 3b:83 | Plan 1zr's records win (D12) |
| custody 3b:104 | The interface amendment is not adopted as written; D8 replaces it |
| custody 3b:217 | The owner confirms 1zr's cap instead of a launch cap |
| custody 3a-3, status | A pointer to D1 and D8 |
| exchange 1m:212-213 | The top-up formula (D5) |
| exchange 1m section 4, "Bitcoin wallet" and "Ethereum keys" | Automated variant only; Variant M per D1 and D2 |
| exchange 1m section 7, backups | Under Variant M the backups hold no private key |
| exchange 1zs:135 | The adapter's own codec, not Alloy (D4) |
| exchange 1zs:403 | The monitor runs in the adapter's one lease-holding process (D7) |
| exchange 1zs:2300 | The tool is chosen by the H3 spike against D4 |

## 9. Brief corrections

| Slice | The brief says | What is right |
| --- | --- | --- |
| 18 | Reuse the backed-up-preparation check at `pass.rs:2039` | `pass.rs:2322-2345` (`broadcast`, points 6 to 8) |
| 18 | The 50-minute rule in prose only | Name `refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes` (spec 5) |
| 18 | A one-shot process | Becomes a sub-task of the daemon in H8 (D7); the brief stands for slice 18 itself |
| 19 | Depends: 18 | 18, H1, H2, H3, H8, H9; H6 for its recovery test |
| 19 | Spec: 1m sections 2, 4-5 | Add this spec, D1. 1m's encrypted-wallet rule does not apply |
| 19 | Accept: three named tests | Add section 5's row 19 tests, including the mainnet refusal and the rehearsal address check |
| 20 | Depends: 16, 18 | 16, 18, H1, H2, H3, H4, H8, H9 |
| 20 | Verify chain ID, genesis | Against the pinned values (D10), not only agreement |
| 20 | Spec: 3b "Keys and addresses" | This spec, D2 and D3: device xpub; no ETH-rail binding |
| 21 | Depends: 20 | 20 and H5 |
| 21 | Use checked wei-width amounts; the common identity uses `u64` at `lib.rs:120` | After H1 the shared identity is `u128`; the check is at the RPC boundary only |
| 22 | Depends: 18, 21 | 18, 21, H3, H4, H5 |
| 22 | Estimate the actual call, reserve `gasLimit × maxFeePerGas` | The gas limit is fixed (90,000 for a token transfer, 21,000 for ETH); the estimate is a check; `F ≤ F_max`; cap 10^16 per sweep; the house keeps `111,000 × F_max` (D5) |
| 22 | Hardware-sign with the device | The adapter builds and checks the bytes with its codec; the tool is per H3 (D4) |
| 22 | Accept: five named tests | Add section 5's row 22 tests, including the rehearsal chain-id test from 1zs slice 4 |
| 23 | Depends: 14, 17, 22 | 14, 17, 22 and H6 merged and pinned |
| 23 | No recovery route | R1x and recovery through `recovered` and `recovered_executed` (D6) |
| 24 | Depends: 19, 23 | 19, 23 and H8 |
| 24 | Funding-stop route at `internal.rs:145` | `internal.rs:146` |
| 24 | No named tests | Name them as in section 5 |
