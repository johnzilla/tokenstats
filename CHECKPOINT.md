# Checkpoint

_Last updated: 2026-12-29 · v0.3.0 shipped (dashboard UI wave) · v0.2.0 (security wave) · cargo audit at zero vulnerabilities · 131 tests green_

## Where I am

Live on tokenstats.ai (DigitalOcean Droplet pulls the CI-built GHCR image, `docs/DEPLOY.md` §6). Since the last checkpoint (Nov):

- **Security wave (v0.2.0)**: `cargo audit` went **33 → 0 vulnerabilities** — serde_json 1.0.157 (untrusted-JSON stack overflow, remotely triggerable from any polled node), url, webpki-roots, rusqlite 0.44 (bundled SQLite CVE), and **nostr-sdk 0.30 → 0.45.8** (forged-event signature bypass RUSTSEC-2026-0224 + the entire old rustls 0.22/webpki stack). MSRV 1.86 → **1.95** (nostr 0.45's faster-hex needs it; pinning older faster-hex would drag in heapless with nine unsoundness advisories).
- **Hardening**: SSRF blocklist covers all IANA special-use ranges (incl. 198.18/15 fake-IP VPN DNS); CSV formula-injection neutralization in `/export.csv`; node response-body cap (10 MB) + 2,000 models/node cap; global 64-request concurrency limit; poisoned SQLite-lock recovery (a panicking save no longer kills persistence); announced `.onion` endpoints skipped with a clear `skip_reason` instead of failing DNS into dormancy.
- **CI**: weekly `cargo audit` job with a reasoned baseline in `.cargo/audit.toml` (now only the wasm-only quinn advisories — a red run means a NEW advisory); all GitHub Actions SHA-pinned; GHCR push retries on the transient `unknown blob`; docker job smoke-tests + publishes on green `main`.
- **Releases**: SSH-signed `vX.Y.Z` tags → `release` workflow builds, smoke-tests, publishes the immutable `:vX.Y.Z` image + GitHub Release notes. `v0.2.0` = security wave, `v0.3.0` = dashboard UI wave. `:latest` stays tied to `main`; rollback via `TOKENSTATS_TAG=vX.Y.Z`.
- **Dashboard UI (Tier 1+2)**: shared site nav (Board · Compare · History · API · GitHub) with active-page highlight; `h1` links home; `viewing: … ✕ reset` filter affordance naming every active filter; real footer (provenance, source link, MPL-2.0); sticky table headers on wide screens (`overflow: clip` so rounded corners don't defeat sticky); mobile horizontal-scroll boards. Tier 3 (soft refresh, tiles) deliberately deferred.
- **Deploy**: container `cap_drop: ALL` + `mem_limit: 512m`; HSTS on Caddy/nginx examples; the Droplet's live Caddy tuning (P-384 certs, 15s health checks) upstreamed so the `/opt/tokenstats` clone tracks `main` cleanly.
- **Consumers**: arbstr unchanged — the `/api/quotes` contract stayed additive-only; AGENTS.md holds it.

## Decisions made

- tokenstats observes, arbstr executes: keep them decoupled; probes stay free ("observe, don't pay")
- Releases are deliberate: bump `Cargo.toml` version in a PR, merge, `git tag -s vX.Y.Z && git push origin vX.Y.Z` — the workflow does the rest; version tags are immutable, `:latest` rolls
- MSRV 1.95 over dependency pins: a clean tree beat keeping 1.89 (see faster-hex/heapless trade-off in #40)
- Nav links go to clean pages (predictability over filter continuity); filter-carrying links stay contextual (row actions, per-section history links)
- One reset affordance, not two: the `viewing: …` line combines the filter summary and the reset
- Audit baseline entries each carry a reason and get pruned when the underlying upgrade lands; unmaintained warnings don't fail the job
- Analytics off unless `TOKENSTATS_PLAUSIBLE_SCRIPT` is set; no inline scripts (CSP)

## Open questions

- Tier 3 UI: soft refresh (fetch + swap instead of the 15s meta-reload — no flash, scroll preserved) and summary tiles; re-evaluate after living with Tier 1+2
- Per-IP rate limiting: tower_governor vs proxy-level `limit_req`; trusting `X-Forwarded-For` behind Caddy needs its own review
- Quote-key collision: two nodes publishing the same `d` tag flap over one quote key; folding the endpoint into the Routstr key needs a price-history migration decision
- `--tor-proxy socks5h://…` (reqwest `socks`) to actually poll announced `.onion` nodes instead of skipping them
- `chrono` → `jiff` migration (the last cargo-audit warning)

## Next step

None queued. The ledger lives in AGENTS.md "Good next features". If the Monday audit job goes red, that's a new advisory — act on it before anything else.

## Anchors

- `AGENTS.md` (API contract, conventions, ledger), `docs/DEPLOY.md` (deploy + release ritual), `docs/USAGE.md`
- `src/store/` (quotes, nodes, history), `src/providers/` (catalogs, probes, netguard), `src/web/` (API, dashboard, CSP), `src/nostr/` (kind 38421 listener, nostr-sdk 0.45)
- `.cargo/audit.toml` (audit baseline), `.github/workflows/release.yml` (version releases), `Cargo.toml` (version = latest release)
- `cargo test`; CI in `.github/workflows/ci.yml`
