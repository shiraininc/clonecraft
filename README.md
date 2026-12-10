# CloneCraft

[![CI](https://github.com/shiraininc/clonecraft/actions/workflows/ci.yml/badge.svg)](https://github.com/shiraininc/clonecraft/actions/workflows/ci.yml)
[![Release](https://github.com/shiraininc/clonecraft/actions/workflows/release.yml/badge.svg)](https://github.com/shiraininc/clonecraft/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Live cloning of authorized systems: mirror a website, replay its API, snapshot
its database, and keep the clone in sync with a live watch loop — in one small,
dependency-light Rust workspace.

CloneCraft is the standalone implementation of the enhancement assessed in
`Craft_Anything_Live_Cloning_Feasibility.docx` (tracks B, C, D and the live
loop of track E, plus the guardrail layer of track F). It follows the same
engineering posture as the craft-anything workspace it was designed for:
loopback-only servers, bounded inputs, audit trails, and consent gates.

```
capture (HAR / mirror crawl)  ->  contract (endpoints + templates)
                                  |
                                  +-> serve: replay API + mirrored site on loopback
                                  +-> watch: diff -> apply -> verify -> drift log
database: clean-room SQLite reader -> verified snapshots -> row-count drift
```

## Install

One binary, fully static (musl), no runtime dependencies — works on any Linux
distro (Debian/Kali/Ubuntu, Alpine, Fedora, Arch) on x86_64 and aarch64:

```bash
# one-line install (downloads from GitHub Releases, SHA-256 verified)
curl -fsSL https://raw.githubusercontent.com/shiraininc/clonecraft/main/install.sh | bash

# or via npm (ships the same prebuilt binaries)
npm install -g github:shiraininc/clonecraft

# or via cargo (builds from source)
cargo install --git https://github.com/shiraininc/clonecraft clonecraft
```

Prefer to build yourself? `cargo build --release` produces `target/release/clonecraft`.

## Quick start

```bash
cargo test          # 68 tests across the workspace
cargo build

# 1. mirror a site you own (the --authorize host must match the seed host)
cargo run -- mirror --url http://127.0.0.1:8055/ --out mirror-out \
              --authorize 127.0.0.1

# 2. turn browser-recording exports (HAR) into a contract
cargo run -- record capture.har --out clonecraft-contract.json

# 3. serve both on one loopback port:
#    recorded API answers, mirrored pages, template near-misses, marked 404s
cargo run -- serve clonecraft-contract.json --port 7777 --mirror-dir mirror-out

# 4. snapshot a SQLite database with clean-room row counts
cargo run -- snapshot backend.db

# 5. the live loop: re-export the HAR / change the DB, and watch it apply
cargo run -- watch clonecraft-contract.json --har capture.har \
              --db backend.db --interval 5
```

Every answer carries `x-clonecraft-source: recorded | template | mirror | miss`,
so a clone can always be recognized as a clone. The watch loop appends every
event to a JSONL drift log and (in review mode, `--review`) writes proposed
contracts as `*.pending.json` instead of applying them.

## Commands

| Command | What it does |
|---|---|
| `record <har...>` | Ingest HAR captures into one contract; learns path templates (`/api/products/{p2}`) |
| `mirror --url --authorize` | Budgeted, robots-respecting, same-site crawl into a static mirror with a JSONL manifest |
| `serve [contract] [--mirror-dir]` | Replay server: API first, static mirror second, SPA fallback, marked misses |
| `snapshot <db>` | Verified SQLite clone (sidecars copied) with per-table row counts |
| `watch [contract] --har --db` | Live loop: watch, diff, apply (or propose), verify, log |
| `diff <old> <new>` | Structural contract comparison (added / removed / changed) |
| `mask <contract> --rules` | Strip secret headers and regulated JSON keys at any depth |
| `status [contract]` | Contract summary, drift-log tail, pending-review notice |

## Crates

| Crate | Responsibility |
|---|---|
| `clonecraft-core` | Domain model: contract store, templates, diffs, masking rules, drift events, safety policy |
| `clonecraft-capture` | HAR ingestion and the authorized mirror crawler (tiny URL model, robots.txt) |
| `clonecraft-db` | Clean-room SQLite 3 reader (header, b-trees, records), verified snapshots, count diffs |
| `clonecraft-replay` | Loopback HTTP server: contract answerer, static mirror server, marked 404s |
| `clonecraft-sync` | The live loop with persistent state and the drift audit log |
| `clonecraft-cli` | The `clonecraft` binary wiring everything together |

## Safety model

- Servers bind **127.0.0.1 only** and refuse a non-loopback `Host` header
  (DNS rebinding), matching the craft-anything `standin_server` posture.
- Every client-controlled quantity is bounded: head size, header count, body
  size, connection count, read timeouts; connections close after one answer.
- Mirroring requires `--authorize <host>` to **exactly match** the seed host;
  robots.txt is honored by default; page count, depth, total bytes, per-response
  size, and inter-request delay are all capped.
- The SQLite reader is clean-room: nothing is executed, nothing is written,
  walks are depth- and cycle-bounded, and overflow rows are reported as
  `truncated_decode` instead of guessed.
- Masking rules exist because wallet and personal-data captures must be
  redacted **before** they are stored or served - see `mask --rules`.

## Use responsibly

CloneCraft is for systems **you own, operate, or are explicitly authorized to
test**: staging replicas, integration environments, disaster-recovery
rehearsal, regression fixtures. It is not for capturing other people's sites,
replaying third-party APIs, or impersonating services you do not control; the
marker header and loopback binding are structural guardrails, not suggestions.
For wallet and financial stacks: authorized test environments only, masked or
synthetic data only, and compliance sign-off recorded on your side.

## What is deliberately not here (yet)

- Row-level CDC streaming (PostgreSQL `pgoutput` / MySQL binlog) - the report's
  track E phase 2; v1 syncs databases via verified snapshots and count diffs.
- Response synthesis for unseen requests (schema-guided generation) - v1
  answers recorded data, learned templates, and honest misses.
- TLS termination for https clones and streaming protocols (WebSocket/SSE).
- See `docs/ARCHITECTURE.md` for how these slots into the existing design.

## Development

```bash
cargo test --workspace   # everything, fast
cargo check --workspace  # types only
cargo build --release    # one binary: target/release/clonecraft
```

The workspace carries no async runtime; the servers are std-thread based and
the HTTP client is a single blocking `ureq` (redirects are never followed —
mirroring stays same-site by construction). All parser code (HAR subset,
SQLite, URL, robots) is hand-written and unit-tested against the public
specifications. `Cargo.lock` is committed for reproducible builds.
