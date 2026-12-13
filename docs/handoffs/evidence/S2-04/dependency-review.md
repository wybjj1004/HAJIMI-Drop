# Dependency and design review (S2-04)

2026-12-13 +08:00. std and current dependencies provide SHA256 and filesystem authority, not ZIP/7z/tar/gzip codecs. No installed project archive helper exists. Cargo metadata/source from the normal crates.io registry was readable. Context7 was unavailable (tool not enabled); search_web returned 401 Invalid API key. No access controls, credentials or proxy settings were changed. Online advisory database verification is therefore NOT claimed.

Selected exact direct versions (before manifest edit):

| Crate | Version | License | Published MSRV | Enabled functionality |
|---|---|---|---|---|
| zip | 9.9.0 | MIT | 1.89 | default-features=false, deflate-flate2; shared flate2 rust_backend |
| sevenz-rust2 | 0.28.0 | Apache-2.0 | 1.93 | default-features=false, compress only |
| tar | 0.4.46 | MIT OR Apache-2.0 | 1.63 | default-features=false (no xattr) |
| flate2 | 1.1.11 | MIT OR Apache-2.0 | 1.67 | default-features=false, rust_backend (miniz_oxide) |

Official documentation: https://docs.rs/zip/9.9.0/ ; https://docs.rs/sevenz-rust2/0.28.0/ ; https://docs.rs/tar/0.4.46/ ; https://docs.rs/flate2/1.1.11/ . Reviewed downloaded normalized manifests, reader/writer source, and ZIP/7z changelogs. These MIT/Apache dependencies do not impose copyleft requirements, but project distribution license review remains separate.

Cargo initially suggested older MSRV-compatible ZIP 4.2.0 and sevenz-rust2 0.7.0. Rejected these defaults: current 7z release contains important malformed-header allocation/count/CRC/short-read/coder-graph fixes (0.24–0.28); current ZIP has duplicate-preserving streaming central-directory iteration and dual-header consistency enforcement. Core MSRV will explicitly become 1.93, not pretend compatibility with 1.80. Actual verification uses rustc/cargo 1.100.1 Windows MSVC only.

Safety API decisions:
- Never use library filesystem extraction/convenience compression helpers. FsPlatform owns every read/create/publish/delete. ZIP ZipIterable preserves duplicates and avoids loading all central directory entries; header consistency enabled. tar raw entry iteration rejects GNU/PAX metadata and all non-file/directory types instead of allocating arbitrary extension records. This intentionally limits accepted tar variants.
- 7z ArchiveReader::new_with_memory_limit bounds header+metadata and decoder models, unlike older versions. Set one decoding thread; reject excessive entries/total sizes before decoding. Limit is not a total process RSS bound: upstream decoder aggregate budget can reach four times the set model limit, plus header and bounded core bookkeeping. No read_file Vec helper.
- Fixed bounds (no generalized options framework): entry/path/depth/total output and tar decoded stream limits. Check declared AND actual bytes. CRC errors are consumed to EOF, compression additionally compares all decoded names/kinds/lengths/SHA256 to source expectations.
- ZIP/tar/7z use one shared cross-platform untrusted-name policy. Only regular files/directories; reject links, special objects, Windows device/ADS/reparse aliases, duplicate/case conflicts and file/dir ancestry conflicts.
- Need one minimal OwnedArtifacts publication method: validates the complete supplied manifest is precisely owned (identity/kind/paths), invokes existing atomic no-replace authority, disarms only on success. No unrestricted release/adopt API.
- Production adapter remains absent, test fixtures are NOT native race-safety evidence. No exists+rename product fallback.

## Review updates

- ZIP `ZipIterable` is crate-private despite its source docs. Final implementation uses public `ZipArchive`; a 64 KiB streaming preflight bounds every EOCD candidate to 4096 entries and an 8 MiB central directory BEFORE the indexed parser. Every ZIP64 signature is conservatively rejected (including a coincidental signature in payload); this trades compatibility for bounded fail-closed behavior. It never loads whole archive bytes. Public duplicate metadata check and validate_header_consistency reject exact duplicates, hidden local headers, overlapping ranges and dual-header names.
- Uses existing `fs.operation_failed` key and reason/committed params without adding locale keys. Full bilingual leaf-key/placeholder test added to the archive suite.
- Fixed resource policy: max4096 explicit entries, max32 components/depth, max1024 UTF8 bytes per entry name, max128 MiB/file, max256 MiB summed output, max512 MiB input archive; total decoded tar stream additionally bounded. Implicit parents count toward core manifest/publication bounds, so highly nested archives may hit the stricter manifest ceiling. 7z model/header limit16 MiB; single-thread decode, upstream aggregate decoder allocations up to64 MiB plus bounded header/core maps. Header allocations are limited before decoding; core checks declared count/output before 7z extraction.
- Accepted formats are unencrypted ZIP Store/Deflate, standard 7z codecs provided by the selected LZMA/LZMA2/filter/Copy feature set, and gzip + regular-file/directory ustar. GNU/PAX extensions, metadata restoration, links, RAR, encryption and ZIP64 are not implemented. Compression includes root basename, no mtimes/ACL/ADS restoration promised.
- ZIP9.9's resolved feature tree includes unconditional zeroize Rust dependencies even with aes-crypto disabled, but no AES package is enabled; no encryption functionality or native/C codec is selected. Full resolved feature tree retained separately. All exact resolved versions/checksums are in Cargo.lock; no cargo-audit executable/advisory database audit was run.
