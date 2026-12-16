# ADR-0010: ingestion keeps raw HTML, the renderer carries the defence

- Status: accepted (implemented in the same change: `parse` stores the markup as received, the
  walkers share the skip list and `html_blocks` fuzzes them)
- Date: 2026-11-10
- Scope: `postino-mime` ingestion (`parse.rs`, `sanitize.rs`), `postino-store` `body_html` rows, the
  reading pane and remote-content consent; supersedes ADR-0009 conditions 1 and 5

## Context

Every received HTML body passes `sanitize_html` before it reaches the store. That allowlist keeps a
reading-order subset of tags and drops everything a mail designer used to build the page:
`<style>` blocks disappear with their content, no `style`, `class` or `id` attribute survives, a
table loses `width`, `bgcolor`, `valign` and `colspan` (only `align` survives on `td`/`th`), `img`
keeps `cid:` sources only, and remote images are deleted and counted. The stored `body_html` is
therefore already a re-authored document, not the sender's.

The sanitizer was an MVP shortcut, not a product security requirement. P4a needed a body the block
renderer could consume without a DOM, CSS or a webview, and one allowlist made "the stored fragment
is safe for every consumer" a single testable property. The threat model cites it as one mitigation
among several, not as the boundary that keeps mail safe, and nothing in the product requires mail to
be stored in reduced form. The cost is visible where the project now cares about it: newsletter 05
(`@media`), 11 (`bgcolor`) and 16 (CSS background) are the corpus cases where the loss is structural,
and ADR-0009 can only note that no renderer, webview or native, recovers what ingestion erased.

The field already promises the new behaviour: `Message::body_html` is documented as "kept exactly as
received" while `parse` overwrites it with allowlist output. This ADR makes the comment true.

## Decision

1. `parse` stores the decoded HTML part as received, cut at `limits.max_html_bytes` on a character
   boundary (2 MiB default, 8 MiB hard ceiling) with the existing `Warning::Truncated`. No DOM pass,
   no attribute rewrite, no tag removal.
2. `body_text` stays derived and bounded: the `text/plain` part when the message has one, otherwise
   `html_to_text` over the stored HTML.
3. Remote images are counted, not deleted. Ingestion counts `http`/`https` `img` sources into the
   existing `remote_images` field (u32, capped at `MAX_REMOTE_IMAGES` = 10 000, with the current
   `CHECK`), and the `src` stays in the stored bytes. Counting is one bounded linear scan, not a parse.
4. The allowlist is retired, not kept as a parallel path. Rows ingested before this change already
   hold sanitized markup, so the block renderer needs no sanitizer to read them: it consumes the
   stored string either way. After the ingestion switch `sanitize_html` has no production caller. It
   stays compiled for one release only so the tests and the `html_sanitize` fuzz target keep
   covering it; the equivalent coverage already exists as the `html_blocks` target over `render_body`
   and `html_to_text`, so the two can be deleted together once the release window closes. The block
   parser drops its "sanitized input" contract now and documents the skip list it enforces instead
   (`script`, `style`, `noscript`, `template`, `svg`, `head`, `iframe`, `object`).
5. ADR-0009 conditions 1 and 5 are superseded: the webview is fed the stored bytes, and the change to
   ingestion is this ADR, as condition 5 anticipated.

## What replaces the old guarantee

The old guarantee was "no consumer ever sees markup that can execute or fetch". It is replaced by
three invariants, each enforced where it applies.

**1. No consumer executes or fetches.** `html_to_text` and `render_body` are bounded pure Rust:
single pass, no recursion on input nesting, no URL resolution, no socket, no window, as their module
docs state; both are covered by the `html_blocks` fuzz target, added with this change. The webview runs no
JavaScript, exposes no application IPC and does not navigate: links go through the existing
confirmation sheet, CSP is `default-src 'none'`, images only from the custom scheme, and any crash
or timeout falls back to blocks.

**2. Remote content never leaves on its own.** The stored bytes are never handed to the webview with
a live `http(s)` source. A bounded pre-render transform rewrites every `img` to a local `postino:`
URL whose path is the message id plus the index of that source in one deterministic scan; nothing
else resolves that scheme. The app fetches a source only after an explicit, per-message consent in
the reading pane, session scoped and revocable, and the request carries no cookies, no referrer and
no credentials, follows `https` redirects only up to a fixed count, and is capped per image and per
message, with a timeout. A refusal leaves the alt text. The fetch lives in an engine operation; it
is not an MCP tool and never runs for CLI or MCP reads. The scheme handler is itself a parser and
gets the same treatment as the sanitizer: refuse paths, schemes and ambiguous ids, cap decoded bytes.

**3. Arbitrary HTML is fuzzed and bounded like the sanitizer was.** The existing bounds stay as a
pre-render gate (8 MiB input, depth 32, 4096 blocks, 256x32 cells) and the `catch_unwind`
last-resort guard moves with the work, as the AGENTS "Never crash" rule requires. `html_to_text`
and `render_body` are first-class fuzz targets fed raw bytes (`html_blocks`), and the scheme
handler and URL rewrite get a target of their own when the webview lands. A 120 s run remains a smoke gate, not a proof.

## Consequences

- The store now holds hostile HTML. Any future consumer inherits this contract, and `body_html` must
  never reach a browser engine outside the sandboxed surface. Search still never reads it.
- Export improves but does not become exact by itself: a rebuilt `.eml` keeps the sender's markup,
  so the remaining gap is serialization (boundaries, base64, header order), not fidelity. Exactness
  today covers only rows whose raw message is retained (PGP/MIME, schema v9); doing it for every row
  means storing the raw message, which this ADR does not decide.
- No backfill. The raw bytes were never retained, so old rows keep their sanitized bodies. The
  corpus is mixed, and both shapes must render. The fallback is only safe if re-sanitizing an
  already-sanitized fragment is idempotent, which a test must establish rather than assume.
- `remote_images` changes meaning from "removed" to "available". The reading-pane sentence that says
  the count proves the sanitizer deleted the references must be rewritten, and the consent control
  uses the same number.
- Stored size grows: up to `max_html_bytes` per message where the sanitized output was often
  smaller. Still bounded, and a body is a row read, not part of the open scan.
- `docs/threat-model.md` needs a re-review beyond §4.1: the sync row "HTML is sanitized on receipt",
  the import row and the search note all describe the old pipeline. `AGENTS.md` §2.8 is now wrong.
  Proposed replacement:

  > 8. **HTML is hostile.** Store what arrived, bounded, and never trust it downstream: the defence
  >    belongs to the renderer, not to ingestion (ADR-0010). No consumer executes script or reaches
  >    the network on its own. Every `img` is rewritten to a local scheme and fetched only after an
  >    explicit per-message consent, with no cookies, no referrer and a byte cap. Untrusted mail
  >    renders in a sandbox with no application IPC and no navigation.

## What would change our mind

- A corpus measurement showing the stored raw bytes buy no measurable fidelity over the sanitized
  fragment, which would refuse both the storage growth and the re-review.
- A webview runtime on a shipped host that cannot enforce no-JavaScript, no-IPC or no-navigation.
- A fuzz finding that `html_to_text` or `render_body` cannot be bounded on raw input without a
  rewrite, which turns this into a parser project before it is a policy change.
- A store decision to retain whole raw messages, which would make byte-exact export the primary goal
  and this ADR a step toward it rather than an end.
- Any consent-off tracking path: a CSP or scheme-handler bypass, or a cache that leaks a request.

## Evidence and assumptions

Read in the repository: the `sanitize_html` call and text derivation in `parse.rs`; the allowlist,
`CLEAN_CONTENT_TAGS`, `MAX_HTML_DEPTH` and remote-image counting in `sanitize.rs`; `limits.rs`; the
`body_html` comment in `crates/core/src/model.rs`; the `remote_images` column, cap and pane copy; the
block-model contract and bounds; the linearity claim in `html_text.rs`; the fuzz targets; raw-byte
exactness in `message_export`; the absence of any `postino:` scheme. Assumed, not verified: that the
webview can rewrite `img` sources before load and block navigation (ADR-0009 conditions,
unimplemented); the cost of the consent UI; the per-message growth; that the fidelity gain is large.
No timing or size figure beyond existing constants is quoted.
