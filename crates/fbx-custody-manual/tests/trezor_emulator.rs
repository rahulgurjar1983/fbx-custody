//! The pinned Trezor emulators answer their model and firmware through the pinned `trezorlib`
//! (spec 6, slices S6e0 and S6e0b): the Model T (`T2T1`), the Safe 5 (`T3T1`) and both hardware
//! revisions of the Safe 3 (`T2B1` and `T3B1`). `check/trezor_emulator.sh` fetches each emulator
//! by its pinned SHA-256 and exports `FBX_TREZOR_DIR`. This test hashes each emulator file itself,
//! has the gate start it in a container with no network, and reads the emulator's own answer,
//! including the `capabilities` field of its features: a Universal build names `Bitcoin_like` and
//! `Ethereum` there, and a Bitcoin-only build names neither. It is the only test in its binary, so
//! no other passing test can stand in for it, and it has no path that returns early.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const FIRMWARE: &str = "2.13.2";
const CLIENT: &str = "0.20.2";
const EMULATORS: [(&str, &str); 4] = [
    (
        "T2T1",
        "a5f70890c439e89b119916902f0cacdcf91e5eda892be0a10534abf36b1cdc13",
    ),
    (
        "T3T1",
        "d77c7699d66edd3c70c7134bba3e5d0aeea3d04bc57e4a8786901ef5c6abd806",
    ),
    (
        "T2B1",
        "125a0b1285c25546dc194322cb0aa3f820bbac79f39a7721b9c04b4e453b1288",
    ),
    (
        "T3B1",
        "19c5d91082096328760ecd46af94c1bef1f135f90a703476b001ba12d09f5ce8",
    ),
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sha256_hex(path: &Path) -> String {
    use std::fmt::Write;
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").expect("a string takes text");
            text
        })
}

#[test]
fn the_pinned_trezor_emulator_reports_the_expected_model() {
    let dir = PathBuf::from(std::env::var_os("FBX_TREZOR_DIR").expect(
        "FBX_TREZOR_DIR names the fetched emulators: eval \"$(check/trezor_emulator.sh)\"",
    ));
    for (model, pin) in EMULATORS {
        let file = dir.join(format!("trezor-emu-core-{model}-v{FIRMWARE}"));
        assert_eq!(
            sha256_hex(&file),
            pin,
            "{} is not the pinned emulator",
            file.display()
        );
    }
    let out = Command::new(repo().join("check/trezor_emulator.sh"))
        .arg("probe")
        .env("FBX_TREZOR_DIR", &dir)
        .output()
        .expect("the gate starts");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the gate exited {}: {stdout}{stderr}",
        out.status
    );
    let answers: Vec<Value> = stdout
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).expect("the emulator's answer is JSON"))
        .collect();
    assert_eq!(
        answers.len(),
        EMULATORS.len(),
        "one answer from each emulator: {stdout}{stderr}"
    );
    for ((model, _), answer) in EMULATORS.iter().zip(&answers) {
        assert_eq!(answer["model"], *model, "{answer}");
        assert_eq!(answer["version"], FIRMWARE, "{answer}");
        assert_eq!(answer["client"], CLIENT, "{answer}");
        let capabilities = answer["capabilities"]
            .as_array()
            .unwrap_or_else(|| panic!("the answer lists the features' capabilities: {answer}"));
        for universal in ["Bitcoin_like", "Ethereum"] {
            assert!(
                capabilities.iter().any(|name| name == universal),
                "the {model} emulator is not a Universal build: its capabilities lack {universal}: {answer}"
            );
        }
    }
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.starts_with("PASS: "))
            .count(),
        EMULATORS.len(),
        "one PASS line for each pinned model: {stdout}{stderr}"
    );
}
