# Spec 3a-1: the `Custody` interface and the Bitcoin node backend's read side

Status: 2026-11-08, the first slice of spec 3 phase 3a (`003-testnet-custody.md`, approved by Rahul
on 2026-11-08). It needs nothing from the exchange: the exchange's record kinds wait on record
format 1 landing (fbx-exchange `specs/001a-record-format-1.md`). Risk tier A (custody).

## What it adds

- **`fbx-custody-api`**: the read half of spec 3's `Custody` interface and its types: `Network`,
  `AccountId`, `Address`, `Identity`, `Deposit`, `Pending`, `Cursor`, `BlockRef` and
  `CustodyError`. The write half (`prepare`, `cancel`, `broadcast`, `status`, `bump`,
  `attempts_final`) is slice 3a-2.
- **`fbx-custody-node`**: `BitcoinNode`, the `node` backend for one Bitcoin rail, over Bitcoin
  Core's JSON-RPC and one descriptor wallet. It keeps our own keys, so it runs only on regtest (CI)
  and testnet4 (certification); it refuses to start on any other chain.

## The read side, as the backend does it

| Method | How |
|---|---|
| `address(account)` | the wallet's addresses labelled with the account's 32-hex id; the first such, by address text, if any, else a new bech32 address with that label. Making one is serialised in the backend, and a `getnewaddress` that times out is followed by a fresh label lookup, so an account never gets two |
| `validate(address)` | `validateaddress` on the node: valid for the node's own chain, so a mainnet address is refused on testnet4 and regtest |
| `deposits(after)` | one `listsinceblock(after, 6)` call, so finality and the cursor come from the wallet's own view in one reply (the wallet can lag the node's tip). Every `receive` with 6 or more confirmations in that reply, in block order, then block index, then output index. Each carries its identity (network, txid, no token, address, amount in satoshis, `k`) and its block (hash, height). `k` counts earlier outputs of the same transaction to the same address with the same amount. The new cursor is the reply's `lastblock`, the block 5 below the tip, and its height is fetched first and is the boundary: a receive above it waits for the next call, and one at or below it with fewer than 6 confirmations is an error to read again, so the cursor never passes a deposit it did not report. A cursor whose block has left the chain is read from the fork point, so a deposit in a replaced block is reported again. A final receive with no address, block hash or block index is an error, never skipped |
| `pending()` | every `receive` with 0 to 5 confirmations, mempool included, for display only; a conflicted one (negative confirmations) is left out |
| `in_chain(block)` | `getblockheader`: `false` once its confirmations are -1 (off the active chain), at any depth. A hash the node does not know is an error |
| `final_height()` | the wallet's last processed block minus 5, never below 0 |
| `balance(at)` | the wallet's receives in blocks at or below `at`, minus its sends and their fees in blocks at or below `at`, in satoshis |

Every RPC call is bounded (`RPC_BOUND`, 10 s) and fails hard past it; a node that answers with an
error, or a body that does not decode, is a `CustodyError` naming the method. No float arithmetic:
amounts come from `corepc-types`' model as `bitcoin::Amount`.

## Existing tools

| Need | Tool | Why |
|---|---|---|
| Bitcoin Core's RPC types | `corepc-types` 0.12 (rust-bitcoin), its `v30` types and model; 0.12 is the version `corepc-node` uses, so the build has one | maintained; `bitcoincore-rpc` was archived on 2025-11-25 and points here |
| The RPC transport | `reqwest` 0.13, as fbx-exchange uses | async and bounded; `corepc-client` is blocking and meant for tests |
| A real node in tests | `corepc-node` 0.12 (`30_2`) to run it; `check/bitcoind.sh` fetches Bitcoin Core 30.2 from bitcoincore.org and checks a pinned SHA-256 (the same in bitcoincore.org's `SHA256SUMS` and in `corepc-node`'s copy) | real chain software in CI, no mock. `corepc-node`'s own `download` feature pulls in `zip` 8, which has four critical advisories (RUSTSEC-2026-0367, -0368, -0369, -0429) |

## Tests first (each fails without its code)

Against a real Bitcoin Core 30.2 on regtest, one node per test:

| Claim | Test |
|---|---|
| An account gets the same address every time; two accounts get two; the address is valid here and a mainnet address and garbage are not | `address_is_stable_and_valid` |
| A deposit with 5 confirmations is pending and not reported; at 6 it is reported once, with its identity and block, and a call from the new cursor reports nothing more | `deposit_waits_for_finality` |
| Two identical outputs to one address in one transaction are two deposits, `k` 0 and 1 | `identical_outputs_are_counted` |
| The cursor stops before a deposit that is not final, which a later call reports | `cursor_never_passes_a_deposit_that_is_not_final` |
| A deposit's block is in the chain until it is replaced, at 1 block deep and at 10 | `in_chain_sees_a_replaced_block_at_any_depth` |
| After the cursor's block is replaced, the next call reports the deposits of the new chain from the fork point | `a_replaced_cursor_reads_from_the_fork_point` |
| `balance(at)` counts only blocks at or below `at`, and a send from the wallet lowers it by the amount and its fee, counted once | `balance_counts_only_blocks_up_to_its_height` |
| Two at once: 16 concurrent asks for one account get one address | `concurrent_asks_give_one_account_one_address` |
| A chain shorter than finality reads as no final deposits yet, and its cursor works once the chain grows | `a_chain_shorter_than_finality_has_no_final_deposits_yet` |
| A backend pointed at a mainnet node refuses to start | `refuses_a_chain_other_than_regtest_and_testnet4` (a fake chain name from `getblockchaininfo` is not possible with a real node, so this test checks the chain rule on its own: `main` and `signet` refused, `regtest` and `testnet4` taken) |

## Verify

| Command | Expected |
|---|---|
| `eval "$(check/bitcoind.sh)" && cargo test --locked --workspace` | `10 passed` in `read`; without `BITCOIND_EXE` every node test fails naming it |
