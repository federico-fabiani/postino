//! Pending IMAP write-back intents: coalescing, cancellation, ordering, completion, failure
//! bounds and the account cascade.

use std::path::PathBuf;

use postino_store::{Account, Address, Folder, FolderKind, ImapIntentKind, Message, MessageSummary, Store, StoreKey};

const ACCOUNT: &str = "acc_intents";

struct Fixture {
    dir: tempfile::TempDir,
    key: StoreKey,
}

impl Fixture {
    fn new() -> Self {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("OS random source");
        Self { dir: tempfile::tempdir().expect("temp dir"), key: StoreKey::from_bytes(bytes) }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("intents.db")
    }

    fn open(&self) -> Store {
        let store = Store::open(&self.path(), &self.key).expect("open");
        if store.get_account(ACCOUNT).expect("account lookup").is_none() {
            let account = Account {
                id: ACCOUNT.to_owned(),
                name: "Studio".to_owned(),
                email: "studio@example.com".to_owned(),
                provider: "imap".to_owned(),
                signature: String::new(),
                created_at: 1_700_000_000_000,
            };
            store.upsert_account(&account).expect("account");
            for (id, name, kind) in [
                ("fld_inbox", "INBOX", FolderKind::Inbox),
                ("fld_a", "Archivio", FolderKind::Archive),
                ("fld_b", "Progetti", FolderKind::Custom),
                ("fld_c", "2026", FolderKind::Custom),
            ] {
                let folder = Folder {
                    id: id.to_owned(),
                    account_id: ACCOUNT.to_owned(),
                    name: name.to_owned(),
                    kind,
                    unread: 0,
                    total: 0,
                    uid_validity: Some(1),
                    uid_next: Some(2),
                    last_sync_at: None,
                };
                store.upsert_folder(&folder).expect("folder");
            }
        }
        store
    }
}

fn message(id: &str, folder_id: &str, uid: u32) -> Message {
    Message {
        summary: MessageSummary {
            id: id.to_owned(),
            account_id: ACCOUNT.to_owned(),
            folder_id: folder_id.to_owned(),
            thread_id: format!("thread_{id}"),
            from: Address::new("Giulia", "giulia@example.com"),
            to: vec![Address::new("Me", "me@example.com")],
            subject: format!("Messaggio {id}"),
            snippet: "corpo".to_owned(),
            date: 1_700_000_100_000,
            unread: true,
            starred: false,
            has_attachments: false,
            labels: Vec::new(),
        },
        uid: Some(uid),
        message_id: Some(format!("<{id}@example.com>")),
        cc: Vec::new(),
        bcc: Vec::new(),
        body_text: "corpo".to_owned(),
        body_html: None,
        remote_images: 0,
        size: Some(5),
    }
}

#[test]
fn enqueue_flag_intent_coalesces_unread_and_starred_updates() {
    let fixture = Fixture::new();
    let store = fixture.open();

    store.enqueue_flag_intent(ACCOUNT, "msg_1", "fld_inbox", 7, Some(true), None, 100).expect("first flag");
    store.enqueue_flag_intent(ACCOUNT, "msg_1", "fld_inbox", 7, None, Some(true), 200).expect("second flag");
    let intents = store.list_imap_intents(ACCOUNT, 50).expect("list");
    assert_eq!(intents.len(), 1, "flag updates for one message coalesce into one row");
    let intent = &intents[0];
    assert!(intent.id.starts_with("int_flag_"), "{}", intent.id);
    assert_eq!(intent.kind, ImapIntentKind::Flags);
    assert_eq!(intent.message_id, "msg_1");
    assert_eq!(intent.source_folder_id, "fld_inbox");
    assert_eq!(intent.source_uid, 7);
    assert_eq!(intent.target_folder_id, None);
    assert_eq!(intent.unread, Some(true));
    assert_eq!(intent.starred, Some(true));
    assert_eq!(intent.attempts, 0);
    assert_eq!(intent.last_error, None);
    assert_eq!(intent.created_at, 100);
    assert_eq!(intent.updated_at, 200);
    assert!(store.has_pending_flag_intent("msg_1").expect("pending flag"));
    assert!(!store.has_pending_move_intent("msg_1").expect("no move"));

    // A later explicit unread update merges without losing the starred update.
    store.enqueue_flag_intent(ACCOUNT, "msg_1", "fld_inbox", 7, Some(false), None, 300).expect("third flag");
    let intents = store.list_imap_intents(ACCOUNT, 50).expect("list");
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].unread, Some(false));
    assert_eq!(intents[0].starred, Some(true));
    assert_eq!(intents[0].updated_at, 300);

    // A local-only row and an empty update are no-ops.
    store.enqueue_flag_intent(ACCOUNT, "msg_2", "fld_inbox", 0, Some(true), Some(true), 400).expect("zero uid no-op");
    store.enqueue_flag_intent(ACCOUNT, "msg_2", "fld_inbox", 8, None, None, 400).expect("empty no-op");
    assert!(!store.has_pending_flag_intent("msg_2").expect("no intent"));
    assert_eq!(store.list_imap_intents(ACCOUNT, 50).expect("list").len(), 1);
}

#[test]
fn enqueue_move_intent_coalesces_chains_and_cancels_a_round_trip() {
    let fixture = Fixture::new();
    let store = fixture.open();

    store.enqueue_move_intent(ACCOUNT, "msg_1", "fld_a", 5, "fld_b", 100).expect("A -> B");
    store.enqueue_move_intent(ACCOUNT, "msg_1", "fld_b", 9, "fld_c", 200).expect("B -> C");
    let intents = store.list_imap_intents(ACCOUNT, 50).expect("list");
    assert_eq!(intents.len(), 1, "chained moves coalesce into one row");
    let intent = &intents[0];
    assert!(intent.id.starts_with("int_move_"), "{}", intent.id);
    assert_eq!(intent.kind, ImapIntentKind::Move);
    assert_eq!(intent.source_folder_id, "fld_a", "the original source folder is preserved");
    assert_eq!(intent.source_uid, 5, "the original source UID is preserved");
    assert_eq!(intent.target_folder_id.as_deref(), Some("fld_c"));
    assert_eq!(intent.unread, None);
    assert_eq!(intent.starred, None);
    assert_eq!(intent.created_at, 100);
    assert_eq!(intent.updated_at, 200);
    assert!(store.has_pending_move_intent("msg_1").expect("pending move"));
    assert!(!store.has_pending_flag_intent("msg_1").expect("no flags"));

    // Moving the message back to its original folder cancels the pending intent.
    store.enqueue_move_intent(ACCOUNT, "msg_1", "fld_c", 11, "fld_a", 300).expect("C -> A cancels");
    assert!(!store.has_pending_move_intent("msg_1").expect("cancelled"));
    assert!(store.list_imap_intents(ACCOUNT, 50).expect("list").is_empty());

    // A local-only row is a no-op.
    store.enqueue_move_intent(ACCOUNT, "msg_2", "fld_a", 0, "fld_b", 400).expect("zero uid no-op");
    assert!(!store.has_pending_move_intent("msg_2").expect("no intent"));
}

#[test]
fn list_is_oldest_first_and_clamps_the_limit() {
    let fixture = Fixture::new();
    let store = fixture.open();

    store.enqueue_flag_intent(ACCOUNT, "msg_b", "fld_inbox", 1, Some(true), None, 200).expect("b");
    store.enqueue_flag_intent(ACCOUNT, "msg_a", "fld_inbox", 2, Some(true), None, 100).expect("a");
    store.enqueue_move_intent(ACCOUNT, "msg_c", "fld_a", 3, "fld_b", 100).expect("c");

    let all = store.list_imap_intents(ACCOUNT, 50).expect("list");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].created_at, 100);
    assert_eq!(all[1].created_at, 100);
    assert_eq!(all[2].created_at, 200);
    assert!(
        (all[0].created_at, &all[0].id) < (all[1].created_at, &all[1].id),
        "ties break by id ascending: {:?}",
        all.iter().map(|intent| (&intent.id, intent.created_at)).collect::<Vec<_>>()
    );
    assert_eq!(all[2].message_id, "msg_b");

    let one = store.list_imap_intents(ACCOUNT, 0).expect("limit zero clamps to one");
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].created_at, 100);
    let capped = store.list_imap_intents(ACCOUNT, u32::MAX).expect("limit clamps to 500");
    assert_eq!(capped.len(), 3);
}

#[test]
fn completion_and_failures_update_the_intent() {
    let fixture = Fixture::new();
    let store = fixture.open();

    store.enqueue_flag_intent(ACCOUNT, "msg_1", "fld_inbox", 4, Some(true), Some(false), 100).expect("flag");
    store.enqueue_move_intent(ACCOUNT, "msg_1", "fld_a", 5, "fld_b", 100).expect("move");
    let intents = store.list_imap_intents(ACCOUNT, 50).expect("list");
    assert_eq!(intents.len(), 2);

    let flag_id = intents.iter().find(|intent| intent.kind == ImapIntentKind::Flags).expect("flag row").id.clone();
    let long_error = "è".repeat(300);
    store.record_imap_intent_failure(&flag_id, &long_error, 500).expect("record failure");
    let row = store.list_imap_intents(ACCOUNT, 50).expect("list").into_iter().find(|intent| intent.id == flag_id).expect("flag row still pending");
    assert_eq!(row.attempts, 1);
    assert_eq!(row.updated_at, 500);
    assert_eq!(row.created_at, 100, "a failure does not change the creation time");
    let last_error = row.last_error.as_deref().expect("error stored");
    assert!(last_error.len() <= 240, "error is bounded: {} bytes", last_error.len());
    assert!(last_error.chars().count() <= 240);
    assert!(last_error.chars().all(|character| character == 'è'), "a character was split");

    store.record_imap_intent_failure(&flag_id, "timeout", 600).expect("second failure");
    let row = store.list_imap_intents(ACCOUNT, 50).expect("list").into_iter().find(|intent| intent.id == flag_id).expect("flag row still pending");
    assert_eq!(row.attempts, 2);
    assert_eq!(row.last_error.as_deref(), Some("timeout"));
    assert_eq!(row.updated_at, 600);

    store.complete_imap_intent(&flag_id).expect("complete");
    assert!(!store.has_pending_flag_intent("msg_1").expect("flag complete"));
    assert!(store.has_pending_move_intent("msg_1").expect("move still pending"));
    assert_eq!(store.list_imap_intents(ACCOUNT, 50).expect("list").len(), 1);
}

#[test]
fn clear_message_imap_uid_clears_the_cached_uid() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.upsert_synced_message(&message("msg_uid", "fld_inbox", 9), &[]).expect("message");
    assert_eq!(store.get_message("msg_uid").expect("get").expect("row").uid, Some(9));

    store.clear_message_imap_uid("msg_uid").expect("clear uid");
    assert_eq!(store.get_message("msg_uid").expect("get").expect("row").uid, None);
    store.clear_message_imap_uid("missing_message").expect("clearing a missing message is a no-op");
}

#[test]
fn deleting_the_account_cascades_to_imap_intents() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.enqueue_flag_intent(ACCOUNT, "msg_1", "fld_inbox", 4, Some(true), None, 100).expect("flag");
    store.enqueue_move_intent(ACCOUNT, "msg_2", "fld_a", 5, "fld_b", 100).expect("move");
    assert_eq!(store.list_imap_intents(ACCOUNT, 50).expect("list").len(), 2);

    assert!(store.delete_account(ACCOUNT).expect("delete account"));
    assert!(store.list_imap_intents(ACCOUNT, 50).expect("list").is_empty(), "the account cascade left intents behind");
}
