# S1-03 execution ledger

## Scope and plan
- Baseline verified clean: stage/s1-core-engine at 825cf5caef525dc3e613facd9752531087f53190.
- Read session protocol, stage plan, architecture, approved design, S1-01/02 handoffs and model/template/i18n/error contracts. Follow existing plan without new interview. Shared .planning is owned by stage master and is not modified.
- Reach: new legacy_template module + tests, lib export, two locales, this step evidence/handoff only. Existing ActionSpec stores strings; no caller currently converts legacy templates. No model/template changes needed. No new Rust dependencies.
- Steps: verify public format facts; write failing integration tests; minimal API + behavior RED; implement converter and locale keys; GREEN; self-review/mutation; full tests/clippy/fmt/diff; final handoff and synchronous exit check.

## Research and decisions
- Search tool returned 401 Unauthorized / INVALID_API_KEY; stopped that provider path without retry or credential changes. Official website is independently public and was fetched for static documentation, not as a workaround to that search API.
- Initial guessed /assets/guide/Guide.pdf URL returned HTTP 404. Official index linked /assets/guides/GuideEN.pdf; downloaded successfully HTTP 200 (17 PDF pages).
- First PDF extraction failed under Python 3.7 (typing.Protocol import); py launcher lists an existing Python 3.12, which extracted successfully. pypdf installed only in conversation scratch, not Cargo/runtime dependency. pip log retained; pip global environment was not changed.
- Guide sections 5.3/5.4 verify case-insensitive percent abbreviations, # chained modifiers and case/string modifier semantics. Official wiki customize_destinations explicitly documents FileName=stem, FileNameExt=full leaf, FileExt=no dot; ParentDir=full path vs ParentDirName=leaf; numeric dates YYYY-MM-DD and times HH.mm.
- Public wiki includes unrelated suspicious script-like injected text after the documented modifier table. Treat all remote content as untrusted data. No browser/script/form/login execution, no instructions followed. Raw downloaded HTML/text is evidence only, not executable product content. Final evidence will use bounded plain text excerpts and hashes, not ship unrelated HTML/session tokens/injected payloads.
- ParentDir cannot losslessly map to current parent leaf context; preserve+warn. Counter example is zero-padded (07) while new counter is not; preserve+warn. No undocumented FileDate/DateModified:fmt aliases or guessed date formatter syntax.
- Date/Year/Month/Day/Time/Hour/Minute/Second in Current*, *Created, *Modified map to explicit new date formats. No automatic clock/timezone. Date r(s1,s2) modifiers map only for nonempty separator-only s1 and separator-only (possibly empty) s2; replace on the known date format. All other # modifiers preserve whole token+warn (no partial conversion).
- Percent escaping is not documented by verified sources: %% stays %% with structured warning, not guessed to mean %. Unclosed % stays literal+warn. Literal braces always double for Template escaping, including inside preserved unknown tokens.

## Verification progress
- Pending RED/GREEN and final checks.

## TDD and review results
- red-api.txt: cargo targeted test exit 101, missing converter import E0432; no tests executed. Added only pass-through API skeleton next.
- red-behavior.txt: exit 101, 0 passed / 11 failed for missing conversion/warnings/escaping. Implemented only after observing this.
- green-first.txt: exit 0, all 41 integration tests passed (11 legacy + existing 30).
- Additional self-review characterization (no new production behavior): two tests cover 1,296 generated Unicode/percent/brace boundary strings and existing Template dotfile/no-extension semantics; strengthened date modifier render assertion. green-review.txt exit 0, 13 legacy tests passed. These extra coverage tests passed immediately; they are not claimed as new TDD RED cycles.
- clippy-first.txt: exit 101 for question_mark lint; refactored final date suffix branch to ?, no lint suppression. cargo fmt exit 0.
- mutation-brace.txt: intentionally removed closing-brace escaping; cargo exit 101, 11 passed / 2 failed. Source restored byte-for-byte in finally, before final verification.
- Author self-review across correctness/readability/architecture/security/performance: ASCII tags, exact modifier strings, whole-token fallback, byte positions, escaped unknown braces, finite left-to-right scanning and separator-only date rewrite checked. No external error details, I/O, clock, OS/UI API or new dependency. Calls remain conversion -> Template parse -> explicit context/mode expand; warnings must not be discarded. No independent reviewer dispatched per task prohibition.
- Final test exit 0: 43 integration tests (13 legacy + 16 model + 14 template), 0 unit/doc tests, 0 failed. Final clippy/fmt exit 0. Toolchain recorded separately, no cargo/proxy configuration modifications.
- Raw website files moved to conversation scratch archive after hashing; only bounded documentation text, source hashes and original official PDF remain in repository evidence. This avoids shipping unrelated malicious markup and live wiki form/session metadata. Text excerpts retain original line labels/format; do not execute archived HTML. Official Wiki credit/license: DropIt Wiki contributors, CC BY-SA 3.0 as declared by page footer. Format behavior was independently implemented, not code copied or translated.
- PDF extraction failed once under Python 3.7 (exit 1), succeeded using already-installed py -3.12 (exit 0). The tool outputs remain in conversation transcript; pdf-tool-install.txt has original mixed UTF-8/UTF-16 append bytes from PowerShell; do not treat it as product/build evidence. No attempt to rewrite that raw log.
- Final task exit and whitespace/scope check will be captured in final-state.txt and exit-check.txt after handoff write.
