//! The lease clock counts time the host spends suspended (spec 3a-3, "Slice 1 plan", review
//! round 2): inside a Linux time namespace whose `CLOCK_BOOTTIME` runs 1000 s ahead of its
//! `CLOCK_MONOTONIC`, as suspended time would put it, `SystemClock` reads that gap. The child in
//! the namespace is this binary run with the extra filter `fbx-custody-clock-probe` (review round
//! 3), never chosen by an environment variable.

use std::time::Duration;

use fbx_custody_service::{Clock, SystemClock};

const PROBE: &str = "FBX_CUSTODY_CLOCK_PROBE";
const TEST: &str = "the_lease_clock_counts_suspended_time";
const CHILD: &str = "fbx-custody-clock-probe";
const AHEAD: i128 = 1_000_000_000_000;
const SLACK: i128 = 1_000_000_000;

fn nanos(d: Duration) -> i128 {
    i128::try_from(d.as_nanos()).expect("a reading in range")
}

fn gap() -> i128 {
    let clock = nanos(SystemClock::new().now());
    let monotonic = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let monotonic = i128::from(monotonic.tv_sec) * 1_000_000_000 + i128::from(monotonic.tv_nsec);
    clock - monotonic
}

#[test]
fn the_lease_clock_counts_suspended_time() {
    if std::env::args().skip(1).any(|arg| arg == CHILD) {
        println!("gap_ns={}", gap());
        return;
    }
    let outside = gap();
    let probe = std::process::Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--time",
            "--boottime",
            "1000",
            "--monotonic",
            "0",
        ])
        .arg(std::env::current_exe().expect("this test binary"))
        .args(["--exact", TEST, CHILD, "--nocapture", "--test-threads", "1"])
        .output()
        .unwrap_or_else(|e| panic!("unshare (util-linux) is required to run this test: {e}"));
    let stdout = String::from_utf8_lossy(&probe.stdout);
    assert!(
        probe.status.success(),
        "unshare could not run the probe in a user and time namespace: {}{stdout}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let inside: i128 = stdout
        .lines()
        .find_map(|line| line.split_once("gap_ns=").map(|(_, reading)| reading))
        .unwrap_or_else(|| panic!("the probe printed no reading: {stdout}"))
        .parse()
        .expect("a reading");
    let added = inside - outside;
    println!("\nadded_ns={added}");
    assert!(
        (added - AHEAD).abs() < SLACK,
        "a boot clock 1000 s ahead of the monotonic one adds {added} ns to SystemClock's reading, not 1000 s"
    );
}

#[test]
fn a_preset_probe_variable_does_not_skip_the_check() {
    let run = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", TEST, "--nocapture", "--test-threads", "1"])
        .env(PROBE, "1")
        .output()
        .expect("this test binary runs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "the clock test failed with {PROBE} preset: {}{stdout}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        stdout.lines().any(|line| line.starts_with("added_ns=")),
        "with {PROBE} preset the clock test did not measure the gap: {stdout}"
    );
}
