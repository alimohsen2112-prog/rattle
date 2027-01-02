# AnTT Windows port — GitHub Actions validation handoff

This branch contains an isolated Windows validation workflow. It does not modify `main`.

## Workflow and source identity

Workflow: `.github/workflows/antt-windows-port.yml`

The workflow is triggered by:
- `workflow_dispatch` (manual run).
- Pushes to `windows-port-antt-ci` or `windows-port-antt-ci-batched` when `antt/**` or the workflow file changes.

The preparation job runs on Ubuntu and checks out the exact triggering commit (`github.sha`). It creates a Windows-safe source snapshot from that checkout:
- Excludes the external `mathlib` corpus and `third_party/cubical` corpus.
- Preserves the `port/` project manifests needed by the repository-wide project gate.
- Renames Rust source files whose names collide with reserved Windows device names and adds explicit module path attributes.
- Applies the Windows PE executable SHA-256 identity implementation to the prepared `antt-elab/src/artifact.rs`.
- Rejects remaining invalid Windows path characters or reserved device names.
- Writes `SOURCE_COMMIT.txt` and uploads the prepared snapshot as an Actions artifact.

The Windows job downloads that artifact and verifies that its recorded source commit matches `GITHUB_SHA`, and that the workspace manifest and lockfile are present. The workflow therefore validates the exact triggering commit with the documented preparation transformations, rather than extracting the older checked-in source archive.

## Windows acceptance scope

The Windows job uses `windows-2025`, requires at least 14 GiB visible RAM, sets `CARGO_BUILD_JOBS=1`, and allows up to 180 minutes.

It performs these checks in order:
1. Installs the pinned `nightly-2026-08-15` Rust toolchain with rustfmt and clippy.
2. Builds `antt` with `cargo build --locked -p antt --bin antt`.
3. Runs the newly built executable with `--version` and `--help`.
4. Verifies that the reported build identity contains a 64-character PE SHA-256 digest.
5. Runs all 19 named `antt_report` regression tests separately and serially, recording individual logs and a JSON result manifest.
6. Runs the repository-wide `project_gate` test:
   `cargo test --locked -p antt --test project_gate -- every_project_is_held_to_something --exact --nocapture --test-threads=1`.
7. Uploads the executable and validation logs, including on failure, then checks the executable, all 19 report-test results, and the project-gate PASS marker.

A successful workflow run is the required evidence for this CI acceptance gate. A source snapshot or successful local static classification alone is not a passing Windows test.

## Operational status

At the time of this update, no GitHub Actions run has been found for commit
`68ce675a11ef41a0633f6c0db56801d7852982bd` with the `push` event. Do not report the Windows gate as started or passed until a run and its job results are visible.

## Branch safety

The Windows-port work remains on `windows-port-antt-ci-batched`. This branch is 23 commits ahead of `main` and contains substantive AnTT source changes as well as the workflow. Do not merge the branch wholesale as a workflow-only change. Review the AnTT source changes and CI evidence before proposing integration into `main`.
