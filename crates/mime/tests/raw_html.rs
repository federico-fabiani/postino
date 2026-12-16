//! Ingestion stores the message's HTML as it arrived.
//!
//! These tests pin the contract of that change: `parse` keeps the markup verbatim, and the Rust
//! consumers that read it — `render_body` and `html_to_text` — stay safe on hostile input.

use postino_mime::{Block, Body, BodyView, Inline, Limits, ParsedMessage, Warning, html_to_text, parse, render_body};

const RAW_BODY: &str = concat!(
    "<style>.lead{color:#173D32}</style>",
    "<script>alert('ingest')</script>",
    "<table width=\"600\" class=\"layout\" style=\"border:1px solid #D9CDB8\">",
    "<tr><td width=\"50%\" bgcolor=\"#173D32\" colspan=\"2\">",
    "<p style=\"color:#fff\" class=\"lead\">Corpo della newsletter</p>",
    "<img src=\"https://cdn.example.com/hero.jpg\" alt=\"Copertina\">",
    "<table width=\"100%\"><tr><td>Lato A</td><td>Lato B</td></tr></table>",
    "</td></tr></table>"
);

fn message_with_html(body: &str) -> ParsedMessage {
    let raw = format!(
        "From: Redazione <redazione@example.com>\r\nTo: Ada <ada@example.com>\r\nSubject: prova\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}"
    );
    parse(raw.as_bytes(), &Limits::default()).expect("the message parses")
}

fn blocks(html: &str) -> Body {
    match render_body(html) {
        BodyView::Blocks(body) => body,
        BodyView::Text(fallback) => panic!("expected blocks, got {:?}: {}", fallback.reason, fallback.text),
    }
}

fn inlines_of(blocks: &[Block]) -> Vec<Inline> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            Block::Paragraph(items) | Block::Heading { inlines: items, .. } => out.extend(items.iter().cloned()),
            Block::Quote(inner) => out.extend(inlines_of(inner)),
            Block::List(list) => {
                for item in &list.items {
                    out.extend(inlines_of(item));
                }
            }
            Block::Table(table) => {
                out.extend(table.caption.iter().cloned());
                for row in &table.rows {
                    for cell in &row.cells {
                        out.extend(inlines_of(&cell.blocks));
                    }
                }
            }
            Block::Pre(_) | Block::Rule => {}
        }
    }
    out
}

#[test]
fn parse_keeps_attributes_tables_and_remote_images_verbatim() {
    let message = message_with_html(RAW_BODY);
    let html = message.html.as_deref().expect("html");
    assert_eq!(html, RAW_BODY, "ingestion must not rewrite the markup");
    for kept in [
        "style=\"border:1px solid #D9CDB8\"",
        "class=\"layout\"",
        "width=\"600\"",
        "bgcolor=\"#173D32\"",
        "colspan=\"2\"",
        "style=\"color:#fff\"",
        "<style>.lead{color:#173D32}</style>",
        "<script>alert('ingest')</script>",
        "src=\"https://cdn.example.com/hero.jpg\"",
    ] {
        assert!(html.contains(kept), "{kept} was rewritten: {html}");
    }
    assert_eq!(message.remote_images_blocked, 1, "the remote hero must be counted");
    assert!(message.warnings.contains(&Warning::RemoteContentBlocked));
}

#[test]
fn render_body_drops_script_and_style_and_paints_remote_images_as_alt_text() {
    let message = message_with_html(RAW_BODY);
    let body = blocks(message.html.as_deref().expect("html"));
    let text = body.plain_text();
    assert!(text.contains("Corpo della newsletter"), "{text}");
    assert!(text.contains("Copertina"), "the remote image alt text must survive: {text}");
    for forbidden in ["alert", "ingest", ".lead", "color:#173D32", "color:#fff"] {
        assert!(!text.contains(forbidden), "{forbidden} leaked into the body: {text}");
    }
    assert!(inlines_of(&body.blocks).iter().all(|inline| !matches!(inline, Inline::Image(_))), "a remote image must never become an Image");

    // The nested table stays a table inside the cell, so both sides survive as blocks.
    let Block::Table(outer) = &body.blocks[0] else {
        panic!("the outer table is not the first block: {:?}", body.blocks[0]);
    };
    assert_eq!(outer.rows.len(), 1, "{outer:?}");
    let cell = &outer.rows[0].cells[0];
    let cell_text = cell.blocks.iter().map(Block::plain_text).collect::<String>();
    assert!(cell_text.contains("Lato A"), "the nested table lost its first cell: {cell_text}");
    assert!(cell_text.contains("Lato B"), "the nested table lost its second cell: {cell_text}");
}

#[test]
fn html_to_text_never_contains_script_or_css_text() {
    let message = message_with_html(RAW_BODY);
    let text = html_to_text(message.html.as_deref().expect("html"));
    assert!(text.contains("Corpo della newsletter"), "{text}");
    assert!(text.contains("Copertina"), "{text}");
    for forbidden in ["alert", "ingest", ".lead", "color:#173D32", "color:#fff"] {
        assert!(!text.contains(forbidden), "{forbidden} leaked into the text alternative: {text}");
    }
}

#[test]
fn both_walkers_skip_every_non_text_container() {
    let html = concat!(
        "<head><title>Titolo nascosto</title></head>",
        "<script>codice()</script><style>.x{color:red}</style>",
        "<noscript>attiva javascript</noscript><template><p>modello</p></template>",
        "<svg><text>disegno</text></svg><iframe src=\"https://example.com\">riquadro</iframe>",
        "<object data=\"x\">oggetto</object>",
        "<p>visibile</p>"
    );
    assert_eq!(html_to_text(html), "visibile");
    assert_eq!(blocks(html).plain_text(), "visibile");
}

#[test]
fn a_script_tag_with_an_angle_bracket_in_a_quoted_attribute_does_not_derail_the_walker() {
    let hostile = concat!("<p>prima</p>", "<script data-payload=\"<img src=https://tracker.example/p.gif>\">alert(1)</script>", "<p>dopo</p>");
    let message = message_with_html(hostile);
    let html = message.html.as_deref().expect("html");
    assert_eq!(blocks(html).plain_text(), "prima\ndopo");
    assert_eq!(html_to_text(html), "prima\ndopo");
    assert_eq!(message.remote_images_blocked, 0, "the fake image inside the script string must not be counted");
}
