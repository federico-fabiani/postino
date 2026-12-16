//! Markdown compose additions and deterministic deliverability checks.

use postino_mime::{DeliverabilityWarning, MAX_COMPOSE_SOURCE_BYTES, WarningSeverity, check_deliverability, compile_html_email};

const CLEAN_BODY: &str = "Ciao Ada,\n\ncome concordato ti invio il preventivo aggiornato.\n\nA presto,\nFederico";

fn codes(warnings: &[DeliverabilityWarning]) -> Vec<&'static str> {
    warnings.iter().map(|warning| warning.code).collect()
}

fn assert_single(warnings: &[DeliverabilityWarning], code: &str, severity: WarningSeverity, message: &str) {
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = warnings.first().expect("one warning");
    assert_eq!(warning.code, code);
    assert_eq!(warning.severity, severity);
    assert_eq!(warning.message, message);
}

#[test]
fn composed_html_is_a_neutral_html5_document_without_the_palette_card() {
    let source = "# Titolo\n\nParagrafo con **grassetto**, *corsivo*, `codice` e [link](https://example.com).\n\n> citazione\n\n---\n\n- voce\n\n```\nlet x = 1;\n```\n\n| Voce | Importo |\n| --- | ---: |\n| Canone | 120 |";
    let out = compile_html_email(source).expect("compile");
    let html = out.html;
    assert!(
        html.starts_with(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body data-postino-compose=\"v1\" style=\"font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;font-size:14px;line-height:1.55;margin:0;padding:0;\">"
        ),
        "{html}"
    );
    assert!(html.ends_with("</body></html>"), "{html}");
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("#f5ebd6"), "{html}");
    assert!(!lower.contains("#173d32"), "{html}");
    assert!(!lower.contains("max-width:640px"), "{html}");
    assert!(!lower.contains("role=\"presentation\""), "{html}");
    assert!(!lower.contains("background-color"), "{html}");
    assert!(html.contains("<blockquote style=\"border-left:3px solid #D0D7DE;padding:2px 0 2px 12px;margin:0 0 12px 0;opacity:0.85;\">"), "{html}");
    assert!(html.contains("border-top:1px solid #D0D7DE;margin:16px 0"), "{html}");
    assert!(html.contains("border:1px solid #D0D7DE"), "{html}");
    assert!(html.contains("border:1px solid #D0D7DE;border-radius:4px;padding:10px 12px"), "{html}");
    assert!(html.contains("border:1px solid #D0D7DE;border-radius:3px;padding:1px 4px"), "{html}");
}

#[test]
fn strikethrough_compiles_to_del_and_disappears_from_plain_text() {
    let out = compile_html_email("Questo ~~vecchio~~ resta **valido**").expect("compile");
    assert!(out.html.contains("<del>vecchio</del>"), "{}", out.html);
    assert!(out.html.contains("<strong>valido</strong>"), "{}", out.html);
    assert!(out.text.contains("Questo vecchio resta valido"), "{}", out.text);
    assert!(!out.text.contains("~~"), "{}", out.text);

    let unmatched = compile_html_email("~~non chiuso").expect("compile");
    assert!(unmatched.html.contains("~~non chiuso"), "{}", unmatched.html);
    assert!(unmatched.text.contains("~~non chiuso"), "{}", unmatched.text);
    assert!(!unmatched.html.contains("<del>"), "{}", unmatched.html);
}

#[test]
fn task_lists_render_checkbox_entities_and_plain_prefixes() {
    let source = "- [ ] Prima cosa\n- [x] Seconda cosa\n- [X] Terza cosa **urgente**";
    let out = compile_html_email(source).expect("compile");
    assert!(out.html.contains("<ul style=\"list-style:none;padding-left:0;margin:0 0 12px 0;\">"), "{}", out.html);
    assert_eq!(out.html.matches("<li style=\"margin:0 0 4px 0;\">").count(), 3, "{}", out.html);
    assert!(out.html.contains("<li style=\"margin:0 0 4px 0;\">&#9744; Prima cosa</li>"), "{}", out.html);
    assert!(out.html.contains("<li style=\"margin:0 0 4px 0;\">&#9745; Seconda cosa</li>"), "{}", out.html);
    assert!(out.html.contains("<li style=\"margin:0 0 4px 0;\">&#9745; Terza cosa <strong>urgente</strong></li>"), "{}", out.html);
    assert!(out.html.contains("</ul>"), "{}", out.html);
    assert!(out.text.contains("[ ] Prima cosa"), "{}", out.text);
    assert!(out.text.contains("[x] Seconda cosa"), "{}", out.text);
    assert!(out.text.contains("[x] Terza cosa urgente"), "{}", out.text);
    assert!(!out.text.contains("- [ ]"), "{}", out.text);
    assert!(!out.html.contains("- [ ]"), "{}", out.html);
}

#[test]
fn task_items_do_not_leak_into_normal_bullet_lists() {
    let out = compile_html_email("- voce normale\n- [ ] attivita\n- altra voce").expect("compile");
    assert!(out.html.contains("&#9744; attivita"), "{}", out.html);
    assert!(!out.html.contains("• [ ]"), "{}", out.html);
    assert!(out.text.contains("• voce normale"), "{}", out.text);
    assert!(out.text.contains("[ ] attivita"), "{}", out.text);
    assert!(out.text.contains("• altra voce"), "{}", out.text);
}

#[test]
fn cid_images_render_img_with_escaped_alt_and_plain_text_label() {
    let out = compile_html_email("Testo prima\n\n![Foto prodotto](cid:logo-1@postino)").expect("compile");
    assert!(
        out.html.contains("<img src=\"cid:logo-1@postino\" alt=\"Foto prodotto\" style=\"max-width:100%;height:auto;display:block;margin:8px 0;\">"),
        "{}",
        out.html
    );
    assert!(out.text.contains("[Immagine: Foto prodotto]"), "{}", out.text);

    let empty_alt = compile_html_email("![](cid:abc_123)").expect("compile");
    assert!(
        empty_alt.html.contains("<img src=\"cid:abc_123\" alt=\"\" style=\"max-width:100%;height:auto;display:block;margin:8px 0;\">"),
        "{}",
        empty_alt.html
    );
    assert!(empty_alt.text.contains("[Immagine]"), "{}", empty_alt.text);
    assert!(!empty_alt.text.contains("[Immagine:"), "{}", empty_alt.text);

    let escaped = compile_html_email("![A & \"B\" <tag>](cid:img-1)").expect("compile");
    assert!(escaped.html.contains("alt=\"A &amp; &quot;B&quot; &lt;tag&gt;\""), "{}", escaped.html);
}

#[test]
fn cid_image_identifier_validation_bounds_and_characters() {
    let max_id = "a".repeat(128);
    let ok = compile_html_email(&format!("![max](cid:{max_id})")).expect("compile");
    assert!(ok.html.contains(&format!("src=\"cid:{max_id}\"")), "{}", ok.html);

    let too_long = "a".repeat(129);
    let long = compile_html_email(&format!("![max](cid:{too_long})")).expect("compile");
    assert!(!long.html.contains("<img"), "{}", long.html);
    assert!(long.html.contains("![max](cid:"), "{}", long.html);

    for id in ["", "a b", "a<b", "a>b", "a\"b", "a'b", "a\\b", "città"] {
        let source = format!("![x](cid:{id})");
        let out = compile_html_email(&source).expect("compile");
        assert!(!out.html.contains("<img"), "id {id:?} must not become an image: {}", out.html);
        assert!(!out.text.contains("[Immagine"), "id {id:?} must stay literal in text: {}", out.text);
    }
}

#[test]
fn non_cid_image_urls_stay_literal_text_and_never_become_images_or_links() {
    for url in ["https://example.com/foto.png", "http://example.com/foto.png", "data:image/png;base64,AAAA", "javascript:alert(1)"] {
        let source = format!("![foto]({url})");
        let out = compile_html_email(&source).expect("compile");
        assert!(!out.html.contains("<img"), "url {url} must not render an image: {}", out.html);
        assert!(!out.html.contains("<a "), "url {url} must not become a link: {}", out.html);
        assert!(!out.text.contains("[Immagine"), "url {url} must stay literal in text: {}", out.text);
    }
    let out = compile_html_email("![foto](https://example.com/foto.png)").expect("compile");
    assert!(out.html.contains("![foto](https://example.com/foto.png)"), "{}", out.html);
    assert!(out.text.contains("![foto](https://example.com/foto.png)"), "{}", out.text);

    let hostile = compile_html_email("![<script>alert(1)</script>](https://example.com/x)").expect("compile");
    assert!(!hostile.html.contains("<script>"), "{}", hostile.html);
    assert!(hostile.html.contains("&lt;script&gt;"), "{}", hostile.html);
    assert!(!hostile.html.contains("<img"), "{}", hostile.html);
}

#[test]
fn empty_subject_is_warned() {
    let warnings = check_deliverability("   ", CLEAN_BODY, 1, 0, 0);
    assert_single(&warnings, "empty_subject", WarningSeverity::Warn, "Oggetto vuoto: molti filtri antispam penalizzano i messaggi senza oggetto.");
}

#[test]
fn all_caps_subject_is_warned_only_with_at_least_six_letters() {
    let warnings = check_deliverability("PREVENTIVO URGENTE", CLEAN_BODY, 1, 0, 0);
    assert_single(&warnings, "all_caps_subject", WarningSeverity::Warn, "Oggetto tutto in maiuscolo: può attivare i filtri antispam.");
    assert!(check_deliverability("CIAO", CLEAN_BODY, 1, 0, 0).is_empty());
    assert!(check_deliverability("Preventivo", CLEAN_BODY, 1, 0, 0).is_empty());
}

#[test]
fn excessive_punctuation_is_information_only() {
    let message = "Punteggiatura eccessiva nell'oggetto: può sembrare spam.";
    for subject in ["Offerta!!!", "Davvero???", "Ciao! Oggi! Domani!"] {
        let warnings = check_deliverability(subject, CLEAN_BODY, 1, 0, 0);
        assert_single(&warnings, "excessive_punctuation", WarningSeverity::Info, message);
    }
    assert!(check_deliverability("Ciao!!", CLEAN_BODY, 1, 0, 0).is_empty());
}

#[test]
fn image_without_accompanying_text_is_warned() {
    let message = "Immagine senza testo di accompagnamento: aggiungi almeno qualche riga di testo per evitare i filtri antispam.";

    let marker_only = check_deliverability("Preventivo", "![foto](cid:abc)", 1, 0, 0);
    assert_single(&marker_only, "image_without_text", WarningSeverity::Warn, message);

    let inline_count_short = check_deliverability("Preventivo", "Ciao", 1, 1, 0);
    assert_single(&inline_count_short, "image_without_text", WarningSeverity::Warn, message);

    let short_body = check_deliverability("Preventivo", &"a".repeat(19), 1, 1, 0);
    assert_single(&short_body, "image_without_text", WarningSeverity::Warn, message);
    assert!(check_deliverability("Preventivo", &"a".repeat(20), 1, 1, 0).is_empty());

    let accompanied = "![foto](cid:abc)\n\nQuesto testo accompagna l'immagine.";
    assert!(check_deliverability("Preventivo", accompanied, 1, 1, 0).is_empty());
}

#[test]
fn shortened_urls_are_detected_case_insensitively() {
    let message = "Link accorciato rilevato: molti filtri antispam bloccano gli URL shortener, usa il link completo.";
    for domain in ["bit.ly", "tinyurl.com", "t.co", "goo.gl", "ow.ly", "is.gd", "rb.gy", "cutt.ly", "shorturl.at"] {
        let body = format!("Visita https://{domain}/offerta per i dettagli.");
        let warnings = check_deliverability("Preventivo", &body, 1, 0, 0);
        assert_single(&warnings, "url_shortener", WarningSeverity::Warn, message);
    }
    let upper = "Visita HTTPS://BIT.LY/Offerta per i dettagli.";
    let case_insensitive = check_deliverability("Preventivo", upper, 1, 0, 0);
    assert_single(&case_insensitive, "url_shortener", WarningSeverity::Warn, message);

    let bare = check_deliverability("Preventivo", "Vai su bit.ly/offerta per i dettagli.", 1, 0, 0);
    assert_single(&bare, "url_shortener", WarningSeverity::Warn, message);

    assert!(check_deliverability("Preventivo", "Visita https://example.com/bit.ly per i dettagli.", 1, 0, 0).is_empty());
    assert!(check_deliverability("Preventivo", "Visita https://notbit.ly/offerta per i dettagli.", 1, 0, 0).is_empty());
}

#[test]
fn link_labels_showing_a_different_domain_are_warned() {
    let message = "Il testo di un link mostra un dominio diverso dalla destinazione: è un segnale tipico di phishing.";
    for body in [
        "[https://example.com](https://evil.example)",
        "[www.example.com](https://evil.example/path)",
        "[http://example.com](https://evil.example)",
        "[nota] e [https://example.com](https://evil.example)",
    ] {
        let warnings = check_deliverability("Preventivo", body, 1, 0, 0);
        assert_single(&warnings, "link_domain_mismatch", WarningSeverity::Warn, message);
    }
    for body in [
        "[https://example.com](https://www.example.com/path)",
        "[www.example.com](http://example.com/path)",
        "[HTTP://EXAMPLE.COM](https://Example.com)",
        "[clicca qui](https://evil.example)",
    ] {
        assert!(check_deliverability("Preventivo", body, 1, 0, 0).is_empty(), "{body}");
    }
    let image_alt = "![https://example.com](cid:abc)\n\nQuesto testo rende il corpo abbastanza lungo.";
    assert!(check_deliverability("Preventivo", image_alt, 1, 1, 0).is_empty());
}

#[test]
fn many_visible_recipients_is_information_only() {
    let message = "Più di 10 destinatari visibili in A: usa Ccn per proteggere gli indirizzi e ridurre il rischio spam.";
    let warnings = check_deliverability("Preventivo", CLEAN_BODY, 11, 0, 0);
    assert_single(&warnings, "many_visible_recipients", WarningSeverity::Info, message);
    assert!(check_deliverability("Preventivo", CLEAN_BODY, 10, 0, 0).is_empty());
}

#[test]
fn oversized_compiled_html_is_flagged_but_oversized_source_is_not() {
    let message = "Messaggio HTML molto grande (>95 KB): Gmail potrebbe troncarlo.";
    let large_body = "a".repeat(100_000);
    assert!(compile_html_email(&large_body).expect("compile").html.len() > 95 * 1024);
    let warnings = check_deliverability("Preventivo", &large_body, 1, 0, 0);
    assert_single(&warnings, "html_size_clipping", WarningSeverity::Info, message);

    let medium_body = "a".repeat(50_000);
    assert!(check_deliverability("Preventivo", &medium_body, 1, 0, 0).is_empty());

    let refused_body = "a".repeat(MAX_COMPOSE_SOURCE_BYTES + 1);
    assert!(compile_html_email(&refused_body).is_err());
    assert!(check_deliverability("Preventivo", &refused_body, 1, 0, 0).is_empty());
}

#[test]
fn warnings_are_deterministic_and_ordered() {
    let body = "![foto](cid:abc)\n\nhttps://bit.ly/x";
    let first = check_deliverability("", body, 11, 0, 3);
    let second = check_deliverability("", body, 11, 0, 3);
    assert_eq!(first, second);
    assert_eq!(codes(&first), vec!["empty_subject", "image_without_text", "url_shortener", "many_visible_recipients"]);
}

#[test]
fn a_clean_email_produces_no_warnings() {
    let warnings = check_deliverability("Preventivo aggiornato", CLEAN_BODY, 4, 0, 2);
    assert!(warnings.is_empty(), "{warnings:?}");

    let with_image = "![Diagramma](cid:diagram-1)\n\nQuesto messaggio contiene abbastanza testo per accompagnare l'immagine.";
    let with_image_warnings = check_deliverability("Aggiornamento", with_image, 2, 1, 1);
    assert!(with_image_warnings.is_empty(), "{with_image_warnings:?}");
}
