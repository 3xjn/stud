use crate::Result;
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(windows)]
pub(crate) mod gpu;
#[cfg(windows)]
pub(crate) mod job;

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    Auto,
    #[value(alias = "igpu", alias = "power-saving")]
    Integrated,
    #[value(alias = "dgpu", alias = "high-performance")]
    Discrete,
    #[value(alias = "software", alias = "cpu")]
    Warp,
}

#[derive(Args, Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceArgs {
    /// Pin each Studio to this many available logical CPUs (Windows).
    #[arg(long, value_name = "N")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// Hard CPU cap per Studio, as a percentage of system capacity.
    #[arg(long = "cpu-cap", value_name = "PERCENT", value_parser = parse_cpu_cap)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_cap_bp: Option<u32>,
    /// Limit committed memory per Studio (minimum 128MiB, e.g. 1.5G).
    #[arg(long = "max-mem", value_name = "SIZE", value_parser = parse_memory)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_mem_bytes: Option<u64>,
    /// Select the Windows graphics preference for this launch.
    #[arg(long, value_enum, value_name = "MODE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<GpuMode>,
}

fn parse_cpu_cap(raw: &str) -> std::result::Result<u32, String> {
    let raw = raw.trim();
    let pct = raw
        .strip_suffix('%')
        .unwrap_or(raw)
        .trim()
        .parse::<f64>()
        .ok();
    match pct {
        Some(p) if p > 0.0 && p <= 100.0 => Ok(((p * 100.0).round() as u32).max(1)),
        _ => Err("expected a percentage greater than 0 and at most 100".into()),
    }
}

const MIN_MEMORY: u64 = 128 << 20;
fn parse_memory(raw: &str) -> std::result::Result<u64, String> {
    let raw = raw.trim();
    let (number, suffix) = raw.split_at(
        raw.find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(raw.len()),
    );
    let scale: u64 = match suffix.to_ascii_lowercase().as_str() {
        "" => 1,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        _ => return Err("expected bytes, MiB or GiB (e.g. 768M or 1.5G)".into()),
    };
    let number = number.trim();
    let bytes = if let Some((whole, frac)) = number.split_once('.') {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid fractional memory size".into());
        }
        // Fold from the least significant digit to avoid overflowing on long decimals.
        let fraction = frac.bytes().rev().fold(0, |carry, digit| {
            (u64::from(digit - b'0') * scale + carry) / 10
        });
        (if whole.is_empty() {
            Some(0)
        } else {
            whole.parse::<u64>().ok()
        })
        .and_then(|n| n.checked_mul(scale))
        .and_then(|n| n.checked_add(fraction))
    } else {
        number
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(scale))
    }
    .ok_or("invalid or overflowing memory size")?;
    if bytes < MIN_MEMORY {
        return Err("minimum is 128 MiB; use 2G for two GiB".into());
    }
    Ok(bytes)
}

#[cfg(any(windows, test))]
fn affinity_mask(available: usize, count: u32) -> Result<usize> {
    if count == 0 || count > available.count_ones() {
        return Err(format!(
            "--cpus {count} must be between 1 and {} available logical CPUs",
            available.count_ones()
        )
        .into());
    }
    let mut rest = available;
    for _ in 0..count {
        rest &= rest - 1;
    }
    Ok(available ^ rest)
}

impl ResourceArgs {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub(crate) fn has_job(&self) -> bool {
        self.cpus.is_some() || self.cpu_cap_bp.is_some() || self.max_mem_bytes.is_some()
    }
    pub(crate) fn routes_gpu(&self) -> bool {
        self.gpu.is_some_and(|mode| mode != GpuMode::Auto)
    }
    pub(crate) fn validate(&self, no_graphics: bool) -> Result<()> {
        if no_graphics && self.routes_gpu() {
            return Err("--gpu cannot be combined with --no-graphics".into());
        }
        #[cfg(not(windows))]
        if (self.has_job() || self.routes_gpu()) && std::env::var_os("STUD_MOCK_ROOT").is_none() {
            return Err("OS resource limits (--cpus, --cpu-cap, --max-mem, --gpu) are currently supported on Windows only".into());
        }
        if let Some(n) = self.cpus {
            #[cfg(windows)]
            affinity_mask(job::available_mask()?, n)?;
            #[cfg(not(windows))]
            {
                let available = std::thread::available_parallelism()?.get();
                if n == 0 || n as usize > available {
                    return Err(format!("--cpus must be between 1 and {available}").into());
                }
            }
        }
        // Session files and library callers bypass clap's value parsers.
        if self
            .max_mem_bytes
            .is_some_and(|n| n < MIN_MEMORY || usize::try_from(n).is_err())
        {
            return Err(
                "--max-mem must be at least 128 MiB and fit the process address space".into(),
            );
        }
        if self.cpu_cap_bp.is_some_and(|n| !(1..=10000).contains(&n)) {
            return Err("--cpu-cap must be greater than 0 and at most 100%".into());
        }
        Ok(())
    }

    pub(crate) fn extend_env(&self, env: &mut Vec<(String, String)>) {
        if let Some(n) = self.cpus {
            env.push(("STUD_LIMIT_CPUS".into(), n.to_string()));
        }
        if let Some(n) = self.cpu_cap_bp {
            env.push(("STUD_LIMIT_CPU_CAP_BP".into(), n.to_string()));
        }
        if let Some(n) = self.max_mem_bytes {
            env.push(("STUD_LIMIT_MAX_MEM".into(), n.to_string()));
        }
        if let Some(g) = self.gpu {
            env.push((
                "STUD_LIMIT_GPU".into(),
                g.to_possible_value().unwrap().get_name().to_owned(),
            ));
        }
    }

    pub(crate) fn report(&self, report: &mut Value) {
        if !self.is_empty() {
            report["limits"] = serde_json::json!(self);
        }
    }
    pub(crate) fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(n) = self.cpus {
            parts.push(format!("cpus={n}"));
        }
        if let Some(n) = self.cpu_cap_bp {
            parts.push(format!("cpu-cap={:.2}%", f64::from(n) / 100.0));
        }
        if let Some(n) = self.max_mem_bytes {
            parts.push(format!("max-mem={n} bytes"));
        }
        if let Some(g) = self.gpu {
            parts.push(format!("gpu={}", g.to_possible_value().unwrap().get_name()));
        }
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_sizes_rates_and_gpu_aliases() {
        for (raw, bytes) in [
            ("128m", 128 << 20),
            ("768MB", 768 << 20),
            ("1.5GiB", 3 << 29),
            ("134217728", MIN_MEMORY),
        ] {
            assert_eq!(parse_memory(raw).unwrap(), bytes);
        }
        for raw in [
            "2",
            "-1G",
            "Nan",
            "2.5TB",
            "18446744073709551616",
            "12..5MiB",
        ] {
            assert!(parse_memory(raw).is_err());
        }
        for (raw, bp) in [
            ("12.5", 1250),
            ("25%", 2500),
            ("0.00001", 1),
            ("100", 10000),
        ] {
            assert_eq!(parse_cpu_cap(raw).unwrap(), bp);
        }
        for raw in ["0", "-1", "100.01", "NaN", "inf", "1%%"] {
            assert!(parse_cpu_cap(raw).is_err());
        }
        for (s, g) in [
            ("igpu", GpuMode::Integrated),
            ("power-saving", GpuMode::Integrated),
            ("dgpu", GpuMode::Discrete),
            ("high-performance", GpuMode::Discrete),
            ("cpu", GpuMode::Warp),
            ("software", GpuMode::Warp),
            ("auto", GpuMode::Auto),
        ] {
            assert_eq!(GpuMode::from_str(s, false).unwrap(), g);
        }
        assert!(GpuMode::from_str("unknown", false).is_err());
    }
    #[test]
    fn selects_only_available_affinity_bits() {
        assert_eq!(affinity_mask(0b10110, 2).unwrap(), 0b110);
        assert!(affinity_mask(2, 2).is_err());
        assert!(affinity_mask(2, 0).is_err());
    }
}
