//! The device gate fails and says why when an emulator is absent, when an emulator file does not
//! match its pinned SHA-256, when a pin is changed by one character, when the pinned client or
//! `docker` is missing, or when no emulator folder is named; it never skips (spec 6, slice S6e0).
//! Each case starts from the emulators `check/trezor_emulator.sh` fetched into `FBX_TREZOR_DIR`
//! with one thing taken away, and needs no network.

use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

const FIRMWARE: &str = "2.13.2";
const T3T1_PIN: &str = "d77c7699d66edd3c70c7134bba3e5d0aeea3d04bc57e4a8786901ef5c6abd806";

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
    let mut command = Command::new(script);
    command.arg("probe").env("FBX_TREZOR_DIR", dir);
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

    let no_client = folder(work.path(), "no-client");
    for model in ["T2T1", "T3T1"] {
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
        Command::new(&gate)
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
        Command::new(&edited).env("FBX_TREZOR_DIR", &target),
        &format!(
            "{} does not have the pinned SHA-256 {one_off}",
            emulator(&target, "T3T1").display()
        ),
    );
}
