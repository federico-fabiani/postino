//! `message_source`: exact retained RFC 5322 bytes when present, readable reconstruction otherwise.

mod support;

use base64::Engine as _;
use postino_core::engine::MAX_SOURCE_VIEW_BYTES;
use postino_core::{Engine, OpError};
use postino_store::FolderKind;
use serde_json::json;

use support::{ACCOUNT_ID, Harness, MemoryVault, seed_account};

#[test]
fn a_demo_message_reconstructs_its_headers_and_body() {
    let mut engine = Engine::demo();
    let result = engine.call("message_source", json!({ "id": "msg_001" })).expect("message_source");
    assert_eq!(result["id"], "msg_001");
    assert_eq!(result["exact"], false, "demo messages have no retained raw bytes");
    assert_eq!(result["truncated"], false);
    let source = result["source"].as_str().expect("source");
    assert_eq!(result["bytes"].as_u64(), Some(source.len() as u64));
    assert!(source.contains("From: Giulia Ferri <giulia.ferri@example.com>\r\n"), "{source}");
    assert!(source.contains("To: Federico <federico@example.it>\r\n"), "{source}");
    assert!(source.contains("Subject: Preventivo sito web — bozza finale\r\n"), "{source}");
    assert!(source.contains("Date: "), "{source}");
    assert!(source.contains("\r\n\r\nCiao Federico,\r\n\r\nho rivisto il preventivo"), "{source}");

    let direct = engine.message_source("msg_005").expect("direct engine source");
    assert_eq!(direct.id, "msg_005");
    assert!(!direct.exact);
    assert!(direct.source.contains("Subject: Benvenuto in Postino\r\n"), "{}", direct.source);
    assert!(direct.source.contains("<strong>Questa è la modalità demo.</strong>"), "{}", direct.source);
}

#[test]
fn retained_raw_bytes_are_returned_exactly() {
    let harness = Harness::new();
    let vault = MemoryVault::new();
    let store = harness.open();
    seed_account(&store, &vault, ACCOUNT_ID, 1, &[("inbox", "Posta in arrivo", FolderKind::Inbox)]);
    let mut engine = Engine::open(store).expect("engine");
    let original = postino_testkit::synthetic_message(1);
    let imported = engine
        .call("message_import", json!({ "account": ACCOUNT_ID, "eml_base64": base64::engine::general_purpose::STANDARD.encode(&original.raw) }))
        .expect("message_import");
    let id = imported["message"]["summary"]["id"].as_str().expect("id").to_owned();

    let store = harness.open();
    let hash = store.blobs().put(&original.raw).expect("raw blob");
    store.set_message_raw_blob_hash(&id, Some(&hash)).expect("retain raw");

    let result = engine.message_source(&id).expect("message_source");
    assert_eq!(result.id, id);
    assert!(result.exact);
    assert!(!result.truncated);
    assert_eq!(result.bytes, original.raw.len());
    assert_eq!(result.source, String::from_utf8_lossy(&original.raw));
    assert!(result.source.contains("Subject: Synthetic message 1"), "{}", result.source);
}

#[test]
fn a_rebuilt_stored_message_keeps_its_threading_headers_without_attachments() {
    let harness = Harness::new();
    let vault = MemoryVault::new();
    let store = harness.open();
    seed_account(&store, &vault, ACCOUNT_ID, 1, &[("inbox", "Posta in arrivo", FolderKind::Inbox)]);
    let mut engine = Engine::open(store).expect("engine");
    let raw = b"From: Ada <ada@example.com>\r\nTo: Bruno <bruno@example.com>\r\nDate: Tue, 27 Oct 2026 10:00:00 +0000\r\nMessage-ID: <reply@example.com>\r\nIn-Reply-To: <parent@example.com>\r\nReferences: <root@example.com> <parent@example.com>\r\nSubject: Re: preventivo\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGrazie.\r\n";
    let imported = engine
        .call("message_import", json!({ "account": ACCOUNT_ID, "eml_base64": base64::engine::general_purpose::STANDARD.encode(raw) }))
        .expect("message_import");
    let id = imported["message"]["summary"]["id"].as_str().expect("id").to_owned();

    let result = engine.message_source(&id).expect("message_source");
    assert!(!result.exact, "an ordinary row is reconstructed");
    assert!(result.source.contains("Message-ID: <reply@example.com>\r\n"), "{}", result.source);
    assert!(result.source.contains("In-Reply-To: <parent@example.com>\r\n"), "{}", result.source);
    assert!(result.source.contains("References: <root@example.com> <parent@example.com>\r\n"), "{}", result.source);
    assert!(result.source.contains("Grazie."), "{}", result.source);
}

#[test]
fn an_unknown_message_is_invalid_arguments() {
    let mut engine = Engine::demo();
    let error = engine.call("message_source", json!({ "id": "msg_missing" })).expect_err("unknown id");
    match error {
        OpError::InvalidArgs(message) => assert!(message.contains("unknown message") && message.contains("msg_missing"), "{message}"),
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
    let error = engine.call("message_source", json!({ "id": "msg_001", "extra": true })).expect_err("unknown field");
    assert!(matches!(error, OpError::InvalidArgs(_)), "{error:?}");
}

#[test]
fn message_source_is_registered_read_only_and_not_destructive() {
    let engine = Engine::demo();
    let defs = engine.tools();
    let def = defs.iter().find(|def| def.name == "message_source").expect("message_source registered");
    assert_eq!(def.title, "Show message source");
    assert_eq!(
        def.description,
        "Return the raw RFC 5322 source of a message (exact retained bytes when available, otherwise reconstructed headers and body, capped at 512 KiB). Read-only."
    );
    assert!(def.read_only);
    assert!(!def.destructive);
    assert!(!def.sensitive, "source is a local read with no credential");
    assert!(def.input_schema["required"].as_array().is_some_and(|required| required.iter().any(|field| field == "id")));
}

#[test]
fn a_large_reconstructed_source_is_capped_on_a_char_boundary() {
    let harness = Harness::new();
    let vault = MemoryVault::new();
    let store = harness.open();
    seed_account(&store, &vault, ACCOUNT_ID, 1, &[("inbox", "Posta in arrivo", FolderKind::Inbox)]);
    let mut engine = Engine::open(store).expect("engine");
    let body = "è".repeat(300 * 1024);
    let raw = format!(
        "From: Ada <ada@example.com>\r\nTo: Bruno <bruno@example.com>\r\nSubject: Grande\r\nDate: Tue, 27 Oct 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    );
    let imported = engine
        .call("message_import", json!({ "account": ACCOUNT_ID, "eml_base64": base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()) }))
        .expect("message_import");
    let id = imported["message"]["summary"]["id"].as_str().expect("id").to_owned();

    let result = engine.message_source(&id).expect("message_source");
    assert!(!result.exact);
    assert!(result.truncated);
    assert!(result.bytes > MAX_SOURCE_VIEW_BYTES);
    assert!(result.source.len() <= MAX_SOURCE_VIEW_BYTES);
    assert!(result.source.len() > MAX_SOURCE_VIEW_BYTES - 4, "only the split character is dropped");
    assert!(std::str::from_utf8(result.source.as_bytes()).is_ok());
}
