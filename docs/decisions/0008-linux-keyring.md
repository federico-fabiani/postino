# ADR-0008 — the Linux Secret Service keyring and XDG autostart

- **Status:** accepted
- **Date:** 2026-11-09
- **Scope:** `crates/platform` (keyring, autostart), `docs`, CI on Linux

## Context

The keyring seam was Windows-only: `install_native_store` returned
`PlatformError::Unsupported` everywhere else, so on Linux the encrypted store, the daemon, the
account commands and a default `postino-app` launch could not start. Linux is a supported
development host (AGENTS.md §7), so the store had to become usable there without weakening the rule
that secrets never touch disk in plaintext.

## Decision

| Dependency | Licence | Where | Why |
|---|---|---|---|
| `zbus-secret-service-keyring-store = 1` (features `rt-tokio-crypto-rust`, `default-features = false`) | MIT OR Apache-2.0 | `postino-platform`, `cfg(target_os = "linux")` only | implements `keyring_core::CredentialStoreApi` over the freedesktop Secret Service; `zbus 5` and `secret-service 5` were already in the lockfile through eframe/accesskit |
| `base64 = 0.22.1` | MIT OR Apache-2.0 | `postino-platform`, `cfg(target_os = "linux")` only | already a workspace dependency; encodes binary secrets as text |

**The Linux vault stores `b64:` + standard base64.** Windows Credential Manager keeps arbitrary
blobs, but KWallet's Secret Service implementation only accepts UTF-8 values. Every secret written
by Postino on Linux is therefore marked text; a value without the marker is returned unchanged, so a
vault written by another tool is never mistranslated. `Keyring::store_secret` still reads the value
back and compares the *decoded* bytes, and `load_or_create_key` still adopts or refuses a key with
the same rules as on Windows.

**The store is installed lazily and only when no default store exists.** The unit tests install
`keyring_core::mock` first, so `cargo test` never opens a session bus and never prompts.

**Autostart is XDG on Linux.** `SystemAutostart` selects the backend at construction: the registry
`Run` value on Windows, `<config>/autostart/postino-daemon.desktop` on Linux, `Unsupported`
elsewhere. The `.desktop` entry quotes its two paths, escapes `%` and `\` per the desktop-entry
specification, is written through a temporary file and a rename, and its `Exec` line is read back
before success. Deleting the file is the entire rollback; no service, no scheduler, no admin right.

**Not in this ADR.** The tray and desktop notifications stay Windows-only (`Win32Tray`): a Linux
implementation would need a StatusNotifierItem/appindicator stack or a new `notify-rust`-class
dependency, which is a separate decision. On Linux the daemon serves headless and logs that the tray
is unavailable, exactly as it does for a Windows session without Explorer.

## Consequences

- `postino-platform` keeps `unsafe_code = "deny"`; the Linux backend is safe Rust behind
  `keyring-core`.
- A locked or missing wallet (KWallet, GNOME Keyring, KeePassXC) makes the first keyring call wait
  for the desktop's unlock prompt. That is the desktop's own flow; Postino still has no plaintext
  fallback. In an isolated test session (`dbus-run-session` with `gnome-keyring-daemon --unlock`) the
  whole path runs unattended.
- Linux secrets live in whatever collection is the Secret Service default alias (`kdewallet` on KDE).
  The entry label is `keyring:<scope>@postino` and its attributes are `service=postino` and
  `username=<scope>`, so `secret-tool search service postino` finds them.
- `cargo test -p postino-cli --test autostart_linux` writes only a temporary `.desktop` file; the
  debug-only `POSTINO_AUTOSTART_FILE` override mirrors Windows' `POSTINO_AUTOSTART_KEY`.
- The Linux backend is additive. Windows keeps the same credential format and the same registry
  value; the base64 codec is compiled only on Linux.
