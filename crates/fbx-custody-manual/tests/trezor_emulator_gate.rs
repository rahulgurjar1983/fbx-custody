//! The device gate fails and says why when an emulator is absent, when an emulator file does not
//! match its pinned SHA-256, when a pin is changed by one character, when the pinned client or
//! `docker` is missing, when no emulator folder is named, or when an emulator answers as a
//! Bitcoin-only build; it never skips (spec 6, slices S6e0 and S6e0b). Each case starts from the
//! emulators `check/trezor_emulator.sh` fetched into `FBX_TREZOR_DIR` with one thing taken away,
//! and needs no network.

use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

const FIRMWARE: &str = "2.13.2";
const T3T1_PIN: &str = "d77c7699d66edd3c70c7134bba3e5d0aeea3d04bc57e4a8786901ef5c6abd806";
const T2B1_PIN: &str = "125a0b1285c25546dc194322cb0aa3f820bbac79f39a7721b9c04b4e453b1288";
const MODELS: [&str; 4] = ["T2T1", "T3T1", "T2B1", "T3B1"];
const CAPABILITIES: &str = r#""capabilities": [c.name for c in f.capabilities],"#;
const BITCOIN_ONLY_T2B1: &str = r#""capabilities": [c.name for c in f.capabilities if f.internal_model != "T2B1" or c.name in ("Bitcoin", "Crypto", "Shamir", "ShamirGroups", "PassphraseEntry", "Translations")],"#;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn emulator(dir: &Path, model: &str) -> PathBuf {
    dir.join(format!("trezor-emu-core-{model}-v{FIRMWARE}"))
}

fn folder(work: &Path, name: &str) -> PathBuf {
    let dir = work.join(name);
    std::fs::create_dir(&dir).expect("a case folder");
    dir
}

fn link(from: &Path, to: &Path) {
    symlink(from, to)
        .unwrap_or_else(|error| panic!("{} -> {}: {error}", to.display(), from.display()));
}

fn refused(command: &mut Command, why: &str) {
    let out = command.output().expect("the gate starts");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "the gate must fail for {why:?}: {stdout}{stderr}"
    );
    assert!(
        stderr.contains(why),
        "the gate must say {why:?}: {stdout}{stderr}"
    );
    assert!(
        !stdout.contains("PASS") && !stdout.contains("export ") && !stdout.contains('{'),
        "nothing may pass or be exported when the gate fails for {why:?}: {stdout}"
    );
}

fn probe(script: &Path, dir: &Path) -> Command {
    let mut command = Command::new("bash");
    command.arg(script).arg("probe").env("FBX_TREZOR_DIR", dir);
    command
}

fn path_without_docker(work: &Path) -> OsString {
    let bin = folder(work, "bin-without-docker");
    let path = std::env::var_os("PATH").expect("a PATH");
    for dir in std::env::split_paths(&path) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.expect("a PATH entry");
            let name = entry.file_name();
            let to = bin.join(&name);
            if name != "docker" && std::fs::symlink_metadata(&to).is_err() {
                link(&entry.path(), &to);
            }
        }
    }
    bin.into_os_string()
}

#[test]
fn a_missing_emulator_fails_the_device_gate() {
    let fetched = PathBuf::from(std::env::var_os("FBX_TREZOR_DIR").expect(
        "FBX_TREZOR_DIR names the fetched emulators: eval \"$(check/trezor_emulator.sh)\"",
    ));
    let gate = repo().join("check/trezor_emulator.sh");
    let work = tempfile::tempdir().expect("a work folder");

    let absent = folder(work.path(), "absent");
    link(&emulator(&fetched, "T2T1"), &emulator(&absent, "T2T1"));
    link(&fetched.join("venv"), &absent.join("venv"));
    refused(
        &mut probe(&gate, &absent),
        &format!("{} is missing", emulator(&absent, "T3T1").display()),
    );

    let changed = folder(work.path(), "changed");
    link(&emulator(&fetched, "T2T1"), &emulator(&changed, "T2T1"));
    link(&fetched.join("venv"), &changed.join("venv"));
    std::fs::write(emulator(&changed, "T3T1"), b"not the emulator").expect("a changed file");
    refused(
        &mut probe(&gate, &changed),
        &format!(
            "{} does not have the pinned SHA-256 {T3T1_PIN}",
            emulator(&changed, "T3T1").display()
        ),
    );

    let absent_safe_3 = folder(work.path(), "absent-safe-3");
    for model in ["T2T1", "T3T1", "T2B1"] {
        link(&emulator(&fetched, model), &emulator(&absent_safe_3, model));
    }
    link(&fetched.join("venv"), &absent_safe_3.join("venv"));
    refused(
        &mut probe(&gate, &absent_safe_3),
        &format!("{} is missing", emulator(&absent_safe_3, "T3B1").display()),
    );

    let altered_safe_3 = folder(work.path(), "altered-safe-3");
    for model in ["T2T1", "T3T1", "T3B1"] {
        link(
            &emulator(&fetched, model),
            &emulator(&altered_safe_3, model),
        );
    }
    link(&fetched.join("venv"), &altered_safe_3.join("venv"));
    let mut bytes = std::fs::read(emulator(&fetched, "T2B1")).expect("the fetched T2B1 emulator");
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(emulator(&altered_safe_3, "T2B1"), bytes).expect("an altered file");
    refused(
        &mut probe(&gate, &altered_safe_3),
        &format!(
            "{} does not have the pinned SHA-256 {T2B1_PIN}",
            emulator(&altered_safe_3, "T2B1").display()
        ),
    );

    let no_client = folder(work.path(), "no-client");
    for model in MODELS {
        link(&emulator(&fetched, model), &emulator(&no_client, model));
    }
    refused(
        &mut probe(&gate, &no_client),
        &format!("{} is missing", no_client.join("venv/bin/python").display()),
    );

    let path = path_without_docker(work.path());
    refused(
        probe(&gate, &fetched).env("PATH", &path),
        "docker is required",
    );

    refused(
        Command::new("bash")
            .arg(&gate)
            .arg("probe")
            .env_remove("FBX_TREZOR_DIR"),
        "FBX_TREZOR_DIR is required",
    );

    let last = if T3T1_PIN.ends_with('0') { '1' } else { '0' };
    let one_off = format!("{}{last}", &T3T1_PIN[..T3T1_PIN.len() - 1]);
    let text = std::fs::read_to_string(&gate).expect("the gate's text");
    let pinned = format!("trezor_emu_sha256_T3T1={T3T1_PIN}");
    assert!(text.contains(&pinned), "the gate pins {pinned}");
    let copy = folder(work.path(), "check");
    link(&repo().join("check/trezor"), &copy.join("trezor"));
    let edited = copy.join("trezor_emulator.sh");
    std::fs::write(
        &edited,
        text.replace(&pinned, &format!("trezor_emu_sha256_T3T1={one_off}")),
    )
    .expect("the edited gate");
    std::fs::set_permissions(&edited, std::fs::Permissions::from_mode(0o755))
        .expect("the edited gate runs");
    let target = folder(work.path(), "fetch");
    for model in ["T2T1", "T3T1"] {
        std::fs::copy(emulator(&fetched, model), emulator(&target, model))
            .expect("a copy of the fetched emulator");
    }
    refused(
        Command::new("bash")
            .arg(&edited)
            .env("FBX_TREZOR_DIR", &target),
        &format!(
            "{} does not have the pinned SHA-256 {one_off}",
            emulator(&target, "T3T1").display()
        ),
    );
}

#[test]
fn a_bitcoin_only_emulator_fails_the_device_gate() {
    let fetched = PathBuf::from(std::env::var_os("FBX_TREZOR_DIR").expect(
        "FBX_TREZOR_DIR names the fetched emulators: eval \"$(check/trezor_emulator.sh)\"",
    ));
    let work = tempfile::tempdir().expect("a work folder");
    let copy = folder(work.path(), "check");
    let trezor = folder(&copy, "trezor");
    for name in ["inside.sh", "image.sh"] {
        std::fs::copy(repo().join("check/trezor").join(name), trezor.join(name))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    let text = std::fs::read_to_string(repo().join("check/trezor/probe.py")).expect("the probe");
    assert!(
        text.contains(CAPABILITIES),
        "the probe reports the features' capabilities as {CAPABILITIES}"
    );
    std::fs::write(
        trezor.join("probe.py"),
        text.replace(CAPABILITIES, BITCOIN_ONLY_T2B1),
    )
    .expect("a probe that reports T2B1 as a Bitcoin-only build");
    let gate = copy.join("trezor_emulator.sh");
    std::fs::copy(repo().join("check/trezor_emulator.sh"), &gate).expect("a copy of the gate");
    refused(
        &mut probe(&gate, &fetched),
        "the Trezor emulator T2B1 is a Bitcoin-only build: its features' capabilities name no Bitcoin_like and no Ethereum, so USDT could not be signed",
    );
}
