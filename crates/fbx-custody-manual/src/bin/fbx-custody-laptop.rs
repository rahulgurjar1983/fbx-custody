//! `fbx-custody-laptop`: the owner's signing session on the laptop (spec 6 slice S6a), closed.
//!
//! It refuses to start: it reads no certificate and contacts no daemon, node or device.

use std::process::ExitCode;

fn main() -> ExitCode {
    fbx_custody_service::refuse_closed(
        "fbx-custody-laptop",
        "closed: slice S6f1 opens it before a device (spec 6)",
    )
}
