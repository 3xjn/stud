use super::load::Load;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
pub struct Frames {
    pub overall: Stats,
    pub buckets: Vec<Stats>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Stats {
    pub start_second: u64,
    pub count: usize,
    pub fps: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub over: usize,
    pub over_percent: f64,
}

fn stats(dt: &[f64], budget: f64, start_second: u64) -> Stats {
    let mut sorted = dt.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    let count = sorted.len();
    let over = dt.iter().filter(|&&s| s > budget).count();
    let nearest_rank_ms = |p: usize| sorted[(count * p).div_ceil(100) - 1] * 1000.0;
    Stats {
        start_second,
        count,
        fps: count as f64 / dt.iter().sum::<f64>(),
        median_ms: (sorted[(count - 1) / 2] + sorted[count / 2]) * 500.0,
        p95_ms: nearest_rank_ms(95),
        p99_ms: nearest_rank_ms(99),
        max_ms: sorted[count - 1] * 1000.0,
        over,
        over_percent: 100.0 * over as f64 / count as f64,
    }
}

pub fn frames(dt: &[f64], target_fps: u32) -> Result<Frames, String> {
    if target_fps == 0 {
        return Err("target FPS must be positive".into());
    }
    if dt.is_empty() || dt.iter().any(|&s| !s.is_finite() || s <= 0.0) {
        return Err("expected positive RenderStepped intervals from a rendering client".into());
    }
    let budget = 1.0 / f64::from(target_fps);
    let mut buckets = Vec::new();
    let mut elapsed = 0.0;
    let mut first = 0;
    let mut second = 0;
    for (i, &interval) in dt.iter().enumerate() {
        // Assign a stall to its start time. Skip empty seconds without splitting frames.
        let start = (elapsed + 1e-9) as u64;
        if start != second {
            buckets.push(stats(&dt[first..i], budget, second));
            first = i;
            second = start;
        }
        elapsed += interval;
    }
    buckets.push(stats(&dt[first..], budget, second));
    Ok(Frames {
        overall: stats(dt, budget, 0),
        buckets,
    })
}

pub fn compare(old: &Frames, new: &Frames, old_load: &Load, new_load: &Load) -> Value {
    let old = &old.overall;
    let new = &new.overall;
    let cpu = new_load.cpu_percent - old_load.cpu_percent;
    // Combine instances of the same executable so PID churn doesn't trigger a warning.
    let mut changes = BTreeMap::<&str, f64>::new();
    for (load, sign) in [(old_load, -1.0), (new_load, 1.0)] {
        for process in &load.others {
            *changes.entry(&process.name).or_default() += sign * process.cpu_percent;
        }
    }
    let largest = changes
        .into_iter()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));
    let delta = largest.map_or(0.0, |(_, d)| d);
    json!({
        "fps": new.fps - old.fps,
        "median_ms": new.median_ms - old.median_ms,
        "p95_ms": new.p95_ms - old.p95_ms,
        "p99_ms": new.p99_ms - old.p99_ms,
        "max_ms": new.max_ms - old.max_ms,
        "over_percentage_points": new.over_percent - old.over_percent,
        "cpu_percentage_points": cpu,
        "changed_process": largest.filter(|(_, d)| *d != 0.0).map(|(name, _)| name),
        "busiest_change_percentage_points": delta,
        "load_warning": cpu.abs() >= 10.0 || delta.abs() >= 5.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_weighted_fps_and_nearest_rank_tails() {
        let intervals: Vec<_> = (1..=100).rev().map(|n| n as f64 / 1000.0).collect();
        let s = frames(&intervals, 20).unwrap().overall;
        assert!((s.fps - 100.0 / 5.05).abs() < 1e-9);
        assert_eq!(
            (s.median_ms, s.p95_ms, s.p99_ms, s.max_ms),
            (50.5, 95.0, 99.0, 100.0)
        );
        assert_eq!((s.over, s.over_percent), (50, 50.0));
    }

    #[test]
    fn buckets_preserve_stalls_and_partial_seconds() {
        let f = frames(&[0.5, 0.5, 2.1, 0.1], 2).unwrap();
        assert_eq!(
            f.buckets
                .iter()
                .map(|s| (s.start_second, s.count))
                .collect::<Vec<_>>(),
            [(0, 2), (1, 1), (3, 1)]
        );
        assert_eq!(f.buckets[1].p99_ms, 2100.0);
        assert!(frames(&[], 60).is_err());
        assert!(frames(&[0.0], 60).is_err());
        assert!(frames(&[0.1], 0).is_err());
    }

    #[test]
    fn compare_signed_deltas_and_load() {
        let old = frames(&[0.02], 60).unwrap();
        let new = frames(&[0.01], 60).unwrap();
        let load = |cpu_percent| Load {
            cpu_percent,
            others: vec![],
        };
        let diff = compare(&old, &new, &load(40.0), &load(30.0));
        assert_eq!(diff["fps"], 50.0);
        assert_eq!(diff["p95_ms"], -10.0);
        assert_eq!(diff["over_percentage_points"], -100.0);
        assert_eq!(diff["load_warning"], true);
        let mut busy = load(30.0);
        busy.others = vec![
            super::super::load::Process {
                name: "browser".into(),
                cpu_percent: 3.0,
            };
            2
        ];
        let diff = compare(&old, &new, &busy, &load(30.0));
        assert_eq!(diff["load_warning"], true);
        assert_eq!(diff["changed_process"], "browser");
        assert_eq!(diff["busiest_change_percentage_points"], -6.0);
        assert_eq!(
            compare(&old, &new, &load(30.0), &load(31.0))["load_warning"],
            false
        );
    }
}
