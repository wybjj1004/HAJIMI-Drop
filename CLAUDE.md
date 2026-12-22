# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

HAJIMI-Drop is a lightweight, rule-based desktop file organizer (a modern DropIt successor) built as a Rust Cargo Workspace + Tauri v2 desktop application (Windows-first, with platform abstraction traits for future macOS/Linux support).

Prerequisites on Windows: Rust stable (`rust-version = 1.93` for `hajimi-core` / `hajimi-cli` / `hajimi-desktop`; workspace default `1.80`), Visual Studio C++ Build Tools, Node.js + `pnpm` (`pnpm@10.26.2`), PowerShell 7.4+ (`pwsh`) for CI/probe scripts, and Windows WebView2 Runtime.

## Common Commands

### Full Local CI Gate (Windows, PowerShell 7.4+)

```powershell
pwsh -File apps/desktop/scripts/windows-ci.ps1
```

This runs probe script self-tests, frontend unit tests and build, `cargo fmt --check`, workspace build, strict Clippy across all desktop feature variants, and workspace tests (`-j 2`).

### Rust (Cargo Workspace)

```powershell
# Format check / apply
cargo fmt --all -- --check
cargo fmt --all

# Build workspace (offline/locked when Cargo.lock and cache are prepared)
cargo build --offline --locked --workspace

# Strict Clippy (workspace + both desktop feature flags used in CI)
cargo clippy --offline --locked --workspace --all-targets -- -D warnings
cargo clippy --offline --locked -p hajimi-desktop --all-targets --features lifecycle-probe -- -D warnings
cargo clippy --offline --locked -p hajimi-desktop --all-targets --features custom-protocol -- -D warnings

# Run all workspace tests
cargo test --offline --locked --workspace -j 2

# Run tests for a single crate, integration test file, or single test function
cargo test -p hajimi-core
cargo test -p hajimi-core --test planner_tests
cargo test -p hajimi-core --test executor_tests <test_name_substring>
cargo test -p hajimi-desktop <test_name_substring>

# CLI binary (package `hajimi-cli`, binary `hajimi-drop`)
cargo run -p hajimi-cli -- --help
cargo run -p hajimi-cli -- run --config <profile.json> <paths...>         # dry-run by default
cargo run -p hajimi-cli -- run --config <profile.json> --apply <paths...> # delegates to running desktop host via IPC when available
```

### Desktop Frontend (`apps/desktop`)

Vanilla TypeScript + Vite (no UI framework) with Node's built-in test runner (`node --test`).

```powershell
# Run all frontend tests
pnpm --dir apps/desktop test

# Run a single frontend test file
node --test apps/desktop/src/api/profiles.test.ts

# Type-check and production build (required before release/Tauri builds)
pnpm --dir apps/desktop build

# Vite dev server (127.0.0.1:1420) / Tauri dev shell
pnpm --dir apps/desktop dev
pnpm --dir apps/desktop tauri dev
```

### Release Memory & Lifecycle Probes (Windows)

```powershell
# Unit-test probe helper logic and PowerShell syntax
pwsh -File apps/desktop/scripts/test-probes.ps1

# Release tray / IPC / floating-window memory & handle probes (add -Quick for 1-sample smoke run)
pwsh -File apps/desktop/scripts/s403-probe.ps1 -Quick
pwsh -File apps/desktop/scripts/s404-probe.ps1 -Quick
```

Note: `s403-probe.ps1` and `s404-probe.ps1` build with `lifecycle-probe` / `probe-pipe`, copy the binaries to a temporary directory under `target/`, and then rebuild ordinary `custom-protocol` release binaries.

## High-Level Architecture

### Crate & Layer Boundaries

- **`crates/hajimi-core`** — Pure cross-platform business engine with **zero UI and zero OS-specific dependencies**. Any new feature belongs here with automated tests first before exposing to CLI or desktop.
  - Core pipeline modules: `model` (versioned `Profile` / `Rule` / `ActionSpec` / `Condition`), `template` & `legacy_template` / `legacy_import` (DropIt INI import), `matcher/` (`basic`, `evaluator`, `metadata`, `extractors` for bounded lazy Office OOXML / PDF / MP3 ID3 / EXIF), `planner` (`ExecutionPlan`, `PlanStep`, `PlanOutput`), `executor`, `fs_ops` (`FsPlatform` fail-closed authority port), `ledger/` (SQLite WAL journal + `review` queue), `undo` (conditional verified undo), `watcher/` (`engine`, `ignore`, `router`, `scheduler`), `archive`, `crypto` (`XChaCha20-Poly1305` + `Argon2id`), `split_join`, `summary_out`, `updater` (Ed25519 manifest + SHA-256 verification), `i18n` (`LocalizedMessage`).
  - All filesystem/metadata I/O must flow through `FsPlatform` (and `M2Services` for secrets & system actions) — never bypass with raw `std::fs` inside core logic.
- **`crates/hajimi-platform`** — Thin OS adapter traits (`TrashProvider`, `SecretStore`, `AutostartProvider`, `SendToProvider`, `FileLockProbe`, plus M2 `ShortcutProvider`, `ClipboardProvider`, `FilePropertiesProvider`, `PrintProvider`, `OpenWithProvider`) with `mock` (fault-injectable test double) and `windows*` implementations (Win32 / COM / WinHTTP / WIC / Credential Manager). Exports `is_unsafe_external_path` to reject UNC, Win32 device (`\\?\`, `\\.\`), and NT namespace (`\??\`) paths.
- **`crates/hajimi-ipc`** — Length-prefixed (LE `u32` + UTF-8 JSON, bounded `1..=1 MiB`) local protocol (`WirePath` preserving unpaired UTF-16 on Windows, `Request` / `Response`) over Windows Named Pipes (`windows_pipe`). Shared by CLI and desktop host.
- **`crates/hajimi-cli`** (`hajimi-drop` binary) — Thin CLI. `run` is dry-run by default; `run --apply` delegates to the running desktop host over IPC so watch loop-suppression and trusted profile checks remain centralized, falling back offline only on `Error::ServerUnavailable`.
- **`apps/desktop`** — Tauri v2 desktop shell (`src-tauri/`) + framework-free TypeScript frontend (`src/`).
  - **Window & memory architecture**: On Windows, the app is single-instance (`Local\hajimi-drop` mutex) and stays resident in the system tray (`tray.rs`). The floating drop target (`drop_window.rs`) is a thin native Win32 window (no WebView2) that only collects dropped paths and posts them to the host worker. The settings WebView2 window (`lifecycle.rs`) is created on demand and destroyed when closed/minimized to tray to stay within strict memory budgets (`< 20 MB` tray-only, `<= 60 MB` with floating target).
  - **Backend concurrency & storage**: Tauri commands (`commands/`, `lifecycle.rs`, `startup.rs`, `backup.rs`, `updater_cmd.rs`) run blocking I/O on `spawn_blocking`, persist config via `atomic_io.rs`, and notify any open settings window via the unified `host-state-changed` event. `paths.rs` resolves `Mode::Portable` (`portable.flag` or writable `data/` next to the exe) vs. `Mode::Installed` (`%APPDATA%\HAJIMI-Drop`), rejecting reparse points/junctions.
  - **Frontend**: `apps/desktop/src/` is plain TypeScript + DOM manipulation under strict release CSP (`default-src 'none'; script-src 'self'; style-src 'self'`). Do not introduce inline scripts/styles, `innerHTML` HTML sinks, or `eval`.

### Core Data Flow & Safety Invariants

```text
Trigger (Win32 floating drop / Explorer --send-to / Tray / Directory Watcher / CLI IPC)
  → Debounce + canonical path routing (prevents same-prefix misrouting, skips temp files & .dropitignore)
  → Rule matching (first-match-wins unless `continue_matching`; multi-action rule chains; lazy bounded metadata extraction)
  → Deterministic ExecutionPlan (source snapshot size/mtime/identity, PlanOutput, conflict & high-risk flags)
  → Direct execution or Preview / Review gate (high-risk actions, double extensions like `.pdf.exe`, Print/OpenWith, destructive M2 flags default unchecked; Auto watch routes high-risk to Review queue)
  → Pre-execution revalidation (source drift or new conflicts abort — never silently mutate an approved plan)
  → Safe commit (same-volume atomic rename; cross-volume temp copy + verify before deleting source; failures clean only OwnedArtifacts; failed trash never falls back to permanent delete)
  → SQLite WAL ledger (intent written before OS mutation; uncertain intents never replayed; conditional verified undo)
```

Key security invariants enforced across the repo:
- **No plaintext secrets**: Profiles, backups, review queues, and SQLite ledgers store only opaque `secret_ref` IDs; secret payloads live in the OS credential store (`SecretStore`), and the desktop backend exposes only `has/set/delete_secret_ref` (never read-back to WebView).
- **Zero automatic network calls**: The updater never contacts the network on startup or settings open; only explicit user action triggers WinHTTP TLS 1.2+ fetch + Ed25519 signature verification + anti-downgrade + streaming SHA-256 verification (portable mode never downloads/replaces its own binary).
- **Reparse point / UNC defense**: Core and platform file operations reject junctions/symlinks, UNC shares, and device paths; metadata extractors avoid hydrating cloud placeholders and enforce strict byte/expansion-ratio limits.

### Localization (`locales/`)

- `locales/zh-CN.json` (default) and `locales/en-US.json` are the built-in sources of truth and must maintain 100% key and placeholder parity.
- Rust core and platform layers emit only structured `LocalizedMessage` keys + parameters (never hardcoded natural-language prose).
- At runtime, the app also scans `<data-root>/locales/*.json` (via `_meta: { code, name, native_name }`), falling back `en-US` → `zh-CN` for missing keys.

### Lints, Formatting & Conventions

- Workspace lints in root `Cargo.toml`: `unsafe_code = "warn"`, `clippy::all = "warn"`, `clippy::unwrap_used = "warn"`, `clippy::expect_used = "warn"`. CI enforces `-D warnings`, so avoid `.unwrap()` / `.expect()` in production Rust code and keep `#[allow(unsafe_code)]` tightly scoped with `// SAFETY:` comments.
- Formatting rules in `.editorconfig`: UTF-8, LF line endings (except `*.ps1` which use CRLF), 4 spaces for `.rs`/`.toml`, 2 spaces for `.ts`/`.js`/`.json`/`.html`/`.css`/`.md`.
- Note on `Cargo.lock`: Stages enforce `--offline --locked` builds; avoid unnecessary dependency churn.

## Reference Documentation

- `docs/architecture.md` — Layering, safety invariants, and localization architecture
- `docs/specs/2026-12-12-hajimi-drop-design.md` — Approved product and technical design spec
- `docs/plans/master-plan.md` — Multi-stage implementation roadmap and per-stage plans
- `docs/workflow/session-protocol.md` — Three-tier session collaboration & handoff protocol (when working inside the project's stage workflow)
