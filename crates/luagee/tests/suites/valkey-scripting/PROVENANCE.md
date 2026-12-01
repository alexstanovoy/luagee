# Valkey scripting test suite

- Source: https://github.com/valkey-io/valkey, release tag `9.2.1` (commit
  `d1a551720f5feb1a2ff5b9a7b5e22520ae77eeef`, 2026-11-26), downloaded 2026-12-02 as
  https://codeload.github.com/valkey-io/valkey/tar.gz/refs/tags/9.2.1.
- sha256 of that archive: `fec5d34ac6f5c7f35cddcaae368734d8a789f1af2f7c29853e790f093d848d71` (GitHub generates
  archives, so `SHA256SUMS` lists each vendored file's own checksum as well).
- License: BSD 3-Clause License, Copyright (c) 2024-present Valkey contributors and Copyright (c) 2006-2020 Redis Ltd.;
  the repository's `COPYING`, vendored here as `LICENSE`.

`scripting.tcl` is the repository's `tests/unit/scripting.tcl`, byte for byte (`SHA256SUMS`).

`tests/suites.rs` parses the `test` cases directly from `scripting.tcl` and runs them against a pure-Rust deterministic
in-memory Valkey scripting host built on `luagee` (`tests/support/valkey/`); `../skips.txt` lists every case that does
not run as written and why (server-only infrastructure such as replication, interactive network debugger sessions,
multi-connection wall-clock timeouts, allocator-specific tests, and >2 GiB memory tests are omitted; any runtime
differences are skipped and verified to fail).
