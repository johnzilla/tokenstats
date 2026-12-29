# tokenstats

**Sovereign inference market observability + oracle** for [Routstr](https://routstr.com) and centralized catalogs (OpenRouter, OrcaRouter).

Rust CLI + lightweight Axum dashboard. Listens on Nostr for provider discovery (RIP-02), polls model catalogs, normalizes prices to **USD and sats**, persists to SQLite, and serves a live price board.

**License:** MPL-2.0

## Quick start

```bash
# Requires Rust 1.95+
cargo run --release -- serve

# Dashboard
open http://127.0.0.1:8080/
```

First boot pulls the OpenRouter and OrcaRouter model catalogs, Coinbase BTC/USD, and (unless disabled) connects to Nostr relays for Routstr kind **38421** node announcements.

## CLI

```bash
tokenstats serve [OPTIONS]

Options:
  --bind <ADDR>       HTTP bind (default 127.0.0.1:8080)   [env: TOKENSTATS_BIND]
  --relay <URL>       Nostr relays (repeatable / comma)    [env: TOKENSTATS_RELAYS]
  --node <URL>        Seed Routstr-compatible endpoints    [env: TOKENSTATS_NODES]
  --allow-private-nodes  Poll Nostr nodes on private IPs (trusted LAN only)
  --db <PATH>         SQLite path (default data/tokenstats.db) [env: TOKENSTATS_DB]
  --no-nostr          Skip Nostr listener
  --no-poll           Skip HTTP provider polling
  --no-persist        In-memory only (no SQLite)
  -v, --verbose       Debug (-v) / trace (-vv)
```

### Examples

```bash
# Catalog + dashboard only (no Nostr)
cargo run -- serve --no-nostr

# Seed a known Routstr node
cargo run -- serve --node https://your-node.example.com

# Custom DB + bind
cargo run -- serve --bind 0.0.0.0:8080 --db ./tokenstats.db
```

## Dashboard

| Feature | Description |
|--------|-------------|
| **Best Now** | Cheapest blended price for popular families (Claude, Grok, DeepSeek, GPT, Gemini, …). Shows **node under the price**. |
| **Blend ratio** | Toggle 1:2 / 1:3 / 1:4 in:out workload (`?ratio=3`). |
| **Presets** | Cheapest Frontier · Fastest · Most Private · Local-first |
| **Feed strip** | Feed status + reasons, last cycle, per-source health, Routstr nodes OK + dormant, stale count, BTC rate age |
| **Signals** | Per-quote 24h reliability, p50 latency, age (stale highlighted), outlier tag; **Quality** pills: healthy only, hide stale / outliers |
| **Capabilities** | `tools` / `reasoning` / `vision` tags per model (dashed = inferred from OpenRouter / OrcaRouter for Routstr nodes); pills filter on them |
| **Δ out** | Price change vs previous catalog snapshot |
| **Hover → copy** | **curl** or OpenAI-compatible **config** JSON for that quote; **compare** opens the model across sources |
| **Navigation** | Site nav on every page (Board · Compare · History · API · GitHub); the title links back to the default board; when filters are active a `viewing: … ✕ reset` line names them and clears them in one click |
| **Compare** | `/compare?model=…`: one model's offers from every source side by side, cheapest first, with spread and cheapest healthy offer |
| **History** | `/history?model=…`: each offer's blend over 1/7/30/90 days (server-rendered SVG) and a log of published price changes; `?changed=1` lists what moved |
| **Export CSV** | Current filtered view → `/export.csv?...` |
| **Nodes** | Discovered RIP-02 endpoints + reliability (last hour; 24h/7d on hover) + p50/p95 latency |

Query params: `?source=openrouter&preset=frontier&ratio=4&model=deepseek`

## HTTP API

| Path | Description |
|------|-------------|
| `GET /` | HTML dashboard (auto-refresh ~15s) |
| `GET /health` | Liveness + feed `status` (`ok`/`degraded`/`down`/…) + counts + `last_updated` |
| `GET /api/quotes` | JSON quotes (`source`, `model`, `kind`, `preset`, `ratio`, `limit`, `max_age_secs`, `min_reliability`, `min_reliability_24h`, `max_latency_ms`, `exclude_stale`, `exclude_outliers`, `healthy`, `capabilities`); each quote carries `canonical_model`, `tools` / `reasoning` / `vision` / `input_modalities` / `max_output_tokens`, and `price_changed_at` / `blend_change_24h_pct` / `_7d_` / `_30d_` |
| `GET /api/nodes` | Discovered nodes + `status` (healthy/failing/dormant/skipped) + `failure_class` + reliability (1h/24h/7d) + latency p50/p95 + last success/error (+ `skip_reason` when not polled) |
| `GET /api/summary` | Aggregates + Best Now strip |
| `GET /api/compare` | Same model across sources, grouped by `canonical_model` (`model`, `ratio`, `limit` groups, plus the quote filters): offers, min/median/max blend, `spread_pct`, `cheapest`, `cheapest_healthy` |
| `GET /compare` | HTML compare view |
| `GET /robots.txt` | Lets crawlers index `/`, `/compare`, `/history`; disallows query-string variants, `/export.csv`, `/api/` |
| `GET /api/history` | Published-price change points per offer, grouped like `/api/compare` (`days` window, default 30; `changed=1` = only offers that moved, latest first) |
| `GET /history` | HTML price history: step chart + change log |
| `GET /export.csv` | CSV of current filtered view |

## Architecture

```
Nostr (kind 38421) ──► store.nodes ──► poll /v1/models ──┐
                                                         ├──► store.quotes ──► dashboard / API
OpenRouter + OrcaRouter /v1/models ─────────────────────┘
Coinbase BTC-USD ──► oracle (USD ↔ sats)
SQLite snapshot every 30s
```

| Module | Role |
|--------|------|
| `src/nostr/` | RIP-02 discovery (also listens for legacy kind 40500) |
| `src/providers/` | Reference catalogs (OpenRouter, OrcaRouter) + Routstr-compatible `/v1/models` |
| `src/market/` | Popular families, blend, presets |
| `src/oracle/` | BTC/USD + dual-unit normalization |
| `src/store/` | In-memory quotes/nodes + poll reliability |
| `src/persist/` | SQLite restore + periodic save |
| `src/web/` | Axum routes + HTML |

### Routstr alignment

- **RIP-02**: provider announcements are kind **38421** (`d`, `u`, `mint`, `version` tags). Models/pricing come from the node’s `/v1/models`, not the event body.
- **RIP-05**: pricing units tracked as USD/1M tokens with sats derived from live BTC/USD.

Specs: [Routstr/protocol](https://github.com/Routstr/protocol)

## Data & privacy

- Default DB: `data/tokenstats.db` (gitignored)
- No API keys required for the public OpenRouter / OrcaRouter models lists or Coinbase spot price
- Nostr-announced nodes on loopback/private/link-local addresses are never requested (SSRF guard); `--node` seeds are trusted
- Routstr node inference still needs Cashu/API keys if you *call* endpoints — tokenstats only observes catalogs

## Configuration highlights

| Concern | Flag / env | Default |
|---------|------------|---------|
| Bind | `--bind` / `TOKENSTATS_BIND` | `127.0.0.1:8080` |
| SQLite | `--db` / `TOKENSTATS_DB` | `data/tokenstats.db` |
| Poll interval | `--poll-interval-secs` | `60` |
| BTC interval | `--btc-interval-secs` | `60` |
| Persist interval | `--persist-interval-secs` | `30` |
| Node poll concurrency / timeout | `--node-concurrency` / `--node-timeout-secs` | `16` / `10` |
| Quote expiry | `--quote-ttl-secs` | `86400` |
| Price history retention (days) | `--price-history-days` | `90` (`0` = off) |
| Node cap / expiry | `--max-nodes` / `--node-ttl-secs` | `512` / `604800` |
| Stale flag threshold | `--stale-after-secs` | `600` |
| Price ceiling (USD/1M) | `--max-price-usd-per-1m` | `1000` |
| Poll private Nostr-announced nodes | `--allow-private-nodes` | off (SSRF guard) |
| Disable Nostr | `--no-nostr` | off |
| Disable OpenRouter | `--no-openrouter` | off |
| Disable OrcaRouter | `--no-orcarouter` | off |
| Plausible analytics | `--plausible-script` / `TOKENSTATS_PLAUSIBLE_SCRIPT` | off (no third-party JS) |
| JSON logs | `--log-json` / `TOKENSTATS_LOG_JSON` | off |

See [docs/USAGE.md](./docs/USAGE.md) for the full list. `SIGINT` / `SIGTERM` trigger graceful shutdown (HTTP drain + final DB snapshot).

## Docker (DigitalOcean Droplet)

CI publishes `ghcr.io/johnzilla/tokenstats` (`:latest`, `:sha-<short>`) for every green `main`, plus immutable `:vX.Y.Z` images + GitHub Release notes for each signed version tag; production pulls it.

```bash
# Production with Caddy HTTPS (set DOMAIN in .env — see deploy/env.example)
docker compose --profile proxy pull && docker compose --profile proxy up -d

# Local build instead (dev / forks); app on 127.0.0.1:8080
docker compose up -d --build
```

Full **doctl + DNS + Caddy/Nginx** guide: [docs/DEPLOY.md](./docs/DEPLOY.md).

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- serve --no-nostr -v
cargo build --release
```

CI runs fmt, clippy (warnings denied) and tests on Rust 1.99.1, plus `cargo check` on the 1.95 MSRV, for every PR and push to `main`.

## Related docs

- [AGENTS.md](./AGENTS.md) — conventions for coding agents
- [docs/USAGE.md](./docs/USAGE.md) — CLI flags, env vars, API, dashboard tips
- [docs/DEPLOY.md](./docs/DEPLOY.md) — Docker / Droplet deployment
- [CHECKPOINT.md](./CHECKPOINT.md) — current session snapshot (work in progress)

## License

Mozilla Public License 2.0 — see [LICENSE](./LICENSE).
