//! Pending IMAP write-back intents.
//!
//! Local flag and move changes are coalesced into at most one pending row per `(message, kind)`:
//! a later flag change merges into the existing row, and a chain of moves collapses to the final
//! target (moving back to the original folder cancels the intent entirely). The worker drains the
//! list oldest-first and completes or records a failure without ever losing the local change.

use std::fmt::Write as _;

use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::model::{ImapIntent, ImapIntentKind};
use crate::repo::get_u32;
use crate::{Store, StoreError};

const INTENT_COLUMNS: &str =
    "id, account_id, message_id, kind, source_folder_id, source_uid, target_folder_id, unread, starred, attempts, last_error, created_at, updated_at";

/// Longest error text persisted on an intent, in bytes, cut on a character boundary.
const MAX_ERROR_BYTES: usize = 240;

fn new_intent_id(prefix: &str) -> Result<String, StoreError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut id = String::with_capacity(prefix.len() + bytes.len() * 2);
    id.push_str(prefix);
    for byte in bytes {
        // Writing to a String is infallible, and the buffer has room for the hex digits.
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

fn truncate_error(error: &str) -> String {
    let mut truncated = String::new();
    for character in error.chars() {
        if truncated.len() + character.len_utf8() > MAX_ERROR_BYTES {
            break;
        }
        truncated.push(character);
    }
    truncated
}

fn row_to_intent(row: &Row<'_>) -> rusqlite::Result<ImapIntent> {
    let raw_kind: String = row.get(3)?;
    let kind = ImapIntentKind::parse(&raw_kind).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(format!("unknown IMAP intent kind {raw_kind:?}"))),
        )
    })?;
    Ok(ImapIntent {
        id: row.get(0)?,
        account_id: row.get(1)?,
        message_id: row.get(2)?,
        kind,
        source_folder_id: row.get(4)?,
        source_uid: get_u32(row, 5)?,
        target_folder_id: row.get(6)?,
        unread: row.get::<_, Option<i64>>(7)?.map(|value| value != 0),
        starred: row.get::<_, Option<i64>>(8)?.map(|value| value != 0),
        attempts: get_u32(row, 9)?,
        last_error: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

impl Store {
    /// Queue a flag write-back, coalescing into an existing pending `flags` row for the message.
    ///
    /// A missing source UID (a local-only row) or an empty update (both flags `None`) is a no-op.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_flag_intent(
        &self,
        account_id: &str,
        message_id: &str,
        source_folder_id: &str,
        source_uid: u32,
        unread: Option<bool>,
        starred: Option<bool>,
        now: i64,
    ) -> Result<(), StoreError> {
        if source_uid == 0 || (unread.is_none() && starred.is_none()) {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let existing: Option<(String, Option<i64>, Option<i64>)> = tx
            .query_row(
                "SELECT id, unread, starred FROM imap_intents
                 WHERE message_id = ?1 AND kind = 'flags'
                 ORDER BY created_at ASC, id ASC LIMIT 1",
                [message_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((id, stored_unread, stored_starred)) = existing {
            let merged_unread = unread.or(stored_unread.map(|value| value != 0));
            let merged_starred = starred.or(stored_starred.map(|value| value != 0));
            tx.execute(
                "UPDATE imap_intents
                 SET unread = ?1, starred = ?2, updated_at = ?3, attempts = 0, last_error = NULL
                 WHERE id = ?4",
                params![merged_unread, merged_starred, now, id],
            )?;
        } else {
            let id = new_intent_id("int_flag_")?;
            tx.execute(
                "INSERT INTO imap_intents(
                     id, account_id, message_id, kind, source_folder_id, source_uid, target_folder_id,
                     unread, starred, attempts, last_error, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 'flags', ?4, ?5, NULL, ?6, ?7, 0, NULL, ?8, ?9)",
                params![id, account_id, message_id, source_folder_id, source_uid, unread, starred, now, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Queue a folder move write-back, coalescing into an existing pending `move` row for the
    /// message. A move back to the original source folder cancels the pending intent.
    pub fn enqueue_move_intent(
        &self,
        account_id: &str,
        message_id: &str,
        source_folder_id: &str,
        source_uid: u32,
        target_folder_id: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        if source_uid == 0 {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id, source_folder_id FROM imap_intents
                 WHERE message_id = ?1 AND kind = 'move'
                 ORDER BY created_at ASC, id ASC LIMIT 1",
                [message_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, original_source)) = existing {
            if target_folder_id == original_source {
                tx.execute("DELETE FROM imap_intents WHERE id = ?1", [id])?;
            } else {
                tx.execute(
                    "UPDATE imap_intents
                     SET target_folder_id = ?1, updated_at = ?2, attempts = 0, last_error = NULL
                     WHERE id = ?3",
                    params![target_folder_id, now, id],
                )?;
            }
        } else {
            let id = new_intent_id("int_move_")?;
            tx.execute(
                "INSERT INTO imap_intents(
                     id, account_id, message_id, kind, source_folder_id, source_uid, target_folder_id,
                     unread, starred, attempts, last_error, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 'move', ?4, ?5, ?6, NULL, NULL, 0, NULL, ?7, ?8)",
                params![id, account_id, message_id, source_folder_id, source_uid, target_folder_id, now, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Pending intents for one account, oldest first. `limit` is clamped to `1..=500`.
    pub fn list_imap_intents(&self, account_id: &str, limit: u32) -> Result<Vec<ImapIntent>, StoreError> {
        let limit = i64::from(limit.clamp(1, 500));
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {INTENT_COLUMNS} FROM imap_intents
             WHERE account_id = ?1
             ORDER BY created_at ASC, id ASC
             LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![account_id, limit], row_to_intent)?;
        let mut intents = Vec::new();
        for row in rows {
            intents.push(row?);
        }
        Ok(intents)
    }

    pub fn has_pending_flag_intent(&self, message_id: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM imap_intents WHERE message_id = ?1 AND kind = 'flags')", [message_id], |row| row.get(0))?)
    }

    pub fn has_pending_move_intent(&self, message_id: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM imap_intents WHERE message_id = ?1 AND kind = 'move')", [message_id], |row| row.get(0))?)
    }

    /// Remove a pending intent that the server has accepted.
    pub fn complete_imap_intent(&self, intent_id: &str) -> Result<(), StoreError> {
        self.conn.execute("DELETE FROM imap_intents WHERE id = ?1", [intent_id])?;
        Ok(())
    }

    /// Record a failed attempt without dropping the intent, keeping the last error bounded to
    /// 240 bytes on a character boundary.
    pub fn record_imap_intent_failure(&self, intent_id: &str, error: &str, now: i64) -> Result<(), StoreError> {
        let truncated = truncate_error(error);
        self.conn.execute(
            "UPDATE imap_intents
             SET attempts = attempts + 1, last_error = ?1, updated_at = ?2
             WHERE id = ?3",
            params![truncated, now, intent_id],
        )?;
        Ok(())
    }

    /// Clear the cached server UID of one message.
    pub fn clear_message_imap_uid(&self, message_id: &str) -> Result<(), StoreError> {
        if self.message_has_imap_uid_column()? {
            self.conn.execute("UPDATE messages SET imap_uid = 0 WHERE id = ?1", [message_id])?;
        } else {
            self.conn.execute("UPDATE messages SET uid = NULL WHERE id = ?1", [message_id])?;
        }
        Ok(())
    }

    fn message_has_imap_uid_column(&self) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare("PRAGMA table_info(messages)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for row in rows {
            if row? == "imap_uid" {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_truncation_respects_char_boundaries() {
        let ascii = "a".repeat(300);
        assert_eq!(truncate_error(&ascii).len(), MAX_ERROR_BYTES);
        let multibyte = "è".repeat(300);
        let truncated = truncate_error(&multibyte);
        assert!(truncated.len() <= MAX_ERROR_BYTES);
        assert!(truncated.chars().all(|character| character == 'è'));
        assert!(truncated.chars().count() <= MAX_ERROR_BYTES);
    }
}
