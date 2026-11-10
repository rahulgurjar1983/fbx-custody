# Spec 3a-D: the custody drill, a testnet4 demonstration of the node backend

Status: draft 5 (tier A: it moves coins, test coins only), after four Codex rounds. From the 12-hour certification plan
of 10 Nov (Claude Doc, tab "Certify in 12 hours", section 2). Certification only: it serves
testnet4 and regtest, as the backend does, and nothing in production ever runs it.

## Why

Testers want to see custody of test coins work before the exchange credits deposits to trading
balances (spec 3a's exchange side, days away). The node backend (3a-1, 3a-2) already makes
deposit addresses, sees final deposits, and signs, sends, bumps and checks withdrawals; nothing
runs it outside its tests. This is the smallest tool that does, with a reconciliation a tester
can add up. It is a demonstration of the backend, not the custody service: there is no ledger
and no journal, so it keeps only what the reconciliation needs.

## The command

`fbx-custody-drill <action>` in a new crate `crates/fbx-custody-drill`. It reads
`FBX_BITCOIN_RPC_URL` (the node's RPC, parsed as a URL: its host must be `127.0.0.1`, `[::1]` or
`localhost`, and any other host is refused),
`FBX_BITCOIN_RPC_COOKIE` (the node's cookie file), `FBX_BITCOIN_WALLET` and `FBX_DRILL_STATE` (its
state file). A missing or empty setting exits 2, naming it. Every action holds an exclusive lock
on a separate lock file beside the state (`<state>.lock`, never renamed) from its first read to
its last write, so two runs never interleave.

| Action | What it does | Prints |
|---|---|---|
| `address <tester>` | The tester's deposit address. A tester name is 1 to 32 characters of `a-z`, `0-9` and `-`; anything else is refused. The account id is the first 16 bytes of SHA-256 of the name; a second name with the same id is refused. The same name always gets the same address. | `<tester> <address>` |
| `deposits` | Lists a kept deposit as final only while its block is in the chain (otherwise it shows as pending, once). Reads final deposits after the state's cursor, keeps those paid to a tester's address (any other receive, such as the house's change, is not a deposit). A deposit already kept, by its identity, is kept once; if it comes back in a different block (re-mined after a reorganisation), its block is updated and the old one is kept in its history. Lists every kept deposit and every pending one to a tester. | tester, txid, `k`, amount in satoshis, `final at <height> <block>` or `<n> confirmations` |
| `send <withdrawal> <tester> <address> <satoshis>` | `<withdrawal>` is the caller's id (1 to 32 of `a-z`, `0-9`, `-`). An id the state already has is refused: a retry never becomes a second payment; `rebroadcast` and `status` handle it. The address must be valid and not the wallet's own (`getaddressinfo` says `ismine`), so no withdrawal pays the drill. It works out the live coins (below), prepares attempt 1, **writes the signed attempt to the state and syncs it to disk before it broadcasts**, then broadcasts. | `<withdrawal> attempt 1 <txid> <broadcast result>` |
| `bump <withdrawal>` | Refuses unless the withdrawal's last attempt is in flight unconfirmed. Signs a replacement over its coins, writes and syncs it, then broadcasts. | `<withdrawal> attempt <k> <txid> <broadcast result>` |
| `rebroadcast <withdrawal>` | Broadcasts the same bytes of the withdrawal's last attempt again, if it is not sent; never signs anything new. This is how a crash or an `Unknown` broadcast is resolved. | as above |
| `status` | For every withdrawal, every attempt's status, and which attempt paid, from `attempts_final` over all its attempts. Two final paying attempts in one withdrawal is a double payment: exit 1. A status the backend cannot give exits 1; nothing is guessed. | one line per attempt |
| `report` | The reconciliation below. | the movements, the totals, `reconciled` or `NOT reconciled`; exit 1 if not |

**Live coins.** Before `send` prepares, the drill asks the status of every recorded attempt of
every withdrawal. The inputs of each one that is neither final nor dead are the live coins, and
they are passed to `prepare`, which locks exactly those. A status error stops the send.

## The state file

JSON, owner-only (mode 0600; the command refuses a file others can read, and makes it 0600 when it
creates it). It holds the network and the wallet's name it was made for, the testers with their
addresses, the deposit cursor and kept deposits, and every withdrawal with every signed attempt.
A write goes to a temporary file in the same directory, which is synced, renamed over the state,
and then the directory is synced, so after a crash or a power loss the state is the old one or
the new one, whole. A write that fails leaves the state on disk unknown (the rename may have
happened), so the drill then refuses every action until it is opened again and reads the file.

- **Made only for an empty wallet.** With no state file, the drill makes one only if the wallet
  holds nothing and has no transactions; otherwise it refuses, since history it never recorded
  could not be reconciled.
- **Bound to its wallet.** The state records the network, the wallet's name, and the wallet's
  fingerprint: the SHA-256 of the sorted `desc` strings of its public descriptors as
  `listdescriptors` gives them, without their counters (`next`, `next_index`, `range`,
  `timestamp`), which move as addresses are made. Every run
  checks all three; a state for another network or another wallet, even one with the same name,
  is refused.
- Like the journal for the custody service, it is the record: an attempt that is not in it is
  never broadcast.

## The reconciliation

`report` first reads the node's chain tips (`getchaintips`: every branch the node knows, with
its tip and status), then takes a snapshot: the final height and the hash of the block at it. It
then reads new deposits as `deposits` does and keeps them; the feed reaches at least the snapshot,
so every deposit final at it is counted. Everything is judged at that snapshot: an attempt counts
as final only if its final block is at or below the snapshot height and still in the chain, and
the same for a deposit. At the end it reads the chain tips again; if they changed, the report
starts over (at most three times, then exits 1). Any block the node learns of, on any branch,
changes a tip, and a branch the node left stays listed, so a chain that moves away and back
during the report also starts it over: every read in a report that is kept saw one chain. A node
leaves its branch on its own only for a branch with more work, which takes a new block. The
report trusts its node's operator, who can also switch between known branches with no new block
(`invalidateblock`, `reconsiderblock`, `preciousblock`), and who holds the state file too; it checks
the backend and the bookkeeping, not that operator. Over final transactions at the snapshot:

- **in**: the sum of kept deposits whose block is still in the chain. A kept deposit whose block
  is not (a reorganisation deeper than finality) is listed as displaced, and the report is
  `NOT reconciled`;
- **out**: for every withdrawal whose paying attempt is final, its amount;
- **fees**: the network fee of every final attempt;
- **held**: the backend's balance at the final height.

`report` prints each movement (deposit: tester, txid, `k`, amount, block; attempt: withdrawal,
number, kind, txid, amount, inputs, change output, fee, status) and then `in − out − fees =
expected`, and `held`. It is `reconciled` when expected equals held, no deposit is displaced,
and no withdrawal has two final paying attempts. Change returns to the house, which is the
wallet's, so it nets out of `held` and appears in no total; unconfirmed change is not in `held`
until final, and neither is its attempt's fee, so both sides wait for the same block. Sends to
the drill's own addresses are refused, so no withdrawal pays the wallet. A coin that reaches the
wallet outside a tester's address shows as a mismatch, which is what the check is for.

## What it is not

No deposits credit any trading balance, and nothing is journaled. Its keys are the node wallet's
(test coins only); the RPC is on localhost with the node's cookie. The drill's state file and the
wallet hold everything needed to send; both stay on the drill's machine.

## Build or buy

- **Bitcoin Core's own wallet and `bitcoin-cli`**: the backend already uses Core's wallet for keys,
  coin selection, signing and fee bumps; the drill adds only the bookkeeping a tester can check.
  `bitcoin-cli` alone has no per-tester addresses, no attempt record and no reconciliation.
- **BTCPay Server** (https://btcpayserver.org): deposit invoices and payouts with a dashboard. Not
  used: a second wallet would test BTCPay, not our backend, which is the point of the drill.
- **The custody service (spec 3a-3)**: the real thing, against the exchange's journal; not built.

## Done when

Tests on regtest, as the backend's, through the drill's library functions and its binary:

1. A tester's address is the same on every call and differs between testers; a bad name and a
   colliding id are refused.
2. A deposit shows pending with its confirmations, then final after 6, once; a repeat read keeps
   it once; a receive to the house is not a deposit.
3. A send writes its attempt to the state before it broadcasts: a send stopped after the write and
   before the broadcast leaves the attempt not sent, `send` with the same id is refused, and
   `rebroadcast` sends the same transaction, which pays once mined.
4. A bump replaces the send; once mined, exactly one attempt is final, `status` names it, and its
   fee is the one counted; with the original mined instead (a test that mines the first attempt
   before the bump reaches the node), that one is counted.
5. Live coins: a send prepared while another withdrawal is in flight does not spend its coins.
6. `report` reconciles after deposits, a send and a bumped send, with exact totals; it says `NOT
   reconciled` and exits 1 when a coin reaches the wallet outside a tester's address, and when a
   kept deposit's block is invalidated (`invalidateblock` past finality).
7. A state file others can read is refused; a state for another wallet with the same name is
   refused (its fingerprint differs); no state for a wallet with history is refused; a missing
   setting exits 2; an RPC URL whose host is not localhost is refused; two runs at once never
   interleave: the second waits for the lock while the first writes and renames its state.
8. The report's snapshot: a block mined between the report's first and last reads makes it start
   over, and it then reconciles, and so does a chain that moves to another branch and back to the
   same tip; a send to another of the wallet's own addresses is refused.
9. Restart and failure: after a restart, a send still sees a not-sent attempt's coins as live and
   does not spend them; a send whose state write fails (a read-only directory) broadcasts nothing;
   with the node stopped, `status` and `send` exit 1 and change nothing; a deposit re-mined in a
   different block after `invalidateblock` is kept once with its new block; after a failed state
   write, every action is refused until the drill is opened again, which reads what is on disk.

## Verify

| Claim | Command | Pass |
|---|---|---|
| Items 1 to 6 | `eval "$(check/bitcoind.sh)"`, then `cargo test --locked -p fbx-custody-drill` | `ok`, exit 0 |
