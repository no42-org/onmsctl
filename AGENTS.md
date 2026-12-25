# AGENTS.md

`onmsctl` is a `kubectl`-style CLI for the OpenNMS Horizon REST API.
Rust workspace, Apache-2.0, pre-1.0.

## Commands

`make help` lists everything. The ones that matter:

| Command | Does |
|---|---|
| `make verify` | The full gate: fmt + clippy + build + test + deny. **Run before every PR** — CI runs this exact target. |
| `make test` | Workspace unit + doc tests. |
| `make lint-actions` | Lint `.github/workflows` (actionlint + zizmor). Also a CI gate. |
| `make schema` | Regenerate the committed `schemas/*.schema.json`. |
| `make licenses` | Regenerate `THIRD-PARTY-LICENSES.md` after a dependency change. CI (`licenses-drift`) fails on a stale report. |
| `make integration` | Live-Horizon tests. Start the test server first with `make integration-up` (Docker), stop it with `make integration-down`. Set `ONMSCTL_TEST_URL` / `_USER` / `_PASSWORD` to test another server. |
| `make fuzz` | Run one cargo-fuzz harness from `fuzz/` on nightly (`FUZZ_TARGET=`, `FUZZ_SECS=`). `make fuzz-check` runs fmt, clippy and cargo-deny on them on stable and is a CI job. |
| `make docs` | Build the documentation site into `website/build`. Fails on a broken link or anchor. |
| `make docs-serve` | Serve the documentation site locally with live reload. |
| `make docs-urls` | Build the site, then check that links from repo files into it resolve. CI runs this in the `docs` gate. |

Single test: `cargo test -p onmsctl-core peek_kind` (add `-- --nocapture` for output).

## Architecture

`crates/onmsctl` is the binary; everything else is a library crate.
`crates/onmsctl-core` holds what is shared: the `kind` router
(`src/kind/`), config/context resolution, the HTTP client, and the
`CmdKind` read/write classification (`src/cmd.rs`). Each remaining crate
is one capability — `-eventconf`, `-provisioning`, `-iam`, `-snmp`,
`-maintenance`, `-datacollection`, `-businessservice` — owning its
models, REST calls, and JSON Schema. `crates/onmsctl-it` is live-server
integration tests only.

`apply -f` is the single mutation entrypoint. It parses every YAML
document, peeks `kind` (`kind/envelope.rs`), orders documents by
dependency rank (`kind/precedence.rs`), and dispatches through a
registry of handlers (`kind/router.rs`, `kind/registry.rs`). There is
no per-capability `apply` verb. Reads, deletes and `convert` stay
imperative under their capability subcommand.

## Gotchas

- **Clean-room rule, non-negotiable.** Never consult, paraphrase, or
  transcribe OpenNMS server source. This holds at every stage: research,
  design, planning, code, tests, review and debugging. Do not fetch the
  `opennms` repository or a fork, and do not read a local checkout. Work
  from the published OpenAPI document, project design notes, and
  black-box observation of a running instance. If a research or planning
  skill asks to verify against source, decline and name the OpenAPI path
  or the live observation instead. `scripts/clean-room-guard.py` blocks
  the common ways in; a block is not something to work around. See
  `CONTRIBUTING.md`.
- **Every new source file needs the SPDX header** (`CONTRIBUTING.md`).
  Not on Markdown/JSON/TOML/YAML, not on generated files.
- **Every new command must classify itself** as `CmdKind::Read` or
  `Write`. That classification is what the `--read-only` gate enforces
  locally, before any HTTP is issued. A pure local transform is `Read`.
- **Schemas are generated, not hand-edited.** Per-crate `schema_drift`
  tests fail CI when a committed schema falls behind its Rust types —
  change the types, then run `make schema`.
- **Integration tests are `#[ignore]`d and run serially.** `make test`
  never runs them. `make integration` always has a server address, so
  they skip only when cargo runs them without the env vars.
- **`runs-on` labels are pinned deliberately** (`ubuntu-24.04`, not
  `-latest`) and Dependabot does not manage them. Don't "modernize"
  them; see `CONTRIBUTING.md`.
- **Capabilities on unreleased endpoints need a version gate** with an
  error naming the required Horizon version — see `TRAPD_UNSUPPORTED`
  in `crates/onmsctl-snmp/src/api.rs` for the shape.
- **Commits**: Conventional Commits, signed off (`git commit -s`), with
  an `Assisted-by:` trailer for AI-assisted work. Only a human adds
  `Signed-off-by:`.
