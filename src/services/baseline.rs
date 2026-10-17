//! Learned normal ranges for the host gauges: what this machine usually does
//! at this time of day, so a chart can shade it and a value outside it stands
//! out.
//!
//! Nothing here is a model to train or to take on faith. Every band is a median
//! and a scaled MAD over the 5-minute rollup means, and every one reads back as
//! a sentence: "around this hour this host's CPU is 12–24%", "at 02:00 its disk
//! reads always jump".
//!
//! # Two windows, one band
//!
//! - **Near**: the last 7 days, within ±2 hours of the time of day. It follows a
//!   deploy that moves the level within days, and keeps a business-hours host's
//!   night apart from its afternoon.
//! - **Slot**: the same 5-minute slot of the day over the last 28 days. A cron
//!   job owns its slot here and only here. A slot an hour wide, or a quarter
//!   hour, dilutes a five-minute job until it falls outside its own band every
//!   night.
//!
//! The band is the union of the two. It was chosen by replaying two months of a
//! real host's rollups, each day's profile fitted from the days before it. An
//! hour-of-week profile with a p10–p90 band left 25–60% of ordinary points
//! outside, and its four-week memory showed every deploy as an anomaly for
//! weeks. This one left about 1% of CPU and load outside, and every night of the
//! 02:00 job inside. There is no weekly profile: that host had no weekly rhythm
//! to learn, and four samples per slot do not make a median.
//!
//! Memory is deliberately absent. Its level drifts over weeks rather than
//! repeating, and no band follows a trend. Capacity, temperature and drive
//! health stay on fixed thresholds and forecasts.
//!
//! Profiles are refitted hourly in the background and kept in memory. A refit
//! reads a few thousand rows per series and costs milliseconds, so a restart
//! simply fits again instead of persisting anything.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::TimeZone;
use log::{debug, info, warn};
use sqlx::{Row, SqlitePool};

use crate::services::forecast::median_sorted;
use crate::services::system::is_hidden_mount;
use crate::state::AppState;

/// One slot is one bucket of the 5-minute tier the profiles learn from.
pub const SLOT_SECS: i64 = 300;
const DAY_SECS: i64 = 86_400;
const SLOTS: usize = (DAY_SECS / SLOT_SECS) as usize;

/// Days the near window spans. Long enough to hold a weekend, short enough
/// that a level a deploy moved is the new normal within half of it.
const NEAR_DAYS: i64 = 7;
/// Slots either side of the time of day the near window draws from (2 hours).
const NEAR_REACH: usize = 24;
/// Days the per-slot window spans: 28 samples of every 5-minute slot.
const SLOT_DAYS: i64 = 28;
/// A slot needs a week of its own samples before it speaks for itself.
const SLOT_MIN_SAMPLES: usize = 7;
/// A near window thinner than this (the host was down at that hour) borrows
/// the whole week instead.
const NEAR_MIN_SAMPLES: usize = 24;
/// A day of 5-minute buckets. Below it nothing is drawn.
const RECENT_MIN_SAMPLES: usize = SLOTS;
/// A week of 5-minute buckets. From here every slot has a history of its own.
const DAILY_MIN_SAMPLES: usize = 7 * SLOTS;

/// Robust sigmas either side of the median: the usual "clearly not chance"
/// line, and the one the forecast holds a trend to as well.
const K: f64 = 3.0;
/// Rescales a MAD to the sigma of a normal distribution.
const MAD_TO_SIGMA: f64 = 1.4826;
/// Sigma never drops below this share of the median, so a steady series does
/// not get a band a hair wide that every reading leaves.
const RELATIVE_FLOOR: f64 = 0.02;

const REFIT_EVERY: Duration = Duration::from_secs(3600);
/// Volumes profiled at most. A host can mount far more than is worth learning.
const MAX_VOLUMES: usize = 16;
/// Points per response: a week at full 5-minute detail.
pub const MAX_POINTS: i64 = 2016;

/// One series a baseline is learned for.
#[derive(Debug)]
pub struct Series {
    pub namespace: &'static str,
    pub field: &'static str,
    table: &'static str,
    /// The table's natural key, for the keyed namespaces.
    pub key: Option<&'static str>,
    /// Smallest sigma worth drawing, in the field's own unit. A series that
    /// barely moves would otherwise get a zero-width band.
    floor: f64,
    /// Hard ceiling of the quantity, so a band never claims a value the field
    /// cannot take.
    ceiling: Option<f64>,
}

/// Grouped by table: one read serves every series of a table.
const SERIES: &[Series] = &[
    Series {
        namespace: "cpu",
        field: "usage_percent",
        table: "metrics_cpu",
        key: None,
        floor: 1.0,
        ceiling: Some(100.0),
    },
    Series {
        namespace: "cpu",
        field: "load_1m",
        table: "metrics_cpu",
        key: None,
        floor: 0.05,
        ceiling: None,
    },
    Series {
        namespace: "network_total",
        field: "rx_bytes_per_sec",
        table: "metrics_network_total",
        key: None,
        floor: 1024.0,
        ceiling: None,
    },
    Series {
        namespace: "network_total",
        field: "tx_bytes_per_sec",
        table: "metrics_network_total",
        key: None,
        floor: 1024.0,
        ceiling: None,
    },
    Series {
        namespace: "disk",
        field: "read_bytes_per_sec",
        table: "metrics_disk",
        key: Some("mount_point"),
        floor: 4096.0,
        ceiling: None,
    },
    Series {
        namespace: "disk",
        field: "write_bytes_per_sec",
        table: "metrics_disk",
        key: Some("mount_point"),
        floor: 4096.0,
        ceiling: None,
    },
];

/// The series `namespace.field` names, or why it has no baseline.
pub fn series(namespace: &str, field: &str) -> Result<&'static Series, String> {
    if let Some(s) = SERIES
        .iter()
        .find(|s| s.namespace == namespace && s.field == field)
    {
        return Ok(s);
    }
    let why = match (namespace, field) {
        ("memory", _) => {
            Some("memory drifts over weeks rather than repeating, so a band would only trail it")
        }
        (
            "disk",
            "total_bytes" | "used_bytes" | "available_bytes" | "used_percent"
            | "inode_used_percent",
        ) => Some("capacity is judged against a fixed threshold or /metrics/disk/forecast"),
        ("components" | "smart", _) => {
            Some("temperature and drive health are judged against fixed thresholds")
        }
        _ => None,
    };
    let known: Vec<String> = SERIES
        .iter()
        .map(|s| format!("{}.{}", s.namespace, s.field))
        .collect();
    Err(match why {
        Some(why) => format!(
            "no baseline for {namespace}.{field}: {why}; baselines: {}",
            known.join(", ")
        ),
        None => format!(
            "no baseline for {namespace}.{field}; baselines: {}",
            known.join(", ")
        ),
    })
}

/// Expected range of one series at one time of day.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub median: f64,
    pub low: f64,
    pub high: f64,
}

/// Median and robust sigma of one window.
#[derive(Debug, Clone, Copy)]
struct Spread {
    median: f64,
    sigma: f64,
}

impl Series {
    /// Sorts `values`. `None` when there are none.
    fn spread(&self, values: &mut [f64]) -> Option<Spread> {
        if values.is_empty() {
            return None;
        }
        values.sort_unstable_by(f64::total_cmp);
        let median = median_sorted(values);
        let mut dev: Vec<f64> = values.iter().map(|v| (v - median).abs()).collect();
        dev.sort_unstable_by(f64::total_cmp);
        let sigma = (MAD_TO_SIGMA * median_sorted(&dev))
            .max(self.floor)
            .max(RELATIVE_FLOOR * median.abs());
        Some(Spread { median, sigma })
    }

    fn band(&self, s: Spread) -> Band {
        let high = s.median + K * s.sigma;
        Band {
            median: s.median,
            // Every series here is a rate or a share, never negative.
            low: (s.median - K * s.sigma).max(0.0),
            high: self.ceiling.map_or(high, |c| high.min(c)),
        }
    }
}

/// How much history a profile stands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// A week or more: every slot of the day has its own history.
    Daily,
    /// At least a day: the near window alone, with fewer days behind it.
    Recent,
    /// Less than a day. Nothing is drawn.
    Learning,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Daily => "daily",
            Level::Recent => "recent",
            Level::Learning => "learning",
        }
    }
}

/// A fitted series: one band per 5-minute slot of the local day.
#[derive(Debug, Clone)]
pub struct Profile {
    pub level: Level,
    /// 5-minute buckets the profile was fitted from.
    pub samples: usize,
    /// When the next level is expected, if collection carries on.
    pub ready_at: Option<i64>,
    /// Empty while learning.
    bands: Vec<Band>,
}

impl Profile {
    /// A series nothing has been fitted for yet: a volume that just appeared,
    /// or a server that has not finished its first refit.
    pub fn unseen(now: i64) -> Self {
        Profile {
            level: Level::Learning,
            samples: 0,
            ready_at: Some(now + RECENT_MIN_SAMPLES as i64 * SLOT_SECS),
            bands: Vec::new(),
        }
    }
}

/// Slots of the near window around `k`, wrapping across midnight.
fn around(k: usize) -> impl Iterator<Item = usize> {
    (0..=2 * NEAR_REACH).map(move |d| (k + SLOTS + d - NEAR_REACH) % SLOTS)
}

/// Whether a slot sits reliably apart from the slots around it: the job at
/// 02:00, rather than a level that moved for the whole day. Only such a slot
/// sets the median line; otherwise the near window does, since it has already
/// followed a move the 28-day slot is still averaging out.
fn recurring(own: Spread, neighbours: &[Spread]) -> bool {
    if neighbours.is_empty() {
        return false;
    }
    let mut medians: Vec<f64> = neighbours.iter().map(|s| s.median).collect();
    medians.sort_unstable_by(f64::total_cmp);
    let mut sigmas: Vec<f64> = neighbours.iter().map(|s| s.sigma).collect();
    sigmas.sort_unstable_by(f64::total_cmp);
    (own.median - median_sorted(&medians)).abs() > K * median_sorted(&sigmas)
}

/// Fit `series` from its 5-minute means `(bucket start, value)`. `slot_of` maps
/// a timestamp to its slot of the local day.
pub fn fit(
    series: &Series,
    samples: &[(i64, f64)],
    now: i64,
    slot_of: impl Fn(i64) -> usize,
) -> Profile {
    let mut own: Vec<Vec<f64>> = vec![Vec::new(); SLOTS];
    let mut near: Vec<Vec<f64>> = vec![Vec::new(); SLOTS];
    let (mut total, mut recent) = (0usize, 0usize);
    for &(ts, v) in samples {
        if ts < now - SLOT_DAYS * DAY_SECS || ts >= now || !v.is_finite() {
            continue;
        }
        let k = slot_of(ts) % SLOTS;
        own[k].push(v);
        total += 1;
        if ts >= now - NEAR_DAYS * DAY_SECS {
            near[k].push(v);
            recent += 1;
        }
    }
    if recent < RECENT_MIN_SAMPLES {
        return Profile {
            level: Level::Learning,
            samples: total,
            ready_at: Some(now + (RECENT_MIN_SAMPLES - recent) as i64 * SLOT_SECS),
            bands: Vec::new(),
        };
    }

    let mut week: Vec<f64> = near.iter().flatten().copied().collect();
    let week = series
        .spread(&mut week)
        .expect("a day of samples is not empty");
    let own: Vec<Option<Spread>> = own
        .iter_mut()
        .map(|v| {
            if v.len() >= SLOT_MIN_SAMPLES {
                series.spread(v)
            } else {
                None
            }
        })
        .collect();

    let mut window = Vec::new();
    let mut bands = Vec::with_capacity(SLOTS);
    for k in 0..SLOTS {
        window.clear();
        for j in around(k) {
            window.extend_from_slice(&near[j]);
        }
        let near_spread = if window.len() >= NEAR_MIN_SAMPLES {
            series.spread(&mut window).unwrap_or(week)
        } else {
            week
        };
        let near_band = series.band(near_spread);
        let Some(own_spread) = own[k] else {
            bands.push(near_band);
            continue;
        };
        let own_band = series.band(own_spread);
        let neighbours: Vec<Spread> = around(k)
            .filter(|&j| j != k)
            .filter_map(|j| own[j])
            .collect();
        bands.push(Band {
            median: if recurring(own_spread, &neighbours) {
                own_spread.median
            } else {
                near_spread.median
            },
            low: near_band.low.min(own_band.low),
            high: near_band.high.max(own_band.high),
        });
    }

    let daily = total >= DAILY_MIN_SAMPLES;
    Profile {
        level: if daily { Level::Daily } else { Level::Recent },
        samples: total,
        ready_at: (!daily).then(|| now + (DAILY_MIN_SAMPLES - total) as i64 * SLOT_SECS),
        bands,
    }
}

/// Slot of the host's local day. Cron runs on local time, and so does the
/// operator reading the chart; a UTC slot would move every job by an hour
/// twice a year.
pub fn local_slot(ts: i64) -> usize {
    let offset = chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or(0, |t| t.offset().local_minus_utc());
    slot_at(ts, offset)
}

/// Every real UTC offset is a whole number of 5-minute slots, so a slot is
/// always one 5-minute rollup bucket.
fn slot_at(ts: i64, offset_secs: i32) -> usize {
    ((ts + i64::from(offset_secs)).rem_euclid(DAY_SECS) / SLOT_SECS) as usize
}

/// Seconds per point for a window of `span` seconds: 5 minutes, or a multiple
/// of it once that would exceed [`MAX_POINTS`].
pub fn step_for(span: i64) -> i64 {
    let slots = (span.max(1) + SLOT_SECS - 1) / SLOT_SECS;
    ((slots + MAX_POINTS - 1) / MAX_POINTS).max(1) * SLOT_SECS
}

/// One point of a drawn band, covering `[ts, ts + step)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub ts: i64,
    pub band: Band,
}

/// The band across `[start, end)`, one point per `step` seconds. A point wider
/// than a slot is the envelope of the slots it covers, so a coarse chart never
/// shows a narrower normal than a fine one. The profile is today's: an older
/// window is drawn with what is normal now, not what was normal then.
pub fn points(
    profile: &Profile,
    start: i64,
    end: i64,
    step: i64,
    slot_of: impl Fn(i64) -> usize,
) -> Vec<Point> {
    if profile.bands.is_empty() || step <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut medians = Vec::new();
    let mut ts = start.div_euclid(step) * step;
    while ts < end {
        medians.clear();
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut t = ts;
        while t < ts + step {
            let b = profile.bands[slot_of(t) % SLOTS];
            low = low.min(b.low);
            high = high.max(b.high);
            medians.push(b.median);
            t += SLOT_SECS;
        }
        medians.sort_unstable_by(f64::total_cmp);
        out.push(Point {
            ts,
            band: Band {
                median: median_sorted(&medians),
                low,
                high,
            },
        });
        ts += step;
    }
    out
}

/// Fitted profiles, replaced whole at each refit.
#[derive(Debug, Default)]
pub struct Store {
    profiles: HashMap<(&'static str, &'static str, Option<String>), Profile>,
    /// When the last refit ran; `None` until the first has.
    pub fitted_at: Option<i64>,
}

impl Store {
    pub fn get(&self, series: &Series, key: Option<&str>) -> Option<&Profile> {
        self.profiles
            .get(&(series.namespace, series.field, key.map(str::to_owned)))
    }
}

/// One series' 5-minute means over the slot window.
type History = (&'static Series, Option<String>, Vec<(i64, f64)>);

/// Every profiled series with its history, one query per table.
async fn read(pool: &SqlitePool, now: i64) -> anyhow::Result<Vec<History>> {
    let from = now - SLOT_DAYS * DAY_SECS;
    let mut out = Vec::new();
    let mut first = 0;
    while first < SERIES.len() {
        let table = SERIES[first].table;
        let len = SERIES[first..]
            .iter()
            .take_while(|s| s.table == table)
            .count();
        let group = &SERIES[first..first + len];
        first += len;

        let cols: Vec<String> = group
            .iter()
            .map(|s| format!("CAST({} AS REAL)", s.field))
            .collect();
        // Table and column names come only from SERIES, never a request.
        let sql = format!(
            "SELECT {} AS k, timestamp, {} FROM {table}
              WHERE resolution = '5m' AND timestamp >= ? AND timestamp < ?",
            group[0].key.unwrap_or("NULL"),
            cols.join(", ")
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(from)
            .bind(now)
            .fetch_all(pool)
            .await?;

        let mut by_key: HashMap<Option<String>, Vec<Vec<(i64, f64)>>> = HashMap::new();
        for row in &rows {
            let key: Option<String> = row.try_get(0)?;
            let ts: i64 = row.try_get(1)?;
            let series = by_key
                .entry(key)
                .or_insert_with(|| vec![Vec::new(); group.len()]);
            for (i, points) in series.iter_mut().enumerate() {
                if let Some(v) = row.try_get::<Option<f64>, _>(i + 2)? {
                    points.push((ts, v));
                }
            }
        }

        // Rows stored before a mount joined the hidden list stay until
        // retention ages them out; they are not volumes anyone charts.
        let mut keys: Vec<_> = by_key
            .into_iter()
            .filter(|(k, _)| k.as_deref().is_none_or(|m| !is_hidden_mount(m)))
            .collect();
        // The volumes with the longest history are the ones a chart is drawn for.
        keys.sort_by_key(|(_, series)| std::cmp::Reverse(series.first().map_or(0, Vec::len)));
        keys.truncate(MAX_VOLUMES);
        for (key, series) in keys {
            for (s, points) in group.iter().zip(series) {
                out.push((s, key.clone(), points));
            }
        }
    }
    Ok(out)
}

/// What one refit cost.
#[derive(Debug)]
pub(crate) struct Refit {
    pub series: usize,
    pub read: Duration,
    pub fit: Duration,
}

/// Refit every profile and swap them in. Visible to the crate so tests and the
/// measurement suite can run one without waiting for the hour.
pub(crate) async fn run_once(state: &AppState) -> anyhow::Result<Refit> {
    let now = chrono::Utc::now().timestamp();
    let started = Instant::now();
    let histories = read(&state.db, now).await?;
    let read_took = started.elapsed();

    // Milliseconds per series of sorting, off the async workers the
    // collectors and the evaluator run on.
    let (profiles, fit_took) = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut profiles = HashMap::with_capacity(histories.len());
        for (series, key, samples) in histories {
            let t = Instant::now();
            let profile = fit(series, &samples, now, local_slot);
            debug!(
                "baseline {}.{}{}: {} from {} samples in {} µs",
                series.namespace,
                series.field,
                key.as_deref()
                    .map(|k| format!("{{{k}}}"))
                    .unwrap_or_default(),
                profile.level.as_str(),
                profile.samples,
                t.elapsed().as_micros()
            );
            profiles.insert((series.namespace, series.field, key), profile);
        }
        (profiles, started.elapsed())
    })
    .await?;

    let refit = Refit {
        series: profiles.len(),
        read: read_took,
        fit: fit_took,
    };
    *state.baselines.write().await = Store {
        profiles,
        fitted_at: Some(now),
    };
    info!(
        "baselines refitted: {} series, read {} ms, fit {} ms",
        refit.series,
        refit.read.as_millis(),
        refit.fit.as_millis()
    );
    Ok(refit)
}

pub fn spawn(state: Arc<AppState>) {
    crate::supervision::supervise(
        "baseline refit",
        tokio::spawn(async move {
            run(state).await;
        }),
    );
}

async fn run(state: Arc<AppState>) {
    // The first tick fires at once, so a restart has profiles within seconds.
    let mut ticker = tokio::time::interval(REFIT_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut shutdown = state.shutdown.subscribe();
    while crate::shutdown::tick_or_stop(&mut ticker, &mut shutdown).await {
        if let Err(e) = run_once(&state).await {
            warn!("baseline refit failed: {:?}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Midnight UTC, so slot arithmetic in the tests reads as clock time.
    const NOW: i64 = 20_000 * DAY_SECS;

    fn utc(ts: i64) -> usize {
        slot_at(ts, 0)
    }

    fn cpu() -> &'static Series {
        series("cpu", "usage_percent").unwrap()
    }

    /// Slot of a wall-clock time.
    fn at(hour: i64, minute: i64) -> usize {
        ((hour * 60 + minute) * 60 / SLOT_SECS) as usize
    }

    /// `days` of 5-minute means ending at `NOW`, with a deterministic
    /// jitter of ±0.5 so medians and MADs are not degenerate.
    fn history(days: i64, value: impl Fn(i64) -> f64) -> Vec<(i64, f64)> {
        let n = days * DAY_SECS / SLOT_SECS;
        (0..n)
            .map(|i| {
                let ts = NOW - (n - i) * SLOT_SECS;
                let jitter = ((i * 7919) % 11) as f64 / 10.0 - 0.5;
                (ts, value(ts) + jitter)
            })
            .collect()
    }

    /// `days` of one exact value, no jitter.
    fn constant(days: i64, value: f64) -> Vec<(i64, f64)> {
        history(days, |_| 0.0)
            .into_iter()
            .map(|(ts, _)| (ts, value))
            .collect()
    }

    fn band(profile: &Profile, slot: usize) -> Band {
        profile.bands[slot]
    }

    fn time_of_day(ts: i64) -> f64 {
        ts.rem_euclid(DAY_SECS) as f64 / DAY_SECS as f64
    }

    #[test]
    fn a_daily_cycle_lands_in_its_own_slots() {
        let curve = |ts: i64| 20.0 + 15.0 * (std::f64::consts::TAU * time_of_day(ts)).sin();
        let p = fit(cpu(), &history(28, curve), NOW, utc);
        assert_eq!(p.level, Level::Daily);
        assert_eq!(p.ready_at, None);

        for k in 0..SLOTS {
            let truth = curve(k as i64 * SLOT_SECS);
            let b = band(&p, k);
            assert!(
                (b.median - truth).abs() < 1.5,
                "slot {k}: median {} vs {truth}",
                b.median
            );
            assert!(b.low <= b.median && b.median <= b.high);
        }
        // The peak's band is the peak's, not the whole day's.
        let peak = band(&p, at(6, 0));
        assert!(peak.low > 25.0, "{peak:?}");
        let trough = band(&p, at(18, 0));
        assert!(trough.high < 15.0, "{trough:?}");
    }

    #[test]
    fn one_spike_moves_neither_the_median_nor_the_band() {
        let calm = history(28, |_| 30.0);
        let mut spiked = calm.clone();
        let i = spiked.len() - 100;
        spiked[i].1 = 100.0;

        let a = fit(cpu(), &calm, NOW, utc);
        let b = fit(cpu(), &spiked, NOW, utc);
        for k in 0..SLOTS {
            let (x, y) = (band(&a, k), band(&b, k));
            assert!(
                (x.median - y.median).abs() < 0.2,
                "slot {k}: {x:?} vs {y:?}"
            );
            assert!((x.high - y.high).abs() < 0.5, "slot {k}: {x:?} vs {y:?}");
            assert!(y.high < 40.0, "slot {k}: the spike widened the band: {y:?}");
        }
    }

    #[test]
    fn a_series_that_never_moves_gets_the_floor_not_a_zero_width_band() {
        let b = band(&fit(cpu(), &constant(28, 0.0), NOW, utc), at(12, 0));
        assert_eq!((b.median, b.low, b.high), (0.0, 0.0, 3.0));

        let b = band(&fit(cpu(), &constant(28, 42.0), NOW, utc), at(12, 0));
        assert_eq!((b.median, b.low, b.high), (42.0, 39.0, 45.0));

        // Pinned at 100%: the band stops where the quantity does.
        let b = band(&fit(cpu(), &constant(28, 100.0), NOW, utc), at(12, 0));
        assert_eq!(b.high, 100.0);
        assert!(b.low < 100.0);
    }

    #[test]
    fn the_level_follows_how_much_history_there_is() {
        let empty = fit(cpu(), &[], NOW, utc);
        assert_eq!(empty.level, Level::Learning);
        assert_eq!(empty.ready_at, Some(NOW + DAY_SECS));
        assert!(points(&empty, NOW - DAY_SECS, NOW, SLOT_SECS, utc).is_empty());

        let half_day = fit(cpu(), &history(1, |_| 20.0)[144..], NOW, utc);
        assert_eq!(half_day.level, Level::Learning);
        assert_eq!(half_day.samples, 144);
        assert_eq!(half_day.ready_at, Some(NOW + DAY_SECS / 2));

        let three_days = fit(cpu(), &history(3, |_| 20.0), NOW, utc);
        assert_eq!(three_days.level, Level::Recent);
        assert_eq!(three_days.ready_at, Some(NOW + 4 * DAY_SECS));
        assert_eq!(
            points(&three_days, NOW - DAY_SECS, NOW, SLOT_SECS, utc).len(),
            SLOTS
        );

        let ten_days = fit(cpu(), &history(10, |_| 20.0), NOW, utc);
        assert_eq!(ten_days.level, Level::Daily);
        assert_eq!(ten_days.ready_at, None);

        // Older than the slot window does not count.
        let stale: Vec<(i64, f64)> = history(40, |_| 20.0).into_iter().take(10 * SLOTS).collect();
        assert_eq!(fit(cpu(), &stale, NOW, utc).level, Level::Learning);
    }

    #[test]
    fn a_nightly_job_is_part_of_normal_and_only_at_its_own_time() {
        // Ten percent all day, and one 5-minute bucket at 80% every night at 02:00.
        let job = |ts: i64| {
            if utc(ts) == at(2, 0) { 80.0 } else { 10.0 }
        };
        let p = fit(cpu(), &history(28, job), NOW, utc);
        let night = band(&p, at(2, 0));
        assert!(
            night.high >= 80.5,
            "the job falls outside its own band: {night:?}"
        );
        assert!((night.median - 80.0).abs() < 1.0, "{night:?}");
        for k in [at(1, 55), at(2, 5), at(3, 0), at(14, 0)] {
            let b = band(&p, k);
            assert!(
                b.high < 20.0,
                "slot {k}: the job widened its neighbours: {b:?}"
            );
            assert!((b.median - 10.0).abs() < 1.0, "slot {k}: {b:?}");
        }
    }

    #[test]
    fn a_level_a_deploy_moved_is_the_new_normal_within_days() {
        // 60% for weeks, then 20% for the last four days.
        let shift = |ts: i64| if ts >= NOW - 4 * DAY_SECS { 20.0 } else { 60.0 };
        let p = fit(cpu(), &history(28, shift), NOW, utc);
        for k in [at(3, 0), at(12, 0), at(21, 30)] {
            let b = band(&p, k);
            assert!(
                b.low <= 20.0 && 20.0 <= b.high,
                "slot {k}: new level flagged: {b:?}"
            );
            assert!(
                (b.median - 20.0).abs() < 1.0,
                "slot {k}: line still on the old level: {b:?}"
            );
            // A silent failure still shows.
            assert!(3.0 < b.low, "slot {k}: {b:?}");
        }
    }

    #[test]
    fn points_cover_the_window_and_widen_into_an_envelope() {
        let curve = |ts: i64| 20.0 + 15.0 * (std::f64::consts::TAU * time_of_day(ts)).sin();
        let p = fit(cpu(), &history(28, curve), NOW, utc);

        assert_eq!(step_for(DAY_SECS), SLOT_SECS);
        assert_eq!(step_for(7 * DAY_SECS), SLOT_SECS);
        assert_eq!(step_for(31 * DAY_SECS), 5 * SLOT_SECS);

        // An unaligned start is covered by the bucket it falls in.
        let day = points(&p, NOW - DAY_SECS + 7, NOW, SLOT_SECS, utc);
        assert_eq!(day.len(), SLOTS);
        assert_eq!(day[0].ts, NOW - DAY_SECS);
        assert_eq!(day[at(6, 0)].band, band(&p, at(6, 0)));

        let hourly = points(&p, NOW - DAY_SECS, NOW, 3600, utc);
        assert_eq!(hourly.len(), 24);
        for (h, pt) in hourly.iter().enumerate() {
            for k in h * 12..(h + 1) * 12 {
                let b = band(&p, k);
                assert!(pt.band.low <= b.low && b.high <= pt.band.high, "hour {h}");
            }
        }
    }

    #[test]
    fn slots_follow_the_local_clock() {
        assert_eq!(slot_at(NOW, 0), 0);
        assert_eq!(slot_at(NOW, 3600), at(1, 0));
        assert_eq!(slot_at(NOW, -1800), at(23, 30));
        assert_eq!(slot_at(NOW + 299, 0), 0);
        assert!(local_slot(NOW) < SLOTS);
    }

    #[test]
    fn unprofiled_series_say_why() {
        assert!(series("cpu", "usage_percent").is_ok());
        assert!(series("disk", "read_bytes_per_sec").unwrap().key.is_some());
        let memory = series("memory", "used_percent").unwrap_err();
        assert!(memory.contains("drifts"), "{memory}");
        let capacity = series("disk", "used_percent").unwrap_err();
        assert!(capacity.contains("forecast"), "{capacity}");
        let unknown = series("cpu", "nope").unwrap_err();
        assert!(unknown.contains("cpu.usage_percent"), "{unknown}");
    }
}
