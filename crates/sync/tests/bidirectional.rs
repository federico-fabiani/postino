//! Bidirectional sync: queued local flag/move intents reach the server, and remote flag changes
//! reconcile local rows without a pending intent blocking them.

mod support;

use postino_store::{FlagUpdate, Store};
use postino_sync::SyncOutcome;
use postino_testkit::{SharedMailbox, TestFolder, TestMessage, synthetic_message};
use support::{ACCOUNT_ID, Harness, RunningServer, assert_consistent, folder, message_by_header, messages_in, seeded, sync};

const NOW: i64 = 1_700_000_000_000;

fn sync_shared(store: &Store, shared: &SharedMailbox, advertise_move: bool) -> SyncOutcome {
    let shared = shared.clone();
    let server = RunningServer::start_handler(move |conn| async move {
        let _ = postino_testkit::serve_shared_mailbox(conn, shared, advertise_move).await;
    });
    let outcome = sync(store, &server).expect("shared mailbox sync");
    server.finish();
    outcome
}

#[test]
fn local_flag_changes_are_pushed_and_completed() {
    let harness = Harness::new();
    let store = seeded(&harness);
    let shared = SharedMailbox::new(vec![
        TestFolder::new("INBOX", 10).with_special_use("\\Inbox").with_messages(vec![TestMessage::synthetic(synthetic_message(1))]),
    ]);
    sync_shared(&store, &shared, false);

    let inbox = folder(&store, "INBOX");
    let row = message_by_header(&store, "synthetic-1@example.test");
    assert!(row.summary.unread);
    assert!(!row.summary.starred);
    let uid = row.uid.expect("the first sync assigned a UID");

    store.set_flags(std::slice::from_ref(&row.summary.id), FlagUpdate { unread: Some(false), starred: Some(true) }).expect("local flag edit");
    store.enqueue_flag_intent(ACCOUNT_ID, &row.summary.id, &inbox.id, uid, Some(false), Some(true), NOW).expect("queue flag intent");

    let outcome = sync_shared(&store, &shared, false);
    assert_eq!(outcome.fetched, 0);
    let server_inbox = shared.folder("INBOX").expect("server INBOX");
    let flags = &server_inbox.messages[0].flags;
    assert!(flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Seen")), "server flags missing \\Seen: {flags:?}");
    assert!(flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Flagged")), "server flags missing \\Flagged: {flags:?}");
    assert!(store.list_imap_intents(ACCOUNT_ID, 500).expect("intents").is_empty(), "the completed intent stayed queued");

    let after = message_by_header(&store, "synthetic-1@example.test");
    assert!(!after.summary.unread);
    assert!(after.summary.starred);
    assert_consistent(&store);
}

fn local_move_is_pushed(advertise_move: bool) {
    let harness = Harness::new();
    let store = seeded(&harness);
    let shared = SharedMailbox::new(vec![
        TestFolder::new("INBOX", 10).with_special_use("\\Inbox").with_messages(vec![TestMessage::synthetic(synthetic_message(1))]),
        TestFolder::new("Archive", 20).with_special_use("\\Archive"),
    ]);
    sync_shared(&store, &shared, advertise_move);

    let inbox = folder(&store, "INBOX");
    let archive = folder(&store, "Archive");
    let row = message_by_header(&store, "synthetic-1@example.test");
    let uid = row.uid.expect("the first sync assigned a UID");
    assert_eq!(row.summary.folder_id, inbox.id);

    store.move_messages(std::slice::from_ref(&row.summary.id), &archive.id).expect("local move");
    store.enqueue_move_intent(ACCOUNT_ID, &row.summary.id, &inbox.id, uid, &archive.id, NOW).expect("queue move intent");

    let outcome = sync_shared(&store, &shared, advertise_move);
    assert_eq!(outcome.fetched, 1, "the moved message was fetched into Archive once");

    let server_inbox = shared.folder("INBOX").expect("server INBOX");
    assert!(server_inbox.messages.is_empty(), "INBOX still has the moved message: {server_inbox:?}");
    let server_archive = shared.folder("Archive").expect("server Archive");
    assert_eq!(server_archive.messages.len(), 1, "Archive did not receive the moved message");
    assert_eq!(server_archive.messages[0].message_id.as_deref(), Some("<synthetic-1@example.test>"));
    let new_uid = server_archive.messages[0].uid;
    assert!(store.list_imap_intents(ACCOUNT_ID, 500).expect("intents").is_empty(), "the completed move intent stayed queued");

    let inbox_rows = messages_in(&store, &inbox.id);
    let archive_rows = messages_in(&store, &archive.id);
    assert!(inbox_rows.is_empty(), "local INBOX still has the moved message: {inbox_rows:?}");
    assert_eq!(archive_rows.len(), 1, "local Archive has a duplicate or is missing the message: {archive_rows:?}");
    let stored = store.get_message(&archive_rows[0].id).expect("message").expect("row");
    assert_eq!(stored.uid, Some(new_uid), "the local row did not adopt the new Archive UID");
    assert_eq!(stored.summary.folder_id, archive.id);
    assert_consistent(&store);
}

#[test]
fn local_move_is_pushed_with_uid_move_when_advertised() {
    local_move_is_pushed(true);
}

#[test]
fn local_move_falls_back_to_copy_delete_expunge_without_move() {
    local_move_is_pushed(false);
}

#[test]
fn remote_flag_changes_reconcile_into_the_local_store() {
    let harness = Harness::new();
    let store = seeded(&harness);
    let shared = SharedMailbox::new(vec![
        TestFolder::new("INBOX", 10).with_special_use("\\Inbox").with_messages(vec![TestMessage::synthetic(synthetic_message(1))]),
    ]);
    sync_shared(&store, &shared, false);

    let row = message_by_header(&store, "synthetic-1@example.test");
    assert!(row.summary.unread);
    assert!(!row.summary.starred);
    let uid = row.uid.expect("the first sync assigned a UID");
    assert!(shared.set_flags("INBOX", uid, &["\\Seen", "\\Flagged"]), "could not change server flags");

    let outcome = sync_shared(&store, &shared, false);
    assert_eq!(outcome.fetched, 0);
    assert_eq!(outcome.updated_flags, 1);
    assert!(
        !outcome.warnings.iter().any(|warning| warning.contains("differ from the server's read/starred flags")),
        "a reconciled flag change emitted a drift warning: {:?}",
        outcome.warnings
    );
    let after = message_by_header(&store, "synthetic-1@example.test");
    assert!(!after.summary.unread, "server \\Seen was not reconciled locally");
    assert!(after.summary.starred, "server \\Flagged was not reconciled locally");
    assert!(store.list_imap_intents(ACCOUNT_ID, 500).expect("intents").is_empty());
    assert_consistent(&store);
}
