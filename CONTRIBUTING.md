# Contributing to onmsctl

Thanks for considering a contribution. A few load-bearing rules below.

## Clean-room implementation

`onmsctl` is licensed under Apache-2.0 and interoperates with the OpenNMS
Horizon REST API. To preserve license clarity, contributors **MUST** follow
clean-room separation:

- All work proceeds from the published OpenAPI document, the project's own design artifacts, and black-box observation of a running Horizon instance.
- Contributors **MUST NOT** consult, paraphrase, or transcribe Horizon's server source code at any stage of work on `onmsctl`.
  That covers research, design, implementation, tests, review and debugging.
  It covers the upstream repository, its forks and mirrors, and local checkouts.
- Research and design notes name the source of each fact about Horizon: the OpenAPI document, or an observation of a running instance with the Horizon version.
  A note that cites server source does not belong in this project.
- Where additional Horizon behaviour needs to be characterized, it is characterised via black-box interaction with a running instance and added to the project's design notes.
  It is never characterised by reading server source.

## Third-party crates

Pull requests adding new crate dependencies are reviewed for license
compatibility. The allowed license set is enforced by `cargo deny check`
(see `deny.toml`):

- Apache-2.0
- MIT
- BSD-2-Clause / BSD-3-Clause
- ISC
- MPL-2.0  *(file-scope copyleft; acceptable)*
- Unicode-3.0 / Unicode-DFS-2016
- Unlicense
- Zlib
- CDLA-Permissive-2.0  *(data license; the Mozilla CA bundle in webpki-roots)*
- NCSA  *(BSD-style; in deny.toml a per-crate exception for libfuzzer-sys in the fuzz workspace, not a general allow. The dependency-review action cannot scope by crate, so it allows NCSA outright; cargo-deny is the gate that enforces the scoping.)*

**Project-scope copyleft licenses (GPL, AGPL, LGPL) MUST NOT be introduced.**
File-scope copyleft (MPL-2.0) is acceptable: it imposes obligations on
modifications to MPL-licensed source files but does not restrict the
license of the wider work.

After adding a dependency, regenerate the third-party license report:

```
make licenses
```

and commit the updated `THIRD-PARTY-LICENSES.md`.
CI runs `make licenses-check` on every pull request and fails if the committed report doesn't match the dependency tree.

## Local checks

Run `make verify` before opening a pull request. CI runs the same target.

If you touched anything under `.github/workflows/`, also run `make lint-actions`.
It runs actionlint and zizmor, the same gate CI applies.
It covers workflow syntax, embedded shell, SHA pinning, least-privilege permissions, template injection, and credential persistence.
The runner-pin and SPDX-header rules below are *not* machine-checked. They are on you.

### Tool pins

The third-party tools behind the gates run at versions committed in the Makefile, never at whatever a cache or package index resolves to today.
Dependabot does not see these pins.
Renovate does, through the `# renovate:` annotation above each `*_VERSION` line and the regex manager in `renovate.json`; every other Renovate manager is disabled so it never overlaps Dependabot.
Renovate can only bump the version line, so its PR fails the gate on the first fetch until the hashes are refreshed: check out its branch and follow steps 2 to 4 below, then push to the same branch.

| Variable | Tool | Exercised by | How it is installed |
|---|---|---|---|
| `CARGO_DENY_VERSION` | cargo-deny | `make deny` (in `make verify`), `make fuzz-check` | pinned release binary in `.bin/`, SHA-256 verified |
| `CARGO_CYCLONEDX_VERSION` | cargo-cyclonedx | `make sbom` (release pipeline) | pinned release binary in `.bin/`, SHA-256 verified |
| `ACTIONLINT_VERSION` | actionlint | `make lint-actions` | pinned release binary in `.bin/`, SHA-256 verified |
| `ZIZMOR_VERSION` | zizmor | `make lint-actions` | pinned release binary in `.bin/`, SHA-256 verified |
| `CARGO_ABOUT_VERSION` | cargo-about | `make licenses`, `make licenses-check` | pinned `cargo install`, reinstalled on mismatch |

The `.bin/` tools are verified against SHA-256 values committed next to the version, one per supported host (macOS and Linux, x86_64 and arm64), before they are extracted.
Committing the hashes freezes what was downloaded when the pin was taken, so a release asset that changes afterwards cannot pass.
It does not vouch for the asset at bump time; that is what the cross-check step below is for.

To bump one:

1. Edit its `*_VERSION` line.
2. Run `make tool-pin-hashes TOOL=<name>`. It downloads the four archives and prints the `sha256_<name>_*` block; nothing is printed if any download fails.
3. Cross-check the printed hashes against upstream: the release's checksum file (cargo-deny, cargo-cyclonedx, actionlint) or `gh attestation verify <archive> --repo <owner/repo>` (zizmor, cargo-cyclonedx, actionlint publish attestations).
4. Paste the block over the old lines and run the gate that uses the tool.

A version bump without fresh hashes fails on the first fetch and says so.
A hash mismatch on a pin you did not bump means the download differs from what this repo pinned. Do not regenerate; investigate.

A tool already on your `PATH` is used as-is and never replaced.
If its version differs from the pin, the recipe prints one warning and continues.
CI sets `TOOL_PINS_STRICT=1`, which turns that warning into a failure, so a runner image that starts shipping one of these tools cannot displace the pin unnoticed; today no GitHub runner image ships any of them.
Fetching needs `curl`, `tar` and `shasum`; on Linux, GNU tar also needs `xz` for cargo-cyclonedx's `.tar.xz` (macOS bsdtar does not).
`make clean` removes `.bin/` along with the cargo target directories, which forces a fresh verified fetch.

cargo-about is different on purpose: the licenses-drift gate diffs its output against the committed `THIRD-PARTY-LICENSES.md`, so every machine must run the identical version and the recipe reinstalls on mismatch.
cargo-fuzz is not pinned: `make fuzz` is local-only and runs on a nightly toolchain that moves under it anyway.

Parsers that read operator-supplied files (the `apply -f` YAML envelope, EventSource YAML, eventconf XML) have cargo-fuzz harnesses under `fuzz/`.
They are a separate Cargo workspace because running them needs a nightly toolchain: `rustup toolchain install nightly`, then `make fuzz FUZZ_TARGET=eventconf_convert FUZZ_SECS=120` (it installs cargo-fuzz on first use).
CI only fmt-, clippy- and license-checks them (`make fuzz-check`), so run a target for a few minutes when you change one of those parsers.
A run starts from the committed seeds in `fuzz/seeds/<target>/`, plus `examples/` for the YAML targets (the `FUZZ_SEEDS` variable in the Makefile decides which).
When you add a parser branch, add a seed that reaches it.
Stable unit tests (`fuzz_seeds` in `onmsctl-core` and `onmsctl-eventconf`) assert what each seed is meant to exercise, so a seed that stops reaching its branch fails `make test`.
A crash lands in `fuzz/artifacts/`. Turn it into a regression unit test before fixing.
The harnesses also check invariants, not just "no panic".
A split document round-trips through serialization, and an accepted EventSource parses back equal from its own YAML.
A crash may therefore point at a serde derive or `validate()` divergence rather than at the parser.

## Documentation

The documentation site source lives in `docs/`.
The Docusaurus app that renders it lives in `website/`.
It needs Node 24, pinned in `website/.nvmrc`.
Build it with `make docs`; a broken link or anchor fails the build.
Run `make docs-urls` to also check that links from repo files into the site resolve.
Serve it locally with `make docs-serve`.
For manual verification steps, see [`dev/manual-test-runbook.md`](dev/manual-test-runbook.md).

## CI runner images

GitHub Actions jobs pin their runner to an explicit version label (e.g. `ubuntu-24.04`,
`macos-26`), never a floating `-latest` alias, with a `# was <floating>` comment recording the
prior label. This keeps the build and release environment deterministic — a runner-image
migration cannot silently change a tag-triggered release.

Unlike `uses:` action SHAs, Dependabot does not manage `runs-on` labels, so these pins are
bumped **manually**. Revisit them when GitHub announces a pinned image's deprecation/removal
(its brownout period), and when adopting a newer OS image deliberately.

## Source file headers

Every new Rust source file starts with this SPDX-compliant header:

```rust
/*
 * Copyright <YEAR> Ronny Trommer <ronny@no42.org>
 * SPDX-License-Identifier: Apache-2.0
 */
```

Rules:

- `<YEAR>` is the file's creation year. Do not bump it on subsequent edits.
- The SPDX identifier line is load-bearing for license tooling — keep it
  exactly as `SPDX-License-Identifier: Apache-2.0`.
- The header sits at the very top of the file.
- Do not add this header to non-source files (Markdown, JSON, TOML, YAML).
- Do not add it to generated files (`// Code generated ... DO NOT EDIT.`).

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/):
`<type>[scope]: <description>`, where type is one of `feat`, `fix`,
`docs`, `style`, `refactor`, `perf`, `test`, `chore`, `ci`, `build`, or
`revert`. Breaking changes append `!` or add a `BREAKING CHANGE:` footer.

## Sign-off (DCO)

Every commit **MUST** be signed off under the
[Developer Certificate of Origin](https://developercertificate.org/) 1.1:

```
git commit -s -m "fix(iam): ..."
```

That appends a trailer from your git identity:

```
Signed-off-by: Jane Developer <jane@example.org>
```

Signing off certifies that you wrote the contribution, or otherwise have
the right to submit it under Apache-2.0. It must carry a real name and a
reachable email — a pseudonym or a `noreply` address does not certify
anything.

Unsigned commits are not merged. If you forgot, `git commit --amend -s`
fixes the last one and `git rebase --signoff <base>` fixes a branch.

## AI-assisted contributions

AI assistance is welcome, under two rules.

**Disclose it.** Any commit produced with AI assistance **MUST** carry an
`Assisted-by:` trailer naming the agent and model:

```
Assisted-by: ClaudeCode:claude-opus-4-8
Signed-off-by: Jane Developer <jane@example.org>
```

**A human stays responsible.** Only the human submitter may add
`Signed-off-by:` — AI agents **MUST NOT** add one, because only a human
can certify the DCO. Signing off on AI-assisted work means you have
reviewed it, you understand it, and you are asserting it is
license-clean.

The clean-room rule above binds AI-assisted work exactly as it binds hand-written work.
An agent must not be pointed at OpenNMS server source, and it must not go there on its own.
Research and planning tools often offer to verify their findings against source code.
Turn that off for Horizon, or restrict the tool to the OpenAPI document and a running instance.

For Claude Code the repository ships a guard: `.claude/settings.json` runs `scripts/clean-room-guard.py` before each fetch, file read, search and shell command.
It refuses calls that reach the `opennms` repository on GitHub, a fork of it, or a local checkout of either.
The guard catches accidents.
The rule stays the authority, also for tools the guard does not cover.

Repository-wide guidance for coding agents lives in [`AGENTS.md`](AGENTS.md).
