# Spec 4: provider URLs never print

Status: draft 1 (tier A: security). From fbx-custody issue #16, found in the design review of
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

## Design

- One private function per crate turns a URL into its host-only form: parse it with
  `reqwest::Url` (the `url` crate, already in the tree), clear the user, password, query and
  fragment, and set the path to `/`. The drill's `redacted` becomes this function.
- `fbx-custody-ethereum::Rpc` gets a hand-written `Debug` that shows the host-only URL. The
  `Debug` of `PairedReader` and `Anvil` stays derived and so follows.
- `fbx-custody-node::Rpc`'s `Debug` shows the host-only URL in its `url` field.
- Every `reqwest::Error` that is kept or turned into text first has its URL made host-only in
  place, with `reqwest::Error::url_mut` (ethereum's three `Transport` sites, the node's
  `Link::call`, the drill's `Raw::call`).
- The node's quarantine text names each node by its host-only URL.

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

## Done when

Every test uses made-up secrets (`SECRETUSER`, `SECRETPASS`, `SECRETKEY`, `SECRET2`) and asserts
that the text holds none of them, nor the path `v2`, and does hold the host. A transport test
uses `127.0.0.1` on a port bound and then closed, so it needs no network.

| Test | What it proves | The wrong build that fails it |
|---|---|---|
| `fbx-custody-ethereum` unit `rpc_debug_shows_the_host_and_no_provider_secret` | `{:?}` and `{:#?}` of `Rpc` | `Rpc` with derived `Debug` (today) |
| `fbx-custody-ethereum` `paired_reader_debug_shows_the_hosts_and_no_provider_secret` | `{:?}` and `{:#?}` of `PairedReader`, both hosts shown | `Rpc` with derived `Debug` (today) |
| `fbx-custody-ethereum` unit `a_transport_error_shows_the_host_and_no_provider_secret` | `{:?}` of `Error::Transport`; `{}` and `{:?}` of the inner `reqwest::Error` and of every error in its `source()` chain | `Transport` built from the bare `reqwest::Error` (today) |
| `fbx-custody-node` `node_rpc_debug_shows_the_host_and_no_url_secret` | `{:?}` and `{:#?}` of the node's `Rpc` | `Debug` printing `url` whole (today) |
| `fbx-custody-node` `an_unreachable_node_shows_the_host_and_no_url_secret` | `{}` and `{:?}` of the `CustodyError::Transport` that `BitcoinNode::connect` returns | `Link::call` keeping the bare error text (today) |
| `fbx-custody-node` unit `a_quarantine_names_the_node_by_host_only` | `{}` and `{:?}` of the `CustodyError::Quarantined` that `confirm_all` returns | `confirm_all` naming the node by its whole URL (today) |
| `fbx-custody-drill` `settings_debug_shows_the_host_and_no_path_or_query` | `{:?}` and `{:#?}` of `Settings` | `redacted` keeping the path and query (today) |
| `fbx-custody-drill` `an_off_localhost_refusal_shows_the_host_and_no_path_or_query` | `{}` and `{:?}` of the refusal for a host off localhost | `redacted` keeping the path and query (today) |
| `fbx-custody-drill` `an_unreachable_node_stops_the_drill_with_the_host_only` | `{}` and `{:?}` of the `DrillError` from `Drill::open` against a closed port | the node's `Link::call` keeping the bare error text (today) |
| `fbx-custody-drill` unit `a_raw_call_transport_error_shows_the_host_and_no_path_or_query` | `{}` and `{:?}` of the `DrillError` from `Raw::call` against a closed port | `Raw::call` keeping the bare error text (today) |

Each test fails on `main` before the code change, and each goes red again when its piece of the
change is reverted.

## Verify

| Claim | Command | Pass |
|---|---|---|
| No URL secret prints | `eval "$(check/anvil.sh)"`, `check/token_artifact.sh`, `eval "$(check/bitcoind.sh)"`, then `cargo test -p fbx-custody-ethereum -p fbx-custody-node -p fbx-custody-drill --locked > test.log 2>&1 && python3 check/test_inventory.py test.log` | `PASS`, exit 0 |

## Out of scope

- `Rpc::url()` still returns the whole URL to a caller who asks.
- `Anvil::start`'s panic text prints anvil's own local URL, which holds no key.
- `fbx-custody-ethereum::Error` gets no `Display` or `std::error::Error`; it has neither today.
- Where the provider URLs come from and how they are stored (`~/.config/fbx/eth-providers.env`
  and the service's settings) is spec 3b's.
- Text a dependency prints on its own, such as a `tracing` span inside reqwest; nothing in this
  repo turns that on.
