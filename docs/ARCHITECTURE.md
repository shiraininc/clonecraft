# CloneCraft architecture

How the six crates fit together, what each guarantees, and where the next
phases of the feasibility report plug in.

## Data flow

```
                authorized source system
        ┌───────────────────────────────────────────┐
        │  web site   │  HTTP API   │  SQLite DB    │
        └──────┬──────────────┬──────────────┬──────┘
               │ mirror crawl │ HAR export   │ file copy
               ▼              ▼              ▼
        clonecraft-capture              clonecraft-db
        (urlx, robots, har)             (clean-room reader)
               │              │              │
               │   contract   │          snapshots + row counts
               ▼              ▼              ▼
        ┌─────────────────────────────────────────────┐
        │            clonecraft-core                  │
        │  Contract (endpoints, templates, masking)   │
        │  ContractDiff · DriftLog · SafetyPolicy     │
        └──────────────────┬──────────────────────────┘
                           │  SharedContract (hot-reload handle)
              ┌────────────┴─────────────┐
              ▼                          ▼
        clonecraft-replay            clonecraft-sync
        loopback server:             live loop (per tick):
        · ContractAnswerer           1. re-ingest changed HARs
          exact -> template          2. diff contracts
          -> marked 404              3. apply (auto) or propose (review)
        · static mirror + SPA        4. snapshot changed DBs, log deltas
        · marker header always       5. verify sample via answerer
                                     6. persist state + JSONL drift log
                           ▲
                           │
                    clonecraft-cli
                 record/mirror/serve/
                 snapshot/watch/diff/
                 mask/status
```

## Crate contracts

### clonecraft-core

The only place domain types live; everything else depends on it and nothing
depends back. Key invariants:

- `Endpoint::key` is `METHOD /path` with the query stripped - the contract's
  primary key everywhere.
- Bodies travel through JSON as base64 (`util::base64_bytes` serde helper) so
  binary responses survive round-trips byte-exact.
- `Contract::fingerprint` mixes keys, status, body length, and bodies - the
  hot-reload handle and the sync state both compare hashes, never timestamps.
- `SafetyPolicy` is the single source of the server bounds; the replay crate
  refuses to start anywhere but loopback when `bind_loopback_only` is set.
- `DriftLog` is append-only JSONL with a torn-line-tolerant reader: an
  interrupted write can never break the audit trail.

### clonecraft-capture

- `har::parse_har_str` accepts the replay-relevant subset of HAR (the format
  browser devtools and the craft-anything recording tools export), keeps
  response headers worth replaying, and learns path templates after ingestion.
- `urlx::Url` is a hand-rolled, tested URL model (IPv6, userinfo, dot-segment
  normalization); `resolve` covers absolute and protocol-relative links,
  `resolve_path` covers relative ones.
- `mirror::mirror_site` enforces the consent gate (authorize host must equal
  seed host), same-site-only crawling, robots.txt (longest-prefix match,
  crawl-delay honored), and the budgets (pages, depth, total bytes,
  per-response cap, delay). Output: one host directory + JSONL manifest.

### clonecraft-db

- `sqlite::open_file` is a clean-room reader: magic check, page-size sanity,
  two bounded b-tree passes (schema decode, then row counting). Overflow
  payloads are counted but not decoded and surfaced as `truncated_decode`.
- `snapshot` copies the database plus `-wal`/`-shm`/`-journal` sidecars and
  verifies the copy by reading it back; a copy that will not read is deleted,
  never presented as a snapshot.
- `diff_counts` is the v1 unit of database drift: row counts per table.

### clonecraft-replay

- One socket, two layers. Routing order is deliberate: a recorded or
  template-matched API answer wins; static files answer next (with SPA
  fallback for extension-less paths); the API's *marked* 404 is the last
  resort. This lets extension-less API paths coexist with SPA routes.
- `ContractAnswerer` hot-reloads the contract file on every request (one file
  hash per request); the sync loop only ever writes files, so clone updates
  need no restart.
- The accept loop is non-blocking (50 ms poll) so `ServerHandle::drop` always
  stops the server promptly - a blocking accept would only wake on the next
  connection.
- Every answer carries the marker header naming its source; recorded headers
  are replayed but `Content-Length`, `Connection`, and the marker are always
  reconstructed server-side, and CR/LF in header names/values is dropped.

### clonecraft-sync

- `run_once` is the tick and is side-effect-isolated: a failing capture never
  blocks database sync, a torn contract write keeps the previous contract
  serving.
- Apply modes: auto (`Applied` event + file replace) or review
  (`ReviewRequired` event + `*.pending.json` written next to the contract).
- State (`SyncState`) persists per-source hashes and last row counts, so
  restarts do not re-detect old drift; verification samples endpoints through
  the real `ContractAnswerer`, not a tautological lookup.

### clonecraft-cli

Arg parsing is hand-rolled (repeatable `--har` options, `--key=value`,
`--flag`); each command is a thin pass over the crates with human-readable
output. No global mutable state; exit code 2 on error with the reason on
stderr.

## Where the report's next phases plug in

| Report track | Slot in this codebase |
|---|---|
| B: contract store | `core::contract` + `template` - done in v1 |
| C: stand-in engine | `replay::answer` (recorded + template) - synthesis is the next Answerer |
| D: database layer | `db::snapshot` + count diffs - row-level diff and write-back are extensions |
| E: live loop | `sync::run_once` - CDC providers (`pgoutput`, binlog) slot in as additional watch sources alongside HAR and DB files |
| F: guardrails | `core::mask` + the consent gates in capture/serve - the MCP exposure would wrap the same commands |

New capabilities should follow the same seams: new `Answerer`
implementations, new watch-source types in `sync`, new analysis-only readers
in `db` - keeping `core` the single place where clone semantics are defined.
