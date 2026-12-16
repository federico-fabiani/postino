#![no_main]

use libfuzzer_sys::fuzz_target;
use postino_mime::{BodyView, html_to_text, render_body};

fuzz_target!(|data: &[u8]| {
    // The block walker now reads the stored markup as it arrived, so it is a first-class target:
    // ingestion no longer filters anything (ADR-0010). Mail bodies are decoded to text before this
    // point; invalid UTF-8 is not a product path but must not make the target itself panic.
    let Ok(text) = std::str::from_utf8(data) else { return };
    let view = render_body(text);
    let _ = html_to_text(text);
    // Touch the emitted tree so a silent overflow or a bad bound surfaces here, not in the pane.
    match view {
        BodyView::Blocks(body) => {
            let _ = body.plain_text();
        }
        BodyView::Text(fallback) => {
            let _ = fallback.text;
        }
    }
});
