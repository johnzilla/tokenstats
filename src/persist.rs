//! SQLite persistence for quotes, nodes, and poll samples.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{params, Connection};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::providers::model_kind;
use crate::store::{HourBucket, PricePoint, ProviderNode, Quote, Store, Stream};

/// SQLite table per hourly history stream (same schema).
const HOURLY_TABLES: [(Stream, &str); 2] = [
    (Stream::Catalog, "endpoint_hours"),
    (Stream::Probe, "endpoint_probe_hours"),
];

pub struct Db {
    conn: Mutex<Connection>,
    path: PathBuf,
    /// Oldest hour that may have changed since the last save (`None` = save all).
    hourly_dirty_from: Mutex<Option<i64>>,
    /// Price points first observed at or after this were not saved yet
    /// (`None` = save all).
    prices_dirty_from: Mutex<Option<i64>>,
}

/// Points recorded while a save runs can carry an `at` slightly before it
/// started; re-saving this overlap is harmless (upsert).
const PRICE_SAVE_OVERLAP_SECS: i64 = 300;

impl Db {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create db dir {}", parent.display()))?;
        }
        let conn =
            Connection::open(&path).with_context(|| format!("open sqlite {}", path.display()))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            CREATE TABLE IF NOT EXISTS quotes (
                key TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                provider TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                model TEXT NOT NULL,
                price_in_usd REAL,
                price_out_usd REAL,
                price_in_sats REAL,
                price_out_sats REAL,
                prev_price_out_usd REAL,
                prev_price_in_usd REAL,
                endpoint TEXT,
                region TEXT,
                context_length INTEGER,
                observed_at TEXT NOT NULL,
                raw_kind INTEGER,
                kind TEXT,
                caps TEXT
            );
            CREATE TABLE IF NOT EXISTS nodes (
                endpoint TEXT PRIMARY KEY,
                provider_id TEXT NOT NULL,
                name TEXT NOT NULL,
                onion TEXT,
                mint TEXT,
                version TEXT,
                region TEXT,
                pubkey TEXT,
                discovered_via TEXT NOT NULL,
                last_seen TEXT NOT NULL,
                reliability REAL NOT NULL DEFAULT 0,
                poll_ok INTEGER NOT NULL DEFAULT 0,
                poll_total INTEGER NOT NULL DEFAULT 0,
                last_latency_ms INTEGER
            );
            CREATE TABLE IF NOT EXISTS endpoint_hours (
                endpoint TEXT NOT NULL,
                hour INTEGER NOT NULL,
                ok INTEGER NOT NULL,
                total INTEGER NOT NULL,
                latency_hist TEXT NOT NULL,
                PRIMARY KEY (endpoint, hour)
            );
            CREATE TABLE IF NOT EXISTS endpoint_probe_hours (
                endpoint TEXT NOT NULL,
                hour INTEGER NOT NULL,
                ok INTEGER NOT NULL,
                total INTEGER NOT NULL,
                latency_hist TEXT NOT NULL,
                PRIMARY KEY (endpoint, hour)
            );
            CREATE TABLE IF NOT EXISTS price_points (
                key TEXT NOT NULL,
                at INTEGER NOT NULL,
                price_in_usd REAL,
                price_out_usd REAL,
                price_in_sats REAL,
                price_out_sats REAL,
                PRIMARY KEY (key, at)
            );
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )?;
        // Columns added after the initial schema.
        for column in ["kind", "caps"] {
            let exists = conn
                .prepare("SELECT 1 FROM pragma_table_info('quotes') WHERE name = ?1")?
                .exists([column])?;
            if !exists {
                conn.execute(&format!("ALTER TABLE quotes ADD COLUMN {column} TEXT"), [])?;
            }
        }
        info!(path = %path.display(), "sqlite opened");
        Ok(Self {
            conn: Mutex::new(conn),
            path,
            hourly_dirty_from: Mutex::new(None),
            prices_dirty_from: Mutex::new(None),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_into(&self, store: &Store) -> Result<()> {
        // Poisoning-resilient on purpose: one panicking save must not disable
        // persistence for the rest of the process lifetime. A save that died
        // mid-transaction simply never committed, and the dirty-water marks
        // only advance after a successful commit, so the next save redoes it.
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // BTC rate
        if let Ok(rate) =
            conn.query_row("SELECT value FROM meta WHERE key = 'btc_usd'", [], |row| {
                row.get::<_, String>(0)
            })
        {
            let at = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'btc_usd_at'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .ok()
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|t| t.with_timezone(&Utc));
            match rate.parse::<f64>() {
                Ok(r) if store.set_btc_usd(r, at) => {}
                _ => warn!(%rate, "ignoring implausible BTC/USD from sqlite"),
            }
        }

        let mut stmt = conn.prepare(
            "SELECT source, provider, provider_id, model,
                    price_in_usd, price_out_usd, price_in_sats, price_out_sats,
                    prev_price_out_usd, prev_price_in_usd,
                    endpoint, region, context_length, observed_at, raw_kind, kind, caps
             FROM quotes",
        )?;
        let quotes: Vec<Quote> = stmt
            .query_map([], |row| {
                let model: String = row.get(3)?;
                let kind = row
                    .get::<_, Option<String>>(15)?
                    .unwrap_or_else(|| model_kind(&model, &[]));
                Ok(Quote {
                    source: row.get(0)?,
                    provider: row.get(1)?,
                    provider_id: row.get(2)?,
                    model,
                    price_in_usd: row.get(4)?,
                    price_out_usd: row.get(5)?,
                    price_in_sats: row.get(6)?,
                    price_out_sats: row.get(7)?,
                    prev_price_out_usd: row.get(8)?,
                    prev_price_in_usd: row.get(9)?,
                    endpoint: row.get(10)?,
                    region: row.get(11)?,
                    context_length: row.get::<_, Option<i64>>(12)?.map(|v| v as u64),
                    observed_at: parse_ts(&row.get::<_, String>(13)?),
                    raw_kind: row.get::<_, Option<i64>>(14)?.map(|v| v as u32),
                    kind,
                    // JSON; missing (older DB) or unreadable = nothing published.
                    caps: row
                        .get::<_, Option<String>>(16)?
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default(),
                })
            })?
            .filter_map(|r| r.ok())
            .collect();
        let n_quotes = quotes.len();
        store.load_quotes(quotes);

        let mut stmt = conn.prepare(
            "SELECT endpoint, provider_id, name, onion, mint, version, region, pubkey,
                    discovered_via, last_seen, reliability, poll_ok, poll_total, last_latency_ms
             FROM nodes",
        )?;
        let nodes: Vec<ProviderNode> = stmt
            .query_map([], |row| {
                Ok(ProviderNode {
                    endpoint: row.get(0)?,
                    provider_id: row.get(1)?,
                    name: row.get(2)?,
                    onion: row.get(3)?,
                    mint: row.get(4)?,
                    version: row.get(5)?,
                    region: row.get(6)?,
                    pubkey: row.get(7)?,
                    discovered_via: row.get(8)?,
                    last_seen: parse_ts(&row.get::<_, String>(9)?),
                    reliability: row.get(10)?,
                    poll_ok: row.get::<_, i64>(11)? as u32,
                    poll_total: row.get::<_, i64>(12)? as u32,
                    last_latency_ms: row.get::<_, Option<i64>>(13)?.map(|v| v as u64),
                    skip_reason: None,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();
        let n_nodes = nodes.len();
        store.load_nodes(nodes);

        let mut n_hours = 0;
        for (stream, table) in HOURLY_TABLES {
            let mut stmt = conn.prepare(&format!(
                "SELECT endpoint, hour, ok, total, latency_hist FROM {table}"
            ))?;
            let hours: Vec<(String, HourBucket)> = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        HourBucket {
                            hour: row.get(1)?,
                            ok: row.get::<_, i64>(2)? as u32,
                            total: row.get::<_, i64>(3)? as u32,
                            latency_hist: HourBucket::hist_from_str(&row.get::<_, String>(4)?),
                        },
                    ))
                })?
                .filter_map(|r| r.ok())
                .collect();
            n_hours += hours.len();
            store.load_hourly(stream, hours);
        }

        let mut stmt = conn.prepare(
            "SELECT key, at, price_in_usd, price_out_usd, price_in_sats, price_out_sats
             FROM price_points ORDER BY key, at",
        )?;
        let points: Vec<(String, PricePoint)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    PricePoint {
                        at: row.get(1)?,
                        price_in_usd: row.get(2)?,
                        price_out_usd: row.get(3)?,
                        price_in_sats: row.get(4)?,
                        price_out_sats: row.get(5)?,
                    },
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();
        let n_points = points.len();
        store.load_price_history(points);

        info!(
            quotes = n_quotes,
            nodes = n_nodes,
            endpoint_hours = n_hours,
            price_points = n_points,
            "restored from sqlite"
        );
        Ok(())
    }

    pub fn save_from(&self, store: &Store) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = conn.unchecked_transaction()?;

        tx.execute("DELETE FROM quotes", [])?;
        tx.execute("DELETE FROM nodes", [])?;

        {
            let mut stmt = tx.prepare(
                "INSERT INTO quotes (
                    key, source, provider, provider_id, model,
                    price_in_usd, price_out_usd, price_in_sats, price_out_sats,
                    prev_price_out_usd, prev_price_in_usd,
                    endpoint, region, context_length, observed_at, raw_kind, kind, caps
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            )?;
            for q in store.all_quotes_raw() {
                let key = Store::quote_key(&q.source, &q.provider_id, &q.model);
                stmt.execute(params![
                    key,
                    q.source,
                    q.provider,
                    q.provider_id,
                    q.model,
                    q.price_in_usd,
                    q.price_out_usd,
                    q.price_in_sats,
                    q.price_out_sats,
                    q.prev_price_out_usd,
                    q.prev_price_in_usd,
                    q.endpoint,
                    q.region,
                    q.context_length.map(|v| v as i64),
                    q.observed_at.to_rfc3339(),
                    q.raw_kind.map(|v| v as i64),
                    q.kind,
                    serde_json::to_string(&q.caps).ok(),
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO nodes (
                    endpoint, provider_id, name, onion, mint, version, region, pubkey,
                    discovered_via, last_seen, reliability, poll_ok, poll_total, last_latency_ms
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            )?;
            for n in store.all_nodes_raw() {
                stmt.execute(params![
                    n.endpoint,
                    n.provider_id,
                    n.name,
                    n.onion,
                    n.mint,
                    n.version,
                    n.region,
                    n.pubkey,
                    n.discovered_via,
                    n.last_seen.to_rfc3339(),
                    n.reliability,
                    n.poll_ok as i64,
                    n.poll_total as i64,
                    n.last_latency_ms.map(|v| v as i64),
                ])?;
            }
        }

        // Hourly buckets: upsert only hours touched since the last save, then
        // expire the oldest. Past hours never change, so this stays small.
        let now_hour = Utc::now().timestamp().div_euclid(3600);
        let dirty_from = *self
            .hourly_dirty_from
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (stream, table) in HOURLY_TABLES {
            let mut stmt = tx.prepare(&format!(
                "INSERT INTO {table} (endpoint, hour, ok, total, latency_hist)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(endpoint, hour) DO UPDATE SET
                    ok = excluded.ok, total = excluded.total,
                    latency_hist = excluded.latency_hist"
            ))?;
            for (endpoint, b) in store.hourly_snapshot(stream, dirty_from) {
                stmt.execute(params![
                    endpoint,
                    b.hour,
                    b.ok as i64,
                    b.total as i64,
                    b.hist_to_string()
                ])?;
            }
            tx.execute(
                &format!("DELETE FROM {table} WHERE hour <= ?1"),
                params![now_hour - crate::store::HISTORY_HOURS],
            )?;
        }

        // Price points: insert what's new since the last save, then mirror the
        // store's pruning (keep each key's price in effect at the cutoff; drop
        // keys that are delisted and unchanged within retention).
        let started = Utc::now().timestamp();
        if let Some(cutoff) = store.price_history_cutoff(started) {
            let dirty_from = *self
                .prices_dirty_from
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut stmt = tx.prepare(
                "INSERT INTO price_points
                    (key, at, price_in_usd, price_out_usd, price_in_sats, price_out_sats)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(key, at) DO UPDATE SET
                    price_in_usd = excluded.price_in_usd,
                    price_out_usd = excluded.price_out_usd,
                    price_in_sats = excluded.price_in_sats,
                    price_out_sats = excluded.price_out_sats",
            )?;
            for (key, p) in store.price_history_snapshot(dirty_from) {
                stmt.execute(params![
                    key,
                    p.at,
                    p.price_in_usd,
                    p.price_out_usd,
                    p.price_in_sats,
                    p.price_out_sats
                ])?;
            }
            tx.execute(
                "DELETE FROM price_points WHERE at < ?1 AND EXISTS (
                    SELECT 1 FROM price_points n
                    WHERE n.key = price_points.key AND n.at > price_points.at AND n.at < ?1)",
                params![cutoff],
            )?;
            tx.execute(
                "DELETE FROM price_points
                 WHERE key NOT IN (SELECT key FROM quotes)
                   AND key NOT IN (SELECT key FROM price_points WHERE at >= ?1)",
                params![cutoff],
            )?;
        }

        if let Some(rate) = store.btc_usd() {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('btc_usd', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![rate.to_string()],
            )?;
        }
        if let Some(at) = store.btc_usd_at() {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('btc_usd_at', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![at.to_rfc3339()],
            )?;
        }

        tx.commit()?;
        // Only advance after a successful commit, so a failed save retries.
        *self
            .hourly_dirty_from
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now_hour);
        *self
            .prices_dirty_from
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(started - PRICE_SAVE_OVERLAP_SECS);
        debug!(
            quotes = store.quote_count(),
            nodes = store.node_count(),
            "sqlite snapshot saved"
        );
        Ok(())
    }
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc.timestamp_opt(0, 0).single().unwrap_or_else(Utc::now))
}

/// Periodic background snapshot of the in-memory store.
pub async fn run_persist_loop(
    store: Arc<Store>,
    db: Arc<Db>,
    interval: Duration,
    cancel: CancellationToken,
) {
    info!(
        path = %db.path().display(),
        interval_secs = interval.as_secs(),
        "persist loop started"
    );
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate first tick; main already restored from DB.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                info!("persist loop received shutdown");
                break;
            }
            _ = ticker.tick() => {
                let store = Arc::clone(&store);
                let db = Arc::clone(&db);
                let res = tokio::task::spawn_blocking(move || db.save_from(&store)).await;
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => warn!(error = %e, "sqlite save failed"),
                    Err(e) => warn!(error = %e, "sqlite save task join failed"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panic while a save holds the connection poisons the Mutex; the next
    /// save must recover instead of panicking forever (which would silently
    /// disable persistence until restart).
    #[test]
    fn save_recovers_from_a_poisoned_lock() {
        let path = std::env::temp_dir().join(format!(
            "tokenstats-test-poison-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let db = Db::open(&path).unwrap();

        // Poison the connection lock: hold it, then panic while holding. The
        // guard dropping during unwind leaves the lock poisoned.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                // catch_unwind keeps the panic from propagating out of the
                // scoped thread; the guard still drops mid-unwind.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _guard = db.conn.lock().unwrap();
                    tx.send(()).unwrap();
                    panic!("poison the connection lock");
                }));
            });
        });
        rx.recv().unwrap();

        // The next save recovers instead of panicking on the poisoned lock.
        let store = Store::new();
        store.record_poll("https://n1", true, Some(10));
        db.save_from(&store).unwrap();

        drop(db);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn hourly_buckets_roundtrip_through_sqlite() {
        let path = std::env::temp_dir().join(format!(
            "tokenstats-test-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::new();
        store.record_poll("https://n1", true, Some(90));
        store.record_poll("https://n1", false, None);
        store.record_probe("https://n1", Ok((Default::default(), 30, None)));
        let btc_at = Utc::now() - chrono::Duration::minutes(3);
        store.set_btc_usd(81_000.0, Some(btc_at));
        let caps = crate::store::Capabilities {
            tools: Some(true),
            vision: Some(false),
            input_modalities: vec!["text".into()],
            max_output_tokens: Some(4096),
            ..Default::default()
        };
        store.upsert_quotes([Quote {
            source: "openrouter".into(),
            provider: "OpenRouter".into(),
            provider_id: "openrouter".into(),
            model: "a/m".into(),
            price_in_usd: Some(1.0),
            price_out_usd: Some(2.0),
            price_in_sats: None,
            price_out_sats: None,
            prev_price_out_usd: None,
            prev_price_in_usd: None,
            endpoint: Some("https://or".into()),
            region: None,
            context_length: None,
            observed_at: Utc::now(),
            raw_kind: None,
            kind: "chat".into(),
            caps: caps.clone(),
        }]);
        let db = Db::open(&path).unwrap();
        db.save_from(&store).unwrap();
        // Second save only rewrites the current hour; still one row.
        store.record_poll("https://n1", true, Some(95));
        db.save_from(&store).unwrap();

        let restored = Store::new();
        db.load_into(&restored).unwrap();
        let st = &restored.endpoint_stats()["https://n1"];
        assert_eq!(st.polls_24h, 3);
        assert_eq!(restored.list_quotes()[0].caps, caps);
        assert_eq!(restored.btc_usd(), Some(81_000.0));
        assert_eq!(
            restored.btc_usd_at().map(|t| t.timestamp()),
            Some(btc_at.timestamp())
        );
        // Probe history persists too and wins for latency.
        assert_eq!(st.latency_source, Some("probe"));
        assert_eq!(st.latency_p50_ms, Some(32));
        drop(db);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn price_history_roundtrips_and_expires_in_sqlite() {
        let path = std::env::temp_dir().join(format!(
            "tokenstats-test-prices-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let quote = |model: &str, out: f64, days_ago: i64| Quote {
            source: "openrouter".into(),
            provider: "OpenRouter".into(),
            provider_id: "openrouter".into(),
            model: model.into(),
            price_in_usd: Some(1.0),
            price_out_usd: Some(out),
            price_in_sats: None,
            price_out_sats: None,
            prev_price_out_usd: None,
            prev_price_in_usd: None,
            endpoint: Some("https://or".into()),
            region: None,
            context_length: None,
            observed_at: Utc::now() - chrono::Duration::days(days_ago),
            raw_kind: None,
            kind: "chat".into(),
            caps: Default::default(),
        };
        let store = Store::new();
        store.set_price_history_days(30);
        store.upsert_quotes([quote("a/m", 2.0, 50)]);
        store.upsert_quotes([quote("a/m", 3.0, 40)]);
        store.upsert_quotes([quote("a/m", 4.0, 5)]);
        let db = Db::open(&path).unwrap();
        db.save_from(&store).unwrap();
        store.upsert_quotes([quote("a/m", 5.0, 0)]);
        db.save_from(&store).unwrap();

        // The 50-day-old point is past retention and superseded by the 40-day one.
        let restored = Store::new();
        restored.set_price_history_days(30);
        db.load_into(&restored).unwrap();
        let outs: Vec<_> = restored
            .price_history_snapshot(None)
            .into_iter()
            .map(|(_, p)| p.price_out_usd.unwrap())
            .collect();
        assert_eq!(outs, [3.0, 4.0, 5.0]);
        drop(db);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn opens_a_db_from_before_the_caps_column() {
        let path = std::env::temp_dir().join(format!(
            "tokenstats-test-old-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE quotes (key TEXT PRIMARY KEY, source TEXT NOT NULL,
                   provider TEXT NOT NULL, provider_id TEXT NOT NULL, model TEXT NOT NULL,
                   price_in_usd REAL, price_out_usd REAL, price_in_sats REAL,
                   price_out_sats REAL, prev_price_out_usd REAL, prev_price_in_usd REAL,
                   endpoint TEXT, region TEXT, context_length INTEGER,
                   observed_at TEXT NOT NULL, raw_kind INTEGER, kind TEXT);
                 INSERT INTO quotes (key, source, provider, provider_id, model, observed_at)
                   VALUES ('k', 'openrouter', 'OpenRouter', 'openrouter', 'a/m',
                           '2026-10-27T00:00:00Z');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let store = Store::new();
        db.load_into(&store).unwrap();
        let q = &store.list_quotes()[0];
        assert_eq!(q.caps, crate::store::Capabilities::default());
        drop(db);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }
}
