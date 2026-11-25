//! The test harness itself: a test server leaves no database or role behind (spec 3a-3, "Slice 1
//! plan", review round 1). It is its own test binary, so no other test makes databases beside it.

mod common;

use common::{Pki, Server, env};

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn counts() -> (i64, i64) {
    let (client, connection) =
        tokio_postgres::connect(&env("FBX_TEST_DATABASE_URL"), tokio_postgres::NoTls)
            .await
            .expect("PostgreSQL accepts the connection");
    tokio::spawn(connection);
    let databases: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_database WHERE datname LIKE 'fbx\\_custody\\_%'",
            &[],
        )
        .await
        .expect("a count")
        .get(0);
    let roles: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'fbx\\_writer\\_%'",
            &[],
        )
        .await
        .expect("a count")
        .get(0);
    (databases, roles)
}

#[tokio::test]
async fn a_server_leaves_no_database_or_role_behind() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let before = counts().await;
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let during = counts().await;
    assert_eq!(
        (during.0 - before.0, during.1 - before.1),
        (2, 1),
        "a server makes two databases and one role"
    );
    drop(server);
    assert_eq!(
        counts().await,
        before,
        "a dropped server leaves none behind"
    );
}

#[tokio::test]
async fn a_failed_setup_leaves_no_database_or_role_behind() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let before = counts().await;
    let pki = Pki::new();
    let setup = tokio::spawn(async move {
        Server::start_with(&pki, &[("FBX_SEAL_INTERVAL_MS", "not a number")]).await
    })
    .await;
    assert!(
        setup.as_ref().is_err_and(tokio::task::JoinError::is_panic),
        "the exchange refuses the setting after install, so the setup fails"
    );
    assert_eq!(counts().await, before, "a failed setup leaves none behind");
}
