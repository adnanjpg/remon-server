//! REST DTOs for the time-series history endpoints.
//!
//! Every list endpoint echoes back the `resolution` it actually served so
//! the client can tell whether the server auto-downsampled or honoured an
//! explicit override. `points` are sorted by `timestamp` ascending.

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct MetricsRangeQuery {
    /// Relative window ending now: `30m`, `1h`, `24h`, `7d`, or raw seconds.
    /// Mutually exclusive with `start`/`end`.
    pub span: Option<String>,
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Optional override; otherwise auto-selected from the span.
    /// One of: "raw", "1m", "5m", "1h".
    pub resolution: Option<String>,
    /// Stored-row cap, default/max 5000. Automatic charts use max_points instead.
    pub limit: Option<u32>,
    /// Chart output budget per series (16..2000) for automatic cpu, memory, disk and network.
    pub max_points: Option<u32>,
}

// ===== CPU =====

#[derive(Debug, Serialize)]
pub struct CpuPoint {
    /// Zero for raw instants; otherwise [timestamp, timestamp + bucket_seconds).
    pub bucket_seconds: i64,
    /// NULL for legacy or mixed-version buckets; never inferred from old means.
    pub statistics:
        Option<std::collections::BTreeMap<String, crate::storage::repositories::GaugeStatistics>>,
    pub timestamp: i64,
    pub usage_percent: f64,
    pub load_1m: f64,
    pub load_5m: f64,
    pub load_15m: f64,
    /// Linux-only: hypervisor steal time as a percent of total CPU.
    /// Sustained >2-3% on a VPS is a credible signal of host throttling.
    /// `null` on Windows / macOS.
    pub steal_percent: Option<f64>,
    /// Linux-only: time the CPU was idle waiting for outstanding disk I/O.
    pub iowait_percent: Option<f64>,
    /// Linux-only: time the kernel ran a guest VM. Non-zero only when
    /// this host *is* a hypervisor.
    pub guest_percent: Option<f64>,
    /// Linux-only: user+nice CPU time as percent of total.
    pub user_percent: Option<f64>,
    /// Linux-only: kernel CPU time (system+irq+softirq) as percent of total.
    pub system_percent: Option<f64>,
    /// Linux-only: kernel-wide context switches per second.
    pub context_switches_per_sec: Option<i64>,
    /// Linux-only: process forks per second (clone() syscall rate).
    pub process_forks_per_sec: Option<i64>,
}

impl From<crate::storage::repositories::CpuHistoryRow> for CpuPoint {
    fn from(row: crate::storage::repositories::CpuHistoryRow) -> Self {
        Self {
            timestamp: row.timestamp,
            usage_percent: row.usage_percent,
            load_1m: row.load_1m,
            load_5m: row.load_5m,
            load_15m: row.load_15m,
            steal_percent: row.steal_percent,
            iowait_percent: row.iowait_percent,
            guest_percent: row.guest_percent,
            user_percent: row.user_percent,
            system_percent: row.system_percent,
            context_switches_per_sec: row.context_switches_per_sec,
            process_forks_per_sec: row.process_forks_per_sec,
            bucket_seconds: row.bucket_seconds,
            statistics: row.statistics,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CpuHistoryResponse {
    /// A single storage tier, or null when chart sources are mixed/unavailable.
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::storage::repositories::ChartMetadata>,
    pub points: Vec<CpuPoint>,
}

// ===== CPU cores (raw only) =====

#[derive(Debug, Serialize)]
pub struct CpuCorePoint {
    pub timestamp: i64,
    pub core_index: i64,
    pub usage_percent: f64,
    pub freq_mhz: i64,
}

#[derive(Debug, Serialize)]
pub struct CpuCoresHistoryResponse {
    pub resolution: String, // always "raw"
    pub points: Vec<CpuCorePoint>,
}

// ===== Memory =====

#[derive(Debug, Serialize)]
pub struct MemoryPoint {
    pub bucket_seconds: i64,
    pub statistics:
        Option<std::collections::BTreeMap<String, crate::storage::repositories::GaugeStatistics>>,
    pub used_percent: Option<f64>,

    pub timestamp: i64,
    pub total_bytes: i64,
    pub used_bytes: i64,
    pub available_bytes: i64,
    pub cached_bytes: i64,
    pub swap_used_bytes: i64,
    /// Linux-only: minor page faults per second (cold-page hits, no I/O).
    pub page_faults_minor_per_sec: Option<i64>,
    /// Linux-only: major page faults per second (required disk I/O — a
    /// sustained non-zero rate means the working set doesn't fit in RAM).
    pub page_faults_major_per_sec: Option<i64>,
    /// Linux-only: pages swapped IN from disk per second.
    /// Sustained > 0 = active thrashing.
    pub swap_in_pages_per_sec: Option<i64>,
    /// Linux-only: pages swapped OUT to disk per second.
    pub swap_out_pages_per_sec: Option<i64>,
}

impl From<crate::storage::repositories::MemoryHistoryRow> for MemoryPoint {
    fn from(row: crate::storage::repositories::MemoryHistoryRow) -> Self {
        Self {
            timestamp: row.timestamp,
            total_bytes: row.total_bytes,
            used_bytes: row.used_bytes,
            available_bytes: row.available_bytes,
            cached_bytes: row.cached_bytes,
            swap_used_bytes: row.swap_used_bytes,
            page_faults_minor_per_sec: row.page_faults_minor_per_sec,
            page_faults_major_per_sec: row.page_faults_major_per_sec,
            swap_in_pages_per_sec: row.swap_in_pages_per_sec,
            swap_out_pages_per_sec: row.swap_out_pages_per_sec,
            used_percent: row.used_percent,
            bucket_seconds: row.bucket_seconds,
            statistics: row.statistics,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MemoryHistoryResponse {
    /// A single storage tier, or null when chart sources are mixed/unavailable.
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::storage::repositories::ChartMetadata>,
    pub points: Vec<MemoryPoint>,
}

// ===== Disk =====

#[derive(Debug, Serialize)]
pub struct DiskPoint {
    pub bucket_seconds: i64,
    pub statistics:
        Option<std::collections::BTreeMap<String, crate::storage::repositories::GaugeStatistics>>,
    pub used_percent: Option<f64>,

    pub timestamp: i64,
    pub mount_point: String,
    pub total_bytes: i64,
    pub used_bytes: i64,
    pub available_bytes: i64,
    pub read_bytes_per_sec: i64,
    pub write_bytes_per_sec: i64,
    /// Linux-only (statvfs): 0..=100. A volume can run out of inodes long
    /// before bytes when there are millions of small files.
    pub inode_used_percent: Option<f64>,
    /// Linux-only (/proc/diskstats): read I/O operations per second.
    pub read_iops: Option<i64>,
    /// Linux-only (/proc/diskstats): write I/O operations per second.
    pub write_iops: Option<i64>,
    /// Linux-only (/proc/diskstats): percent of wall-clock time the device had I/O in flight.
    pub io_util_percent: Option<f64>,
}

impl From<crate::storage::repositories::DiskHistoryRow> for DiskPoint {
    fn from(row: crate::storage::repositories::DiskHistoryRow) -> Self {
        Self {
            timestamp: row.timestamp,
            mount_point: row.mount_point,
            total_bytes: row.total_bytes,
            used_bytes: row.used_bytes,
            available_bytes: row.available_bytes,
            read_bytes_per_sec: row.read_bytes_per_sec,
            write_bytes_per_sec: row.write_bytes_per_sec,
            inode_used_percent: row.inode_used_percent,
            read_iops: row.read_iops,
            write_iops: row.write_iops,
            io_util_percent: row.io_util_percent,
            used_percent: row.used_percent,
            bucket_seconds: row.bucket_seconds,
            statistics: row.statistics,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct DiskHistoryResponse {
    /// A single storage tier, or null when chart sources are mixed/unavailable.
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::storage::repositories::ChartMetadata>,
    pub points: Vec<DiskPoint>,
}

// ===== Network =====

#[derive(Debug, Serialize)]
pub struct NetworkPoint {
    pub bucket_seconds: i64,
    pub statistics:
        Option<std::collections::BTreeMap<String, crate::storage::repositories::GaugeStatistics>>,

    pub timestamp: i64,
    pub interface_name: String,
    pub rx_bytes_per_sec: i64,
    pub tx_bytes_per_sec: i64,
    pub rx_packets_per_sec: i64,
    pub tx_packets_per_sec: i64,
    /// Frames the NIC dropped or rejected on receive / transmit, per second.
    /// Sustained non-zero usually = bad cable, MTU mismatch, driver bug.
    pub errors_in_per_sec: i64,
    pub errors_out_per_sec: i64,
}

impl From<crate::storage::repositories::NetworkHistoryRow> for NetworkPoint {
    fn from(row: crate::storage::repositories::NetworkHistoryRow) -> Self {
        Self {
            timestamp: row.timestamp,
            interface_name: row.interface_name,
            rx_bytes_per_sec: row.rx_bytes_per_sec,
            tx_bytes_per_sec: row.tx_bytes_per_sec,
            rx_packets_per_sec: row.rx_packets_per_sec,
            tx_packets_per_sec: row.tx_packets_per_sec,
            errors_in_per_sec: row.errors_in_per_sec,
            errors_out_per_sec: row.errors_out_per_sec,
            bucket_seconds: row.bucket_seconds,
            statistics: row.statistics,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct NetworkHistoryResponse {
    /// Simultaneous non-tunnel interface totals, with their own rollup state.
    pub totals: Vec<NetworkPoint>,
    /// A single storage tier, or null when chart sources are mixed/unavailable.
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::storage::repositories::ChartMetadata>,
    pub points: Vec<NetworkPoint>,
}

#[derive(Debug, Serialize)]
pub struct NetworkUsageInterface {
    pub name: String,
    pub rx_bytes: i64,
    pub tx_bytes: i64,
    /// An encapsulating tunnel: the same payload crosses a physical NIC on its
    /// way out, so counting both reports roughly double the traffic the host
    /// actually moved. Listed, but left out of the totals.
    pub is_tunnel: bool,
}

/// Bytes moved over a window, integrated from the stored rates.
#[derive(Debug, Serialize)]
pub struct NetworkUsageResponse {
    pub start: i64,
    pub end: i64,
    /// Bucket size the sum was taken at; a longer window integrates coarser rows.
    pub resolution: String,
    /// Non-tunnel interfaces only — see `NetworkUsageInterface::is_tunnel`.
    pub total_rx_bytes: i64,
    pub total_tx_bytes: i64,
    /// Share of the window that actually holds samples, 0.0..=1.0. Below 1.0 the
    /// daemon was down or the rows aged out, and the totals are a floor rather
    /// than the whole truth — a distinction anyone reading this against a
    /// bandwidth quota needs to see.
    pub coverage: f64,
    pub interfaces: Vec<NetworkUsageInterface>,
}

#[derive(Debug, Serialize)]
pub struct DiskForecastMount {
    pub mount_point: String,
    pub used_bytes: i64,
    pub total_bytes: i64,
    /// `filling` | `draining` | `stable` | `unclear`. `unclear` is the honest
    /// answer for a volume whose drift is smaller than its own churn, and it is
    /// a normal outcome rather than an error — a date drawn through that noise
    /// would be wrong often enough to make every other date untrustworthy.
    pub verdict: String,
    /// Signed: negative while space is being freed.
    pub bytes_per_day: i64,
    /// Only present on `filling`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_until_full: Option<f64>,
    /// Interquartile spread of the same estimate, not a confidence interval:
    /// `low` is the steeper quartile and so the nearer day. `high` is absent
    /// when the slower quartile is not filling at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_until_full_low: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_until_full_high: Option<f64>,
    /// Samples the fit actually ran on, after thinning.
    pub points: usize,
}

/// When each volume runs out, for the volumes where that can be said.
#[derive(Debug, Serialize)]
pub struct DiskForecastResponse {
    /// Span the trends were fitted over.
    pub start: i64,
    pub end: i64,
    pub resolution: String,
    /// Fills further out than this are reported as `stable` rather than dated.
    pub horizon_days: f64,
    pub mounts: Vec<DiskForecastMount>,
}

// ===== Baselines =====

#[derive(Debug, Deserialize)]
pub struct BaselineQuery {
    pub namespace: String,
    pub field: String,
    /// Required for `disk`, whose baselines are learned per volume.
    pub mount_point: Option<String>,
    /// Relative window ending now. Mutually exclusive with `start`/`end`.
    /// Default `24h`, at most `31d`.
    pub span: Option<String>,
    pub start: Option<i64>,
    pub end: Option<i64>,
}

/// The expected range over `[ts, ts + step_seconds)`.
#[derive(Debug, Serialize)]
pub struct BaselinePoint {
    pub ts: i64,
    pub median: f64,
    pub low: f64,
    pub high: f64,
}

/// What is normal for one host series, across the requested window. Too
/// little history is an answer, not an error: `learning`, no points, and
/// when to expect them.
#[derive(Debug, Serialize)]
pub struct BaselineResponse {
    pub namespace: String,
    pub field: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_point: Option<String>,
    pub start: i64,
    pub end: i64,
    /// `daily` | `recent` | `learning`.
    pub level: &'static str,
    /// 5-minute buckets the profile was fitted from.
    pub samples: usize,
    /// When the next level is expected. Absent at `daily`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<i64>,
    /// When the profiles were last refitted; null until the first refit.
    pub fitted_at: Option<i64>,
    pub step_seconds: i64,
    pub points: Vec<BaselinePoint>,
}

// ===== Docker containers =====

#[derive(Debug, Serialize)]
pub struct DockerPoint {
    pub timestamp: i64,
    pub cpu_percent: f64,
    pub memory_used_bytes: i64,
    /// 0 when the container has no memory limit.
    pub memory_limit_bytes: i64,
    /// Byte counters below are cumulative since the container started.
    pub network_rx_bytes: i64,
    pub network_tx_bytes: i64,
    pub block_read_bytes: i64,
    pub block_write_bytes: i64,
    pub pids: i64,
}

#[derive(Debug, Serialize)]
pub struct DockerHistoryResponse {
    pub resolution: String,
    pub points: Vec<DockerPoint>,
}

// ===== Pressure (PSI) =====

#[derive(Debug, Serialize)]
pub struct PressurePoint {
    pub timestamp: i64,
    pub some_avg10: f64,
    pub some_avg60: f64,
    pub some_avg300: f64,
    pub full_avg10: f64,
    pub full_avg60: f64,
    pub full_avg300: f64,
}

#[derive(Debug, Serialize)]
pub struct PressureHistoryResponse {
    pub resolution: String,
    /// Echoes the path-param resource: `"cpu" | "memory" | "io"`.
    pub resource: String,
    pub points: Vec<PressurePoint>,
}

// ===== Components (hardware sensors) =====

#[derive(Debug, Serialize)]
pub struct ComponentPoint {
    pub timestamp: i64,
    pub label: String,
    pub temperature_c: Option<f64>,
    pub max_c: Option<f64>,
    pub critical_c: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct ComponentsHistoryResponse {
    pub resolution: String,
    pub points: Vec<ComponentPoint>,
}

// ===== Batch =====

/// Query for `GET /metrics/batch`. Collapses N per-resource requests into
/// one — saves cellular radio wake-ups and JWT/envelope overhead.
#[derive(Debug, Deserialize)]
pub struct BatchMetricsQuery {
    /// Comma-separated, e.g. `cpu,memory,disk`. Whitelist enforced.
    pub resources: String,
    /// Relative window: `30m`, `1h`, `24h`, `7d`, or raw seconds.
    /// Mutually exclusive with `start`/`end`.
    pub span: Option<String>,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub resolution: Option<String>,
    pub limit: Option<u32>,
    /// Chart output budget per series (16..2000) for automatic cpu, memory, disk and network.
    pub max_points: Option<u32>,
}

/// Tagged on `resource` so new variants (probe, pressure) stay additive.
#[derive(Debug, Serialize)]
#[serde(tag = "resource", rename_all = "snake_case")]
pub enum BatchSeries {
    Cpu {
        #[serde(skip_serializing_if = "Option::is_none")]
        chart: Option<crate::storage::repositories::ChartMetadata>,
        points: Vec<CpuPoint>,
    },
    CpuCores {
        points: Vec<CpuCorePoint>,
    },
    Memory {
        #[serde(skip_serializing_if = "Option::is_none")]
        chart: Option<crate::storage::repositories::ChartMetadata>,
        points: Vec<MemoryPoint>,
    },
    Disk {
        #[serde(skip_serializing_if = "Option::is_none")]
        chart: Option<crate::storage::repositories::ChartMetadata>,
        points: Vec<DiskPoint>,
    },
    Network {
        #[serde(skip_serializing_if = "Option::is_none")]
        chart: Option<crate::storage::repositories::ChartMetadata>,
        points: Vec<NetworkPoint>,
        totals: Vec<NetworkPoint>,
    },
    Components {
        points: Vec<ComponentPoint>,
    },
}

#[derive(Debug, Serialize)]
pub struct BatchMetricsResponse {
    pub start: i64,
    pub end: i64,
    /// Default storage resolution for series without their own chart metadata.
    pub resolution: String,
    pub series: Vec<BatchSeries>,
}
