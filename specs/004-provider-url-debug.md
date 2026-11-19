# Spec 4: provider URLs never print

Status: draft 3 (tier A: security), after review rounds 1 (8 findings) and 2 (5 findings), all fixed as answered. From fbx-custody issue #16, found in the design review of
2026-11-18 (Actions, candidate 10). It changes what the repo prints, not what it does.

## Why

An Ethereum provider URL often carries the provider's key in its path or query, such as
`https://node.example/v2/KEY`. Three places in `fbx-custody-ethereum` could print such a URL:

- `Rpc` holds the URL and derives `Debug`, so `{:?}` prints it whole.
- `PairedReader` derives `Debug` over two `Rpc`s, and `Anvil` over one.
- `Error::Transport` wraps a `reqwest::Error`, which keeps the request URL and prints it in both
  `Display` (`error sending request for url (...)`) and `Debug` (`url: "..."`).

Today nothing prints these values, so this is a risk and not a leak. One `{:?}` in a log line
or a panic would make it a leak.

## The same pattern elsewhere

Every crate was read for a struct that holds a URL and prints it, and for a `reqwest::Error`
that is kept or turned into text.

| Crate | Site | Finding |
|---|---|---|
| `fbx-custody-api` | all types | No URL and no `reqwest`. Nothing to do. |
| `fbx-custody-ethereum` | `Rpc`, `PairedReader`, `Anvil` (`Debug`) | Prints the whole URL. Fixed. |
| `fbx-custody-ethereum` | `Error::Transport` (three `map_err` sites) | Keeps the URL. Fixed. |
| `fbx-custody-ethereum` | `PairError` | Holds a provider number and a method only. Nothing to do. |
| `fbx-custody-node` | `Rpc` (hand-written `Debug`) | Prints `url` whole. Fixed. |
| `fbx-custody-node` | `Link::call` (`CustodyError::Transport { detail: e.to_string() }`) | The text holds the URL, with `/wallet/<name>`. Fixed. |
| `fbx-custody-node` | `Mark::confirm_all` (`CustodyError::Quarantined`) | Names each node by its whole URL. Fixed. |
| `fbx-custody-node` | the client build error in `open` | A builder error with no URL. Nothing to do. |
| `fbx-custody-drill` | `redacted` (used by `Settings`, `Raw` and the off-localhost refusal) | Drops the user and password but keeps the path and query. Fixed. |
| `fbx-custody-drill` | `Raw::call` (`backend(reqwest::Error)`) | The text holds the URL. Fixed. |
| `fbx-custody-drill` | `BitcoinNode::connect(..).map_err(backend)` | Prints a `CustodyError`. Fixed by the node fix. |

The node and the drill talk to a Bitcoin Core node whose credentials are separate fields, so
their URLs hold no key today. They are fixed anyway, so every crate in the repo follows one rule.

## The rule

A `Debug`, `Display` or error text in this repo may show a URL's scheme, host and port. It never
shows its user, password, path, query or fragment. A URL that does not parse shows as
`an unparsable URL`, as the drill already does.

## Telling two links apart

Host-only text cannot tell two links on one host apart, such as two keys at one provider or two
nodes behind one reverse proxy. The text never takes anything else from the URL:

- `PairedReader`'s `Debug` lists its providers in the order they are configured, first then
  second. That is the `provider` number (1, 2) that every `PairError` carries.
- The node's quarantine text names each node it could not lock by its host-only URL (scheme,
  host and port). The `Transport` detail of a wallet call ends with `(wallet <name>)`: the wallet
  name is not secret, and it is what the host-only URL drops from `/wallet/<name>`.
- The limit: two nodes behind one host and port are not told apart in the quarantine text. A
  label the operator configures for each node is a follow-up.

The quarantine text carries no number. The order of the quarantine list is the order in which
backends of this process were quarantined, and it renumbers when one is cleared, so a number
would not name a configured node. It carries no hash of the URL either: an operator cannot map
a hash back to the settings without a tool, and a hash of key-bearing text in a log is one more
thing to reason about.

## Design

- One function turns a URL into its host-only form: parse it with `reqwest::Url` (the `url`
  crate, already in the tree), clear the user, password, query and fragment, and set the path to
  `/`. `fbx-custody-node` exports it as `redacted(&str) -> String` (`#[doc(hidden)]`), and the
  drill uses it in place of its own copy. No `pub` item of the node crate names a `reqwest`
  type, so a `reqwest` upgrade in one crate never breaks the other's build.
- `redacted_error`, which makes a `reqwest::Error`'s URL host-only, stays private to each crate
  that keeps such errors. The drill's copy is built on the node's exported `redacted`.
- `fbx-custody-ethereum` keeps a private copy of its three small functions. It depends on no
  other crate of this repo (it is the Ethereum rail, beside the Bitcoin node rail), and one more
  dependency for them would join two rails that share nothing else. The table test runs on both
  copies of `redacted` with the same inputs and outputs, so they cannot drift apart unseen.
- `fbx-custody-ethereum::Rpc` gets a hand-written `Debug` that shows the host-only URL. The
  `Debug` of `PairedReader` and `Anvil` stays derived and so follows.
- `fbx-custody-node::Rpc`'s `Debug` shows the host-only URL in its `url` field.
- Every `reqwest::Error` that is kept or turned into text first has its URL made host-only in
  place, with `reqwest::Error::url_mut` (ethereum's three `Transport` sites, the node's
  `Link::call`, the drill's `Raw::call`).
- The node's quarantine text names each node by its host-only URL, and a wallet call's
  `Transport` detail names the wallet.
- `check/test_inventory.py` takes `--require <binary>...` and fails when a named test binary did
  not run or ran no test, so a renamed, deleted or emptied test file fails the check, not a
  reader's eye. A name matches a whole binary name only. CI and the README row require
  `tests/provider_urls_never_print.rs` and `tests/url_secrets_never_print.rs`.
- The names are not qualified by crate (cargo prints a test binary's path relative to its
  package): a test file moved to another crate still runs its tests, which is the outcome the
  row claims.

`Rpc::url()` in `fbx-custody-ethereum` still returns the whole URL: a caller who asks for it
gets it, and the tests use it to reach anvil.

## Existing tools considered

A web search (2026-11-20) for "reqwest Error without_url redact" and for the `secrecy` crate
found:

- **`reqwest::Error::without_url` and `url_mut`** (reqwest's own API; its docs warn that an
  error "may include the full URL used to make the Request" and name `without_url` as the way to
  remove it). Used: `url_mut`, as the spike below shows why.
- **`url::Url`** (already a dependency through reqwest): parsing and clearing the parts. Used.
- **`secrecy`** (`SecretString`): hides the whole value in `Debug` and zeroizes it. Not used: we
  want the host to print, and the URL is not a key we must wipe. It would add a crate.
- **`sensitive_url`** (0.1.0) and **`uv-redacted`**: URL wrappers that redact in `Debug`. Not
  used: a new, small crate for ten lines the `url` crate already gives, and `cargo deny` keeps
  one version of each crate.

### Spike (reqwest 0.13.5, the pinned version)

A scratch test (not kept) posted to `http://user:PASSWORD@127.0.0.1:<closed port>/v2/SECRETKEY?token=SECRET2`
on a port that was bound and then closed. The real output:

```text
DISPLAY: error sending request for url (http://127.0.0.1:37639/v2/SECRETKEY?token=SECRET2)
DEBUG: reqwest::Error { kind: Request, url: "http://127.0.0.1:37639/v2/SECRETKEY?token=SECRET2", source: hyper_util::client::legacy::Error(Connect, ConnectError("tcp connect error", 127.0.0.1:37639, Os { code: 111, kind: ConnectionRefused, message: "Connection refused" })) }
WITHOUT DISPLAY: error sending request
WITHOUT DEBUG: reqwest::Error { kind: Request, source: hyper_util::client::legacy::Error(Connect, ConnectError("tcp connect error", 127.0.0.1:37639, Os { code: 111, kind: ConnectionRefused, message: "Connection refused" })) }
SOURCE: client error (Connect) | hyper_util::client::legacy::Error(Connect, ConnectError("tcp connect error", 127.0.0.1:37639, Os { code: 111, kind: ConnectionRefused, message: "Connection refused" }))
SOURCE: tcp connect error | ConnectError("tcp connect error", 127.0.0.1:37639, Os { code: 111, kind: ConnectionRefused, message: "Connection refused" })
SOURCE: Connection refused (os error 111) | Os { code: 111, kind: ConnectionRefused, message: "Connection refused" }
ORIGIN: http://127.0.0.1:37639
```

What it shows:

1. reqwest already moves the user and password out of the URL into a header, so they never
   reach the error. The path and the query do.
2. `without_url()` removes the URL from `Display` and `Debug`, and the host with it: the
   `Display` text is then only `error sending request`.
3. The source chain holds the socket address and never the path or query.

So `url_mut` keeps the host for diagnosis and drops the rest, where `without_url` would drop
the host too.

A second spike (round 1) answered once from a local listener. A `500` answer gives
`HTTP status server error (500 Internal Server Error) for url (http://127.0.0.1:41095/SECRETPATH)`
from `error_for_status`, and `200` with the body `xyz` gives
`error decoding response body for url (http://127.0.0.1:35233/SECRETPATH)` from `.json()`. Both
hold the URL, so both sites need the redaction and a test. A listener that accepts and drops
each connection gives `error sending request for url (...)` with the source
`hyper::Error(IncompleteMessage)`. The host-only form of the edge cases, as the two table
tests check them (they pass at url 2.5.8):

| Input | Host-only form |
|---|---|
| `http://SECRETUSER:SECRETPASS@[::1]:8332/SECRETPATH?token=SECRET2#SECRETFRAG` | `http://[::1]:8332/` |
| `unix:/run/SECRETKEY` | `unix:/` |
| `localhost:18443/SECRETKEY` (parses as scheme `localhost`) | `localhost:%2F` |
| `not a url` | `an unparsable URL` |
| `https://h.example/#SECRETFRAG` | `https://h.example/` |

## Done when

Every fixture holds made-up secrets that cannot occur by chance (`SECRETUSER`, `SECRETPASS`,
`SECRETPATH`, `SECRETKEY`, `SECRET2`, `SECRETFRAG`). Each test asserts the exact host-only text
where the text is ours (a `url` field, an error's `Display`), and that no secret occurs anywhere
in the `Debug` text. A transport test reaches a listener on `127.0.0.1` that the test keeps bound
for its whole run, so no other process can take the port. Every transport test checks the
error's kind (ethereum `Error::Transport`, node `CustodyError::Transport` or `Quarantined`, drill
`DrillError::Backend`) before it checks any text, so a port collision reports as one and not as
a leak. Nothing needs the network.

| Test | What it proves | The wrong build that fails it |
|---|---|---|
| `fbx-custody-ethereum` unit `rpc_debug_shows_the_host_and_no_provider_secret` | `{:?}` and `{:#?}` of `Rpc` hold `url: "https://node.example/"` | `Rpc` with derived `Debug`; no `set_fragment` |
| `fbx-custody-ethereum` `paired_reader_debug_shows_the_hosts_and_no_provider_secret` | `{:?}` and `{:#?}` of `PairedReader`, both hosts, first then second | `Rpc` with derived `Debug` |
| `fbx-custody-ethereum` unit `a_transport_error_shows_the_host_and_no_provider_secret` | `{:?}` of `Error::Transport`; `{}` (exact) and `{:?}` of the inner `reqwest::Error`, and its `source()` chain, after `.send()` fails | `.send()`'s `Transport` built from the bare error |
| `fbx-custody-ethereum` unit `a_server_error_status_shows_the_host_and_no_provider_secret` | the same, for a `500` answer | `error_for_status`'s `Transport` built from the bare error |
| `fbx-custody-ethereum` unit `an_undecodable_answer_shows_the_host_and_no_provider_secret` | the same, for `200` with the body `xyz` | `.json()`'s `Transport` built from the bare error |
| `fbx-custody-ethereum` unit `redacted_shows_the_host_only_for_every_kind_of_url` | the table above, exactly | no `set_fragment`; any part not cleared |
| `fbx-custody-node` `node_rpc_debug_shows_the_host_and_no_url_secret` | `{:?}` and `{:#?}` of the node's `Rpc` hold `url: "http://node.example:8332/"` | `Debug` printing `url` whole |
| `fbx-custody-node` `an_unreachable_node_shows_the_host_and_no_url_secret` | `CustodyError::Transport` from `BitcoinNode::connect`; its `{}` exactly | `Link::call` keeping the bare error text |
| `fbx-custody-node` `redacted_shows_the_host_only_for_every_kind_of_url` | the table above, exactly, on the exported `redacted` | `redacted` not exported; no `set_fragment` |
| `fbx-custody-node` unit `a_quarantine_names_each_node_by_host_and_wallet_only` | two links on one host (`/SECRETPATH/a`, `/SECRETPATH/b`): `{}` exactly names each by `http://127.0.0.1:<port>/` with `(wallet w)`, and no number | the whole URL in the text; a `link <n>` number; no wallet name |
| `fbx-custody-drill` `settings_debug_shows_the_host_and_no_path_or_query` | `{:?}` and `{:#?}` of `Settings` hold `rpc_url: "http://127.0.0.1:18443/"` | `redacted` keeping the path and query |
| `fbx-custody-drill` `an_off_localhost_refusal_shows_the_host_and_no_path_or_query` | the refusal's `{}` exactly, and its `{:?}` | `redacted` keeping the path and query |
| `fbx-custody-drill` `an_unreachable_node_stops_the_drill_with_the_host_only` | `DrillError::Backend` from `Drill::open`; its `{}` exactly | the node's `Link::call` keeping the bare error text |
| `fbx-custody-drill` unit `a_raw_call_transport_error_shows_the_host_and_no_path_or_query` | `DrillError::Backend` from `Raw::call` when `.send()` fails; `{}` exactly | `Raw::call`'s `.send()` keeping the bare error |
| `fbx-custody-drill` unit `a_raw_call_server_error_shows_the_host_and_no_path_or_query` | the same, for a `500` answer with no body | `Raw::call`'s `.json()` keeping the bare error |
| `fbx-custody-drill` unit `a_raw_call_undecodable_answer_shows_the_host_and_no_path_or_query` | the same, for `200` with the body `xyz` | `Raw::call`'s `.json()` keeping the bare error |
| `check/test_inventory_selftest.py` | `--require` takes a log where every named binary ran tests, and refuses a named binary that did not run, one that ran 0 tests, and a prefix of a binary's name | `test_inventory.py` without `--require`, one that ignores it, one that takes 0 tests, one that matches a prefix |

Each test of round 0 fails on `main`. A round 1 test whose code landed in round 0 (a new
fixture, a new site's test) passes when it is added, and is proved by reverting its site: each
goes red when its piece of the change is reverted.

## Verify

| Claim | Command | Pass |
|---|---|---|
| No URL secret prints | `eval "$(check/anvil.sh)"`, `check/token_artifact.sh`, `eval "$(check/bitcoind.sh)"`, then `cargo test -p fbx-custody-ethereum -p fbx-custody-node -p fbx-custody-drill --locked > test.log 2>&1 && python3 check/test_inventory.py test.log --require tests/provider_urls_never_print.rs tests/url_secrets_never_print.rs` | `PASS`, exit 0 |
| `--require` fails hard | `python3 check/test_inventory_selftest.py` | `PASS`, exit 0 |

## Out of scope

- `Rpc::url()` still returns the whole URL to a caller who asks.
- `Anvil::start`'s panic text prints anvil's own local URL, which holds no key.
- `fbx-custody-ethereum::Error` gets no `Display` or `std::error::Error`; it has neither today.
- Where the provider URLs come from and how they are stored (`~/.config/fbx/eth-providers.env`
  and the service's settings) is spec 3b's.
- A key in the host itself (a provider that puts it in a subdomain): the host always prints.
  No provider this repo uses does that.
- Other README rows that name test binaries by eye (the node backend's row) keep their wording;
  they can move to `--require` later.
- Text a dependency prints on its own, such as a `tracing` span inside reqwest; nothing in this
  repo turns that on.
