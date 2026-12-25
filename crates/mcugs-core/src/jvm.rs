use std::fs;

use crate::config::{JvmPreset, JvmSection};
use crate::{CoreError, CoreResult};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const MIN_RESERVE_BYTES: u64 = 768 * MIB;
const AIKAR_LARGE_HEAP_THRESHOLD: u64 = 12 * GIB;

/// Host RAM & swap information parsed from `/proc/meminfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemoryInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
}

/// Memory recommendation output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRecommendation {
    pub host_total_bytes: u64,
    pub reserved_bytes: u64,
    pub safe_max_bytes: u64,
    pub recommended_min: String,
    pub recommended_max: String,
}

/// Parse `/proc/meminfo` on Linux.
pub fn read_host_memory() -> CoreResult<HostMemoryInfo> {
    let content = fs::read_to_string("/proc/meminfo")
        .map_err(|e| CoreError::Other(format!("无法读取 /proc/meminfo: {e}")))?;
    parse_proc_meminfo(&content)
}

pub fn parse_proc_meminfo(content: &str) -> CoreResult<HostMemoryInfo> {
    let mut total_kb = None;
    let mut avail_kb = None;
    let mut free_kb = None;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;

    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => total_kb = Some(val),
            "MemAvailable:" => avail_kb = Some(val),
            "MemFree:" => free_kb = Some(val),
            "SwapTotal:" => swap_total_kb = val,
            "SwapFree:" => swap_free_kb = val,
            _ => {}
        }
    }

    let total_kb =
        total_kb.ok_or_else(|| CoreError::Other("/proc/meminfo 缺少 MemTotal 字段".to_string()))?;
    let avail_kb = avail_kb.or(free_kb).unwrap_or(total_kb);

    Ok(HostMemoryInfo {
        total_bytes: total_kb * 1024,
        available_bytes: avail_kb * 1024,
        swap_total_bytes: swap_total_kb * 1024,
        swap_free_bytes: swap_free_kb * 1024,
    })
}

/// Compute safe JVM heap ceiling to avoid Linux OOM Killer.
/// Reserves `max(768 MiB, total * 20%)` for OS + JVM off-heap memory.
pub fn recommend_memory(host_total_bytes: u64) -> MemoryRecommendation {
    let twenty_pct = host_total_bytes / 5;
    let reserved = MIN_RESERVE_BYTES.max(twenty_pct);
    let safe_max = host_total_bytes.saturating_sub(reserved).max(512 * MIB);

    // Round down to nearest 256 MiB for clean flags.
    let step = 256 * MIB;
    let rounded_max = ((safe_max / step) * step).max(512 * MIB);
    let rounded_min = ((rounded_max / 2 / step) * step)
        .max(512 * MIB)
        .min(rounded_max);

    MemoryRecommendation {
        host_total_bytes,
        reserved_bytes: reserved,
        safe_max_bytes: safe_max,
        recommended_min: format_jvm_memory(rounded_min),
        recommended_max: format_jvm_memory(rounded_max),
    }
}

/// Check if user-chosen max heap exceeds host safe limit; returns a warning message if so.
pub fn check_memory_oom_warning(
    configured_max_bytes: u64,
    host_total_bytes: u64,
) -> Option<String> {
    let rec = recommend_memory(host_total_bytes);
    if configured_max_bytes > rec.safe_max_bytes {
        Some(format!(
            "警告: 配置的最大内存 ({}) 超过宿主机安全上限 ({}，总内存 {}，建议预留至少 {})，高负载时可能触发 Linux OOM Killer！",
            format_bytes_human(configured_max_bytes),
            format_bytes_human(rec.safe_max_bytes),
            format_bytes_human(host_total_bytes),
            format_bytes_human(rec.reserved_bytes),
        ))
    } else {
        None
    }
}

/// Parse strings like `512M`, `2G`, `4096m`, `1024K`, or raw bytes into bytes.
pub fn parse_memory_bytes(input: &str) -> CoreResult<u64> {
    let s = input.trim();
    if s.is_empty() {
        return Err(CoreError::Config("内存配置不能为空".to_string()));
    }
    let s_upper = s.to_ascii_uppercase();
    let (num_part, multiplier) = if let Some(n) = s_upper.strip_suffix("GB") {
        (n, GIB)
    } else if let Some(n) = s_upper.strip_suffix("MB") {
        (n, MIB)
    } else if let Some(n) = s_upper.strip_suffix("KB") {
        (n, 1024u64)
    } else if let Some(n) = s_upper.strip_suffix('G') {
        (n, GIB)
    } else if let Some(n) = s_upper.strip_suffix('M') {
        (n, MIB)
    } else if let Some(n) = s_upper.strip_suffix('K') {
        (n, 1024u64)
    } else if let Some(n) = s_upper.strip_suffix('B') {
        (n, 1u64)
    } else {
        (s_upper.as_str(), 1u64)
    };

    let value: u64 = num_part
        .trim()
        .parse()
        .map_err(|_| CoreError::Config(format!("无效的内存大小格式: '{input}'")))?;
    value
        .checked_mul(multiplier)
        .ok_or_else(|| CoreError::Config(format!("内存数值溢出: '{input}'")))
}

/// Format bytes as JVM `-Xms`/`-Xmx` flag unit (e.g. `2G` or `1536M`).
pub fn format_jvm_memory(bytes: u64) -> String {
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{}G", bytes / GIB)
    } else {
        format!("{}M", (bytes / MIB).max(1))
    }
}

/// Human-readable byte display (e.g. `2.50 GiB`, `512 MiB`).
pub fn format_bytes_human(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Build full JVM flags before `-jar <jar> nogui`.
pub fn build_jvm_args(jvm: &JvmSection) -> CoreResult<Vec<String>> {
    let min_bytes = parse_memory_bytes(&jvm.memory_min)?;
    let max_bytes = parse_memory_bytes(&jvm.memory_max)?;

    let mut args = vec![
        format!("-Xms{}", format_jvm_memory(min_bytes)),
        format!("-Xmx{}", format_jvm_memory(max_bytes)),
    ];

    match jvm.preset {
        JvmPreset::None => {}
        JvmPreset::Aikar => {
            let large_heap = max_bytes >= AIKAR_LARGE_HEAP_THRESHOLD;
            let (new_size, max_new_size, region_size, reserve_pct, ihop) = if large_heap {
                (40, 50, "16M", 15, 20)
            } else {
                (30, 40, "8M", 20, 15)
            };
            args.extend([
                "-XX:+UseG1GC".to_string(),
                "-XX:+ParallelRefProcEnabled".to_string(),
                "-XX:MaxGCPauseMillis=200".to_string(),
                "-XX:+UnlockExperimentalVMOptions".to_string(),
                "-XX:+DisableExplicitGC".to_string(),
                "-XX:+AlwaysPreTouch".to_string(),
                format!("-XX:G1NewSizePercent={new_size}"),
                format!("-XX:G1MaxNewSizePercent={max_new_size}"),
                format!("-XX:G1HeapRegionSize={region_size}"),
                format!("-XX:G1ReservePercent={reserve_pct}"),
                "-XX:G1HeapWastePercent=5".to_string(),
                "-XX:G1MixedGCCountTarget=4".to_string(),
                format!("-XX:InitiatingHeapOccupancyPercent={ihop}"),
                "-XX:G1MixedGCLiveThresholdPercent=90".to_string(),
                "-XX:G1RSetUpdatingPauseTimePercent=5".to_string(),
                "-XX:SurvivorRatio=32".to_string(),
                "-XX:+PerfDisableSharedMem".to_string(),
                "-XX:MaxTenuringThreshold=1".to_string(),
                "-Dusing.aikars.flags=https://mcflags.emc.gs".to_string(),
                "-Daikars.new.flags=true".to_string(),
            ]);
        }
        JvmPreset::ZgcGen => {
            args.extend([
                "-XX:+UseZGC".to_string(),
                "-XX:+ZGenerational".to_string(),
                "-XX:+AlwaysPreTouch".to_string(),
                "-XX:+DisableExplicitGC".to_string(),
            ]);
        }
    }

    args.extend(jvm.extra_args.iter().cloned());
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_memory_bytes() {
        assert_eq!(parse_memory_bytes("2G").unwrap(), 2 * GIB);
        assert_eq!(parse_memory_bytes("512m").unwrap(), 512 * MIB);
        assert_eq!(parse_memory_bytes("1024K").unwrap(), 1024 * 1024);
        assert!(parse_memory_bytes("abc").is_err());
    }

    #[test]
    fn test_recommend_memory_formula() {
        // 4 GiB host -> 20% = 819.2 MiB > 768 MiB -> safe_max ~ 3.2 GiB -> rounded 3G
        let rec4 = recommend_memory(4 * GIB);
        assert_eq!(rec4.recommended_max, "3G");

        // 2 GiB host -> 20% = 409.6 MiB < 768 MiB -> reserve 768 MiB -> safe_max = 1280 MiB
        let rec2 = recommend_memory(2 * GIB);
        assert_eq!(rec2.reserved_bytes, 768 * MIB);
        assert_eq!(rec2.safe_max_bytes, 1280 * MIB);
        assert_eq!(rec2.recommended_max, "1280M");

        assert!(check_memory_oom_warning(3800 * MIB, 4 * GIB).is_some());
        assert!(check_memory_oom_warning(2 * GIB, 4 * GIB).is_none());
    }

    #[test]
    fn test_aikar_flags_threshold() {
        let small = JvmSection {
            memory_min: "4G".into(),
            memory_max: "4G".into(),
            preset: JvmPreset::Aikar,
            extra_args: vec![],
        };
        let args_small = build_jvm_args(&small).unwrap();
        assert!(args_small.contains(&"-XX:G1HeapRegionSize=8M".to_string()));
        assert!(args_small.contains(&"-XX:G1NewSizePercent=30".to_string()));

        let large = JvmSection {
            memory_min: "12G".into(),
            memory_max: "12G".into(),
            preset: JvmPreset::Aikar,
            extra_args: vec!["-Dfile.encoding=UTF-8".into()],
        };
        let args_large = build_jvm_args(&large).unwrap();
        assert!(args_large.contains(&"-XX:G1HeapRegionSize=16M".to_string()));
        assert!(args_large.contains(&"-XX:G1NewSizePercent=40".to_string()));
        assert!(args_large.contains(&"-Dfile.encoding=UTF-8".to_string()));
    }

    #[test]
    fn test_zgc_gen_flags() {
        let cfg = JvmSection {
            memory_min: "8G".into(),
            memory_max: "8G".into(),
            preset: JvmPreset::ZgcGen,
            extra_args: vec![],
        };
        let args = build_jvm_args(&cfg).unwrap();
        assert!(args.contains(&"-XX:+UseZGC".to_string()));
        assert!(args.contains(&"-XX:+ZGenerational".to_string()));
    }

    #[test]
    fn test_parse_proc_meminfo() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:   12000000 kB
SwapTotal:       4194304 kB
SwapFree:        4000000 kB
";
        let info = parse_proc_meminfo(sample).unwrap();
        assert_eq!(info.total_bytes, 16_384_000 * 1024);
        assert_eq!(info.available_bytes, 12_000_000 * 1024);
        assert_eq!(info.swap_total_bytes, 4_194_304 * 1024);
    }
}
