//! `fbx-custody-daemon`: the custody host's keyless daemon (spec 6 slice S6a), closed.
//!
//! It refuses to start: it reads no certificate and contacts neither the exchange nor a node.

use std::process::ExitCode;

fn main() -> ExitCode {
    fbx_custody_service::refuse_closed(
        "fbx-custody-daemon",
        "closed: slice S6c opens it on a money journal (spec 6)",
    )
}
