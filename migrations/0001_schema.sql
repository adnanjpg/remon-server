-- ============================================================================
-- 0001_schema.sql — complete schema for remon-server
-- ============================================================================
-- Design notes:
-- 1. Single-host: one server instance monitors the machine it runs on.
--    Multi-host is handled at the frontend layer (connect to multiple instances).
-- 2. Time-series rolled up into resolution buckets ('raw','1m','5m','1h')
--    via a self-organizing rollup task (see services/rollup.rs).
-- 3. Retention is per (resource, resolution) and configurable at runtime
--    via the retention_policy table.
-- 4. Server-side runtime configuration lives in server_config; TOML defaults
--    are layered under DB values (DB always wins) at boot.
-- 5. WITHOUT ROWID where the primary key fully covers row identity, to skip
--    the extra rowid index.
-- 6. Foreign keys are enforced (set by SqliteConnectOptions::foreign_keys).
-- ============================================================================

-- ─── DEVICES & SESSIONS (mobile clients) ────────────────────────────────────
CREATE TABLE devices (
    id                TEXT PRIMARY KEY,
    name              TEXT NOT NULL,
    token_hash        TEXT NOT NULL,
    fcm_token         TEXT,
    -- A browser's Web Push subscription, set or cleared as a whole. The
    -- browser brings its own VAPID key (PKCS#8 PEM), so the one subscription
    -- it may hold can be shared by every server it pairs with.
    web_push_endpoint     TEXT,
    web_push_p256dh       TEXT,
    web_push_auth         TEXT,
    web_push_vapid_key    TEXT,
    -- Opaque client handle echoed in each payload; the web app's profile id.
    web_push_ref          TEXT,
    -- NULL takes both.
    web_push_min_severity TEXT CHECK (web_push_min_severity IN ('warn', 'crit')),
    last_ip           TEXT,
    last_seen         INTEGER NOT NULL DEFAULT (unixepoch()),
    created_at        INTEGER NOT NULL DEFAULT (unixepoch()),
    is_active         INTEGER NOT NULL DEFAULT 1,
    -- What the device may do; see src/auth/policy.rs. Chosen by whoever
    -- opened the pairing window, never by the device that joins.
    role              TEXT    NOT NULL DEFAULT 'viewer'
                        CHECK (role IN ('viewer', 'operator', 'admin'))
);

CREATE TABLE sessions (
    id         TEXT PRIMARY KEY,
    device_id  TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX idx_sessions_device  ON sessions(device_id);
CREATE INDEX idx_sessions_expires ON sessions(expires_at);
CREATE INDEX idx_devices_active_fcm ON devices(is_active, fcm_token);

-- The JWT signing secret. An operator-provided strong secret (config/env)
-- takes precedence; otherwise a per-install secret is generated on first boot
-- and persisted here.
CREATE TABLE server_secrets (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    jwt_secret TEXT    NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- ─── RUNTIME CONFIG ─────────────────────────────────────────────────────────
CREATE TABLE server_config (
    id                              INTEGER PRIMARY KEY CHECK (id = 1),
    server_name                     TEXT NOT NULL DEFAULT 'My Server',
    collector_stats_interval_ms     INTEGER NOT NULL DEFAULT 2000,
    collector_processes_interval_ms INTEGER NOT NULL DEFAULT 5000,
    collector_docker_interval_ms    INTEGER NOT NULL DEFAULT 3000,
    collector_smart_interval_ms     INTEGER NOT NULL DEFAULT 1800000,
    rollup_tick_interval_ms         INTEGER NOT NULL DEFAULT 60000,
    retention_tick_interval_ms      INTEGER NOT NULL DEFAULT 3600000,
    updated_at                      INTEGER NOT NULL DEFAULT (unixepoch())
);
INSERT INTO server_config (id) VALUES (1);

-- ─── RESOLUTIONS ────────────────────────────────────────────────────────────
CREATE TABLE resolutions (
    name             TEXT PRIMARY KEY,
    interval_seconds INTEGER NOT NULL,
    rollup_from      TEXT REFERENCES resolutions(name),
    enabled          INTEGER NOT NULL DEFAULT 1,
    sort_order       INTEGER NOT NULL
);
INSERT INTO resolutions (name, interval_seconds, rollup_from, enabled, sort_order) VALUES
    ('raw', 2,    NULL,  1, 0),
    ('1m',  60,   'raw', 1, 1),
    ('5m',  300,  '1m',  1, 2),
    ('1h',  3600, '5m',  1, 3);

-- ─── RETENTION POLICY ───────────────────────────────────────────────────────
CREATE TABLE retention_policy (
    resource     TEXT NOT NULL,
    resolution   TEXT NOT NULL,
    keep_seconds INTEGER NOT NULL,
    PRIMARY KEY (resource, resolution)
) WITHOUT ROWID;

INSERT INTO retention_policy (resource, resolution, keep_seconds) VALUES
    -- The host gauges keep their `5m` tier for as long as `incidents` keeps an
    -- episode (90 days), so reading an old incident's window is still possible
    -- at five-minute resolution rather than collapsing to a single hourly
    -- bucket whose extrema describe the whole hour. This is what lets a frame
    -- carry only the instant it was taken instead of a frozen copy of the
    -- gauges — measured at roughly 50 MB for an ordinary host, against the
    -- duplication and the plumbing that copy cost. Deliberately not extended to
    -- the keyed-and-unbounded resources (`docker`, `process`): their row count
    -- scales with containers and process names, so the same change there is
    -- open-ended rather than a fixed 50 MB.
    ('cpu',          'raw', 86400),
    ('cpu',          '1m',  604800),
    ('cpu',          '5m',  7776000),
    ('cpu',          '1h',  31536000),
    ('cpu_cores',    'raw', 86400),
    ('memory',       'raw', 86400),
    ('memory',       '1m',  604800),
    ('memory',       '5m',  7776000),
    ('memory',       '1h',  31536000),
    ('disk',         'raw', 86400),
    ('disk',         '1m',  604800),
    ('disk',         '5m',  7776000),
    ('disk',         '1h',  31536000),
    ('network',      'raw', 86400),
    ('network',      '1m',  604800),
    ('network',      '5m',  7776000),
    ('network',      '1h',  31536000),
    ('docker',       'raw', 86400),
    ('docker',       '1m',  604800),
    ('docker',       '5m',  2592000),
    ('docker',       '1h',  31536000),
    ('process',      'raw', 86400),
    ('process',      '1m',  604800),
    ('process',      '5m',  2592000),
    ('process',      '1h',  31536000),
    ('pressure',     'raw', 86400),
    ('pressure',     '1m',  604800),
    ('pressure',     '5m',  7776000),
    ('pressure',     '1h',  31536000),
    ('components',   'raw', 86400),
    ('components',   '1m',  604800),
    ('components',   '5m',  7776000),
    ('components',   '1h',  31536000),
    ('logs',            'raw', 2592000),
    ('probe_runs',      'raw', 2592000),
    ('heartbeat_pings', 'raw', 2592000),
    -- Matches the two event stores below, not the 30 days the other bulky
    -- tables get: `GET /events` unions all three into one timeline, so a
    -- shorter window here makes captures disappear out of a feed that still
    -- shows the alerts which produced them, and says nothing about the gap.
    ('incidents',          'raw', 7776000),
    -- raw only: probe metrics have no rollup, because nothing can read one.
    -- See ROLLUP_RESOURCES in services/rollup.rs.
    ('probe',        'raw', 86400),
    ('smart',        'raw', 31536000),
    ('alert_events', 'raw', 7776000),
    ('host_events',  'raw', 7776000),
    -- Same window as the alert events they answer: an action run read without
    -- the fire that drafted it says nothing about why it happened.
    ('action_runs',  'raw', 7776000);

-- ─── ROLLUP STATE ───────────────────────────────────────────────────────────
CREATE TABLE rollup_state (
    resource       TEXT NOT NULL,
    resolution     TEXT NOT NULL,
    -- NULL means legacy/unknown coverage; never infer it from the last cursor.
    processed_from INTEGER,
    last_bucket_ts INTEGER NOT NULL DEFAULT 0,
    last_run_at    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (resource, resolution)
) WITHOUT ROWID;

-- ─── METRICS — host-level ───────────────────────────────────────────────────
CREATE TABLE metrics_cpu (
    -- v1 preserves observed extrema and per-field sums/counts; NULL means legacy.
    summary_version INTEGER,
    usage_percent_min REAL,
    usage_percent_max REAL,
    usage_percent_sum REAL,
    usage_percent_valid_count INTEGER,
    load_1m_min REAL,
    load_1m_max REAL,
    load_1m_sum REAL,
    load_1m_valid_count INTEGER,
    load_5m_min REAL,
    load_5m_max REAL,
    load_5m_sum REAL,
    load_5m_valid_count INTEGER,
    load_15m_min REAL,
    load_15m_max REAL,
    load_15m_sum REAL,
    load_15m_valid_count INTEGER,
    steal_percent_min REAL,
    steal_percent_max REAL,
    steal_percent_sum REAL,
    steal_percent_valid_count INTEGER,
    iowait_percent_min REAL,
    iowait_percent_max REAL,
    iowait_percent_sum REAL,
    iowait_percent_valid_count INTEGER,
    guest_percent_min REAL,
    guest_percent_max REAL,
    guest_percent_sum REAL,
    guest_percent_valid_count INTEGER,
    user_percent_min REAL,
    user_percent_max REAL,
    user_percent_sum REAL,
    user_percent_valid_count INTEGER,
    system_percent_min REAL,
    system_percent_max REAL,
    system_percent_sum REAL,
    system_percent_valid_count INTEGER,
    context_switches_per_sec_min REAL,
    context_switches_per_sec_max REAL,
    context_switches_per_sec_sum REAL,
    context_switches_per_sec_valid_count INTEGER,
    process_forks_per_sec_min REAL,
    process_forks_per_sec_max REAL,
    process_forks_per_sec_sum REAL,
    process_forks_per_sec_valid_count INTEGER,
    resolution                TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp                 INTEGER NOT NULL,
    usage_percent             REAL    NOT NULL,
    load_1m                   REAL    NOT NULL,
    load_5m                   REAL    NOT NULL,
    load_15m                  REAL    NOT NULL,
    steal_percent             REAL,
    iowait_percent            REAL,
    guest_percent             REAL,
    user_percent              REAL,
    system_percent            REAL,
    context_switches_per_sec  INTEGER,
    process_forks_per_sec     INTEGER,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp)
) WITHOUT ROWID;

CREATE TABLE metrics_cpu_cores (
    timestamp     INTEGER NOT NULL,
    core_index    INTEGER NOT NULL,
    usage_percent REAL    NOT NULL,
    freq_mhz      INTEGER NOT NULL,
    PRIMARY KEY (timestamp, core_index)
) WITHOUT ROWID;

CREATE TABLE metrics_memory (
    used_percent REAL,
    summary_version INTEGER,
    total_bytes_min REAL,
    total_bytes_max REAL,
    total_bytes_sum REAL,
    total_bytes_valid_count INTEGER,
    used_bytes_min REAL,
    used_bytes_max REAL,
    used_bytes_sum REAL,
    used_bytes_valid_count INTEGER,
    available_bytes_min REAL,
    available_bytes_max REAL,
    available_bytes_sum REAL,
    available_bytes_valid_count INTEGER,
    cached_bytes_min REAL,
    cached_bytes_max REAL,
    cached_bytes_sum REAL,
    cached_bytes_valid_count INTEGER,
    swap_used_bytes_min REAL,
    swap_used_bytes_max REAL,
    swap_used_bytes_sum REAL,
    swap_used_bytes_valid_count INTEGER,
    page_faults_minor_per_sec_min REAL,
    page_faults_minor_per_sec_max REAL,
    page_faults_minor_per_sec_sum REAL,
    page_faults_minor_per_sec_valid_count INTEGER,
    page_faults_major_per_sec_min REAL,
    page_faults_major_per_sec_max REAL,
    page_faults_major_per_sec_sum REAL,
    page_faults_major_per_sec_valid_count INTEGER,
    swap_in_pages_per_sec_min REAL,
    swap_in_pages_per_sec_max REAL,
    swap_in_pages_per_sec_sum REAL,
    swap_in_pages_per_sec_valid_count INTEGER,
    swap_out_pages_per_sec_min REAL,
    swap_out_pages_per_sec_max REAL,
    swap_out_pages_per_sec_sum REAL,
    swap_out_pages_per_sec_valid_count INTEGER,
    used_percent_min REAL,
    used_percent_max REAL,
    used_percent_sum REAL,
    used_percent_valid_count INTEGER,
    resolution                 TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp                  INTEGER NOT NULL,
    total_bytes                INTEGER NOT NULL,
    used_bytes                 INTEGER NOT NULL,
    available_bytes            INTEGER NOT NULL,
    cached_bytes               INTEGER NOT NULL,
    swap_used_bytes            INTEGER NOT NULL,
    page_faults_minor_per_sec  INTEGER,
    page_faults_major_per_sec  INTEGER,
    swap_in_pages_per_sec      INTEGER,
    swap_out_pages_per_sec     INTEGER,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp)
) WITHOUT ROWID;

CREATE TABLE metrics_disk (
    used_percent REAL,
    summary_version INTEGER,
    total_bytes_min REAL,
    total_bytes_max REAL,
    total_bytes_sum REAL,
    total_bytes_valid_count INTEGER,
    used_bytes_min REAL,
    used_bytes_max REAL,
    used_bytes_sum REAL,
    used_bytes_valid_count INTEGER,
    available_bytes_min REAL,
    available_bytes_max REAL,
    available_bytes_sum REAL,
    available_bytes_valid_count INTEGER,
    read_bytes_per_sec_min REAL,
    read_bytes_per_sec_max REAL,
    read_bytes_per_sec_sum REAL,
    read_bytes_per_sec_valid_count INTEGER,
    write_bytes_per_sec_min REAL,
    write_bytes_per_sec_max REAL,
    write_bytes_per_sec_sum REAL,
    write_bytes_per_sec_valid_count INTEGER,
    inode_used_percent_min REAL,
    inode_used_percent_max REAL,
    inode_used_percent_sum REAL,
    inode_used_percent_valid_count INTEGER,
    read_iops_min REAL,
    read_iops_max REAL,
    read_iops_sum REAL,
    read_iops_valid_count INTEGER,
    write_iops_min REAL,
    write_iops_max REAL,
    write_iops_sum REAL,
    write_iops_valid_count INTEGER,
    io_util_percent_min REAL,
    io_util_percent_max REAL,
    io_util_percent_sum REAL,
    io_util_percent_valid_count INTEGER,
    used_percent_min REAL,
    used_percent_max REAL,
    used_percent_sum REAL,
    used_percent_valid_count INTEGER,
    resolution          TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp           INTEGER NOT NULL,
    mount_point         TEXT    NOT NULL,
    total_bytes          INTEGER NOT NULL,
    used_bytes          INTEGER NOT NULL,
    available_bytes     INTEGER NOT NULL,
    read_bytes_per_sec  INTEGER NOT NULL DEFAULT 0,
    write_bytes_per_sec INTEGER NOT NULL DEFAULT 0,
    inode_used_percent  REAL,
    read_iops           INTEGER,
    write_iops          INTEGER,
    io_util_percent     REAL,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, mount_point)
) WITHOUT ROWID;

-- Latest-value-per-key index for the alert resolver: `WHERE resolution=?
-- GROUP BY mount_point` picking MAX(timestamp) per mount. Without a
-- (resolution, key, timestamp) index the group-wise max forces a full
-- raw-partition scan into a temp-b-tree sorter every eval tick (the
-- dominant CPU + allocation cost profiling surfaced).
CREATE INDEX idx_metrics_disk_latest ON metrics_disk(resolution, mount_point, timestamp);

CREATE TABLE metrics_network (
    summary_version INTEGER,
    rx_bytes_per_sec_min REAL,
    rx_bytes_per_sec_max REAL,
    rx_bytes_per_sec_sum REAL,
    rx_bytes_per_sec_valid_count INTEGER,
    tx_bytes_per_sec_min REAL,
    tx_bytes_per_sec_max REAL,
    tx_bytes_per_sec_sum REAL,
    tx_bytes_per_sec_valid_count INTEGER,
    rx_packets_per_sec_min REAL,
    rx_packets_per_sec_max REAL,
    rx_packets_per_sec_sum REAL,
    rx_packets_per_sec_valid_count INTEGER,
    tx_packets_per_sec_min REAL,
    tx_packets_per_sec_max REAL,
    tx_packets_per_sec_sum REAL,
    tx_packets_per_sec_valid_count INTEGER,
    errors_in_per_sec_min REAL,
    errors_in_per_sec_max REAL,
    errors_in_per_sec_sum REAL,
    errors_in_per_sec_valid_count INTEGER,
    errors_out_per_sec_min REAL,
    errors_out_per_sec_max REAL,
    errors_out_per_sec_sum REAL,
    errors_out_per_sec_valid_count INTEGER,
    resolution         TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp          INTEGER NOT NULL,
    interface_name     TEXT    NOT NULL,
    rx_bytes_per_sec   INTEGER NOT NULL,
    tx_bytes_per_sec   INTEGER NOT NULL,
    rx_packets_per_sec INTEGER NOT NULL,
    tx_packets_per_sec INTEGER NOT NULL,
    errors_in_per_sec  INTEGER NOT NULL DEFAULT 0,
    errors_out_per_sec INTEGER NOT NULL DEFAULT 0,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, interface_name)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_network_latest ON metrics_network(resolution, interface_name, timestamp);

CREATE TABLE metrics_docker (
    resolution         TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp          INTEGER NOT NULL,
    container_id       TEXT    NOT NULL,
    cpu_percent        REAL    NOT NULL,
    memory_used_bytes  INTEGER NOT NULL,
    memory_limit_bytes INTEGER NOT NULL,
    network_rx_bytes   INTEGER NOT NULL,
    network_tx_bytes   INTEGER NOT NULL,
    block_read_bytes   INTEGER NOT NULL DEFAULT 0,
    block_write_bytes  INTEGER NOT NULL DEFAULT 0,
    pids               INTEGER NOT NULL DEFAULT 0,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, container_id)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_docker_latest ON metrics_docker(resolution, container_id, timestamp);

-- Name-grouped process series — the persistent, bounded complement of the
-- in-memory per-pid ring (state.process_history). The collector aggregates
-- the live snapshot by process name once a minute and stores only the top-K
-- groups by cpu and by memory (union), so cardinality is bounded by config,
-- not by the host's process table — the same trade prometheus'
-- process-exporter makes (group, never per-pid). Feeds the `process`
-- alert/history namespace: process.cpu_percent{name="clickhouse-server"}.
CREATE TABLE metrics_process (
    resolution     TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp      INTEGER NOT NULL,
    name           TEXT    NOT NULL,
    -- Live pids aggregated into this row (name group size at sample time).
    pid_count      INTEGER NOT NULL,
    cpu_percent    REAL    NOT NULL,
    memory_bytes   INTEGER NOT NULL,
    disk_read_bps  INTEGER NOT NULL DEFAULT 0,
    disk_write_bps INTEGER NOT NULL DEFAULT 0,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, name)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_process_latest ON metrics_process(resolution, name, timestamp);

CREATE TABLE metrics_components (
    resolution    TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp     INTEGER NOT NULL,
    label         TEXT    NOT NULL,
    temperature_c REAL,
    max_c         REAL,
    critical_c    REAL,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, label)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_components_latest ON metrics_components(resolution, label, timestamp);

CREATE TABLE metrics_pressure (
    resolution  TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp   INTEGER NOT NULL,
    resource    TEXT    NOT NULL CHECK (resource IN ('cpu','memory','io')),
    some_avg10  REAL    NOT NULL,
    some_avg60  REAL    NOT NULL,
    some_avg300 REAL    NOT NULL,
    full_avg10  REAL    NOT NULL,
    full_avg60  REAL    NOT NULL,
    full_avg300 REAL    NOT NULL,
    -- Raw samples behind this row. NULL at raw resolution (one sample).
    -- Rollup folds children by weighted mean; AVG-of-AVG is only correct
    -- when every child covered the same span, and chained tiers compound
    -- the error. Without this the weighting cannot be recovered later.
    sample_count INTEGER,
    PRIMARY KEY (resolution, timestamp, resource)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_pressure_latest ON metrics_pressure(resolution, resource, timestamp);

-- ─── METRICS — probes ───────────────────────────────────────────────────────
-- `labels` is a canonicalised JSON object (sorted keys, no whitespace).
-- Empty labels map to '{}' so the PK is well-defined.
CREATE TABLE metrics_probe (
    resolution  TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp   INTEGER NOT NULL,
    probe_name  TEXT    NOT NULL,
    metric_name TEXT    NOT NULL,
    labels      TEXT    NOT NULL DEFAULT '{}',
    value       REAL    NOT NULL,
    PRIMARY KEY (resolution, timestamp, probe_name, metric_name, labels)
) WITHOUT ROWID;

-- History reads: one probe's one metric over a time range, newest first.
CREATE INDEX idx_metrics_probe_lookup ON metrics_probe(probe_name, metric_name, timestamp DESC);
-- The evaluator's latest-per-stream read groups by (probe_name, labels) after
-- fixing resolution and metric_name, so those four have to lead in that order
-- for the group-wise max to come off the index instead of a temp b-tree.
CREATE INDEX idx_metrics_probe_latest
    ON metrics_probe(resolution, metric_name, probe_name, labels, timestamp);

-- ─── METRICS — SMART disk health ────────────────────────────────────────────
-- Populated by the smartctl-wrapping collector (collectors/smart.rs).
-- One row per (device, tick). Raw-only: SMART changes on the scale of
-- hours/days, so rollup resolutions would add rows without adding signal.
-- ATA-only columns are NULL on NVMe devices and vice versa.
CREATE TABLE metrics_smart (
    resolution              TEXT    NOT NULL REFERENCES resolutions(name),
    timestamp               INTEGER NOT NULL,
    device                  TEXT    NOT NULL,
    model                   TEXT,
    serial                  TEXT,
    -- Overall smartctl verdict (smart_status.passed). 1/0; NULL when the
    -- device did not report.
    health_passed           INTEGER,
    temperature_c           REAL,
    power_on_hours          INTEGER,
    power_cycles            INTEGER,
    -- ATA attributes (raw values): 5, 197, 198, 199.
    reallocated_sectors     INTEGER,
    pending_sectors         INTEGER,
    uncorrectable_sectors   INTEGER,
    udma_crc_errors         INTEGER,
    -- NVMe health log fields.
    percentage_used         INTEGER,
    available_spare_percent INTEGER,
    media_errors            INTEGER,
    PRIMARY KEY (resolution, timestamp, device)
) WITHOUT ROWID;

CREATE INDEX idx_metrics_smart_latest ON metrics_smart(resolution, device, timestamp);

-- ─── LOGS ───────────────────────────────────────────────────────────────────
CREATE TABLE logs (
    id        INTEGER PRIMARY KEY,
    timestamp INTEGER NOT NULL,
    level     INTEGER NOT NULL,
    source    TEXT    NOT NULL,
    target    TEXT    NOT NULL,
    message   TEXT    NOT NULL
);
-- The only reader filters `level <= ? AND timestamp BETWEEN ? AND ?` and
-- orders by timestamp, so the range on `timestamp` is the whole access path.
-- `source` is never a predicate anywhere and an open-ended `level` range
-- cannot lead an index the ORDER BY also has to serve.
CREATE INDEX idx_logs_ts     ON logs(timestamp DESC);

-- ─── PROBES ─────────────────────────────────────────────────────────────────
-- Source of truth = YAML manifest on disk. This table shadows it so the
-- scheduler can track enabled state and detect manifest drift via hash.
CREATE TABLE probe_definitions (
    name           TEXT PRIMARY KEY,
    enabled        INTEGER NOT NULL DEFAULT 0,
    schedule       TEXT NOT NULL,
    timeout_ms     INTEGER NOT NULL DEFAULT 30000,
    manifest_hash  TEXT NOT NULL,
    last_loaded_at INTEGER NOT NULL DEFAULT (unixepoch())
) WITHOUT ROWID;

-- Run-meta only: did the script execute cleanly?
-- exit_code = NULL  → killed by us on timeout
-- exit_code = 0     → success, metrics are in metrics_probe
-- exit_code != 0    → script failure; metrics may still exist if it emitted any
-- parse_ok = false  → runner read no well-formed JSON line (contract violation)
CREATE TABLE probe_runs (
    id         INTEGER PRIMARY KEY,
    probe_name TEXT    NOT NULL REFERENCES probe_definitions(name) ON DELETE CASCADE,
    timestamp  INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    exit_code  INTEGER,
    message    TEXT,
    parse_ok   INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX idx_probe_runs_name_ts ON probe_runs(probe_name, timestamp DESC);
CREATE INDEX idx_probe_runs_ts      ON probe_runs(timestamp DESC);

-- ─── HEARTBEATS ─────────────────────────────────────────────────────────────
-- Push-model dead-man's switches: an external job proves liveness by pinging
-- an anonymous capability URL (/ping/{slug}). The inverse of a probe — no
-- scheduler, no watchdog task. State (up/late/down/…) is a pure function of
-- the timestamps below, derived at read/eval time; see models/heartbeat.rs
-- for the anchor formula. Severity stays in alert_rules (heartbeat.up < 1).
CREATE TABLE heartbeat_checks (
    id               INTEGER PRIMARY KEY,
    name             TEXT    NOT NULL UNIQUE,
    description      TEXT,
    -- blake3 hex of the capability slug. The slug itself is returned once
    -- at create/rotate and never stored; high-entropy (128-bit), so a fast
    -- hash suffices — Argon2 here would just tax the ping hot path.
    slug_hash        TEXT    NOT NULL UNIQUE,
    period_secs      INTEGER NOT NULL,
    grace_secs       INTEGER NOT NULL,
    enabled          INTEGER NOT NULL DEFAULT 1,
    last_ping_at     INTEGER,
    -- `failed` is the explicit-failure latch: /fail (and nonzero exit
    -- codes) set it, the next success clears it. A write-order flag, not
    -- a timestamp comparison — epoch-second ties would misread rapid
    -- fail→recover sequences. last_fail_at is display metadata.
    failed           INTEGER NOT NULL DEFAULT 0,
    last_fail_at     INTEGER,
    -- Pause = "this silence is expected". Active while paused_at is set and
    -- (paused_until IS NULL — operator-indefinite — or now < paused_until).
    -- Expired pause columns are never cleared: a stale paused_until
    -- re-anchors the down-deadline so maintenance expiry grants one fresh
    -- period+grace instead of firing the instant the window lapses.
    -- pause_until_ping marks a bare service pause ("quiet until I ping
    -- again"); it is the only pause a success ping auto-resumes.
    paused_at        INTEGER,
    paused_until     INTEGER,
    pause_origin     TEXT CHECK (pause_origin IN ('operator','service')),
    pause_reason     TEXT,
    pause_until_ping INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at       INTEGER NOT NULL DEFAULT (unixepoch())
);

-- One row per accepted ping-family request; the check's timeline.
-- `body` is captured only for fail/nonzero-exit pings, truncated server-side.
CREATE TABLE heartbeat_pings (
    id          INTEGER PRIMARY KEY,
    check_id    INTEGER NOT NULL REFERENCES heartbeat_checks(id) ON DELETE CASCADE,
    received_at INTEGER NOT NULL,
    kind        TEXT    NOT NULL CHECK (kind IN ('success','fail','pause','resume')),
    exit_code   INTEGER,
    source_ip   TEXT,
    user_agent  TEXT,
    body        TEXT
);
CREATE INDEX idx_heartbeat_pings_check ON heartbeat_pings(check_id, received_at DESC);
CREATE INDEX idx_heartbeat_pings_ts    ON heartbeat_pings(received_at DESC);

-- ─── ALERT ENGINE ───────────────────────────────────────────────────────────
-- Expression syntax: <metric_ref> <comparator> <number>
--   metric_ref = ns "." field [ "{" k="v",... "}" ]
-- Examples:
--   cpu.usage_percent > 80
--   disk.used_bytes{mount_point="/"} > 1073741824
--   probe.free_pct{probe_name="disk-free-root"} < 10
CREATE TABLE alert_rules (
    id                 INTEGER PRIMARY KEY,
    name               TEXT    NOT NULL,
    description        TEXT,
    enabled            INTEGER NOT NULL DEFAULT 1,
    expression         TEXT    NOT NULL,
    severity           TEXT    NOT NULL CHECK (severity IN ('warn','crit')),
    for_duration_secs  INTEGER NOT NULL DEFAULT 30,
    eval_interval_secs INTEGER NOT NULL DEFAULT 10
                         CHECK (eval_interval_secs >= 3 AND eval_interval_secs <= 3600),
    cooldown_secs      INTEGER NOT NULL DEFAULT 900,
    -- Unix epoch seconds; NULL = not silenced. Evaluator gates Fired
    -- notifications when `now < silenced_until`; state transitions and
    -- event history continue regardless. Resolved notifications are NOT
    -- silenced — recovery is always delivered.
    silenced_until     INTEGER,
    created_at         INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at         INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX idx_alert_rules_enabled ON alert_rules(enabled);

-- One row per (rule, label_set). A label-less rule produces one row keyed by
-- label_set='{}'. A rule on a multi-target metric (e.g. per-disk) produces one
-- row per distinct label set — each target's lifecycle is independent.
-- Lifecycle: ok → pending (for_duration not elapsed) → firing → ok
CREATE TABLE alert_state (
    rule_id          INTEGER NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
    label_set        TEXT    NOT NULL DEFAULT '{}',
    state            TEXT    NOT NULL CHECK (state IN ('ok','pending','firing')),
    state_since      INTEGER NOT NULL DEFAULT (unixepoch()),
    last_value       REAL,
    last_eval_at     INTEGER NOT NULL DEFAULT (unixepoch()),
    last_notified_at INTEGER,
    PRIMARY KEY (rule_id, label_set)
) WITHOUT ROWID;

CREATE INDEX idx_alert_state_state ON alert_state(state);

-- Append-only audit log of every state transition.
-- `notified` is false on cooldown-suppressed fires (still recorded for audit).
CREATE TABLE alert_events (
    id           INTEGER PRIMARY KEY,
    -- The record outlives the rule, the same way an incident capture does:
    -- cascading turned an append-only audit log into one that could be erased
    -- by deleting the rule it audits, taking with it the evidence that the rule
    -- ever fired. The name is denormalized so a row still says what it was
    -- about once the join has nothing to reach.
    rule_id      INTEGER REFERENCES alert_rules(id) ON DELETE SET NULL,
    rule_name    TEXT    NOT NULL,
    label_set    TEXT    NOT NULL DEFAULT '{}',
    event_type   TEXT    NOT NULL CHECK (event_type IN ('fired','resolved')),
    severity     TEXT    NOT NULL CHECK (severity IN ('warn','crit')),
    occurred_at  INTEGER NOT NULL DEFAULT (unixepoch()),
    metric_value REAL,
    notified     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_alert_events_rule ON alert_events(rule_id, occurred_at DESC);
CREATE INDEX idx_alert_events_ts   ON alert_events(occurred_at DESC);

-- ─── ALERT ACTIONS ──────────────────────────────────────────────────────────
-- The other end of the alert fanout: a notification tells a human, an action
-- does something about it. Bindings hang off a rule, not off a probe — the
-- lifecycle (for_duration debounce, cooldown, silence, per-label_set state)
-- already lives in `alert_rules` + `alert_state`, and re-deriving "is this
-- really broken yet" in a second place would be the same logic, worse.
--
-- Two kinds of thing can be run:
--   * `script`    — an operator-authored file in the actions directory, run
--                   by the probe runner (argv only, no shell, timeout,
--                   optional privilege drop). `action_target` = manifest name.
--   * `service` / `container` — the built-in catalog, routed to the same
--                   ServiceManager / docker calls the REST API uses, so the
--                   permission and audit story is identical to an operator
--                   pressing the button. `action_target` = unit / container,
--                   `action_verb` = which button.
--
-- Nothing here executes on its own authority. `mode` decides:
--   * `manual` (default) — the transition drafts an `action_runs` row in
--                   `pending` and pages an operator; it runs only when
--                   someone confirms it, and expires unconfirmed.
--   * `auto`    — runs immediately, under every guardrail below.
--   * `dry_run` — records what would have run and stops. For building trust
--                   in a binding before arming it.
CREATE TABLE alert_actions (
    id            INTEGER PRIMARY KEY,
    rule_id       INTEGER NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
    action_kind   TEXT    NOT NULL CHECK (action_kind IN ('script','service','container')),
    action_target TEXT    NOT NULL,
    -- NULL for scripts (the script *is* the verb); required for the catalog.
    action_verb   TEXT,
    on_event      TEXT    NOT NULL DEFAULT 'fired'
                    CHECK (on_event IN ('fired','resolved','both')),
    mode          TEXT    NOT NULL DEFAULT 'manual'
                    CHECK (mode IN ('manual','auto','dry_run')),
    enabled       INTEGER NOT NULL DEFAULT 1,

    -- Guardrails. Deliberately per-binding rather than global: "restart the
    -- worker" and "page the on-call script" do not deserve the same leash.
    -- Minimum spacing between runs of this binding for the same label_set.
    -- Independent of the rule's notification cooldown — how often you want to
    -- hear about something and how often you want to act on it are different
    -- questions.
    cooldown_secs     INTEGER NOT NULL DEFAULT 300 CHECK (cooldown_secs >= 0),
    -- Ceiling across all label_sets, counted over a trailing hour. The stop
    -- against a flapping rule turning into a restart loop.
    max_runs_per_hour INTEGER NOT NULL DEFAULT 3 CHECK (max_runs_per_hour >= 1),
    -- Circuit breaker: after this many consecutive failed runs the binding
    -- disables itself and says so. An automation that cannot fix the problem
    -- and will not stop trying is a second incident on top of the first.
    failure_limit     INTEGER NOT NULL DEFAULT 3 CHECK (failure_limit >= 1),
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    -- Set when the breaker (or any other automatic path) flipped `enabled`
    -- off, so the UI can distinguish "operator turned this off" from "this
    -- turned itself off, here's why". Cleared on re-enable.
    disabled_reason   TEXT,

    created_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at    INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX idx_alert_actions_rule ON alert_actions(rule_id, enabled);

-- Append-only ledger of every action the engine drafted, ran, refused or
-- skipped. Also the pending queue: a `manual` binding's proposal lives here
-- in `pending` until an operator confirms it, dismisses it, or it expires.
-- Denormalized like `alert_events` — a row still says what it was about
-- after its binding or rule is deleted.
CREATE TABLE action_runs (
    id            INTEGER PRIMARY KEY,
    action_id     INTEGER REFERENCES alert_actions(id) ON DELETE SET NULL,
    rule_id       INTEGER REFERENCES alert_rules(id) ON DELETE SET NULL,
    rule_name     TEXT    NOT NULL,
    label_set     TEXT    NOT NULL DEFAULT '{}',
    action_kind   TEXT    NOT NULL,
    action_target TEXT    NOT NULL,
    action_verb   TEXT,
    -- Which transition drafted this. `manual` = an operator ran the binding
    -- from the API with no transition behind it (the "test this" path).
    trigger_event TEXT    NOT NULL CHECK (trigger_event IN ('fired','resolved','manual')),
    -- How it came to run, once it did: unattended, or a confirmed proposal.
    origin        TEXT    NOT NULL CHECK (origin IN ('auto','confirmed','dry_run')),
    -- Device that confirmed (or directly requested) the run; NULL for auto.
    requested_by  TEXT,
    status        TEXT    NOT NULL
                    CHECK (status IN ('pending','running','succeeded','failed',
                                      'skipped','expired','dismissed')),
    -- Only set on `pending` rows: past this the proposal is no longer
    -- offered. A remediation confirmed an hour after the fact is acting on
    -- a host that has moved on.
    expires_at    INTEGER,
    started_at    INTEGER,
    finished_at   INTEGER,
    duration_ms   INTEGER,
    exit_code     INTEGER,
    -- One-line outcome for the timeline; `output_tail` is the bounded tail of
    -- stdout/stderr, same treatment probe output gets.
    message       TEXT,
    output_tail   TEXT,
    created_at    INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX idx_action_runs_created ON action_runs(created_at DESC);
CREATE INDEX idx_action_runs_status  ON action_runs(status, created_at DESC);
-- Serves both the cooldown probe and the single-flight check, which are the
-- only queries on the transition hot path.
CREATE INDEX idx_action_runs_binding ON action_runs(action_id, label_set, created_at DESC);

-- ─── INCIDENTS ──────────────────────────────────────────────────────────────
-- A bounded record of observed rule evaluation, with a frozen trigger definition.
-- Missing data, rule changes and recording deadlines are interruptions, never
-- proof of recovery. Notification cooldown does not discard a new violation.
CREATE TABLE incidents (
    id            INTEGER PRIMARY KEY,
    opened_at     INTEGER NOT NULL DEFAULT (unixepoch()),
    -- NULL while the episode is live. Retention never reaps an open one.
    closed_at     INTEGER,
    close_reason  TEXT CHECK (close_reason IN ('resolved','expired','daemon_restart','completed','data_gap','rule_removed','rule_disabled','rule_changed')),
    trigger_kind  TEXT    NOT NULL CHECK (trigger_kind IN ('alert','manual')),
    category      TEXT    NOT NULL DEFAULT 'resource'
                    CHECK (category IN ('resource','availability','security','custom')),
    -- Alert-driven episodes; NULL on manual ones. Rule deletion keeps the
    -- episode (the record outlives the rule) but drops the join.
    rule_id       INTEGER REFERENCES alert_rules(id) ON DELETE SET NULL,
    rule_name     TEXT,
    label_set     TEXT,
    -- The value at onset, and the worst seen while the episode was open. The
    -- pair is the headline an operator reads first: "crossed at 81, peaked
    -- at 99" says more than either number alone.
    recovery_started_at INTEGER,
    violation_count INTEGER NOT NULL DEFAULT 0 CHECK (violation_count >= 0),
    confirmation_count INTEGER NOT NULL DEFAULT 0 CHECK (confirmation_count >= 0),
    trigger_context TEXT,
    trigger_value REAL,
    worst_value    REAL,
    -- Manual episodes; the caller's stated reason.
    reason        TEXT
);
CREATE INDEX idx_incidents_ts   ON incidents(opened_at DESC);
CREATE INDEX idx_incidents_rule ON incidents(rule_id, opened_at DESC);
-- Every alert transition asks "is an episode already open for this key", so
-- the lookup is on the hot path of rule evaluation. Partial, because only the
-- open rows are ever searched and they are a vanishing fraction of the table.
CREATE UNIQUE INDEX idx_incidents_open ON incidents(rule_id, label_set) WHERE closed_at IS NULL;

-- One captured moment within an episode. `kind` says why this moment was
-- worth freezing, which is the whole point of the redesign: `peak` and
-- `resolution` are the frames the old two-photo shape could never take.
--
-- `payload` stays opaque JSON owned by `services::incidents` — the route and
-- repository layers carry the envelope and never parse the body, so the two
-- cannot drift apart.
CREATE TABLE incident_frames (
    incident_id INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    seq         INTEGER NOT NULL,
    kind        TEXT    NOT NULL
                  CHECK (kind IN ('onset','continuation','escalation','peak','checkpoint','recovery','relapse','resolution','cleared','interrupted','followup')),
    captured_at INTEGER NOT NULL,
    payload     TEXT    NOT NULL,
    PRIMARY KEY (incident_id, seq)
) WITHOUT ROWID;

-- ─── HOST EVENTS ────────────────────────────────────────────────────────────
-- The host's event ledger: discrete things that happened, as opposed to the
-- continuous metric series. Three sources:
--   system   — detected by the daemon (host boot, OOM kill, SMART health
--              transition, …)
--   operator — an authenticated client did something through the API
--              (service restart, process kill, alert silence, config change);
--              actor_* records which paired device pulled the trigger
--   agent    — reserved for actions the assistant executes directly
-- `kind` is an open vocabulary (boot, oom_kill, smart_health, service_action,
-- process_killed, …) — CHECK-constraining it would turn every new detector
-- into a schema change. `details` is small bounded JSON, shape per kind.
-- Alert fire/resolve and incident captures keep their own tables; the
-- GET /events endpoint unions all three into one timeline.
CREATE TABLE host_events (
    id              INTEGER PRIMARY KEY,
    created_at      INTEGER NOT NULL DEFAULT (unixepoch()),
    source          TEXT    NOT NULL CHECK (source IN ('system','operator','agent')),
    kind            TEXT    NOT NULL,
    severity        TEXT    NOT NULL DEFAULT 'info'
                      CHECK (severity IN ('info','warn','error')),
    message         TEXT    NOT NULL,
    actor_device_id TEXT,
    actor_name      TEXT,
    -- What the event is about, when it points at a concrete object:
    -- ('service','nginx'), ('process','1234'), ('disk','/dev/sda'), …
    ref_type        TEXT,
    ref_id          TEXT,
    details         TEXT
);
-- Only the timestamp range is sargable: `/events` filters kind and source
-- with `instr(?, ','||col||',')` against a wrapped CSV, which no index can
-- serve, so those are applied row-by-row over the range.
CREATE INDEX idx_host_events_ts ON host_events(created_at DESC);

-- ─── RUNTIME STATE ──────────────────────────────────────────────────────────
-- Tiny daemon-owned KV: cross-restart breadcrumbs that are neither config
-- nor metrics — last seen host boot time, the clean-shutdown marker, sweep
-- cursors. Values are strings; readers parse.
CREATE TABLE runtime_state (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) WITHOUT ROWID;

-- ─── NOTIFICATION CHANNELS ──────────────────────────────────────────────────
-- Credentials live in server config / env vars — never here.
-- `config` shape by type:
--   fcm:      {}   (targets come from devices.fcm_token)
--   telegram: {"chat_id": "-1001234..."}
--   ntfy:     {"server": "https://ntfy.sh", "topic": "my-alerts"}
--   webhook:  {"url": "https://hooks.example.com/..."}
-- Web Push is not a channel: it is built in, and each subscribed browser on
-- `devices` is its own opt-in.
-- `min_severity` NULL = all severities; 'warn' = warn+crit; 'crit' = crit only.
CREATE TABLE notification_channels (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL,
    type         TEXT    NOT NULL CHECK (type IN ('fcm', 'telegram', 'ntfy', 'webhook')),
    enabled      INTEGER NOT NULL DEFAULT 1,
    config       TEXT    NOT NULL DEFAULT '{}',
    min_severity TEXT    CHECK (min_severity IN ('warn', 'crit')),
    created_at   INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at   INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX idx_notification_channels_enabled ON notification_channels(enabled);

-- Snapshot totals exclude encapsulating tunnels to avoid counting traffic twice.
-- Shares network's rollup cursor and retention policy.
CREATE TABLE metrics_network_total (
    resolution TEXT NOT NULL REFERENCES resolutions(name),
    timestamp INTEGER NOT NULL,
    rx_bytes_per_sec INTEGER NOT NULL,
    tx_bytes_per_sec INTEGER NOT NULL,
    rx_packets_per_sec INTEGER NOT NULL,
    tx_packets_per_sec INTEGER NOT NULL,
    errors_in_per_sec INTEGER NOT NULL,
    errors_out_per_sec INTEGER NOT NULL,
    sample_count INTEGER,
    summary_version INTEGER,
    rx_bytes_per_sec_min REAL,
    rx_bytes_per_sec_max REAL,
    rx_bytes_per_sec_sum REAL,
    rx_bytes_per_sec_valid_count INTEGER,
    tx_bytes_per_sec_min REAL,
    tx_bytes_per_sec_max REAL,
    tx_bytes_per_sec_sum REAL,
    tx_bytes_per_sec_valid_count INTEGER,
    rx_packets_per_sec_min REAL,
    rx_packets_per_sec_max REAL,
    rx_packets_per_sec_sum REAL,
    rx_packets_per_sec_valid_count INTEGER,
    tx_packets_per_sec_min REAL,
    tx_packets_per_sec_max REAL,
    tx_packets_per_sec_sum REAL,
    tx_packets_per_sec_valid_count INTEGER,
    errors_in_per_sec_min REAL,
    errors_in_per_sec_max REAL,
    errors_in_per_sec_sum REAL,
    errors_in_per_sec_valid_count INTEGER,
    errors_out_per_sec_min REAL,
    errors_out_per_sec_max REAL,
    errors_out_per_sec_sum REAL,
    errors_out_per_sec_valid_count INTEGER,
    PRIMARY KEY (resolution, timestamp)
) WITHOUT ROWID;
