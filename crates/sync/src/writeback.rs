//! Push queued local read/star/move intents to the IMAP server.
//!
//! The engine writes the user's intent into the local store with
//! [`postino_store::Store::enqueue_flag_intent`] and
//! [`postino_store::Store::enqueue_move_intent`]. This module replays those intents after the
//! session has logged in and discovered the folders, before any new mail is fetched or any
//! liveness scan runs. A transient failure keeps the intent for the next run and becomes a bounded
//! warning; a server `NO` for a vanished message or folder drops the intent.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use postino_net::{Flag, FlagMode, NetError, Session, UidSet};
use postino_store as store;

use crate::warnings::Warnings;
use crate::{SyncError, now_ms};

/// The most intents one run pushes, matching the store's page limit.
const INTENT_BATCH: u32 = 500;

/// Replay every queued flag and move intent for `account_id`.
///
/// `folder_wire_names` maps local folder ids to the names the server currently reports; an intent
/// whose source folder is no longer selectable is dropped, and a move whose target is missing is
/// kept with a recorded failure.
///
/// # Errors
///
/// Returns [`SyncError::Cancelled`] when `cancel` is set before an intent, a store error when an
/// intent cannot be read or updated, and a connection error when the session itself fails while
/// selecting a folder.
pub(crate) async fn push_pending_intents(
    session: &mut Session,
    store: &store::Store,
    account_id: &str,
    folder_wire_names: &HashMap<String, String>,
    cancel: &AtomicBool,
    warnings: &mut Warnings,
) -> Result<(), SyncError> {
    let intents = store.list_imap_intents(account_id, INTENT_BATCH)?;
    if intents.is_empty() {
        return Ok(());
    }
    let mut selected: Option<String> = None;
    for intent in intents {
        if cancel.load(Ordering::Relaxed) {
            return Err(SyncError::Cancelled);
        }
        let Some(source_wire) = folder_wire_names.get(&intent.source_folder_id).cloned() else {
            // The source folder is gone or no longer selectable: the intent can never be applied.
            store.complete_imap_intent(&intent.id)?;
            continue;
        };
        if selected.as_deref() != Some(source_wire.as_str()) {
            match session.select(&source_wire).await {
                Ok(_) => selected = Some(source_wire),
                Err(NetError::ServerNo { .. } | NetError::ServerBad { .. }) => {
                    selected = None;
                    record_failure(store, &intent, "the source folder cannot be selected", warnings)?;
                    continue;
                }
                Err(error) => return Err(SyncError::from(error)),
            }
        }
        match intent.kind {
            store::ImapIntentKind::Flags => push_flags(session, store, &intent, warnings).await?,
            store::ImapIntentKind::Move => {
                let Some(target_wire) = intent.target_folder_id.as_deref().and_then(|id| folder_wire_names.get(id)).cloned() else {
                    record_failure(store, &intent, "the target folder is not available on the server", warnings)?;
                    continue;
                };
                push_move(session, store, &intent, &target_wire, warnings).await?;
            }
        }
    }
    Ok(())
}

async fn push_flags(session: &mut Session, store: &store::Store, intent: &store::ImapIntent, warnings: &mut Warnings) -> Result<(), SyncError> {
    let uids = match UidSet::single(intent.source_uid) {
        Ok(uids) => uids,
        Err(error) => {
            record_failure(store, intent, &error.to_string(), warnings)?;
            return Ok(());
        }
    };
    let mut failure: Option<NetError> = None;
    if let Some(unread) = intent.unread {
        let mode = if unread { FlagMode::Remove } else { FlagMode::Add };
        if let Err(error) = session.store_flags(uids.clone(), &[Flag::Seen], mode).await {
            failure = Some(error);
        }
    }
    if failure.is_none()
        && let Some(starred) = intent.starred
    {
        let mode = if starred { FlagMode::Add } else { FlagMode::Remove };
        if let Err(error) = session.store_flags(uids.clone(), &[Flag::Flagged], mode).await {
            failure = Some(error);
        }
    }
    match failure {
        None | Some(NetError::ServerNo { .. }) => {
            store.complete_imap_intent(&intent.id)?;
        }
        Some(error) => record_failure(store, intent, &error.to_string(), warnings)?,
    }
    Ok(())
}

async fn push_move(
    session: &mut Session,
    store: &store::Store,
    intent: &store::ImapIntent,
    target_wire: &str,
    warnings: &mut Warnings,
) -> Result<(), SyncError> {
    let uids = match UidSet::single(intent.source_uid) {
        Ok(uids) => uids,
        Err(error) => {
            record_failure(store, intent, &error.to_string(), warnings)?;
            return Ok(());
        }
    };
    let result = if session.capabilities().move_ext() {
        session.uid_move(uids, target_wire).await
    } else {
        // RFC 6851 is optional: copy to the target, mark the source deleted, then expunge it.
        match session.uid_copy(uids.clone(), target_wire).await {
            Ok(()) => match session.store_flags(uids, &[Flag::Deleted], FlagMode::Add).await {
                Ok(()) => session.expunge().await.map(|_| ()),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        }
    };
    match result {
        Ok(()) => {
            store.complete_imap_intent(&intent.id)?;
            store.clear_message_imap_uid(&intent.message_id)?;
        }
        Err(NetError::ServerNo { .. }) => {
            store.complete_imap_intent(&intent.id)?;
        }
        Err(error) => record_failure(store, intent, &error.to_string(), warnings)?,
    }
    Ok(())
}

fn record_failure(store: &store::Store, intent: &store::ImapIntent, reason: &str, warnings: &mut Warnings) -> Result<(), SyncError> {
    store.record_imap_intent_failure(&intent.id, reason, now_ms())?;
    warnings.push(format!("queued server update for message {} failed and will be retried: {reason}", intent.message_id));
    Ok(())
}
