# AnTT Windows port — GitHub Actions handoff

This branch is an isolated validation handoff. It does not modify `main` or replace the repository's existing Rattle bootstrap workflow.

## Source snapshot

- Archive: `antt-windows-port-source.zip`
- The archive contains the current Windows-port AnTT workspace from the local validation tree, including Cargo manifests/lockfile, crates, kernels, libraries, fixtures, third-party source, and the port status notes.
- Build outputs (`target/`), temporary work (`_tmp/`), backups (`_backups/`, `*.bak`), logs, and compiled binaries are excluded.
- The source snapshot uses the pinned `nightly-2026-08-15` toolchain from `rust-toolchain.toml`.
- The upstream tree contains a test-only source file named `con.rs`, which is a reserved Windows device name. The local Windows port uses `con_module.rs` through an explicit `#[path]` attribute. The workflow downloads and extracts the source archive rather than checking out the upstream tree on Windows, avoiding the reserved-path checkout failure.

## CI acceptance scope

The workflow runs on `windows-2025`, requires at least 14 GiB visible RAM (approximately 16 GB installed), and limits Cargo to one build job.

1. Build a fresh `antt.exe` from this exact commit's source archive.
2. Run `antt --version` and `antt --help` on that newly built executable.
3. Run only the seven outstanding `antt_report` regressions, each separately and serially:
   - `a_guess_costs_no_record_and_a_probe_tells_none`
   - `a_report_carries_an_imported_modules_diagnostics`
   - `a_report_carries_the_kernels_view_of_each_declaration`
   - `a_report_says_where_each_module_came_from`
   - `a_report_says_where_the_elaborations_steps_went`
   - `a_report_says_which_block_parameters_a_definition_uses`
   - `a_report_tells_the_dearest_calls_of_tactics`
4. Upload the executable, test harness, individual logs, and JSON test summary even when a test fails.

Previously passing test suites are deliberately not repeated. A successful run validates only this Windows build and the seven listed regressions; it is not by itself a claim of full Linux/Windows equivalence.

## Branch safety

- Intended branch: `windows-port-antt-ci`
- Base: the observed `main` commit `2e13e96f5f5188c20f7e2ae0f9d1473773df9d62`
- The branch adds the source snapshot and this workflow without rewriting existing AnTT or Rattle paths.
- No automatic merge to `main` is configured.

## Snapshot integrity

- Archive size: 70,367,614 bytes; 18,252 regular files.
- SHA-256: `13b99dd3b31cff77c1a5762df1b82be3c32f6a961fb432a15ea9520ef52f0dae`.
- ZIP integrity check passed; required workspace files are present; build outputs, temporary folders, backups, symlinks, and Windows-reserved path entries are absent.
- The workflow downloads the checksum from the same commit and verifies the archive before extraction.
