//! An in-memory mailbox that answers LIST/SELECT/FETCH for a whole test run.
//!
//! Hand-written scripts are the right tool for a protocol edge; a 2 000-message reconciliation
//! test needs a responder that stays correct while the client walks batches. [`serve_mailbox`]
//! answers the subset of IMAP that `postino-net` and `postino-sync` speak, from a [`TestFolder`]
//! list, and records every client line on the [`Conn`] it returns.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::responses::{
    EnvelopeAddress, EnvelopeFields, SelectStatus, fetch_body_response, fetch_envelope_line, fetch_uid_flags_labels_line, fetch_uid_flags_line,
    idle_continuation, list_line, select_lines,
};
use crate::server::Conn;
use crate::synthetic::SyntheticMessage;

/// One message in a fake folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestMessage {
    /// UID inside the folder.
    pub uid: u32,
    /// Wire flags, for example `"\\Seen"`.
    pub flags: Vec<String>,
    /// Complete RFC 5322 bytes.
    pub raw: Vec<u8>,
    /// `INTERNALDATE`, in `01-Jan-2024 10:00:00 +0000` form.
    pub internal_date: String,
    /// Header `Date`.
    pub date: String,
    /// Subject.
    pub subject: String,
    /// Sender display name.
    pub from_name: String,
    /// Sender local part.
    pub from_mailbox: String,
    /// Sender domain.
    pub from_host: String,
    /// `Message-ID`, angle brackets included.
    pub message_id: Option<String>,
    /// Gmail labels returned with the envelope when the script advertises `X-GM-EXT-1`.
    pub labels: Vec<String>,
}

impl TestMessage {
    /// Build a message from a [`SyntheticMessage`].
    #[must_use]
    pub fn synthetic(message: SyntheticMessage) -> Self {
        Self {
            uid: message.uid,
            flags: Vec::new(),
            raw: message.raw,
            internal_date: message.internal_date.to_owned(),
            date: message.date.to_owned(),
            subject: message.subject,
            from_name: message.from_name,
            from_mailbox: message.from_mailbox,
            from_host: message.from_host.to_owned(),
            message_id: Some(message.message_id),
            labels: Vec::new(),
        }
    }

    /// Add Gmail labels to the envelope. The owning script must advertise `X-GM-EXT-1`.
    #[must_use]
    pub fn with_labels(mut self, labels: &[&str]) -> Self {
        self.labels = labels.iter().map(|label| (*label).to_owned()).collect();
        self
    }

    /// Set the wire flags.
    #[must_use]
    pub fn with_flags(mut self, flags: &[&str]) -> Self {
        self.flags = flags.iter().map(|flag| (*flag).to_owned()).collect();
        self
    }

    /// Replace the `Message-ID` header and the envelope value with `message_id`.
    ///
    /// Used by the duplicate-identity test: two distinct bodies must carry the same header.
    #[must_use]
    pub fn with_message_id(mut self, message_id: &str) -> Self {
        let raw = String::from_utf8_lossy(&self.raw).into_owned();
        let mut rewritten = String::with_capacity(raw.len() + message_id.len());
        for line in raw.split_inclusive("\r\n") {
            if line.starts_with("Message-ID:") || line.starts_with("Message-Id:") {
                rewritten.push_str("Message-ID: ");
                rewritten.push_str(message_id);
                rewritten.push_str("\r\n");
            } else {
                rewritten.push_str(line);
            }
        }
        self.raw = rewritten.into_bytes();
        self.message_id = Some(message_id.to_owned());
        self
    }

    /// The `FETCH` line this message answers a UID/FLAGS-only fetch with.
    #[must_use]
    pub fn flags_line(&self, sequence: u32) -> String {
        let flags = self.flags.iter().map(String::as_str).collect::<Vec<_>>();
        fetch_uid_flags_line(sequence, self.uid, &flags)
    }

    /// The `FETCH` line for a Gmail liveness scan, including `X-GM-LABELS`.
    #[must_use]
    pub fn flags_labels_line(&self, sequence: u32) -> String {
        let flags = self.flags.iter().map(String::as_str).collect::<Vec<_>>();
        fetch_uid_flags_labels_line(sequence, self.uid, &flags, &self.labels)
    }

    /// The `FETCH` line this message answers with.
    #[must_use]
    pub fn envelope_line(&self, sequence: u32) -> String {
        let name = (!self.from_name.is_empty()).then_some(self.from_name.as_str());
        let flags = self.flags.iter().map(String::as_str).collect::<Vec<_>>();
        let fields = EnvelopeFields {
            uid: self.uid,
            flags: &flags,
            internal_date: &self.internal_date,
            size: u32::try_from(self.raw.len()).unwrap_or(u32::MAX),
            date: &self.date,
            subject: &self.subject,
            from: Some(EnvelopeAddress { name, mailbox: &self.from_mailbox, host: &self.from_host }),
            to: Some(EnvelopeAddress::named("Postino Test", "postino", "example.test")),
            cc: None,
            message_id: self.message_id.as_deref(),
        };
        let line = fetch_envelope_line(sequence, &fields);
        if self.labels.is_empty() {
            return line;
        }
        let labels = self.labels.iter().map(|label| crate::responses::quoted(label)).collect::<Vec<_>>().join(" ");
        match line.strip_suffix(')') {
            Some(prefix) => format!("{prefix} X-GM-LABELS ({labels}))"),
            None => line,
        }
    }
}

/// One folder in a fake mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFolder {
    /// Decoded display name.
    pub name: String,
    /// Name exactly as the server reports it and the client sends it back.
    pub wire_name: String,
    /// Special-use attribute, for example `"\\Sent"`.
    pub special_use: Option<String>,
    /// Hierarchy delimiter.
    pub delimiter: char,
    /// `UIDVALIDITY`.
    pub uid_validity: u32,
    /// Messages, kept sorted by UID.
    pub messages: Vec<TestMessage>,
    /// Whether `SELECT` succeeds (`false` for a `\Noselect` container).
    pub selectable: bool,
}

impl TestFolder {
    /// A selectable folder with no messages.
    #[must_use]
    pub fn new(name: &str, uid_validity: u32) -> Self {
        Self {
            name: name.to_owned(),
            wire_name: name.to_owned(),
            special_use: None,
            delimiter: '/',
            uid_validity,
            messages: Vec::new(),
            selectable: true,
        }
    }

    /// Give the folder an RFC 6154 special-use attribute.
    #[must_use]
    pub fn with_special_use(mut self, attribute: &str) -> Self {
        self.special_use = Some(attribute.to_owned());
        self
    }

    /// Fill the folder, sorting by UID.
    #[must_use]
    pub fn with_messages(mut self, messages: Vec<TestMessage>) -> Self {
        self.messages = messages;
        self.messages.sort_by_key(|message| message.uid);
        self
    }

    /// Make the folder a `\Noselect` container.
    #[must_use]
    pub fn noselect(mut self) -> Self {
        self.selectable = false;
        self
    }

    /// Append one message and keep the UID order.
    pub fn add(&mut self, message: TestMessage) {
        self.messages.push(message);
        self.messages.sort_by_key(|message| message.uid);
    }

    /// The UID the server will assign next.
    #[must_use]
    pub fn uid_next(&self) -> u32 {
        self.messages.iter().map(|message| message.uid).max().unwrap_or(0).saturating_add(1)
    }
}

/// A way to break a scripted mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailPoint {
    /// Close the connection when the Nth `SELECT`/`EXAMINE` arrives (1-based).
    OnSelect(u32),
    /// Close the connection instead of answering the Nth body fetch (1-based).
    OnBody(u32),
    /// Close the connection instead of answering the Nth envelope fetch (1-based).
    OnEnvelopeFetch(u32),
    /// Close the connection instead of answering the Nth UID/FLAGS-only fetch (1-based).
    OnFlagsFetch(u32),
}

/// What a scripted mailbox should do beyond answering commands.
#[derive(Default, Clone)]
pub struct MailboxScript {
    /// Close the connection at this point.
    pub fail: Option<FailPoint>,
    /// Set the flag when the Nth body fetch arrives, before it is answered (1-based). The client
    /// commits that message and stops before the next one.
    pub cancel_after_body: Option<(u32, Arc<AtomicBool>)>,
    /// Set the flag when the Nth UID/FLAGS-only fetch arrives, before it is answered (1-based).
    pub cancel_after_flags: Option<(u32, Arc<AtomicBool>)>,
    /// UIDs whose body is answered with a bare `OK` and no `FETCH`: the message vanished.
    pub vanish_bodies: Vec<u32>,
    /// Omit `UIDNEXT` from `SELECT`.
    pub omit_uidnext: bool,
    /// Advertise this `UIDNEXT` instead of the real one, to fake a stale or low hint.
    pub uid_next_hint: Option<u32>,
    /// Advertise this `EXISTS` instead of the real count, to fake a wrong liveness hint.
    pub exists_hint: Option<u32>,
    /// Advertise Gmail's `X-GM-EXT-1`, so the client requests and reads `X-GM-LABELS`.
    pub gmail: bool,
}

impl MailboxScript {
    /// Close the connection at `point`.
    #[must_use]
    pub fn fail(mut self, point: FailPoint) -> Self {
        self.fail = Some(point);
        self
    }

    /// Set `cancel` when the `after`th body fetch arrives.
    #[must_use]
    pub fn cancel_after_body(mut self, after: u32, cancel: Arc<AtomicBool>) -> Self {
        self.cancel_after_body = Some((after, cancel));
        self
    }

    /// Set `cancel` when the `after`th UID/FLAGS-only fetch arrives.
    #[must_use]
    pub fn cancel_after_flags(mut self, after: u32, cancel: Arc<AtomicBool>) -> Self {
        self.cancel_after_flags = Some((after, cancel));
        self
    }

    /// Answer this UID's body fetch with no body.
    #[must_use]
    pub fn vanish_body(mut self, uid: u32) -> Self {
        self.vanish_bodies.push(uid);
        self
    }

    /// Do not advertise `UIDNEXT`.
    #[must_use]
    pub fn without_uidnext(mut self) -> Self {
        self.omit_uidnext = true;
        self
    }

    /// Advertise a fake `UIDNEXT`.
    #[must_use]
    pub fn with_uid_next_hint(mut self, uid_next: u32) -> Self {
        self.uid_next_hint = Some(uid_next);
        self
    }

    /// Advertise Gmail's `X-GM-EXT-1`; messages may then carry labels.
    #[must_use]
    pub fn gmail(mut self) -> Self {
        self.gmail = true;
        self
    }

    /// Advertise a fake `EXISTS`.
    #[must_use]
    pub fn with_exists_hint(mut self, exists: u32) -> Self {
        self.exists_hint = Some(exists);
        self
    }
}

/// Mutable mailbox state shared between a server handler and the test that drives it.
///
/// Clone the handle to give the server and the assertions access to the same folders: a test can
/// inspect the final flags and messages after a sync run, or change server flags between two runs.
#[derive(Debug, Clone, Default)]
pub struct SharedMailbox(
    /// The folders behind a mutex; both sides share the same allocation.
    pub Arc<Mutex<Vec<TestFolder>>>,
);

impl SharedMailbox {
    /// Wrap `folders` in shared state.
    #[must_use]
    pub fn new(folders: Vec<TestFolder>) -> Self {
        Self(Arc::new(Mutex::new(folders)))
    }

    /// Clone the underlying shared handle.
    #[must_use]
    pub fn handle(&self) -> Arc<Mutex<Vec<TestFolder>>> {
        Arc::clone(&self.0)
    }

    /// A snapshot of every folder and message as the server currently sees it.
    #[must_use]
    pub fn folders(&self) -> Vec<TestFolder> {
        lock_folders(self).clone()
    }

    /// One folder snapshot by wire name.
    #[must_use]
    pub fn folder(&self, name: &str) -> Option<TestFolder> {
        lock_folders(self).iter().find(|folder| folder.wire_name == name).cloned()
    }

    /// Mutate the shared folders directly, for example to change server flags between two sync
    /// runs.
    pub fn with_folders<T>(&self, operation: impl FnOnce(&mut Vec<TestFolder>) -> T) -> T {
        let mut folders = lock_folders(self);
        operation(&mut folders)
    }

    /// Replace one message's flags in a folder, returning `false` when the folder or UID is
    /// missing.
    pub fn set_flags(&self, folder_name: &str, uid: u32, flags: &[&str]) -> bool {
        let mut folders = lock_folders(self);
        let Some(folder) = folders.iter_mut().find(|folder| folder.wire_name == folder_name) else {
            return false;
        };
        let Some(message) = folder.messages.iter_mut().find(|message| message.uid == uid) else {
            return false;
        };
        message.flags = flags.iter().map(|flag| (*flag).to_owned()).collect();
        true
    }
}

impl From<Vec<TestFolder>> for SharedMailbox {
    fn from(folders: Vec<TestFolder>) -> Self {
        Self::new(folders)
    }
}

impl From<Arc<Mutex<Vec<TestFolder>>>> for SharedMailbox {
    fn from(folders: Arc<Mutex<Vec<TestFolder>>>) -> Self {
        Self(folders)
    }
}

fn lock_folders(shared: &SharedMailbox) -> MutexGuard<'_, Vec<TestFolder>> {
    match shared.0.lock() {
        Ok(folders) => folders,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Answer IMAP commands from `folders` until the client logs out or closes the connection.
///
/// The handler is deliberately strict: `STORE`, `EXPUNGE`, `COPY`, `MOVE` and `APPEND` are answered
/// `BAD`, so a sync run that mutates the server fails the test instead of passing silently.
pub async fn serve_mailbox(conn: Conn, folders: Vec<TestFolder>) -> Conn {
    serve_mailbox_with(conn, folders, MailboxScript::default()).await
}

/// [`serve_mailbox`] with failure and cancellation hooks.
pub async fn serve_mailbox_with(conn: Conn, folders: Vec<TestFolder>, script: MailboxScript) -> Conn {
    let mut conn = conn;
    let extra = if script.gmail { "X-GM-EXT-1" } else { "" };
    conn.prepare_sasl_with(extra).await;
    serve_mailbox_inner(conn, folders, script).await
}

/// [`serve_mailbox`] for an account that authenticates with `AUTHENTICATE XOAUTH2`.
pub async fn serve_mailbox_with_xoauth2(conn: Conn, folders: Vec<TestFolder>, script: MailboxScript, token: &str) -> Conn {
    let mut conn = conn;
    let expected = crate::expected_xoauth2(crate::USER, token);
    let extra = if script.gmail { "X-GM-EXT-1" } else { "" };
    conn.prepare_xoauth2_with(&expected, extra).await;
    serve_mailbox_inner(conn, folders, script).await
}

async fn serve_mailbox_inner(mut conn: Conn, folders: Vec<TestFolder>, script: MailboxScript) -> Conn {
    let mut selected: Option<usize> = None;
    let mut selects = 0u32;
    let mut bodies = 0u32;
    let mut envelopes = 0u32;
    let mut flags_fetches = 0u32;
    loop {
        let Some(line) = conn.read_line_opt().await else { return conn };
        let Some((tag, rest)) = line.split_once(' ') else { return conn };
        let mut pieces = rest.splitn(2, ' ');
        let verb = pieces.next().unwrap_or_default();
        let arguments = pieces.next().unwrap_or_default();
        match verb {
            "LOGOUT" => {
                conn.send_line("* BYE closing").await;
                conn.send_line(&format!("{tag} OK logout completed")).await;
                return conn;
            }
            "CAPABILITY" => {
                let extra = if script.gmail { " X-GM-EXT-1" } else { "" };
                conn.send_line(&format!("* CAPABILITY IMAP4rev1 AUTH=PLAIN IDLE{extra}")).await;
                conn.send_line(&format!("{tag} OK done")).await;
            }
            "NOOP" => conn.send_line(&format!("{tag} OK done")).await,
            "LIST" => {
                for folder in &folders {
                    let mut attributes = vec![if folder.selectable { "\\HasNoChildren" } else { "\\Noselect" }];
                    if let Some(special_use) = &folder.special_use {
                        attributes.push(special_use);
                    }
                    conn.send_line(&list_line(&attributes, Some(folder.delimiter), &folder.wire_name)).await;
                }
                conn.send_line(&format!("{tag} OK list completed")).await;
            }
            "SELECT" | "EXAMINE" => {
                selects = selects.saturating_add(1);
                if script.fail == Some(FailPoint::OnSelect(selects)) {
                    return conn;
                }
                let Some(name) = parse_mailbox(arguments) else {
                    conn.send_line(&format!("{tag} BAD invalid mailbox name")).await;
                    continue;
                };
                let Some(index) = folders.iter().position(|folder| folder.selectable && folder.wire_name == name) else {
                    conn.send_line(&format!("{tag} NO [NONEXISTENT] no such mailbox")).await;
                    continue;
                };
                let folder = &folders[index];
                let exists = script.exists_hint.unwrap_or_else(|| u32::try_from(folder.messages.len()).unwrap_or(u32::MAX));
                let uid_next = if script.omit_uidnext { None } else { Some(script.uid_next_hint.unwrap_or_else(|| folder.uid_next())) };
                let status = SelectStatus { exists, recent: 0, uid_validity: folder.uid_validity, uid_next };
                for response in select_lines(&status) {
                    conn.send_line(&response).await;
                }
                conn.send_line(&format!("{tag} OK [READ-WRITE] {} completed", if verb == "SELECT" { "SELECT" } else { "EXAMINE" })).await;
                selected = Some(index);
            }
            "UID" => {
                let Some(rest) = arguments.strip_prefix("FETCH ") else {
                    conn.send_line(&format!("{tag} BAD unsupported UID command")).await;
                    continue;
                };
                let Some((set, items)) = rest.split_once(' ') else {
                    conn.send_line(&format!("{tag} BAD missing FETCH items")).await;
                    continue;
                };
                let Some(folder) = selected.and_then(|index| folders.get(index)) else {
                    conn.send_line(&format!("{tag} NO [NONEXISTENT] no mailbox selected")).await;
                    continue;
                };
                if items.contains("BODY.PEEK[]") {
                    bodies = bodies.saturating_add(1);
                    if script.fail == Some(FailPoint::OnBody(bodies)) {
                        return conn;
                    }
                    let Some(uid) = set.parse::<u32>().ok().filter(|uid| *uid != 0) else {
                        conn.send_line(&format!("{tag} BAD invalid UID")).await;
                        continue;
                    };
                    let Some((sequence, message)) = folder.messages.iter().enumerate().find(|(_, message)| message.uid == uid) else {
                        conn.send_line(&format!("{tag} OK no such message")).await;
                        continue;
                    };
                    // Set the flag before answering: the client has already passed its check for
                    // this message, so it commits it and stops before the next one. Setting it after
                    // the write would be a race with the client's next check.
                    if let Some((after, cancel)) = &script.cancel_after_body
                        && *after == bodies
                    {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    if script.vanish_bodies.contains(&uid) {
                        // A real server answers a fetch of an expunged UID with a bare OK.
                        conn.send_line(&format!("{tag} OK done")).await;
                        continue;
                    }
                    let sequence = u32::try_from(sequence).unwrap_or(u32::MAX).saturating_add(1);
                    conn.send_bytes(&fetch_body_response(sequence, uid, &message.raw)).await;
                    conn.send_line(&format!("{tag} OK done")).await;
                    continue;
                }
                if matches!(items.trim(), "(UID FLAGS)" | "(UID FLAGS X-GM-LABELS)") {
                    flags_fetches = flags_fetches.saturating_add(1);
                    if script.fail == Some(FailPoint::OnFlagsFetch(flags_fetches)) {
                        return conn;
                    }
                    // Set the flag before answering, so the client's next window check sees it.
                    if let Some((after, cancel)) = &script.cancel_after_flags
                        && *after == flags_fetches
                    {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    let Some(ranges) = parse_ranges(set) else {
                        conn.send_line(&format!("{tag} BAD invalid UID set")).await;
                        continue;
                    };
                    for (index, message) in folder.messages.iter().enumerate() {
                        if !ranges.iter().any(|(start, end)| message.uid >= *start && message.uid <= *end) {
                            continue;
                        }
                        let sequence = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
                        if items.trim() == "(UID FLAGS X-GM-LABELS)" {
                            conn.send_line(&message.flags_labels_line(sequence)).await;
                        } else {
                            conn.send_line(&message.flags_line(sequence)).await;
                        }
                    }
                    conn.send_line(&format!("{tag} OK done")).await;
                    continue;
                }
                envelopes = envelopes.saturating_add(1);
                if script.fail == Some(FailPoint::OnEnvelopeFetch(envelopes)) {
                    return conn;
                }
                let Some(ranges) = parse_ranges(set) else {
                    conn.send_line(&format!("{tag} BAD invalid UID set")).await;
                    continue;
                };
                for (index, message) in folder.messages.iter().enumerate() {
                    if !ranges.iter().any(|(start, end)| message.uid >= *start && message.uid <= *end) {
                        continue;
                    }
                    let sequence = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
                    conn.send_line(&message.envelope_line(sequence)).await;
                }
                conn.send_line(&format!("{tag} OK done")).await;
            }
            "IDLE" => {
                conn.send_line(&idle_continuation("idling")).await;
                conn.expect("DONE").await;
                conn.send_line(&format!("{tag} OK IDLE terminated")).await;
            }
            "STORE" => conn.send_line(&format!("{tag} BAD sync must not change server flags")).await,
            other => conn.send_line(&format!("{tag} BAD unsupported command {other}")).await,
        }
    }
}

/// Answer IMAP commands against shared, mutable folders until the client logs out or closes the
/// connection.
///
/// Unlike [`serve_mailbox`], this handler accepts the write-back commands a sync run needs:
/// `UID STORE`, `UID COPY`, `UID MOVE`, `EXPUNGE` and `APPEND`. The test keeps the [`SharedMailbox`]
/// handle to inspect the final state or mutate flags between two connections. `UID MOVE` is
/// advertised and accepted only when `advertise_move` is true; otherwise it is answered `BAD`.
pub async fn serve_shared_mailbox(mut conn: Conn, shared: SharedMailbox, advertise_move: bool) -> Conn {
    let extra = if advertise_move { "MOVE" } else { "" };
    conn.prepare_sasl_with(extra).await;
    serve_shared_mailbox_inner(conn, shared, advertise_move).await
}

async fn serve_shared_mailbox_inner(mut conn: Conn, shared: SharedMailbox, advertise_move: bool) -> Conn {
    let mut selected: Option<String> = None;
    loop {
        let Some(line) = conn.read_line_opt().await else { return conn };
        let Some((tag, rest)) = line.split_once(' ') else { return conn };
        let mut pieces = rest.splitn(2, ' ');
        let verb = pieces.next().unwrap_or_default();
        let arguments = pieces.next().unwrap_or_default();
        match verb {
            "LOGOUT" => {
                conn.send_line("* BYE closing").await;
                conn.send_line(&format!("{tag} OK logout completed")).await;
                return conn;
            }
            "CAPABILITY" => {
                let extra = if advertise_move { " MOVE" } else { "" };
                conn.send_line(&format!("* CAPABILITY IMAP4rev1 AUTH=PLAIN IDLE{extra}")).await;
                conn.send_line(&format!("{tag} OK done")).await;
            }
            "NOOP" => conn.send_line(&format!("{tag} OK done")).await,
            "LIST" => {
                let folders = shared.folders();
                for folder in &folders {
                    let mut attributes = vec![if folder.selectable { "\\HasNoChildren" } else { "\\Noselect" }];
                    if let Some(special_use) = &folder.special_use {
                        attributes.push(special_use);
                    }
                    conn.send_line(&list_line(&attributes, Some(folder.delimiter), &folder.wire_name)).await;
                }
                conn.send_line(&format!("{tag} OK list completed")).await;
            }
            "SELECT" | "EXAMINE" => {
                let Some(name) = parse_mailbox(arguments) else {
                    conn.send_line(&format!("{tag} BAD invalid mailbox name")).await;
                    continue;
                };
                let Some(folder) = shared.folder(&name).filter(|folder| folder.selectable) else {
                    conn.send_line(&format!("{tag} NO [NONEXISTENT] no such mailbox")).await;
                    continue;
                };
                let exists = u32::try_from(folder.messages.len()).unwrap_or(u32::MAX);
                let status = SelectStatus { exists, recent: 0, uid_validity: folder.uid_validity, uid_next: Some(folder.uid_next()) };
                for response in select_lines(&status) {
                    conn.send_line(&response).await;
                }
                conn.send_line(&format!("{tag} OK [READ-WRITE] {} completed", if verb == "SELECT" { "SELECT" } else { "EXAMINE" })).await;
                selected = Some(folder.wire_name);
            }
            "UID" => {
                let Some((subverb, subarguments)) = arguments.split_once(' ') else {
                    conn.send_line(&format!("{tag} BAD unsupported UID command")).await;
                    continue;
                };
                match subverb {
                    "FETCH" => {
                        let Some((set, items)) = subarguments.split_once(' ') else {
                            conn.send_line(&format!("{tag} BAD missing FETCH items")).await;
                            continue;
                        };
                        let Some(selected_name) = selected.as_deref() else {
                            conn.send_line(&format!("{tag} NO [NONEXISTENT] no mailbox selected")).await;
                            continue;
                        };
                        let Some(folder) = shared.folder(selected_name) else {
                            conn.send_line(&format!("{tag} NO [NONEXISTENT] no such mailbox")).await;
                            continue;
                        };
                        if items.contains("BODY.PEEK[]") {
                            let Some(uid) = set.parse::<u32>().ok().filter(|uid| *uid != 0) else {
                                conn.send_line(&format!("{tag} BAD invalid UID")).await;
                                continue;
                            };
                            let Some((sequence, message)) = folder.messages.iter().enumerate().find(|(_, message)| message.uid == uid) else {
                                conn.send_line(&format!("{tag} OK no such message")).await;
                                continue;
                            };
                            let sequence = u32::try_from(sequence).unwrap_or(u32::MAX).saturating_add(1);
                            conn.send_bytes(&fetch_body_response(sequence, uid, &message.raw)).await;
                            conn.send_line(&format!("{tag} OK done")).await;
                            continue;
                        }
                        if items.trim() == "(UID FLAGS)" || items.trim() == "(UID FLAGS X-GM-LABELS)" {
                            let Some(ranges) = parse_ranges(set) else {
                                conn.send_line(&format!("{tag} BAD invalid UID set")).await;
                                continue;
                            };
                            for (index, message) in folder.messages.iter().enumerate() {
                                if !uid_in_ranges(&ranges, message.uid) {
                                    continue;
                                }
                                let sequence = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
                                if items.trim() == "(UID FLAGS X-GM-LABELS)" {
                                    conn.send_line(&message.flags_labels_line(sequence)).await;
                                } else {
                                    conn.send_line(&message.flags_line(sequence)).await;
                                }
                            }
                            conn.send_line(&format!("{tag} OK done")).await;
                            continue;
                        }
                        let Some(ranges) = parse_ranges(set) else {
                            conn.send_line(&format!("{tag} BAD invalid UID set")).await;
                            continue;
                        };
                        for (index, message) in folder.messages.iter().enumerate() {
                            if !uid_in_ranges(&ranges, message.uid) {
                                continue;
                            }
                            let sequence = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
                            conn.send_line(&message.envelope_line(sequence)).await;
                        }
                        conn.send_line(&format!("{tag} OK done")).await;
                    }
                    "STORE" => {
                        let result = store_messages(&shared, selected.as_deref(), subarguments);
                        send_shared_write_reply(&mut conn, tag, result, "store completed").await;
                    }
                    "COPY" => {
                        let result = copy_messages(&shared, selected.as_deref(), subarguments);
                        send_shared_write_reply(&mut conn, tag, result, "copy completed").await;
                    }
                    "MOVE" => {
                        let result = move_messages(&shared, selected.as_deref(), subarguments, advertise_move);
                        send_shared_write_reply(&mut conn, tag, result, "move completed").await;
                    }
                    _ => conn.send_line(&format!("{tag} BAD unsupported UID command")).await,
                }
            }
            "EXPUNGE" => {
                let result = expunge_deleted(&shared, selected.as_deref());
                send_shared_write_reply(&mut conn, tag, result, "expunge completed").await;
            }
            "APPEND" => {
                let Some((name, flags, size)) = parse_append_arguments(arguments) else {
                    conn.send_line(&format!("{tag} BAD invalid APPEND")).await;
                    continue;
                };
                let exists = lock_folders(&shared).iter().any(|folder| folder.selectable && folder.wire_name == name);
                if !exists {
                    conn.send_line(&format!("{tag} NO [TRYCREATE] no such mailbox")).await;
                    continue;
                }
                conn.send_line("+ ready").await;
                let raw = conn.read_exact_bytes(size).await;
                let _trailer = conn.read_exact_bytes(2).await;
                let appended = {
                    let mut folders = lock_folders(&shared);
                    match find_selectable_mut(&mut folders, &name) {
                        Some(folder) => {
                            let uid = folder.uid_next();
                            folder.add(message_from_append(uid, &raw, flags));
                            true
                        }
                        None => false,
                    }
                };
                if appended {
                    conn.send_line(&format!("{tag} OK append completed")).await;
                } else {
                    conn.send_line(&format!("{tag} NO [TRYCREATE] no such mailbox")).await;
                }
            }
            "IDLE" => {
                conn.send_line(&idle_continuation("idling")).await;
                conn.expect("DONE").await;
                conn.send_line(&format!("{tag} OK IDLE terminated")).await;
            }
            "STORE" => conn.send_line(&format!("{tag} BAD unsupported STORE command")).await,
            other => conn.send_line(&format!("{tag} BAD unsupported command {other}")).await,
        }
    }
}

enum CommandError {
    Bad(&'static str),
    No(&'static str),
}

async fn send_shared_write_reply(conn: &mut Conn, tag: &str, result: Result<Vec<u32>, CommandError>, ok_text: &str) {
    match result {
        Ok(sequences) => {
            for sequence in sequences {
                conn.send_line(&format!("* {sequence} EXPUNGE")).await;
            }
            conn.send_line(&format!("{tag} OK {ok_text}")).await;
        }
        Err(CommandError::Bad(reason)) => conn.send_line(&format!("{tag} BAD {reason}")).await,
        Err(CommandError::No(reason)) => conn.send_line(&format!("{tag} NO {reason}")).await,
    }
}

fn find_selectable<'a>(folders: &'a [TestFolder], name: &str) -> Option<&'a TestFolder> {
    folders.iter().find(|folder| folder.selectable && folder.wire_name == name)
}

fn find_selectable_mut<'a>(folders: &'a mut [TestFolder], name: &str) -> Option<&'a mut TestFolder> {
    folders.iter_mut().find(|folder| folder.selectable && folder.wire_name == name)
}

fn uid_in_ranges(ranges: &[(u32, u32)], uid: u32) -> bool {
    ranges.iter().any(|(start, end)| uid >= *start && uid <= *end)
}

fn split_first(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.split_once(char::is_whitespace) {
        Some((first, rest)) => Some((first, rest.trim_start())),
        None => Some((trimmed, "")),
    }
}

#[derive(Clone, Copy)]
enum StoreFlagsMode {
    Add,
    Remove,
    Replace,
}

fn parse_store_mode(text: &str) -> Option<StoreFlagsMode> {
    match text.to_ascii_uppercase().as_str() {
        "+FLAGS" | "+FLAGS.SILENT" => Some(StoreFlagsMode::Add),
        "-FLAGS" | "-FLAGS.SILENT" => Some(StoreFlagsMode::Remove),
        "FLAGS" | "FLAGS.SILENT" => Some(StoreFlagsMode::Replace),
        _ => None,
    }
}

fn parse_flag_tokens(inner: &str) -> Option<Vec<String>> {
    let mut flags = Vec::new();
    for flag in inner.split_whitespace() {
        if flag.chars().any(|ch| matches!(ch, '(' | ')' | '{' | '}')) {
            return None;
        }
        if !flags.iter().any(|existing: &String| existing.eq_ignore_ascii_case(flag)) {
            flags.push(flag.to_owned());
        }
    }
    Some(flags)
}

fn parse_flags(text: &str) -> Option<Vec<String>> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix('(')?.strip_suffix(')')?;
    parse_flag_tokens(inner)
}

fn apply_flag_change(current: &mut Vec<String>, changes: &[String], mode: StoreFlagsMode) {
    match mode {
        StoreFlagsMode::Add => {
            for flag in changes {
                if !current.iter().any(|existing| existing.eq_ignore_ascii_case(flag)) {
                    current.push(flag.clone());
                }
            }
        }
        StoreFlagsMode::Remove => {
            current.retain(|existing| !changes.iter().any(|flag| flag.eq_ignore_ascii_case(existing)));
        }
        StoreFlagsMode::Replace => {
            current.clear();
            for flag in changes {
                if !current.iter().any(|existing| existing.eq_ignore_ascii_case(flag)) {
                    current.push(flag.clone());
                }
            }
        }
    }
}

fn store_messages(shared: &SharedMailbox, selected: Option<&str>, arguments: &str) -> Result<Vec<u32>, CommandError> {
    let Some(selected) = selected else { return Err(CommandError::No("[NONEXISTENT] no mailbox selected")) };
    let Some((set, rest)) = split_first(arguments) else { return Err(CommandError::Bad("malformed UID STORE")) };
    let Some((mode_text, flags_text)) = split_first(rest) else { return Err(CommandError::Bad("malformed UID STORE")) };
    let Some(mode) = parse_store_mode(mode_text) else { return Err(CommandError::Bad("invalid flag mode")) };
    let Some(flags) = parse_flags(flags_text) else { return Err(CommandError::Bad("invalid flag list")) };
    let Some(ranges) = parse_ranges(set) else { return Err(CommandError::Bad("invalid UID set")) };
    let mut folders = lock_folders(shared);
    let Some(folder) = find_selectable_mut(&mut folders, selected) else { return Err(CommandError::No("[NONEXISTENT] no such mailbox")) };
    for message in &mut folder.messages {
        if uid_in_ranges(&ranges, message.uid) {
            apply_flag_change(&mut message.flags, &flags, mode);
        }
    }
    Ok(Vec::new())
}

fn destination_arguments(arguments: &str) -> Option<(&str, String)> {
    let (set, mailbox) = split_first(arguments)?;
    let destination = parse_mailbox(mailbox)?;
    Some((set, destination))
}

fn append_copies(folder: &mut TestFolder, copies: Vec<TestMessage>) {
    let mut next = folder.uid_next();
    for mut message in copies {
        message.uid = next;
        next = next.saturating_add(1);
        folder.add(message);
    }
}

fn copy_messages(shared: &SharedMailbox, selected: Option<&str>, arguments: &str) -> Result<Vec<u32>, CommandError> {
    let Some(selected) = selected else { return Err(CommandError::No("[NONEXISTENT] no mailbox selected")) };
    let Some((set, destination)) = destination_arguments(arguments) else { return Err(CommandError::Bad("invalid UID COPY arguments")) };
    let Some(ranges) = parse_ranges(set) else { return Err(CommandError::Bad("invalid UID set")) };
    let mut folders = lock_folders(shared);
    if find_selectable(&folders, &destination).is_none() {
        return Err(CommandError::No("[TRYCREATE] no such mailbox"));
    }
    let copied = {
        let Some(source) = find_selectable(&folders, selected) else { return Err(CommandError::No("[NONEXISTENT] no such mailbox")) };
        source.messages.iter().filter(|message| uid_in_ranges(&ranges, message.uid)).cloned().collect::<Vec<_>>()
    };
    let Some(target) = find_selectable_mut(&mut folders, &destination) else { return Err(CommandError::No("[TRYCREATE] no such mailbox")) };
    append_copies(target, copied);
    Ok(Vec::new())
}

fn move_messages(shared: &SharedMailbox, selected: Option<&str>, arguments: &str, advertise_move: bool) -> Result<Vec<u32>, CommandError> {
    if !advertise_move {
        return Err(CommandError::Bad("UID MOVE not supported"));
    }
    let Some(selected) = selected else { return Err(CommandError::No("[NONEXISTENT] no mailbox selected")) };
    let Some((set, destination)) = destination_arguments(arguments) else { return Err(CommandError::Bad("invalid UID MOVE arguments")) };
    let Some(ranges) = parse_ranges(set) else { return Err(CommandError::Bad("invalid UID set")) };
    let mut folders = lock_folders(shared);
    if find_selectable(&folders, &destination).is_none() {
        return Err(CommandError::No("[TRYCREATE] no such mailbox"));
    }
    let (copies, removed_uids, mut expunges) = {
        let Some(source) = find_selectable(&folders, selected) else { return Err(CommandError::No("[NONEXISTENT] no such mailbox")) };
        let mut copies = Vec::new();
        let mut removed_uids = Vec::new();
        let mut expunges = Vec::new();
        for (index, message) in source.messages.iter().enumerate() {
            if uid_in_ranges(&ranges, message.uid) {
                copies.push(message.clone());
                removed_uids.push(message.uid);
                expunges.push(u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1));
            }
        }
        (copies, removed_uids, expunges)
    };
    expunges.sort_unstable_by(|left, right| right.cmp(left));
    let Some(target) = find_selectable_mut(&mut folders, &destination) else { return Err(CommandError::No("[TRYCREATE] no such mailbox")) };
    append_copies(target, copies);
    let Some(source) = find_selectable_mut(&mut folders, selected) else { return Err(CommandError::No("[NONEXISTENT] no such mailbox")) };
    source.messages.retain(|message| !removed_uids.contains(&message.uid));
    Ok(expunges)
}

fn expunge_deleted(shared: &SharedMailbox, selected: Option<&str>) -> Result<Vec<u32>, CommandError> {
    let Some(selected) = selected else { return Err(CommandError::No("[NONEXISTENT] no mailbox selected")) };
    let mut folders = lock_folders(shared);
    let Some(folder) = find_selectable_mut(&mut folders, selected) else { return Err(CommandError::No("[NONEXISTENT] no such mailbox")) };
    let mut expunges = Vec::new();
    for (index, message) in folder.messages.iter().enumerate() {
        if message.flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Deleted")) {
            expunges.push(u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1));
        }
    }
    expunges.sort_unstable_by(|left, right| right.cmp(left));
    folder.messages.retain(|message| !message.flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Deleted")));
    Ok(expunges)
}

fn parse_append_arguments(arguments: &str) -> Option<(String, Vec<String>, usize)> {
    let head = arguments.trim_end();
    let open = head.rfind('{')?;
    let close = head.rfind('}')?;
    if close != head.len().saturating_sub(1) {
        return None;
    }
    let size = head.get(open.saturating_add(1)..close)?.parse::<usize>().ok()?;
    let before_literal = head.get(..open)?.trim_end();
    let (name_text, flags) = if before_literal.ends_with(')') {
        let open_flags = before_literal.rfind('(')?;
        let flags = parse_flags(before_literal.get(open_flags..)?)?;
        (before_literal.get(..open_flags)?.trim_end(), flags)
    } else {
        (before_literal, Vec::new())
    };
    let name = parse_mailbox(name_text)?;
    Some((name, flags, size))
}

fn header_value(raw: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some((header, value)) = line.split_once(':') else {
            continue;
        };
        if header.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn parse_from_header(value: &str) -> (String, String, String) {
    let (name, address) = match value.split_once('<') {
        Some((before, rest)) => {
            let address = rest.split_once('>').map(|(address, _)| address).unwrap_or(rest);
            (before.trim().trim_matches('"').to_owned(), address.trim())
        }
        None => (String::new(), value.trim()),
    };
    let (mailbox, host) = match address.rsplit_once('@') {
        Some((mailbox, host)) => (mailbox.trim(), host.trim()),
        None => (address, crate::synthetic::HOST),
    };
    let mailbox = if mailbox.is_empty() { "postino".to_owned() } else { mailbox.to_owned() };
    let host = if host.is_empty() { crate::synthetic::HOST.to_owned() } else { host.to_owned() };
    (name, mailbox, host)
}

fn message_from_append(uid: u32, raw: &[u8], flags: Vec<String>) -> TestMessage {
    let subject = header_value(raw, "Subject").unwrap_or_default();
    let date = header_value(raw, "Date").unwrap_or_else(|| crate::synthetic::DATE.to_owned());
    let message_id = header_value(raw, "Message-ID");
    let (from_name, from_mailbox, from_host) = match header_value(raw, "From") {
        Some(value) => parse_from_header(&value),
        None => (String::new(), "postino".to_owned(), crate::synthetic::HOST.to_owned()),
    };
    TestMessage {
        uid,
        flags,
        raw: raw.to_vec(),
        internal_date: crate::synthetic::INTERNAL_DATE.to_owned(),
        date,
        subject,
        from_name,
        from_mailbox,
        from_host,
        message_id,
        labels: Vec::new(),
    }
}

/// Parse a quoted or atom mailbox name, refusing an unterminated string.
fn parse_mailbox(argument: &str) -> Option<String> {
    let argument = argument.trim();
    if let Some(rest) = argument.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => out.push(chars.next()?),
                '"' => return Some(out),
                other => out.push(other),
            }
        }
        return None;
    }
    let name = argument.split(' ').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Parse a UID set into inclusive ranges. `*` is `u32::MAX` so a membership test stays simple.
fn parse_ranges(spec: &str) -> Option<Vec<(u32, u32)>> {
    if spec.is_empty() {
        return None;
    }
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let (start, end) = match part.split_once(':') {
            None => {
                let uid = parse_uid(part)?;
                (uid, uid)
            }
            Some((start, end)) => (parse_uid(start)?, parse_uid(end)?),
        };
        if start == 0 || start > end {
            return None;
        }
        ranges.push((start, end));
    }
    Some(ranges)
}

fn parse_uid(text: &str) -> Option<u32> {
    if text == "*" { Some(u32::MAX) } else { text.parse().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_sets_are_inclusive_ranges() {
        assert_eq!(parse_ranges("3"), Some(vec![(3, 3)]));
        assert_eq!(parse_ranges("1:5"), Some(vec![(1, 5)]));
        assert_eq!(parse_ranges("1:*,9"), Some(vec![(1, u32::MAX), (9, 9)]));
        assert_eq!(parse_ranges("0"), None);
        assert_eq!(parse_ranges("5:3"), None);
        assert_eq!(parse_ranges(""), None);
    }

    #[test]
    fn mailbox_names_unquote_and_unescape() {
        assert_eq!(parse_mailbox("\"INBOX\"").as_deref(), Some("INBOX"));
        assert_eq!(parse_mailbox("\"a \\\"b\\\"\"").as_deref(), Some("a \"b\""));
        assert_eq!(parse_mailbox("INBOX").as_deref(), Some("INBOX"));
        assert_eq!(parse_mailbox("\"unterminated"), None);
    }

    #[test]
    fn folders_keep_messages_sorted_and_report_uid_next() {
        let mut folder = TestFolder::new("INBOX", 7);
        assert_eq!(folder.uid_next(), 1);
        folder.add(TestMessage::synthetic(crate::synthetic_message(4)));
        folder.add(TestMessage::synthetic(crate::synthetic_message(2)));
        assert_eq!(folder.messages.iter().map(|message| message.uid).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(folder.uid_next(), 5);
    }

    #[test]
    fn uid_move_is_refused_when_not_advertised() {
        let shared = SharedMailbox::new(vec![TestFolder::new("INBOX", 1), TestFolder::new("Archive", 2)]);
        let result = move_messages(&shared, Some("INBOX"), "1 \"Archive\"", false);
        assert!(matches!(result, Err(CommandError::Bad(_))));
    }

    #[tokio::test]
    async fn shared_mailbox_handles_uid_store() -> Result<(), postino_net::NetError> {
        use postino_net::{Flag, FlagMode, Session, UidSet};

        let tls = crate::TlsFixture::generate();
        let shared = SharedMailbox::new(vec![
            TestFolder::new("INBOX", 10)
                .with_messages(vec![TestMessage::synthetic(crate::synthetic_message(1)), TestMessage::synthetic(crate::synthetic_message(2))]),
        ]);
        let server = start_shared_server(&tls, shared.clone(), false).await;
        let mut session = Session::connect(server.config(&tls)).await?;
        session.login().await?;
        session.select("INBOX").await?;
        session.store_flags(UidSet::single(1)?, &[Flag::Seen, Flag::Flagged], FlagMode::Add).await?;
        session.store_flags(UidSet::parse("1:2")?, &[Flag::Seen], FlagMode::Remove).await?;
        session.store_flags(UidSet::single(2)?, &[Flag::Deleted], FlagMode::Replace).await?;
        session.logout().await?;
        server.finish().await;

        let folders = shared.folders();
        assert_eq!(flags_for(&folders, "INBOX", 1), Some(vec!["\\Flagged".to_owned()]));
        assert_eq!(flags_for(&folders, "INBOX", 2), Some(vec!["\\Deleted".to_owned()]));
        Ok(())
    }

    #[tokio::test]
    async fn shared_mailbox_handles_uid_move_and_copy_with_expunges() -> Result<(), postino_net::NetError> {
        use postino_net::{Session, UidSet};

        let tls = crate::TlsFixture::generate();
        let shared = SharedMailbox::new(vec![
            TestFolder::new("INBOX", 10).with_special_use("\\Inbox").with_messages(vec![
                TestMessage::synthetic(crate::synthetic_message(1)),
                TestMessage::synthetic(crate::synthetic_message(2)),
                TestMessage::synthetic(crate::synthetic_message(3)).with_flags(&["\\Seen"]),
            ]),
            TestFolder::new("Archive", 20).with_special_use("\\Archive").with_messages(vec![TestMessage::synthetic(crate::synthetic_message(5))]),
        ]);
        let server = start_shared_server(&tls, shared.clone(), true).await;
        let mut session = Session::connect(server.config(&tls)).await?;
        session.login().await?;
        assert!(session.capabilities().move_ext(), "MOVE must be advertised");
        session.select("INBOX").await?;
        session.uid_move(UidSet::parse("1:2")?, "Archive").await?;
        session.select("INBOX").await?;
        session.uid_copy(UidSet::parse("3")?, "Archive").await?;
        session.logout().await?;
        server.finish().await;

        let folders = shared.folders();
        assert_eq!(uids_in(&folders, "INBOX"), Some(vec![3]));
        assert_eq!(uids_in(&folders, "Archive"), Some(vec![5, 6, 7, 8]));
        let Some(archive) = find_folder(&folders, "Archive") else { panic!("Archive disappeared") };
        assert_eq!(archive.messages.get(1).map(|message| message.raw.clone()), Some(crate::synthetic_message(1).raw));
        assert_eq!(archive.messages.get(2).map(|message| message.raw.clone()), Some(crate::synthetic_message(2).raw));
        assert_eq!(archive.messages.get(3).map(|message| message.raw.clone()), Some(crate::synthetic_message(3).raw));
        Ok(())
    }

    #[tokio::test]
    async fn shared_mailbox_handles_uid_copy_then_expunge() -> Result<(), postino_net::NetError> {
        use postino_net::{Session, UidSet};

        let tls = crate::TlsFixture::generate();
        let shared = SharedMailbox::new(vec![
            TestFolder::new("INBOX", 10).with_messages(vec![
                TestMessage::synthetic(crate::synthetic_message(1)).with_flags(&["\\Deleted"]),
                TestMessage::synthetic(crate::synthetic_message(2)),
                TestMessage::synthetic(crate::synthetic_message(3)).with_flags(&["\\Deleted"]),
            ]),
            TestFolder::new("Archive", 20).with_messages(vec![TestMessage::synthetic(crate::synthetic_message(5))]),
        ]);
        let server = start_shared_server(&tls, shared.clone(), false).await;
        let mut session = Session::connect(server.config(&tls)).await?;
        session.login().await?;
        session.select("INBOX").await?;
        session.uid_copy(UidSet::parse("1:3")?, "Archive").await?;
        let expunged = session.expunge().await?;
        assert_eq!(expunged, 2);
        session.logout().await?;
        server.finish().await;

        let folders = shared.folders();
        assert_eq!(uids_in(&folders, "INBOX"), Some(vec![2]));
        assert_eq!(uids_in(&folders, "Archive"), Some(vec![5, 6, 7, 8]));
        assert_eq!(flags_for(&folders, "Archive", 6), Some(vec!["\\Deleted".to_owned()]));
        assert_eq!(flags_for(&folders, "Archive", 7), Some(Vec::new()));
        assert_eq!(flags_for(&folders, "Archive", 8), Some(vec!["\\Deleted".to_owned()]));
        let Some(archive) = find_folder(&folders, "Archive") else { panic!("Archive disappeared") };
        assert_eq!(archive.messages.get(2).map(|message| message.raw.clone()), Some(crate::synthetic_message(2).raw));
        Ok(())
    }

    #[tokio::test]
    async fn shared_mailbox_handles_append_literal() -> Result<(), postino_net::NetError> {
        use postino_net::{Flag, Session};

        let tls = crate::TlsFixture::generate();
        let synthetic = crate::synthetic_message(7);
        let raw = synthetic.raw.clone();
        let shared = SharedMailbox::new(vec![TestFolder::new("INBOX", 10), TestFolder::new("Sent", 20).with_special_use("\\Sent")]);
        let server = start_shared_server(&tls, shared.clone(), false).await;
        let mut session = Session::connect(server.config(&tls)).await?;
        session.login().await?;
        session.append("Sent", &[Flag::Seen], &raw).await?;
        session.logout().await?;
        server.finish().await;

        let folders = shared.folders();
        let Some(sent) = find_folder(&folders, "Sent") else { panic!("Sent disappeared") };
        assert_eq!(sent.messages.len(), 1);
        let Some(message) = sent.messages.first() else { panic!("appended message disappeared") };
        assert_eq!(message.uid, 1);
        assert_eq!(message.flags, vec!["\\Seen".to_owned()]);
        assert_eq!(message.raw, raw);
        assert_eq!(message.subject, synthetic.subject);
        assert_eq!(message.message_id.as_deref(), Some(synthetic.message_id.as_str()));
        Ok(())
    }

    async fn start_shared_server(tls: &crate::TlsFixture, shared: SharedMailbox, advertise_move: bool) -> crate::FakeServer {
        crate::FakeServer::start_tls(tls, move |conn| async move {
            let _ = serve_shared_mailbox(conn, shared, advertise_move).await;
        })
        .await
    }

    fn find_folder<'a>(folders: &'a [TestFolder], name: &str) -> Option<&'a TestFolder> {
        folders.iter().find(|folder| folder.wire_name == name)
    }

    fn uids_in(folders: &[TestFolder], folder: &str) -> Option<Vec<u32>> {
        Some(find_folder(folders, folder)?.messages.iter().map(|message| message.uid).collect())
    }

    fn flags_for(folders: &[TestFolder], folder: &str, uid: u32) -> Option<Vec<String>> {
        find_folder(folders, folder)?.messages.iter().find(|message| message.uid == uid).map(|message| message.flags.clone())
    }
}
