//! Write-back commands: `UID COPY`, `UID MOVE` and `EXPUNGE`.

use postino_net::{NetError, Session, UidSet};
use postino_testkit::{FakeServer, TlsFixture};

#[tokio::test]
async fn uid_copy_sends_the_set_and_quoted_mailbox() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl().await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 0 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        conn.expect("A0004 UID COPY 4,9:12 \"Archivio 2026\"").await;
        conn.send_line("A0004 OK [COPYUID 1 4,9:12 20,30:33] copied").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    session.select("INBOX").await.expect("select");
    session.uid_copy(UidSet::parse("4,9:12").expect("uid set"), "Archivio 2026").await.expect("copy");
    session.logout().await.expect("logout");
    server.finish().await;
}

#[tokio::test]
async fn uid_copy_maps_no_to_server_no() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl().await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 0 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        conn.expect("A0004 UID COPY 7 \"Missing\"").await;
        conn.send_line("A0004 NO [TRYCREATE] mailbox does not exist").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    session.select("INBOX").await.expect("select");
    let error = session.uid_copy(UidSet::single(7).expect("uid"), "Missing").await.expect_err("the server refused the copy");
    match &error {
        NetError::ServerNo { command, reason } => {
            assert_eq!(*command, "UID COPY");
            assert!(reason.contains("TRYCREATE"), "{reason}");
            assert!(reason.contains("mailbox does not exist"), "{reason}");
        }
        other => panic!("expected ServerNo, got {other:?}"),
    }
    session.logout().await.expect("logout");
    server.finish().await;
}

#[tokio::test]
async fn uid_move_drains_untagged_expunge_and_copyuid_when_move_is_advertised() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl_with("MOVE").await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 3 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        conn.expect("A0004 UID MOVE 1:3 \"Archivio\"").await;
        conn.send_line("* OK [COPYUID 1 1:3 101:103] copied").await;
        conn.send_line("* 3 EXPUNGE").await;
        conn.send_line("* 2 EXPUNGE").await;
        conn.send_line("A0004 OK [COPYUID 1 1:3 101:103] moved").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    assert!(session.capabilities().move_ext());
    session.select("INBOX").await.expect("select");
    session.uid_move(UidSet::parse("1:3").expect("uid set"), "Archivio").await.expect("move");
    session.logout().await.expect("logout");
    server.finish().await;
}

#[tokio::test]
async fn uid_move_without_move_capability_returns_unsupported_without_writing() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl().await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 0 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        // No UID MOVE may appear before this NOOP: the tag is still A0004.
        conn.expect("A0004 NOOP").await;
        conn.send_line("A0004 OK done").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    assert!(!session.capabilities().move_ext());
    session.select("INBOX").await.expect("select");
    let error = session.uid_move(UidSet::single(1).expect("uid"), "Archivio").await.expect_err("MOVE is not advertised");
    assert!(matches!(error, NetError::Unsupported { feature: "MOVE" }), "{error:?}");
    session.noop().await.expect("the session stays usable");
    drop(session);
    server.finish().await;
}

#[tokio::test]
async fn expunge_counts_untagged_expunge_responses() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl().await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 5 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        conn.expect("A0004 EXPUNGE").await;
        conn.send_line("* 5 EXPUNGE").await;
        conn.send_line("* 4 EXPUNGE").await;
        conn.send_line("* 2 EXPUNGE").await;
        conn.send_line("A0004 OK expunge completed").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    session.select("INBOX").await.expect("select");
    let count = session.expunge().await.expect("expunge");
    assert_eq!(count, 3);
    session.logout().await.expect("logout");
    server.finish().await;
}

#[tokio::test]
async fn control_characters_and_empty_sets_are_refused_before_any_network_write() {
    let tls = TlsFixture::generate();
    let server = FakeServer::start_tls(&tls, |mut conn| async move {
        conn.prepare_sasl_with("MOVE").await;
        conn.expect("A0003 SELECT \"INBOX\"").await;
        conn.send_line("* 0 EXISTS").await;
        conn.send_line("* OK [UIDVALIDITY 1] ok").await;
        conn.send_line("A0003 OK selected").await;
        // None of the refused calls may send a command: the tag must still be A0004.
        conn.expect("A0004 NOOP").await;
        conn.send_line("A0004 OK done").await;
    })
    .await;

    let mut session = Session::connect(server.config(&tls)).await.expect("connect");
    session.login().await.expect("login");
    session.select("INBOX").await.expect("select");

    let uid = UidSet::single(1).expect("uid");
    let error = session.uid_copy(UidSet::default(), "Archivio").await.expect_err("empty UID set");
    assert!(matches!(error, NetError::Protocol { .. }), "{error:?}");
    let error = session.uid_move(UidSet::default(), "Archivio").await.expect_err("empty UID set");
    assert!(matches!(error, NetError::Protocol { .. }), "{error:?}");

    let invalid =
        ["Archivio\r\nA0004 NOOP", "Archivio\nA0004 NOOP", "Archivio\rA0004 NOOP", "Archivio\u{0}2026", "Archivio\t2026", "Archivio\u{1}2026"];
    for name in invalid {
        let error = session.uid_copy(uid.clone(), name).await.expect_err("control character in mailbox");
        assert!(matches!(error, NetError::Protocol { .. }), "{name:?}: {error:?}");
        let error = session.uid_move(uid.clone(), name).await.expect_err("control character in mailbox");
        assert!(matches!(error, NetError::Protocol { .. }), "{name:?}: {error:?}");
    }

    session.noop().await.expect("no command was written before validation");
    drop(session);
    server.finish().await;
}
