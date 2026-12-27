import sys
from pathlib import Path

def sub(path, old, new, count=1):
    p = Path(path)
    s = p.read_text()
    assert s.count(old) == count, (path, old, s.count(old))
    p.write_text(s.replace(old, new))

SERVICE = "crates/fbx-custody-service/src/"
MANUAL = "crates/fbx-custody-manual/"
name = sys.argv[1]
if name == "posted-is-pub-crate":
    sub(SERVICE + "provenance.rs", "    async fn posted(\n", "    pub(crate) async fn posted(\n")
elif name == "withdraw-connects-first":
    sub(MANUAL + "src/main.rs", '''    if std::env::var("FBX_MANUAL_DEVICE")''', '''    let _early = exchange.journal(fbx_custody_service::FIRST_CALL_BOUND).await;
    if std::env::var("FBX_MANUAL_DEVICE")''')
    sub(MANUAL + "src/main.rs", "async fn withdraw(_exchange: Exchange", "async fn withdraw(exchange: Exchange")
    sub(MANUAL + "src/main.rs", '''    refuse(
        "FBX_MANUAL_DEVICE: this build has''', '''    let _early = exchange.journal(fbx_custody_service::FIRST_CALL_BOUND).await;
    refuse(
        "FBX_MANUAL_DEVICE: this build has''')
elif name == "listener-takes-hot-settings":
    sub(SERVICE + "lib.rs", "        refuse_hot_settings()?;\n        Self::read()", "        Self::read()")
elif name == "closed-start-takes-hot-settings":
    sub(SERVICE + "lib.rs", "no_core_dumps().and_then(|()| refuse_hot_settings())", "no_core_dumps()")
elif name == "refusal-shows-the-value":
    sub(SERVICE + "lib.rs", '''if std::env::var_os(name).is_some() {
            return Err(Refused::new(name, "is set: only the hot service takes it"));''', '''if let Some(value) = std::env::var_os(name) {
            return Err(Refused::new(name, format!("is set: only the hot service takes it: {value:?}")));''')
elif name == "empty-is-taken":
    sub(SERVICE + "lib.rs", "if std::env::var_os(name).is_some() {", "if std::env::var_os(name).is_some_and(|value| !value.is_empty()) {")
elif name == "hot-service-refuses-too":
    sub(SERVICE + "lib.rs", "let listener = Listener::read()?;", "let listener = Listener::from_env()?;")
elif name == "ungated-signing-command":
    sub("crates/fbx-custody-node/src/write.rs", '''    async fn decode(&self, hex: &str)''', '''    /// Mutation: a signing command with no feature.
    ///
    /// # Errors
    /// As any call.
    pub async fn leaked(&self, psbt: &str) -> Result<Value, CustodyError> {
        self.call("walletprocesspsbt", json!([psbt, true]), true).await
    }

    async fn decode(&self, hex: &str)''')
elif name == "manual-selects-the-hot-node":
    sub(MANUAL + "Cargo.toml", '''[dependencies]
fbx-custody-api = { path = "../fbx-custody-api" }
fbx-custody-node = { path = "../fbx-custody-node" }''', '''[dependencies]
fbx-custody-api = { path = "../fbx-custody-api" }
fbx-custody-node = { path = "../fbx-custody-node", features = ["hot-wallet"] }''')
elif name == "red":
    sub(SERVICE + "lib.rs", "pub fn refuse_closed", "pub fn refuse_closed")
