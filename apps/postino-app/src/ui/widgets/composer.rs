//! The composer surface: recipients, subject, body, formatting, attachments and draft state.
//! The component owns no mail state. The screen saves and sends through the operation registry.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use eframe::egui::containers::Sides;
use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{self, Align, FontId, Frame, Layout, Margin, Rect, Stroke, TextEdit, Ui, UiBuilder, Vec2, pos2};
use postino_core::{
    Account, Address, Attachment, BodyFormat, Identity, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_TOTAL_BYTES, MAX_DRAFT_ATTACHMENTS, MessageTemplate,
    PgpKey,
};

use crate::theme::Tokens;
use crate::ui::icons;
use crate::ui::tokens::{self, inset, radius, size as ui_size, space, type_size};
use crate::ui::typography::{self, Role};
use crate::ui::widgets::suggest;
use crate::ui::widgets::{Button, ButtonSize, IconButton, IconButtonSize};

/// Wait this long after the last keystroke before autosaving. Short enough to feel automatic,
/// long enough that typing a sentence does not write on every key.
pub const AUTOSAVE_DELAY: f64 = 1.2;

/// Shown next to the Send button: sending is real and the undo window is short. The text never
/// claims a local-only move.
pub const SEND_NOTICE: &str = "Invio reale via SMTP. Puoi annullare entro 5 secondi.";
/// Why Send is unavailable for the demo. Shared by the button and Ctrl+Enter so both say the
/// same sentence.
pub const DEMO_SEND_REASON: &str = "La modalità demo non invia: usa un account reale con SMTP";
/// Why Send is unavailable when a store account has no submission endpoint.
pub const NO_SMTP_SEND_REASON: &str = "Questo account non ha un server SMTP: aggiungilo nelle impostazioni per inviare";

/// Each composer gets a fresh text-edit id so undo history and cursor state cannot leak from a
/// previous message.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposeMode {
    New,
    Draft,
    Reply,
    ReplyAll,
    Forward,
}

impl ComposeMode {
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::New => "Nuovo messaggio",
            Self::Draft => "Modifica bozza",
            Self::Reply => "Rispondi",
            Self::ReplyAll => "Rispondi a tutti",
            Self::Forward => "Inoltra",
        }
    }

    #[must_use]
    pub fn icon(self) -> &'static str {
        match self {
            Self::New | Self::Draft => icons::COMPOSE,
            Self::Reply => icons::REPLY,
            Self::ReplyAll => icons::REPLY_ALL,
            Self::Forward => icons::FORWARD,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerFocus {
    To,
    Cc,
    Bcc,
    Subject,
    Body,
}

pub type ComposerRecipients = (Vec<Address>, Vec<Address>, Vec<Address>);

#[derive(Debug)]
pub struct ComposerState {
    pub open: bool,
    pub mode: ComposeMode,
    pub draft_id: Option<String>,
    /// Selected From address when it is not the account address. The engine validates it against
    /// the stored identities at save and send time.
    pub sender: Option<String>,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    /// The recipient autocomplete. One popover, because only one of To/Cc/Bcc can hold focus.
    pub suggest: crate::ui::widgets::suggest::SuggestState,
    pub show_cc: bool,
    pub show_bcc: bool,
    pub subject: String,
    pub body: String,
    /// Plain source or compiled email-safe HTML. The source is always `body`; the engine owns the
    /// compilation and never accepts raw HTML from the composer.
    pub body_format: BodyFormat,
    /// Whether this edit explicitly chose a representation. An unchanged existing draft omits
    /// `body_format` so a legacy HTML part is preserved instead of being recompiled by accident.
    pub body_format_explicit: bool,
    pub attachments: Vec<Attachment>,
    /// Parent `Message-ID` for a reply. It is part of the draft, not of the body.
    pub in_reply_to: Option<String>,
    /// Parent attachment ids a forward has not copied yet. The first save copies their bytes
    /// through the engine, then clears this list.
    pub forward_sources: Vec<String>,
    /// A failed forward copy blocks Send until the named rows are removed. It is kept separately
    /// from the draft body state because the body may already be saved.
    pub attachment_failure: Option<String>,
    /// Composer-local failure rows (metadata only, no blob). They are removable even before the
    /// draft metadata save gives them a store row.
    pub failed_attachment_ids: Vec<String>,
    pub focus: Option<ComposerFocus>,
    pub dirty: bool,
    pub last_edit: f64,
    pub saved_at: Option<String>,
    pub save_error: Option<String>,
    pub notice: Option<String>,
    /// The email-safe HTML preview sheet over the composer. It is display-only and rebuilds from
    /// the source every frame; it lives here because the sheet belongs to this surface, not to the
    /// shell behind it.
    pub preview: bool,
    /// Fill the workspace area by default; can be reduced to the centered card.
    pub expanded: bool,
    /// The widget that owned the keyboard when the composer opened. Closing the modal returns
    /// focus there instead of dropping the user on the shell with no focus at all.
    pub return_focus: Option<egui::Id>,
    /// Set when a composer opens, cleared once [`Self::return_focus`] has captured the widget the
    /// keyboard has to go back to. Part of the composer because it only marks the one frame in
    /// which this surface takes the keyboard.
    pub focus_pending: bool,
    /// Public key ids selected for this send. Signing uses `pgp_sign`; encryption uses every id.
    pub pgp_sign: Option<String>,
    pub pgp_encrypt: Vec<String>,
    session: u64,
    body_selection: Option<(usize, usize)>,
    pending_selection: Option<(usize, usize)>,
}

impl ComposerState {
    #[must_use]
    pub fn new(mode: ComposeMode) -> Self {
        Self {
            open: true,
            mode,
            draft_id: None,
            sender: None,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            suggest: crate::ui::widgets::suggest::SuggestState::default(),
            show_cc: false,
            show_bcc: false,
            subject: String::new(),
            body: String::new(),
            body_format: BodyFormat::Html,
            body_format_explicit: true,
            attachments: Vec::new(),
            in_reply_to: None,
            forward_sources: Vec::new(),
            attachment_failure: None,
            failed_attachment_ids: Vec::new(),
            focus: Some(ComposerFocus::To),
            dirty: false,
            last_edit: 0.0,
            saved_at: None,
            save_error: None,
            notice: None,
            preview: false,
            expanded: true,
            return_focus: None,
            focus_pending: false,
            pgp_sign: None,
            pgp_encrypt: Vec::new(),
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            body_selection: None,
            pending_selection: None,
        }
    }

    pub fn touch(&mut self, now: f64) {
        self.dirty = true;
        self.last_edit = now;
        self.save_error = None;
        self.notice = None;
    }

    pub fn mark_saved(&mut self, at: String) {
        self.dirty = false;
        self.saved_at = Some(at);
        self.save_error = None;
        self.notice = None;
    }

    pub fn mark_failed(&mut self, error: impl Into<String>, now: f64) {
        self.save_error = Some(error.into());
        self.dirty = true;
        self.last_edit = now;
        self.notice = None;
    }

    /// Parse the three recipient fields before a save or a send. The UI keeps the raw text so a
    /// half-typed address is never silently rewritten.
    pub fn recipients(&self) -> Result<ComposerRecipients, String> {
        Ok((Address::parse_list(&self.to)?, Address::parse_list(&self.cc)?, Address::parse_list(&self.bcc)?))
    }

    /// The field a freshly opened composer should focus: the first empty one, in reading order.
    /// A reply or a reopened draft usually has every field filled, so the body is the fallback.
    #[must_use]
    pub fn first_empty_focus(&self) -> ComposerFocus {
        if self.to.trim().is_empty() {
            ComposerFocus::To
        } else if self.show_cc && self.cc.trim().is_empty() {
            ComposerFocus::Cc
        } else if self.show_bcc && self.bcc.trim().is_empty() {
            ComposerFocus::Bcc
        } else if self.subject.trim().is_empty() {
            ComposerFocus::Subject
        } else {
            ComposerFocus::Body
        }
    }

    fn apply_format(&mut self, action: FormatAction, now: f64) {
        let chars = self.body.chars().collect::<Vec<_>>();
        let (start, end) = self.body_selection.unwrap_or((chars.len(), chars.len()));
        let start = start.min(chars.len());
        let end = end.min(chars.len());
        let (start, end) = if start <= end { (start, end) } else { (end, start) };
        let start_byte = byte_at_char(&self.body, start);
        let end_byte = byte_at_char(&self.body, end);
        let selected = self.body.get(start_byte..end_byte).unwrap_or("");

        let (replacement, selection) = match action {
            FormatAction::Bold => {
                let (replacement, (selection_start, selection_end)) = wrap(selected, "**", "grassetto");
                (replacement, (start + selection_start, start + selection_end))
            }
            FormatAction::Italic => {
                let (replacement, (selection_start, selection_end)) = wrap(selected, "*", "testo");
                (replacement, (start + selection_start, start + selection_end))
            }
            FormatAction::Strikethrough => {
                let (replacement, (selection_start, selection_end)) = wrap(selected, "~~", "testo barrato");
                (replacement, (start + selection_start, start + selection_end))
            }
            FormatAction::Checklist => prefix_lines(&self.body, start_byte, end_byte, "- [ ] ", start_byte == end_byte),
            FormatAction::Table => {
                let replacement = "| Colonna 1 | Colonna 2 |\n| --- | --- |\n| Testo | Testo |".to_owned();
                let end = start + replacement.chars().count();
                (replacement, (end, end))
            }
            FormatAction::Link => {
                if selected.is_empty() {
                    ("[testo](https://)".to_owned(), (start + 1, start + 6))
                } else {
                    let replacement = format!("[{selected}](https://)");
                    let selection_end = start + replacement.chars().count();
                    (replacement, (start, selection_end))
                }
            }
            FormatAction::Bullet => prefix_lines(&self.body, start_byte, end_byte, "• ", start_byte == end_byte),
            FormatAction::Quote => prefix_lines(&self.body, start_byte, end_byte, "> ", start_byte == end_byte),
        };

        let before = self.body.get(..start_byte).unwrap_or("");
        let after = self.body.get(end_byte..).unwrap_or("");
        self.body = format!("{before}{replacement}{after}");
        self.pending_selection = Some(selection);
        self.focus = Some(ComposerFocus::Body);
        self.touch(now);
    }
}

impl ComposerState {
    #[must_use]
    pub fn closed() -> Self {
        let mut state = Self::new(ComposeMode::New);
        state.open = false;
        state
    }

    /// Close the surface and forget the draft fields, but keep [`Self::return_focus`]: the shell
    /// hands the keyboard back in the same frame the modal disappears, after this reset, and a
    /// close that wiped the id would strand focus on a text field that no longer exists.
    pub fn close(&mut self) {
        let return_focus = self.return_focus;
        *self = Self::closed();
        self.return_focus = return_focus;
    }
}

impl Default for ComposerState {
    fn default() -> Self {
        Self::closed()
    }
}

#[derive(Clone, Copy)]
enum FormatAction {
    Bold,
    Italic,
    Strikethrough,
    Bullet,
    Checklist,
    Quote,
    Link,
    Table,
}

#[derive(Default)]
pub struct ComposerResponse {
    pub close: bool,
    pub save: bool,
    pub send: bool,
    pub discard: bool,
    /// Ask the screen to open the injected file picker.
    pub pick_files: bool,
    /// Files dropped on the composer this frame. The screen reads and bounds them; the component
    /// never touches the filesystem.
    pub dropped_files: Vec<PathBuf>,
    /// Ask the screen to remove one attachment row through the operation registry.
    pub remove_attachment: Option<String>,
    /// Ask the screen to insert one local template. The component never edits the body itself.
    pub insert_template: Option<String>,
    /// Ask the screen to show the email-safe HTML preview.
    pub preview: bool,
    /// Ask the screen to pick an image and insert it inline with a `cid:` reference.
    pub attach_inline_image: bool,
    /// Schedule the saved draft for delivery at this instant.
    pub schedule_at: Option<DateTime<Utc>>,
}

pub struct Composer<'a> {
    state: &'a mut ComposerState,
    account: &'a Account,
    send_available: bool,
    demo: bool,
    attachments_available: bool,
    pgp_keys: &'a [PgpKey],
    templates: &'a [MessageTemplate],
    identities: &'a [Identity],
    correspondents: Option<&'a mut suggest::Fetch<'a>>,
    now_utc: DateTime<Utc>,
}

impl<'a> Composer<'a> {
    #[must_use]
    pub fn new(state: &'a mut ComposerState, account: &'a Account) -> Self {
        Self {
            state,
            account,
            send_available: true,
            demo: true,
            attachments_available: false,
            pgp_keys: &[],
            templates: &[],
            identities: &[],
            correspondents: None,
            now_utc: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    /// The app-owned clock, used for the scheduling presets. Tests keep a fixed instant instead of
    /// reading the wall clock inside the component.
    #[must_use]
    pub fn now_utc(mut self, now: DateTime<Utc>) -> Self {
        self.now_utc = now;
        self
    }

    /// Recipient completions for the To/Cc/Bcc fields. The provider runs once per typed token.
    #[must_use]
    pub fn correspondents(mut self, fetch: &'a mut suggest::Fetch<'a>) -> Self {
        self.correspondents = Some(fetch);
        self
    }

    /// Alternate senders for the account. An empty list hides the From row completely.
    #[must_use]
    pub fn identities(mut self, identities: &'a [Identity]) -> Self {
        self.identities = identities;
        self
    }

    /// Local compose templates. The screen owns loading and insertion; an empty list disables the
    /// menu with a reason.
    #[must_use]
    pub fn templates(mut self, templates: &'a [MessageTemplate]) -> Self {
        self.templates = templates;
        self
    }

    /// The account's stored PGP keys. The screen loads them through the registry; the component
    /// never calls the engine and an empty list hides the row instead of showing a dead toggle.
    #[must_use]
    pub fn pgp_keys(mut self, keys: &'a [PgpKey]) -> Self {
        self.pgp_keys = keys;
        self
    }

    /// Whether this account can submit. The demo has no SMTP endpoint and must not pretend.
    #[must_use]
    pub fn send_available(mut self, available: bool) -> Self {
        self.send_available = available;
        self
    }

    /// Whether the mailbox is the synthetic demo. A real account without an SMTP endpoint gets its
    /// own sentence: "demo" is not the reason it cannot send.
    #[must_use]
    pub fn demo(mut self, demo: bool) -> Self {
        self.demo = demo;
        self
    }

    /// Whether the composer can read files and store their bytes. The demo and a store-less
    /// screenshot session pass false: the button stays visible but refuses with a reason.
    #[must_use]
    pub fn attachments_available(mut self, available: bool) -> Self {
        self.attachments_available = available;
        self
    }

    pub fn show(self, ui: &mut Ui) -> ComposerResponse {
        let session = self.state.session;
        ui.push_id(("composer-session", session), |ui| self.show_session(ui)).inner
    }

    fn show_session(mut self, ui: &mut Ui) -> ComposerResponse {
        let t = tokens::tokens(ui.visuals().dark_mode);
        let now = ui.input(|input| input.time);
        let mut response = ComposerResponse::default();

        let area = ui.max_rect();
        // A drop anywhere on the composer is an attachment; the screen owns the bounded read.
        if ui.ctx().pointer_interact_pos().is_some_and(|pointer| area.contains(pointer)) {
            for file in ui.ctx().input(|input| input.raw.dropped_files.clone()) {
                response.dropped_files.push(file.path().to_path_buf());
            }
        }

        let parsed = self.state.recipients();
        let addresses_ok = parsed.is_ok();
        let send_ready = parsed.as_ref().is_ok_and(|(to, cc, bcc)| !to.is_empty() || !cc.is_empty() || !bcc.is_empty());
        let recipient_error = parsed.as_ref().err().cloned();
        let recipient_count = parsed.as_ref().map_or(0, |(to, _, _)| to.len());
        let inline_count = self
            .state
            .attachments
            .iter()
            .filter(|attachment| attachment.mime.starts_with("image/") && self.state.body.contains(&format!("cid:{}", attachment.id)))
            .count();
        let warnings =
            postino_mime::check_deliverability(&self.state.subject, &self.state.body, recipient_count, inline_count, self.state.attachments.len());
        let show_warnings = self.state.dirty || !self.state.body.trim().is_empty() || !self.state.subject.trim().is_empty();
        let warnings = if show_warnings { warnings } else { Vec::new() };

        // 1. Top bar: quiet draft status on the left, window actions on the right.
        let header_rect = Rect::from_min_size(area.min, Vec2::new(area.width(), ui_size::COMPOSER_HEADER));
        self.header(ui, &t, header_rect, &mut response);

        // 2. Bottom bar: secondary actions on the left, primary Send on the right.
        let footer_rect = Rect::from_min_max(pos2(area.min.x, (area.max.y - ui_size::COMPOSER_FOOTER_BLOCK).max(header_rect.max.y)), area.max);

        // 3. Full-width content area between top bar and bottom bar, aligned to header and footer.
        let column_top = header_rect.max.y + space::SM;
        let column_bottom = footer_rect.min.y;
        let col = Rect::from_min_max(pos2(area.min.x, column_top), pos2(area.max.x, column_bottom.max(column_top)));

        let mut changed = false;
        let mut y = col.min.y;

        if !self.identities.is_empty() || self.state.sender.is_some() {
            let da_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_FIELD_ROW));
            self.da_row(ui, &t, da_rect);
            ui.painter().hline(col.x_range(), da_rect.max.y, hairline(&t));
            y = da_rect.max.y;
        }

        let to_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_FIELD_ROW));
        changed |= self.recipient_row(ui, &t, to_rect, ComposerFocus::To);
        ui.painter().hline(col.x_range(), to_rect.max.y, hairline(&t));
        y = to_rect.max.y;

        if self.state.show_cc {
            let cc_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_FIELD_ROW));
            changed |= self.recipient_row(ui, &t, cc_rect, ComposerFocus::Cc);
            ui.painter().hline(col.x_range(), cc_rect.max.y, hairline(&t));
            y = cc_rect.max.y;
        }
        if self.state.show_bcc {
            let bcc_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_FIELD_ROW));
            changed |= self.recipient_row(ui, &t, bcc_rect, ComposerFocus::Bcc);
            ui.painter().hline(col.x_range(), bcc_rect.max.y, hairline(&t));
            y = bcc_rect.max.y;
        }
        if let Some(error) = &recipient_error {
            let error_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), 20.0));
            ui.scope_builder(UiBuilder::new().max_rect(error_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.add_space(ui_size::COMPOSER_FIELD_LABEL);
                ui.add(egui::Label::new(typography::text(Role::Caption, error.as_str(), t.danger)).truncate());
            });
            y = error_rect.max.y;
        }

        let subject_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_SUBJECT_ROW));
        changed |= self.subject_row(ui, &t, subject_rect);
        ui.painter().hline(col.x_range(), subject_rect.max.y, hairline(&t));
        y = subject_rect.max.y;

        if !self.pgp_keys.is_empty() {
            let pgp_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_PGP_ROW));
            self.pgp_bar(ui, &t, pgp_rect);
            ui.painter().hline(col.x_range(), pgp_rect.max.y, hairline(&t));
            y = pgp_rect.max.y;
        }

        let toolbar_rect = Rect::from_min_size(pos2(col.min.x, y), Vec2::new(col.width(), ui_size::COMPOSER_TOOLBAR));
        self.formatting_bar(ui, &t, toolbar_rect, now, &mut response);
        ui.painter().hline(col.x_range(), toolbar_rect.max.y, hairline_soft(&t));
        let body_top = toolbar_rect.max.y + 1.0;

        // Reserve bottom strips inside the column before allocating the body scroll area.
        let mut cursor_bottom = col.max.y;
        let warning_height = if warnings.is_empty() { 0.0 } else { 28.0 };
        let warning_rect = if warning_height > 0.0 {
            let bottom = (cursor_bottom - space::SM).max(body_top);
            let top = (bottom - warning_height).max(body_top);
            cursor_bottom = top;
            Some(Rect::from_min_max(pos2(col.min.x, top), pos2(col.max.x, bottom)))
        } else {
            None
        };

        let strip_height = self.attachment_strip_height(ui, &t, col.width());
        let strip_rect = if strip_height > 0.0 {
            let top = (cursor_bottom - strip_height).max(body_top);
            let rect = Rect::from_min_max(pos2(col.min.x, top), pos2(col.max.x, cursor_bottom));
            cursor_bottom = top;
            Some(rect)
        } else {
            None
        };

        let body_rect = Rect::from_min_max(pos2(col.min.x, body_top), pos2(col.max.x, cursor_bottom.max(body_top)));
        if body_rect.height() > 0.0 {
            changed |= self.body_field(ui, &t, body_rect);
        }

        if let Some(rect) = strip_rect {
            let content_rect =
                Rect::from_min_max(pos2(rect.min.x, rect.min.y + space::SM), pos2(rect.max.x, (rect.max.y - space::SM).max(rect.min.y + space::SM)));
            ui.scope_builder(UiBuilder::new().max_rect(content_rect), |ui| {
                self.attachment_section(ui, &t, &mut response);
            });
        }

        if let Some(rect) = warning_rect {
            warning_strip(ui, &t, rect, &warnings);
        }

        self.footer(ui, &t, footer_rect, addresses_ok, send_ready, &mut response);

        if changed {
            self.state.touch(now);
        }
        self.state.focus = None;
        response
    }

    fn header(&mut self, ui: &mut Ui, t: &Tokens, rect: Rect, response: &mut ComposerResponse) {
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            Sides::new().height(rect.height()).show(
                ui,
                |ui| {
                    let (status, color) = if let Some(error) = &self.state.save_error {
                        (format!("Non salvata · {error}"), t.danger)
                    } else if let Some(notice) = &self.state.notice {
                        (notice.clone(), t.danger)
                    } else if self.state.dirty {
                        ("Modifiche non salvate".to_owned(), t.text_faint)
                    } else if let Some(at) = &self.state.saved_at {
                        (format!("Salvata alle {at}"), t.text_faint)
                    } else {
                        (String::new(), t.text_faint)
                    };
                    let label = ui.add(egui::Label::new(typography::text(Role::Caption, status, color)).truncate());
                    #[cfg(test)]
                    crate::app::probe::composer_footer_state(ui, label.rect);
                    #[cfg(not(test))]
                    let _ = label;
                },
                |ui| {
                    ui.spacing_mut().item_spacing.x = space::XS;
                    // Sides lays out the right closure right-to-left, so Close comes first to stay outermost.
                    if IconButton::new(icons::CLOSE, "Chiudi e conserva la bozza").size(IconButtonSize::Md).show(ui).clicked() {
                        response.close = true;
                    }
                    let (glyph, label) =
                        if self.state.expanded { (icons::ARROWS_IN, "Riduci compositore") } else { (icons::ARROWS_OUT, "Espandi compositore") };
                    if IconButton::new(glyph, label).size(IconButtonSize::Md).show(ui).clicked() {
                        self.state.expanded = !self.state.expanded;
                    }
                    let discard = IconButton::new(icons::TRASH, "Scarta bozza").size(IconButtonSize::Md).show(ui);
                    #[cfg(test)]
                    crate::app::probe::composer_cancel(ui, discard.rect);
                    if discard.clicked() {
                        response.discard = true;
                    }
                },
            );
        });
        ui.painter().hline(rect.x_range(), rect.max.y, hairline_soft(t));
    }

    /// Switch the From address and carry the conventional signature with it. Text after the old
    /// signature is preserved; a body the person already edited without a matching signature is
    /// never rewritten.
    fn change_sender(&mut self, sender: Option<String>, now: f64) {
        let old_signature = self.sender_signature(self.state.sender.as_deref()).to_owned();
        let new_signature = self.sender_signature(sender.as_deref()).to_owned();
        if old_signature != new_signature {
            let old_prefix = postino_core::new_message_body(&old_signature);
            let new_prefix = postino_core::new_message_body(&new_signature);
            if !old_prefix.is_empty() && self.state.body.starts_with(&old_prefix) {
                self.state.body.replace_range(0..old_prefix.len(), &new_prefix);
            } else if old_prefix.is_empty() && !new_prefix.is_empty() {
                self.state.body = format!("{new_prefix}{}", self.state.body);
            } else if self.state.body.is_empty() {
                self.state.body = new_prefix;
            }
        }
        self.state.sender = sender;
        self.state.touch(now);
    }

    fn sender_signature(&self, email: Option<&str>) -> &str {
        match email {
            Some(email) => {
                self.identities.iter().find(|identity| identity.email.eq_ignore_ascii_case(email)).map_or("", |identity| identity.signature.as_str())
            }
            None => self.account.signature.as_str(),
        }
    }

    fn da_row(&mut self, ui: &mut Ui, t: &Tokens, row: Rect) {
        ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            row_label(ui, t, "Da");
            let selected = self.state.sender.as_deref();
            let selected_identity = selected.and_then(|email| self.identities.iter().find(|identity| identity.email.eq_ignore_ascii_case(email)));
            let stale = selected.is_some() && selected_identity.is_none();
            let label = selected_identity.map_or_else(
                || {
                    if let Some(sender) = selected.filter(|_| stale) {
                        format!("{sender} · mittente non disponibile")
                    } else {
                        format!("{} <{}>", self.account.name, self.account.email)
                    }
                },
                |identity| format!("{} <{}>", identity.name, identity.email),
            );
            let mut chosen = None;
            let combo = egui::ComboBox::from_id_salt(("composer-from", self.state.session))
                .selected_text(label)
                .width(ui.available_width().max(160.0))
                .show_ui(ui, |ui| {
                    if stale && let Some(sender) = selected {
                        ui.label(typography::text(Role::Caption, format!("{sender} non è più configurato"), t.text_faint));
                        ui.separator();
                    }
                    if ui.selectable_label(selected.is_none(), format!("{} <{}>", self.account.name, self.account.email)).clicked() {
                        chosen = Some(None);
                    }
                    for identity in self.identities {
                        if ui
                            .selectable_label(
                                selected.is_some_and(|email| email.eq_ignore_ascii_case(&identity.email)),
                                format!("{} <{}>", identity.name, identity.email),
                            )
                            .clicked()
                        {
                            chosen = Some(Some(identity.email.clone()));
                        }
                    }
                });
            #[cfg(test)]
            crate::app::probe::composer_from(ui, combo.response.rect);
            #[cfg(not(test))]
            let _ = combo;
            if let Some(chosen) = chosen
                && chosen.as_deref() != selected
            {
                let now = ui.input(|input| input.time);
                self.change_sender(chosen, now);
            }
        });
    }

    fn recipient_row(&mut self, ui: &mut Ui, t: &Tokens, row: Rect, field: ComposerFocus) -> bool {
        let label = match field {
            ComposerFocus::To => "A",
            ComposerFocus::Cc => "Cc",
            ComposerFocus::Bcc => "Bcc",
            ComposerFocus::Subject | ComposerFocus::Body => return false,
        };
        let hint = match field {
            ComposerFocus::To => "nome@esempio.it, altro@esempio.it",
            ComposerFocus::Cc => "Cc",
            ComposerFocus::Bcc => "Bcc",
            ComposerFocus::Subject | ComposerFocus::Body => "",
        };

        let mut trailing_width = 0.0_f32;
        if field == ComposerFocus::To {
            if !self.state.show_cc {
                trailing_width += ghost_sm_width(ui, t, "Cc") + space::XS;
            }
            if !self.state.show_bcc {
                trailing_width += ghost_sm_width(ui, t, "Bcc") + space::XS;
            }
        } else if matches!(field, ComposerFocus::Cc | ComposerFocus::Bcc) {
            trailing_width += 24.0 + space::XS;
        }

        let mut changed = false;
        let mut clicked_link = None;
        let mut hide_clicked = false;

        ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            row_label(ui, t, label);

            let input_width = (ui.available_width() - trailing_width).max(40.0);
            changed = self.edit_singleline(ui, t, field, hint, Role::BodySmall, input_width);

            ui.spacing_mut().item_spacing.x = space::XS;
            if field == ComposerFocus::To {
                if !self.state.show_cc && Button::ghost("Cc").size(ButtonSize::Sm).show(ui).clicked() {
                    clicked_link = Some(ComposerFocus::Cc);
                }
                if !self.state.show_bcc && Button::ghost("Bcc").size(ButtonSize::Sm).show(ui).clicked() {
                    clicked_link = Some(ComposerFocus::Bcc);
                }
            } else if matches!(field, ComposerFocus::Cc | ComposerFocus::Bcc) {
                let empty = match field {
                    ComposerFocus::Cc => self.state.cc.trim().is_empty(),
                    ComposerFocus::Bcc => self.state.bcc.trim().is_empty(),
                    _ => true,
                };
                let tip = if empty { "Nascondi campo" } else { "Svuota il campo per nasconderlo" };
                let (_, activated) = compact_icon_button(ui, t, icons::CLOSE, tip, 24.0, empty);
                hide_clicked = activated;
            }
        });

        if let Some(link_field) = clicked_link {
            match link_field {
                ComposerFocus::Cc => self.state.show_cc = true,
                ComposerFocus::Bcc => self.state.show_bcc = true,
                _ => {}
            }
            self.state.focus = Some(link_field);
        }
        if hide_clicked {
            match field {
                ComposerFocus::Cc => self.state.show_cc = false,
                ComposerFocus::Bcc => self.state.show_bcc = false,
                _ => {}
            }
        }
        changed
    }

    fn subject_row(&mut self, ui: &mut Ui, t: &Tokens, row: Rect) -> bool {
        ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
            self.edit_singleline(ui, t, ComposerFocus::Subject, "Oggetto", Role::Section, ui.available_width())
        })
        .inner
    }

    fn edit_singleline(&mut self, ui: &mut Ui, t: &Tokens, field: ComposerFocus, hint: &str, role: Role, width: f32) -> bool {
        let allow_suggest = matches!(field, ComposerFocus::To | ComposerFocus::Cc | ComposerFocus::Bcc);
        let session = self.state.session;
        let focus = self.state.focus == Some(field);
        let salt = match field {
            ComposerFocus::To => ("composer-to", session),
            ComposerFocus::Cc => ("composer-cc", session),
            ComposerFocus::Bcc => ("composer-bcc", session),
            ComposerFocus::Subject => ("composer-subject", session),
            ComposerFocus::Body => ("composer-field", session),
        };
        let mut state = if allow_suggest { Some(&mut self.state.suggest) } else { None };
        let mut fetch = if allow_suggest { self.correspondents.as_deref_mut() } else { None };
        let text = match field {
            ComposerFocus::To => &mut self.state.to,
            ComposerFocus::Cc => &mut self.state.cc,
            ComposerFocus::Bcc => &mut self.state.bcc,
            ComposerFocus::Subject => &mut self.state.subject,
            ComposerFocus::Body => return false,
        };
        let mut key_caret: Option<usize> = None;
        if let (Some(suggest_state), Some(fetch)) = (state.as_mut(), fetch.as_mut()) {
            key_caret = suggest::keys(ui.ctx(), suggest_state)
                .and_then(|action| suggest::prepare(text, suggest_state, Some(action), text.len(), 0, suggest::TokenMode::Recipient, fetch));
        }
        let edit = TextEdit::singleline(text)
            .id_salt(salt)
            .hint_text(hint)
            .font(role.font())
            .text_color(t.text)
            .frame(Frame::NONE)
            .desired_width(width)
            .margin(Margin::ZERO);
        let mut output = edit.show(ui);
        let caret = output.cursor_range.map_or(text.chars().count(), |range| range.primary.index.0);
        let response = output.response.response;
        if focus {
            response.request_focus();
        }
        if let (Some(suggest_state), Some(fetch)) = (state.as_mut(), fetch.as_mut()) {
            let byte = suggest::caret_byte(text, caret);
            if key_caret.is_none() {
                suggest::prepare(text, suggest_state, None, text.len(), byte, suggest::TokenMode::Recipient, fetch);
            }
            let chosen = suggest::clicked(ui, response.id, response.rect, text, suggest_state, byte, suggest::TokenMode::Recipient);
            if let Some(next) = key_caret.or(chosen) {
                output.state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(next))));
                output.state.store(ui.ctx(), response.id);
                response.request_focus();
            }
        }
        response.changed()
    }

    /// Signing and encryption are per-send choices, not draft fields: cancelling a draft leaves no
    /// key selected. The row disappears when the account has no keys, so it never offers a dead
    /// toggle.
    fn pgp_bar(&mut self, ui: &mut Ui, t: &Tokens, rect: Rect) {
        if self.pgp_keys.is_empty() {
            return;
        }
        let keys = self.pgp_keys.to_vec();
        let has_secret = keys.iter().any(|key| key.has_secret);
        ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = space::SM;
            ui.label(icons::icon(icons::LOCK, ui_size::ICON_SM, t.text_faint));
            if has_secret {
                let selected = self
                    .state
                    .pgp_sign
                    .as_deref()
                    .and_then(|id| keys.iter().find(|key| key.id == id))
                    .map_or_else(|| "Nessuna firma".to_owned(), pgp_key_label);
                egui::ComboBox::from_id_salt(("composer-pgp-sign", self.state.session)).width(190.0).selected_text(selected).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.state.pgp_sign, None, "Nessuna firma");
                    for key in keys.iter().filter(|key| key.has_secret) {
                        ui.selectable_value(&mut self.state.pgp_sign, Some(key.id.clone()), pgp_key_label(key));
                    }
                });
            } else {
                ui.label(typography::text(Role::Secondary, "Nessuna chiave privata per firmare", t.text_faint));
            }
            let count = self.state.pgp_encrypt.len();
            let label = if count == 0 { "Cifra".to_owned() } else { format!("Cifra · {count}") };
            let button = Button::ghost(label.as_str()).size(ButtonSize::Sm).show(ui);
            egui::Popup::menu(&button).frame(menu_frame(t)).width(220.0).show(|ui| {
                for key in &keys {
                    let mut selected = self.state.pgp_encrypt.contains(&key.id);
                    if ui.checkbox(&mut selected, pgp_key_label(key)).changed() {
                        if selected {
                            self.state.pgp_encrypt.push(key.id.clone());
                        } else {
                            self.state.pgp_encrypt.retain(|id| id != &key.id);
                        }
                    }
                }
            });
            #[cfg(test)]
            crate::app::probe::composer_pgp(ui, rect);
        });
    }

    fn formatting_bar(&mut self, ui: &mut Ui, t: &Tokens, toolbar_rect: Rect, now: f64, response: &mut ComposerResponse) {
        let mut action = None;
        let inline_reason = if self.demo {
            "La modalità demo non allega file: le immagini inline richiedono un account su un archivio locale"
        } else {
            "Questo account non ha un archivio locale: riapri Postino su un archivio per inserire immagini"
        };
        ui.scope_builder(UiBuilder::new().max_rect(toolbar_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(space::XS, space::XS);
            if IconButton::new(icons::TEXT_BOLD, "Grassetto (Markdown)").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Bold);
            }
            if IconButton::new(icons::TEXT_ITALIC, "Corsivo (Markdown)").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Italic);
            }
            if IconButton::new(icons::TEXT_STRIKETHROUGH, "Barrato (Markdown)").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Strikethrough);
            }
            toolbar_divider(ui, t);
            if IconButton::new(icons::LIST_BULLETS, "Elenco puntato").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Bullet);
            }
            if IconButton::new(icons::LIST_CHECKS, "Elenco attività").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Checklist);
            }
            if IconButton::new(icons::QUOTES, "Citazione").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Quote);
            }
            toolbar_divider(ui, t);
            if IconButton::new(icons::LINK, "Inserisci link").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Link);
            }
            if IconButton::new(icons::TABLE, "Inserisci tabella").size(IconButtonSize::Sm).show(ui).clicked() {
                action = Some(FormatAction::Table);
            }
            let inline_clicked = ui
                .scope(|ui| {
                    ui.set_opacity(if self.attachments_available { 1.0 } else { 0.38 });
                    IconButton::new(icons::IMAGE, "Inserisci immagine inline")
                        .size(IconButtonSize::Sm)
                        .enabled(self.attachments_available)
                        .disabled_reason(inline_reason)
                        .show(ui)
                        .clicked()
                })
                .inner;
            if inline_clicked {
                response.attach_inline_image = true;
            }
        });
        if let Some(action) = action {
            self.state.apply_format(action, now);
        }
    }

    fn body_field(&mut self, ui: &mut Ui, t: &Tokens, rect: Rect) -> bool {
        let mut changed = false;
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.spacing_mut().scroll = tokens::scroll_style();
            let scroll = egui::ScrollArea::vertical()
                .id_salt(("composer-body-scroll", self.state.session))
                .auto_shrink([false, false])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let body_salt = ("composer-body", self.state.session);
                    let body_id = ui.make_persistent_id(body_salt);
                    let edit = TextEdit::multiline(&mut self.state.body)
                        .id_salt(body_salt)
                        .hint_text("Scrivi il messaggio…")
                        .font(Role::Body.font())
                        .text_color(t.text)
                        .frame(Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .min_size(Vec2::new(0.0, rect.height().max(0.0)))
                        .margin(Margin { left: 0, right: 0, top: inset::XL, bottom: inset::XL });
                    let mut output = edit.show(ui);
                    self.state.body_selection = output.cursor_range.map(|range| {
                        let range = range.as_sorted_char_range();
                        (range.start.0, range.end.0)
                    });
                    if let Some((start, end)) = self.state.pending_selection.take() {
                        let range = CCursorRange::two(CCursor::new(start), CCursor::new(end));
                        output.state.cursor.set_char_range(Some(range));
                        output.state.store(ui.ctx(), body_id);
                        output.response.request_focus();
                        self.state.body_selection = Some((start, end));
                    }
                    if self.state.focus == Some(ComposerFocus::Body) {
                        output.response.request_focus();
                    }
                    changed = output.response.changed();
                });
            #[cfg(test)]
            crate::app::probe::composer_scroll(ui, scroll.state.offset.y, scroll.inner_rect, scroll.content_size);
            #[cfg(not(test))]
            let _ = scroll;
        });
        changed
    }

    /// The attachment strip height. It is zero when there are no attachments: there is no
    /// permanent drop-hint stealing space from the writing canvas.
    fn attachment_strip_height(&self, ui: &Ui, t: &Tokens, width: f32) -> f32 {
        if self.state.attachments.is_empty() {
            return 0.0;
        }
        let available = width.max(160.0);
        let summary = attachment_summary(&self.state.attachments);
        let summary_width = crate::ui::widgets::layout(ui, &summary, &Role::Caption.font(), t.text_muted).size().x;
        let mut widths = vec![summary_width];
        for attachment in &self.state.attachments {
            let inline = self.state.body.contains(&format!("cid:{}", attachment.id));
            let (chip_width, _) = attachment_chip_metrics(ui, t, attachment, inline);
            widths.push(chip_width);
        }
        let mut rows = 1usize;
        let mut used = 0.0_f32;
        let spacing_x = space::SM;
        for item_width in widths {
            if used > 0.0 && used + spacing_x + item_width > available {
                rows += 1;
                used = item_width;
            } else {
                if used > 0.0 {
                    used += spacing_x;
                }
                used += item_width;
            }
        }
        let chip_height = ui_size::COMPOSER_CHIP_HEIGHT;
        let content_height = rows as f32 * chip_height + rows.saturating_sub(1) as f32 * space::XS;
        space::SM + content_height + space::SM
    }

    fn attachment_section(&mut self, ui: &mut Ui, t: &Tokens, response: &mut ComposerResponse) {
        if self.state.attachments.is_empty() {
            return;
        }
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(space::SM, space::XS);
            let summary = attachment_summary(&self.state.attachments);
            let summary_width = crate::ui::widgets::layout(ui, &summary, &Role::Caption.font(), t.text_muted).size().x;
            ui.add_sized([summary_width, ui_size::COMPOSER_CHIP_HEIGHT], |ui: &mut Ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(typography::text(Role::Caption, summary, t.text_muted))).inner
            });
            for attachment in &self.state.attachments {
                let inline = self.state.body.contains(&format!("cid:{}", attachment.id));
                let (chip_width, name_width) = attachment_chip_metrics(ui, t, attachment, inline);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(chip_width, ui_size::COMPOSER_CHIP_HEIGHT), egui::Sense::hover());
                ui.painter().rect_filled(rect, egui::CornerRadius::same(radius::CONTROL), t.panel_alt);
                ui.painter().rect_stroke(rect, egui::CornerRadius::same(radius::CONTROL), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                let inner = rect.shrink2(Vec2::new(space::SM, space::XXS));
                ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
                    ui.spacing_mut().item_spacing.x = space::XS;
                    ui.label(icons::icon(if inline { icons::IMAGE } else { icons::PAPERCLIP }, 12.0, if inline { t.gold_ink } else { t.text_muted }));
                    let name = ui.add_sized(
                        [name_width, 18.0],
                        egui::Label::new(typography::text(Role::Secondary, attachment.filename.as_str(), t.text)).truncate(),
                    );
                    name.on_hover_text(attachment.filename.as_str());
                    ui.label(typography::text(Role::Caption, format_size_it(attachment.size), t.text_faint));
                    if inline {
                        ui.label(typography::text(Role::Caption, "inline", t.gold_ink)).on_hover_text("Immagine referenziata nel corpo con cid:");
                    }
                    let (button, activated) = compact_icon_button(ui, t, icons::CLOSE, "Rimuovi allegato", 20.0, true);
                    #[cfg(test)]
                    crate::app::probe::composer_attachment_remove(ui, &attachment.id, button.rect);
                    #[cfg(test)]
                    crate::app::probe::composer_attachment_remove_id(ui, &attachment.id, button.id);
                    #[cfg(test)]
                    crate::app::probe::composer_attachment_remove_clicked(ui, &attachment.id, activated || button.clicked());
                    if activated || button.clicked() {
                        remove = Some(attachment.id.clone());
                    }
                });
            }
            if let Some(warning) = attachment_limit_warning(&self.state.attachments) {
                ui.label(typography::text(Role::Caption, warning, t.danger));
            }
        });
        if let Some(id) = remove {
            response.remove_attachment = Some(id);
        }
    }

    fn footer(&mut self, ui: &mut Ui, t: &Tokens, rect: Rect, addresses_ok: bool, send_ready: bool, response: &mut ComposerResponse) {
        ui.painter().hline(rect.x_range(), rect.top(), hairline_soft(t));
        let notice_text = self.state.notice.as_deref().unwrap_or(if self.send_available {
            SEND_NOTICE
        } else if self.demo {
            "Demo: nessun messaggio lascia il computer."
        } else {
            "Nessun server SMTP configurato: questo account può solo ricevere."
        });
        #[cfg(not(test))]
        let _ = notice_text;

        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            Sides::new().height(rect.height()).show(
                ui,
                |ui| {
                    ui.spacing_mut().item_spacing.x = space::SM;
                    let attach_reason = if self.attachments_available {
                        "Scegli uno o più file da allegare"
                    } else if self.demo {
                        "La modalità demo non ha un archivio locale: gli allegati reali richiedono un account"
                    } else {
                        "Questo account non ha un archivio locale: riapri Postino su un archivio per allegare file"
                    };
                    let attach = Button::ghost("Allega")
                        .icon(icons::PAPERCLIP)
                        .size(ButtonSize::Md)
                        .enabled(self.attachments_available)
                        .disabled_reason(attach_reason)
                        .show(ui);
                    #[cfg(test)]
                    crate::app::probe::composer_attach(ui, attach.rect, self.attachments_available);
                    #[cfg(test)]
                    crate::app::probe::composer_attach_id(ui, attach.id);
                    #[cfg(test)]
                    crate::app::probe::composer_attach_clicked(ui, attach.clicked());
                    if attach.clicked() {
                        response.pick_files = true;
                    }

                    let templates = self.templates;
                    let templates_button = Button::ghost("Modelli")
                        .icon(icons::TEMPLATE)
                        .size(ButtonSize::Md)
                        .enabled(!templates.is_empty())
                        .disabled_reason("Nessun modello locale disponibile")
                        .show(ui);
                    egui::Popup::menu(&templates_button).frame(menu_frame(t)).width(220.0).show(|ui| {
                        for template in templates {
                            if Button::ghost(template.name.as_str()).size(ButtonSize::Sm).full_width().show(ui).clicked() {
                                response.insert_template = Some(template.id.clone());
                                ui.close();
                            }
                        }
                    });

                    let preview = Button::ghost("Anteprima").icon(icons::EYE).size(ButtonSize::Md).show(ui);
                    #[cfg(test)]
                    crate::app::probe::composer_preview_button(ui, preview.rect);
                    if preview.clicked() {
                        response.preview = true;
                    }
                },
                |ui| {
                    ui.spacing_mut().item_spacing.x = space::SM;
                    let send_reason = if !self.send_available && self.demo {
                        DEMO_SEND_REASON
                    } else if !self.send_available {
                        NO_SMTP_SEND_REASON
                    } else if !addresses_ok {
                        "Controlla gli indirizzi: c'è un destinatario non valido"
                    } else if !send_ready {
                        "Aggiungi almeno un destinatario"
                    } else {
                        ""
                    };
                    let send = Button::primary("Invia")
                        .icon(icons::SEND)
                        .size(ButtonSize::Md)
                        .shortcut_hint("Ctrl+Invio")
                        .enabled(send_ready && self.send_available)
                        .disabled_reason(send_reason)
                        .show(ui);
                    #[cfg(test)]
                    crate::app::probe::composer_send(ui, send.rect);
                    #[cfg(test)]
                    probe::send_notice(notice_text, send.rect);
                    if send.clicked() {
                        response.send = true;
                    }

                    let schedule_enabled = send_ready && self.send_available && addresses_ok;
                    let schedule_reason = if !self.send_available && self.demo {
                        DEMO_SEND_REASON
                    } else if !self.send_available {
                        NO_SMTP_SEND_REASON
                    } else if !addresses_ok {
                        "Controlla gli indirizzi: c'è un destinatario non valido"
                    } else if !send_ready {
                        "Aggiungi almeno un destinatario"
                    } else {
                        "Scegli quando inviare"
                    };
                    let schedule = IconButton::new(icons::SCHEDULE, "Programma invio")
                        .size(IconButtonSize::Md)
                        .enabled(schedule_enabled)
                        .disabled_reason(schedule_reason)
                        .show(ui);
                    if schedule_enabled {
                        let now_utc = self.now_utc;
                        egui::Popup::menu(&schedule).frame(menu_frame(t)).width(190.0).show(|ui| {
                            for (label, preset) in [
                                ("Tra 1 ora", SchedulePreset::InOneHour),
                                ("Domani alle 09:00", SchedulePreset::TomorrowNine),
                                ("Lunedì alle 09:00", SchedulePreset::MondayNine),
                            ] {
                                if Button::ghost(label).size(ButtonSize::Sm).full_width().show(ui).clicked() {
                                    response.schedule_at = Some(schedule_preset(preset, now_utc));
                                    ui.close();
                                }
                            }
                        });
                    }

                    if !self.send_available {
                        let caption = if self.demo { "Modalità demo · invio disabilitato" } else { "SMTP non configurato" };
                        ui.add(egui::Label::new(typography::text(Role::Caption, caption, t.text_faint)).truncate());
                    }
                },
            );
        });
    }
}

fn hairline(t: &Tokens) -> Stroke {
    Stroke::new(1.0, t.border)
}

fn hairline_soft(t: &Tokens) -> Stroke {
    Stroke::new(1.0, t.border.gamma_multiply(0.55))
}

fn menu_frame(t: &Tokens) -> Frame {
    Frame::new()
        .fill(t.panel)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(radius::CARD)
        .inner_margin(Margin::symmetric(inset::XS, inset::XS))
        .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 12, spread: 0, color: egui::Color32::from_black_alpha(48) })
}

fn row_label(ui: &mut Ui, t: &Tokens, label: &str) {
    ui.add_sized([ui_size::COMPOSER_FIELD_LABEL, ui_size::COMPOSER_FIELD_ROW], |ui: &mut Ui| {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::Label::new(typography::text(Role::BodySmall, label, t.text_muted)).truncate())
        })
        .inner
    });
}

fn toolbar_divider(ui: &mut Ui, t: &Tokens) {
    ui.add_space(space::XS);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 14.0), egui::Sense::hover());
    ui.painter().vline(rect.center().x, rect.y_range(), hairline_soft(t));
    ui.add_space(space::XS);
}

fn ghost_sm_width(ui: &Ui, t: &Tokens, label: &str) -> f32 {
    let font = FontId::new(type_size::SECONDARY, crate::theme::medium());
    20.0 + crate::ui::widgets::layout(ui, label, &font, t.text).size().x
}

fn attachment_summary(attachments: &[Attachment]) -> String {
    let total = attachments.iter().map(|attachment| attachment.size).sum::<u64>();
    let count = attachments.len();
    let label = if count == 1 { "1 allegato".to_owned() } else { format!("{count} allegati") };
    format!("{label} · {}", format_size_it(total))
}

fn attachment_chip_metrics(ui: &Ui, t: &Tokens, attachment: &Attachment, inline: bool) -> (f32, f32) {
    let name_width = crate::ui::widgets::layout(ui, &attachment.filename, &Role::Secondary.font(), t.text).size().x;
    let size_text = format_size_it(attachment.size);
    let size_width = crate::ui::widgets::layout(ui, &size_text, &Role::Caption.font(), t.text_faint).size().x;
    let inline_extra = if inline {
        let text_width = crate::ui::widgets::layout(ui, "inline", &Role::Caption.font(), t.gold_ink).size().x;
        space::XS + text_width
    } else {
        0.0
    };
    let fixed = f32::from(inset::SM) * 2.0 + 12.0 + space::XS + space::XS + size_width + inline_extra + space::XS + 20.0;
    let max_width = ui_size::COMPOSER_CHIP_MAX;
    let chip_width = (fixed + name_width).min(max_width).max(80.0);
    let name_capacity = (chip_width - fixed).max(0.0);
    (chip_width, name_capacity)
}

fn compact_icon_button(ui: &mut Ui, t: &Tokens, icon: &str, label: &str, side: f32, enabled: bool) -> (egui::Response, bool) {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), sense);
    let hovered = enabled && response.hovered();
    if hovered {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(radius::SM), t.hover);
    }
    if enabled && response.has_focus() {
        tokens::paint_focus_ring(ui, rect, radius::SM, t);
    }
    let keyboard = enabled && response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    let clicked = enabled && (response.clicked() || keyboard);
    if clicked {
        response.request_focus();
    }
    let color = if !enabled {
        t.text_faint.gamma_multiply(0.45)
    } else if hovered {
        t.text
    } else {
        t.text_muted
    };
    let icon_size = if side <= 20.0 { 12.0 } else { 14.0 };
    let galley = crate::ui::widgets::layout(ui, icon, &icons::font(icon_size), color);
    let pos = pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley(pos, galley, egui::Color32::PLACEHOLDER);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    let response = response.on_hover_text(label);
    (response, clicked)
}

fn wrap(selected: &str, marker: &str, placeholder: &str) -> (String, (usize, usize)) {
    if selected.is_empty() {
        let replacement = format!("{marker}{placeholder}{marker}");
        let start = marker.chars().count();
        let end = start + placeholder.chars().count();
        (replacement, (start, end))
    } else {
        let replacement = format!("{marker}{selected}{marker}");
        let start = marker.chars().count();
        let end = start + selected.chars().count();
        (replacement, (start, end))
    }
}

fn prefix_lines(body: &str, start_byte: usize, end_byte: usize, prefix: &str, include_empty: bool) -> (String, (usize, usize)) {
    let line_start = body.get(..start_byte).and_then(|before| before.rfind('\n')).map_or(0, |index| index + 1);
    let line_end = body.get(end_byte..).and_then(|after| after.find('\n')).map_or(body.len(), |index| end_byte + index);
    let block = body.get(line_start..line_end).unwrap_or("");
    let replacement = block
        .lines()
        .map(|line| if line.is_empty() && !include_empty { line.to_owned() } else { format!("{prefix}{line}") })
        .collect::<Vec<_>>()
        .join("\n");
    let start = body.get(..line_start).map_or(0, |before| before.chars().count());
    let end = start + replacement.chars().count();
    (replacement, (start, end))
}

fn byte_at_char(text: &str, char_index: usize) -> usize {
    text.char_indices().nth(char_index).map_or(text.len(), |(index, _)| index)
}

#[derive(Clone, Copy)]
enum SchedulePreset {
    InOneHour,
    TomorrowNine,
    MondayNine,
}

fn schedule_preset(preset: SchedulePreset, now: DateTime<Utc>) -> DateTime<Utc> {
    let local_now = now.with_timezone(&Local);
    match preset {
        SchedulePreset::InOneHour => now + Duration::hours(1),
        SchedulePreset::TomorrowNine => {
            let date = local_now.date_naive().checked_add_days(chrono::Days::new(1)).unwrap_or_else(|| local_now.date_naive());
            local_morning(date, 9, now)
        }
        SchedulePreset::MondayNine => {
            let today = local_now.weekday().num_days_from_monday();
            let days = if today == 0 { 7 } else { u64::from(7 - today) };
            let date = local_now.date_naive().checked_add_days(chrono::Days::new(days)).unwrap_or_else(|| local_now.date_naive());
            local_morning(date, 9, now)
        }
    }
}

fn local_morning(date: chrono::NaiveDate, hour: u32, fallback: DateTime<Utc>) -> DateTime<Utc> {
    let Some(naive) = date.and_hms_opt(hour, 0, 0) else {
        return fallback;
    };
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => dt.with_timezone(&Utc),
        chrono::LocalResult::Ambiguous(dt, _) => dt.with_timezone(&Utc),
        chrono::LocalResult::None => fallback,
    }
}

/// A compact, non-blocking deliverability strip. It never prevents sending; it points out the
/// things spam filters commonly penalise so the author can decide.
fn warning_strip(ui: &mut Ui, t: &Tokens, rect: Rect, warnings: &[postino_mime::DeliverabilityWarning]) {
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        Frame::new()
            .fill(t.panel_alt)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(radius::CONTROL)
            .inner_margin(Margin::symmetric(inset::LG, inset::XS))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let has_warn = warnings.iter().any(|warning| warning.severity == postino_mime::WarningSeverity::Warn);
                    let accent = if has_warn { t.gold_ink } else { t.text_muted };
                    ui.label(icons::icon(icons::WARNING, ui_size::ICON_SM, accent));
                    let shown = warnings.len().min(2);
                    let other_count = warnings.len().saturating_sub(shown);
                    let reserved = if other_count > 0 { 86.0 } else { 0.0 };
                    let each = ((rect.width() - reserved - 60.0) / shown.max(1) as f32).max(80.0);
                    for (index, warning) in warnings.iter().take(shown).enumerate() {
                        if index > 0 {
                            ui.label(typography::text(Role::Caption, "·", t.text_faint));
                        }
                        let color = match warning.severity {
                            postino_mime::WarningSeverity::Warn => t.gold_ink,
                            postino_mime::WarningSeverity::Info => t.text_muted,
                        };
                        let label =
                            ui.add_sized([each, 18.0], egui::Label::new(typography::text(Role::Caption, warning.message.as_str(), color)).truncate());
                        label.on_hover_text(warning.message.as_str());
                    }
                    if other_count > 0 {
                        let rest = warnings.iter().skip(shown).map(|warning| warning.message.as_str()).collect::<Vec<_>>().join("\n");
                        ui.label(typography::text(Role::Caption, format!("+{other_count} altri avvisi"), t.text_muted)).on_hover_text(rest);
                    }
                });
            });
    });
}

fn format_size_it(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0).replace('.', ",")
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)).replace('.', ",")
    }
}

/// One sentence for the composer when a row set is already over a cap. The operation refuses the
/// next file, but an older draft can still carry an over-limit set that must be visible.
fn attachment_limit_warning(attachments: &[Attachment]) -> Option<String> {
    if attachments.len() > MAX_DRAFT_ATTACHMENTS {
        return Some(format!("Troppi allegati: il limite è {MAX_DRAFT_ATTACHMENTS}. Rimuovine alcuni prima di inviare."));
    }
    if attachments.iter().any(|attachment| attachment.size > MAX_ATTACHMENT_BYTES) {
        return Some(format!("Un allegato supera {}. Sostituiscilo con un file più piccolo.", format_size_it(MAX_ATTACHMENT_BYTES)));
    }
    let total = attachments.iter().map(|attachment| attachment.size).sum::<u64>();
    if total > MAX_ATTACHMENT_TOTAL_BYTES {
        return Some(format!("Gli allegati totali superano {}. Rimuovine alcuni prima di inviare.", format_size_it(MAX_ATTACHMENT_TOTAL_BYTES)));
    }
    None
}

fn pgp_key_label(key: &PgpKey) -> String {
    let name = key.user_id.as_deref().unwrap_or("chiave PGP");
    let short = key.fingerprint.chars().take(16).collect::<String>();
    if short.is_empty() { name.to_owned() } else { format!("{name} · {short}") }
}

#[cfg(test)]
mod probe {
    use std::cell::RefCell;

    use eframe::egui::Rect;

    thread_local! {
        static SEND_NOTICE: RefCell<Option<(String, Rect)>> = const { RefCell::new(None) };
    }

    pub(super) fn send_notice(text: &str, rect: Rect) {
        SEND_NOTICE.with(|slot| {
            *slot.borrow_mut() = Some((text.to_owned(), rect));
        });
    }

    pub(super) fn take_send_notice() -> Option<(String, Rect)> {
        SEND_NOTICE.with(|slot| slot.borrow().clone())
    }

    pub(super) fn clear() {
        SEND_NOTICE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Pos2, RawInput, Rect, Vec2};

    use super::*;

    #[test]
    fn quote_prefixes_every_line() {
        assert_eq!(postino_core::quote_body("Ciao\n\nGiulia"), "> Ciao\n>\n> Giulia");
    }

    #[test]
    fn choosing_an_identity_adds_its_signature_to_a_reply_with_no_account_signature() {
        let account = Account {
            id: "acc".to_owned(),
            name: "Ada".to_owned(),
            email: "ada@example.com".to_owned(),
            provider: "custom".to_owned(),
            signature: String::new(),
        };
        let identity = Identity {
            id: "idn_1".to_owned(),
            account_id: "acc".to_owned(),
            name: "Laboratorio".to_owned(),
            email: "lab@example.com".to_owned(),
            signature: "Laboratorio".to_owned(),
            created_at: 1,
            updated_at: 1,
        };
        let mut state = ComposerState::new(ComposeMode::Reply);
        state.body = "> Ciao Ada".to_owned();
        let mut composer = Composer::new(&mut state, &account).identities(std::slice::from_ref(&identity));
        composer.change_sender(Some("lab@example.com".to_owned()), 1.0);
        assert_eq!(state.sender.as_deref(), Some("lab@example.com"));
        assert_eq!(state.body, "-- \nLaboratorio\n\n> Ciao Ada");
        assert!(state.dirty);
    }

    #[test]
    fn bold_and_list_formatting_keep_a_usable_selection() {
        let mut state = ComposerState::new(ComposeMode::New);
        state.body = "Ciao".to_owned();
        state.body_selection = Some((0, 4));
        state.apply_format(FormatAction::Bold, 1.0);
        assert_eq!(state.body, "**Ciao**");
        assert_eq!(state.pending_selection, Some((2, 6)));
        assert!(state.dirty);

        state.body = "uno\ndue".to_owned();
        state.body_selection = Some((0, 7));
        state.apply_format(FormatAction::Bullet, 2.0);
        assert_eq!(state.body, "• uno\n• due");
    }

    #[test]
    fn the_send_notice_says_nothing_leaves_the_machine() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, false);
        let account = Account {
            id: "acc_demo".to_owned(),
            name: "Federico".to_owned(),
            email: "federico@example.it".to_owned(),
            provider: "Aruba".to_owned(),
            signature: String::new(),
        };
        let mut state = ComposerState::new(ComposeMode::New);
        state.to = "giulia.ferri@example.com".to_owned();
        probe::clear();

        let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(980.0, 600.0))), ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let _ = Composer::new(&mut state, &account).show(ui);
        });
        output.textures_delta.clear();

        let (notice, rect) = probe::take_send_notice().expect("the composer did not draw the send notice next to Send");
        assert_eq!(notice, SEND_NOTICE);
        assert_eq!(SEND_NOTICE, "Invio reale via SMTP. Puoi annullare entro 5 secondi.");
        assert!(rect.width() > 0.0 && rect.height() > 0.0, "the notice has no clickable/tooltip surface: {rect:?}");
    }

    #[test]
    fn a_demo_composer_disables_send_with_a_reason() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, false);
        let account = Account {
            id: "acc_demo".to_owned(),
            name: "Federico".to_owned(),
            email: "federico@example.it".to_owned(),
            provider: "Aruba".to_owned(),
            signature: String::new(),
        };
        let mut state = ComposerState::new(ComposeMode::New);
        state.to = "giulia.ferri@example.com".to_owned();
        probe::clear();
        let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(980.0, 600.0))), ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let _ = Composer::new(&mut state, &account).send_available(false).show(ui);
        });
        output.textures_delta.clear();
        let (notice, _) = probe::take_send_notice().expect("the demo notice");
        assert!(notice.contains("nessun messaggio lascia il computer"), "{notice}");
    }

    #[test]
    fn a_real_account_without_smtp_says_so_instead_of_blaming_the_demo() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, false);
        let account = Account {
            id: "acc_real".to_owned(),
            name: "Federico".to_owned(),
            email: "federico@example.it".to_owned(),
            provider: "custom".to_owned(),
            signature: String::new(),
        };
        let mut state = ComposerState::new(ComposeMode::New);
        state.to = "giulia.ferri@example.com".to_owned();
        probe::clear();
        let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(980.0, 600.0))), ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            let _ = Composer::new(&mut state, &account).send_available(false).demo(false).show(ui);
        });
        output.textures_delta.clear();
        let (notice, _) = probe::take_send_notice().expect("the no-SMTP notice");
        assert!(notice.contains("Nessun server SMTP"), "{notice}");
        assert!(!notice.contains("Demo"), "a real read-only account is not the demo: {notice}");
    }
}
