# ADR-0009: rendering real HTML mail

- Status: proposed
- Date: 2026-11-10
- Superseded in part by [ADR-0010](0010-ingestion-without-sanitization.md): the paragraph below
  headed "One fact from ingestion frames the choice" describes the pre-0010 state; ingestion no
  longer sanitizes.
- Scope: P11b (`postino-app` renderer); `postino-mime` block model, the 20-newsletter corpus, the
  composer preview and a possible print-to-PDF path

## Context

Real mail (newsletters, shop mail, transactional tables) is HTML. P11a shipped a bounded block
renderer and P11b, an optional sandboxed webview, is still open in `docs/architecture.md` §6 and
ADR-0001. Two implementations are on the table:

- **Option A:** the OS webview (WebView2, WebKitGTK, WKWebView) behind `BodyRenderer`, in a
  dedicated surface with no JavaScript, no application IPC, a strict CSP, remote content blocked
  and a custom protocol for local `cid:` attachments.
- **Option B:** a native Rust CSS/layout engine (Blitz/Stylo class) inside the app.

**Updated by ADR-0010.** When this ADR was written the app never saw raw HTML: `sanitize.rs`
removed `<style>` with its content and kept no `style`, `class`, `id`, `width`, `bgcolor`, `valign`
or `colspan`, so either renderer started from the same skeleton. ADR-0010 removed sanitization from
ingestion, so that premise no longer holds: the stored body is the sender's markup and the renderer
is now the only place the guarantee can live. The analysis below is kept as the record; read it with
that correction.

## Comparison

**Fidelity (revised).** Both options now consume the sender's markup, so the split is real: A
brings inline CSS, `@media`, floats, `bgcolor` and column spans back, because nothing removed them;
B still cannot, unless the native engine grows a CSS cascade. Newsletter 05 (`@media`), 11
(`bgcolor`) and 16 (CSS background) are the corpus cases that separate the two. The cost moved too:
with raw markup the engine is the defence, so A's sandbox conditions below stop being optional and
B would have to make its sanitizer the only gate. The app already keeps the block view as the
fallback, so A stays the recommendation.

**Attack surface.** A adds an OS engine and its CVE stream, a custom scheme handler and a navigation
policy; no JavaScript removes the largest class of bugs but not font, image or decoder bugs. The
scheme handler is a new parser that maps `cid:` to a local blob and must refuse paths, other
schemes and ambiguity. WebView2 and WebKitGTK run the page out of process, so an engine crash is a
renderer failure, not an app crash. B keeps the attack surface in memory-safe Rust and needs no
remote-content policy beyond the one already in the block path, but every panic, allocation and
layout bound becomes ours to prove.

**Three platforms.** A ships three different engines with independent versions: evergreen WebView2,
the distro's WebKitGTK, the system WKWebView. The corpus job runs on all three but only
`cargo test -p postino-mime --test newsletters`, that is, the sanitizer and block parser, with no
pixel comparison; `ROADMAP.md` records the first remote Linux/macOS run as still pending. Rendering
divergence on A is therefore currently unmeasured. B has one layout engine everywhere, but font
fallback and text shaping still differ per host.

**Build and packaging.** Nothing webview- or CSS-engine related exists in `Cargo.lock` today.
A adds a runtime prerequisite (WebView2 runtime on Windows, WebKitGTK on Linux) and packaging work
for the MSI and for non-Windows packages. B adds no system dependency but a large compile-time tree
and a new toolchain risk on all three hosts.

**Maintenance.** A is a small amount of our code against a permanent platform-bump and CVE-triage
job. B is a browser-sized project: cascade, table layout, floats, fonts, text shaping, forever.

**Composer preview and print.** `composer_preview_modal` compiles the source with
`compile_html_email` and then feeds that inline-styled, table-based HTML through
`SubsetBodyRenderer`, which discards the styles it just produced. A would make the preview truthful
and is the natural source for print-to-PDF through the platform. B must implement the same CSS
subset or the preview stays decorative. No print or PDF path exists in the repository today.

**Project rules.** `unsafe_code = "forbid"` is a workspace lint, so it binds our crates, not a
third-party webview crate; A stays acceptable only in `postino-app`, behind a feature. "Never crash"
favours A's out-of-process engine. "Bound everything" still rests on the existing block bounds
(8 MiB input, depth 32, 4096 blocks, 256x32 cells), which A keeps as a pre-render gate and B must
reimplement. The layering check keeps the core headless under either option.

## Decision

Recommend **Option A**, as an optional, feature-gated `WebviewBodyRenderer` in `postino-app` only,
with the block renderer as default and fallback. The reason is maintenance: a CSS engine is a
browser-sized commitment, and the project already declares this one sandboxed exception. The limit
is that A buys less fidelity than the brief implies while ingestion keeps stripping the CSS.

## Conditions

1. The webview receives the stored markup, bounded by the same size and structure limits. Since
   ADR-0010 that is the sender's own HTML, so this condition is what makes the sandbox load-bearing:
   every `img` is rewritten to a local scheme before load, navigation is refused, and a remote
   request happens only after an explicit per-message consent.
2. No JavaScript, no application IPC, no navigation, no downloads; CSP `default-src 'none'` with
   images only from the custom `cid:` scheme; external navigation goes through the existing link
   confirmation sheet.
3. Any init failure, crash or timeout falls back to blocks and says so; the pane never goes blank.
4. The feature is off in the default package until the runtime prerequisite and the packaging path
   are proven on Windows and Linux.
5. A fidelity comparison on the 20-newsletter corpus is recorded before the backend is enabled by
   default. What ingestion stores is settled by ADR-0010 and is no longer a variable here.

## What would change our mind

- A corpus measurement showing A and B render the stored fragment equivalently, which would make
  the webview cost unjustified.
- A maintained pure-Rust CSS/layout engine that passes the corpus, prints, and does not need
  `unsafe` or a nightly toolchain.
- A first-class requirement for hosts without a webview runtime.
- A security review finding the scheme handler or CSP is bypassable, or engine CVE cadence
  unmanageable.
- A decision to stop sanitizing so aggressively: then fidelity is an ingestion question and this
  ADR's premise changes.

## Evidence and assumptions

Read in the repository: `sanitize.rs` allowlists; the block bounds in `blocks.rs`; the app
`BodyRenderer`/`View` seam (`body.rs` returns data, so a webview needs a new variant or handle, not
the same `View`); `body_ui.rs`; the corpus test and `renderer.yml`; the composer preview; the
layering check; `ROADMAP.md` and ADR-0001. Assumed, not measured: engine version drift and CVE
cadence, the maturity and build requirements of Blitz/Stylo, WASM-free print-to-PDF support per
platform, and any size or timing figure (none is quoted).
