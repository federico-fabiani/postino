//! Engine write-through queues coalesced IMAP write-back intents for synced mail only.

use std::path::PathBuf;

use postino_core::Engine;
use postino_store::{Account, Address, Folder, FolderKind, ImapIntentKind, Message, MessageSummary, Store, StoreKey};

const ACCOUNT: &str = "acc_imap";
const INBOX: &str = "fld_inbox";
const ARCHIVE: &str = "fld_archive";
const DRAFTS: &str = "fld_drafts";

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
        self.dir.path().join("mail.db")
    }

    fn open(&self) -> Store {
        Store::open(&self.path(), &self.key).expect("open store")
    }

    fn seed(&self) {
        let store = self.open();
        store
            .upsert_account(&Account {
                id: ACCOUNT.to_owned(),
                name: "Studio".to_owned(),
                email: "studio@example.com".to_owned(),
                provider: "imap".to_owned(),
                signature: String::new(),
                created_at: 1_700_000_000_000,
            })
            .expect("account");
        for (id, name, kind) in
            [(INBOX, "INBOX", FolderKind::Inbox), (ARCHIVE, "Archive", FolderKind::Archive), (DRAFTS, "Drafts", FolderKind::Drafts)]
        {
            store
                .upsert_folder(&Folder {
                    id: id.to_owned(),
                    account_id: ACCOUNT.to_owned(),
                    name: name.to_owned(),
                    kind,
                    unread: 0,
                    total: 0,
                    uid_validity: Some(1),
                    uid_next: Some(100),
                    last_sync_at: None,
                })
                .expect("folder");
        }
        store.upsert_synced_message(&message("msg_synced", INBOX, Some(42), true, false), &[]).expect("synced message");
        store.upsert_message(&message("msg_draft", DRAFTS, None, true, false)).expect("local draft");
        store.upsert_message(&message("msg_zero", DRAFTS, Some(0), true, false)).expect("zero-uid local message");
    }
}

fn message(id: &str, folder_id: &str, uid: Option<u32>, unread: bool, starred: bool) -> Message {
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
            unread,
            starred,
            has_attachments: false,
            labels: Vec::new(),
        },
        uid,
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
fn flagging_a_synced_message_enqueues_and_coalesces_unread_and_starred() {
    let fixture = Fixture::new();
    fixture.seed();
    let mut engine = Engine::open(fixture.open()).expect("engine");

    engine.set_flags("msg_synced", Some(false), None).expect("mark read");
    engine.set_flags("msg_synced", None, Some(true)).expect("star");

    let store = fixture.open();
    let intents = store.list_imap_intents(ACCOUNT, 50).expect("list intents");
    assert_eq!(intents.len(), 1, "flag updates coalesce into one intent");
    let intent = &intents[0];
    assert_eq!(intent.kind, ImapIntentKind::Flags);
    assert_eq!(intent.message_id, "msg_synced");
    assert_eq!(intent.source_folder_id, INBOX);
    assert_eq!(intent.source_uid, 42);
    assert_eq!(intent.unread, Some(false));
    assert_eq!(intent.starred, Some(true));
    assert!(store.has_pending_flag_intent("msg_synced").expect("pending flag"));
}

#[test]
fn moving_a_synced_message_enqueues_and_moving_back_cancels_the_intent() {
    let fixture = Fixture::new();
    fixture.seed();
    let mut engine = Engine::open(fixture.open()).expect("engine");

    engine.move_message("msg_synced", ARCHIVE).expect("move to archive");
    {
        let store = fixture.open();
        let intents = store.list_imap_intents(ACCOUNT, 50).expect("list intents");
        assert_eq!(intents.len(), 1);
        let intent = &intents[0];
        assert_eq!(intent.kind, ImapIntentKind::Move);
        assert_eq!(intent.message_id, "msg_synced");
        assert_eq!(intent.source_folder_id, INBOX);
        assert_eq!(intent.source_uid, 42);
        assert_eq!(intent.target_folder_id.as_deref(), Some(ARCHIVE));
    }

    engine.move_message("msg_synced", INBOX).expect("move back to inbox");
    let store = fixture.open();
    assert!(store.list_imap_intents(ACCOUNT, 50).expect("list intents").is_empty(), "moving back cancels the pending move");
}

#[test]
fn local_drafts_without_a_server_uid_enqueue_no_intents() {
    let fixture = Fixture::new();
    fixture.seed();
    let mut engine = Engine::open(fixture.open()).expect("engine");

    engine.set_flags("msg_draft", Some(false), Some(true)).expect("flag local draft");
    engine.set_flags("msg_zero", Some(false), None).expect("flag zero-uid message");
    engine.move_message("msg_draft", ARCHIVE).expect("move local draft");
    engine.move_message("msg_zero", ARCHIVE).expect("move zero-uid message");

    let store = fixture.open();
    assert!(store.list_imap_intents(ACCOUNT, 50).expect("list intents").is_empty());
}
