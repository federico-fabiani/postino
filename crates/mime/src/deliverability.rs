//! Deterministic deliverability checks for composed mail.
//!
//! The checks are intentionally local, synchronous and side-effect free: they inspect the subject,
//! the Markdown compose source and a few message counts, and return explainable warnings. Nothing
//! here performs network I/O or depends on the current clock.

use crate::compose::compile_html_email;

/// Severity of a [`DeliverabilityWarning`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningSeverity {
    /// Advisory: the message is deliverable but could be improved.
    Info,
    /// Warning: the message is more likely to be filtered or clipped.
    Warn,
}

/// One deliverability issue found by [`check_deliverability`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverabilityWarning {
    /// Stable machine-readable identifier for the check, for example `empty_subject`.
    pub code: &'static str,
    /// How strongly the issue affects deliverability.
    pub severity: WarningSeverity,
    /// Human-readable Italian explanation shown to the sender.
    pub message: String,
}

const URL_SHORTENERS: [&str; 9] = ["bit.ly", "tinyurl.com", "t.co", "goo.gl", "ow.ly", "is.gd", "rb.gy", "cutt.ly", "shorturl.at"];

/// Check an outgoing message for common deliverability pitfalls.
///
/// The result is deterministic and ordered: an empty vector means no issue was detected.
/// `attachment_count` is part of the signature for future attachment-aware checks and is currently
/// unused.
pub fn check_deliverability(
    subject: &str,
    body_source: &str,
    to_count: usize,
    inline_images: usize,
    attachment_count: usize,
) -> Vec<DeliverabilityWarning> {
    let _ = attachment_count;
    let mut warnings = Vec::new();

    if subject.trim().is_empty() {
        warnings.push(DeliverabilityWarning {
            code: "empty_subject",
            severity: WarningSeverity::Warn,
            message: "Oggetto vuoto: molti filtri antispam penalizzano i messaggi senza oggetto.".to_owned(),
        });
    }

    let alphabetic = subject.chars().filter(|ch| ch.is_alphabetic()).collect::<Vec<_>>();
    if alphabetic.len() >= 6 && alphabetic.iter().all(|ch| ch.is_uppercase()) {
        warnings.push(DeliverabilityWarning {
            code: "all_caps_subject",
            severity: WarningSeverity::Warn,
            message: "Oggetto tutto in maiuscolo: può attivare i filtri antispam.".to_owned(),
        });
    }

    let exclamation_marks = subject.chars().filter(|&ch| ch == '!').count();
    if subject.contains("!!!") || subject.contains("???") || exclamation_marks >= 3 {
        warnings.push(DeliverabilityWarning {
            code: "excessive_punctuation",
            severity: WarningSeverity::Info,
            message: "Punteggiatura eccessiva nell'oggetto: può sembrare spam.".to_owned(),
        });
    }

    if (inline_images > 0 || body_source.contains("](cid:")) && visible_text_without_cid_images_len(body_source) < 20 {
        warnings.push(DeliverabilityWarning {
            code: "image_without_text",
            severity: WarningSeverity::Warn,
            message: "Immagine senza testo di accompagnamento: aggiungi almeno qualche riga di testo per evitare i filtri antispam.".to_owned(),
        });
    }

    if contains_shortener(body_source) {
        warnings.push(DeliverabilityWarning {
            code: "url_shortener",
            severity: WarningSeverity::Warn,
            message: "Link accorciato rilevato: molti filtri antispam bloccano gli URL shortener, usa il link completo.".to_owned(),
        });
    }

    if has_link_domain_mismatch(body_source) {
        warnings.push(DeliverabilityWarning {
            code: "link_domain_mismatch",
            severity: WarningSeverity::Warn,
            message: "Il testo di un link mostra un dominio diverso dalla destinazione: è un segnale tipico di phishing.".to_owned(),
        });
    }

    if to_count > 10 {
        warnings.push(DeliverabilityWarning {
            code: "many_visible_recipients",
            severity: WarningSeverity::Info,
            message: "Più di 10 destinatari visibili in A: usa Ccn per proteggere gli indirizzi e ridurre il rischio spam.".to_owned(),
        });
    }

    if let Ok(compiled) = compile_html_email(body_source)
        && compiled.html.len() > 95 * 1024
    {
        warnings.push(DeliverabilityWarning {
            code: "html_size_clipping",
            severity: WarningSeverity::Info,
            message: "Messaggio HTML molto grande (>95 KB): Gmail potrebbe troncarlo.".to_owned(),
        });
    }

    warnings
}

fn visible_text_without_cid_images_len(source: &str) -> usize {
    let mut rest = source;
    let mut count = 0usize;
    loop {
        let Some(start) = rest.find("![") else {
            count += rest.chars().filter(|ch| !ch.is_whitespace()).count();
            return count;
        };
        count += rest[..start].chars().filter(|ch| !ch.is_whitespace()).count();
        let after = &rest[start + 2..];
        let Some(label_close) = after.find("](") else {
            count += rest[start..].chars().filter(|ch| !ch.is_whitespace()).count();
            return count;
        };
        let dest = &after[label_close + 2..];
        if dest.starts_with("cid:")
            && let Some(end) = dest.find(')')
        {
            rest = &dest[end + 1..];
            continue;
        }
        count += 1;
        rest = &rest[start + 1..];
    }
}

fn contains_shortener(source: &str) -> bool {
    source
        .split(|ch: char| {
            ch.is_whitespace() || matches!(ch, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';' | '*' | '_' | '~' | '`' | '|')
        })
        .filter_map(host_from_token)
        .any(|host| URL_SHORTENERS.contains(&host.as_str()))
}

fn has_link_domain_mismatch(source: &str) -> bool {
    let mut rest = source;
    while let Some(open) = rest.find('[') {
        let preceded_by_bang = open > 0 && rest.as_bytes().get(open - 1) == Some(&b'!');
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else {
            break;
        };
        let label = &after[..close];
        let dest = &after[close + 2..];
        let Some(end) = dest.find(')') else {
            rest = &rest[open + 1..];
            continue;
        };
        let url = dest[..end].trim();
        if !preceded_by_bang && let Some(label_host) = label_host(label) {
            if url_host(url).as_deref() != Some(label_host.as_str()) {
                return true;
            }
            rest = &dest[end + 1..];
            continue;
        }
        if label.contains('[') {
            rest = &rest[open + 1..];
        } else {
            rest = &dest[end + 1..];
        }
    }
    false
}

fn label_host(label: &str) -> Option<String> {
    let trimmed = label.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")) {
        return None;
    }
    host_from_token(trimmed)
}

fn url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")) {
        return None;
    }
    host_from_token(trimmed)
}

fn host_from_token(token: &str) -> Option<String> {
    let token = token.split_whitespace().next()?;
    let token = token.trim_matches(|ch: char| matches!(ch, '.' | '!' | '?' | ':'));
    if token.is_empty() {
        return None;
    }
    let after_scheme = match token.find("://") {
        Some(index) => token.get(index + 3..)?,
        None => token,
    };
    let host_port = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = match host_port.rsplit_once('@') {
        Some((_, host)) => host,
        None => host_port,
    };
    let host = host.split(':').next().unwrap_or(host);
    let host = host.trim_end_matches('.');
    let lower = host.to_ascii_lowercase();
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    if host.is_empty() || !host.contains('.') {
        return None;
    }
    Some(host.to_owned())
}
