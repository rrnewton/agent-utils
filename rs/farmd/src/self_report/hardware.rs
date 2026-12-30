//! Optional inventory of the machine, independent of farm resource limits.

use crate::shared::Hardware;

#[cfg(target_os = "linux")]
mod linux {
    use super::Hardware;
    use std::{collections::HashSet, fs, time::Duration};

    pub(super) fn observe(wsl: bool) -> Hardware {
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let linux = fs::read_to_string("/etc/os-release").unwrap_or_default();
        let mut result = linux_hardware(&cpuinfo, &meminfo, &linux);
        result.x86_64_level = x86_level(&cpuinfo);
        if wsl {
            let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            let platform = if kernel.to_ascii_lowercase().contains("wsl2") {
                "WSL2"
            } else {
                "WSL"
            };
            if let Some(host) = windows_hardware() {
                result.cpu_model = host.cpu_model;
                result.physical_cores = host.physical_cores;
                result.logical_threads = host.logical_threads;
                result.total_ram_bytes = host.total_ram_bytes;
                result.gpu_model = host.gpu_model;
                result.os_label = Some(format!(
                    "{} · {platform}",
                    host.os_label.as_deref().unwrap_or("Windows")
                ));
            } else {
                result.os_label = Some(format!(
                    "{} · {platform} (Linux view)",
                    result.os_label.as_deref().unwrap_or("Linux")
                ));
            }
        }
        let nvidia = fs::metadata("/proc/driver/nvidia/gpus").is_ok();
        let wsl_nvidia = wsl && fs::metadata("/usr/lib/wsl/lib/nvidia-smi").is_ok();
        if nvidia || wsl_nvidia {
            let program = if wsl_nvidia {
                "/usr/lib/wsl/lib/nvidia-smi"
            } else {
                "nvidia-smi"
            };
            if let Some((model, bytes)) = super::super::said_bounded(
                program,
                &[
                    "--query-gpu=name,memory.total",
                    "--format=csv,noheader,nounits",
                ],
                "/",
                Duration::from_secs(2),
            )
            .as_deref()
            .and_then(nvidia_gpu)
            {
                result.gpu_model = Some(model);
                result.gpu_vram_bytes = bytes;
            }
        } else if !wsl {
            // AMD drivers expose dedicated memory here. Only use a device's
            // own memory, never the configured farm cap or shared system RAM.
            if let Some((model, bytes)) = fs::read_dir("/sys/class/drm")
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| {
                    e.file_name().to_str().is_some_and(|n| {
                        n.strip_prefix("card")
                            .is_some_and(|d| d.parse::<u32>().is_ok())
                    })
                })
                .find_map(|e| {
                    let dev = e.path().join("device");
                    let bytes = fs::read_to_string(dev.join("mem_info_vram_total"))
                        .ok()?
                        .trim()
                        .parse::<u64>()
                        .ok()?;
                    let model = fs::read_to_string(dev.join("product_name"))
                        .ok()
                        .as_deref()
                        .and_then(label);
                    (bytes > 0).then_some((model, bytes))
                })
            {
                result.gpu_model = model;
                result.gpu_vram_bytes = Some(bytes);
            }
        }
        result
    }

    fn linux_hardware(cpuinfo: &str, meminfo: &str, os_release: &str) -> Hardware {
        let mut result = Hardware::default();
        let mut threads = 0;
        let mut cores = HashSet::new();
        let mut complete_topology = true;
        for cpu in cpuinfo.split("\n\n") {
            let value = |key: &str| {
                cpu.lines()
                    .filter_map(|line| line.split_once(':'))
                    .find_map(|(k, v)| (k.trim() == key).then_some(v.trim()))
            };
            if value("processor")
                .and_then(|p| p.parse::<u32>().ok())
                .is_none()
            {
                continue;
            }
            threads += 1;
            if result.cpu_model.is_none() {
                result.cpu_model = value("model name").and_then(label);
            }
            match (value("physical id"), value("core id")) {
                (Some(socket), Some(core)) => {
                    cores.insert((socket, core));
                }
                _ => complete_topology = false,
            }
        }
        result.logical_threads = (threads > 0).then_some(threads);
        result.physical_cores =
            (complete_topology && !cores.is_empty()).then_some(cores.len() as u64);
        result.total_ram_bytes = meminfo.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == "MemTotal")
                .then_some(value)?
                .trim()
                .strip_suffix(" kB")?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        });
        result.os_label = os_release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .and_then(|value| label(value.trim_matches(['"', '\''])))
            .or_else(|| Some("Linux".into()));
        result
    }

    fn nvidia_gpu(text: &str) -> Option<(String, Option<u64>)> {
        // The first adapter, as enumerated by the driver. Pair its model and
        // dedicated memory rather than mixing one model with another's VRAM.
        let (name, mib) = text.lines().next()?.rsplit_once(',')?;
        let bytes = mib
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(1 << 20));
        Some((label(name)?, bytes.filter(|n| *n > 0)))
    }

    fn windows_hardware() -> Option<Hardware> {
        // CIM's VideoController.AdapterRAM is only 32 bits. It wraps on modern
        // cards, so leave VRAM to a driver with a reliable size query.
        let script = r#"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$cpu = Get-CimInstance Win32_Processor
@{ cpu_model = ($cpu | Select-Object -First 1).Name
   physical_cores = ($cpu | Measure-Object NumberOfCores -Sum).Sum
   logical_threads = ($cpu | Measure-Object NumberOfLogicalProcessors -Sum).Sum
   total_ram_bytes = (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
   gpu_model = (Get-CimInstance Win32_VideoController | Where-Object { $_.AdapterCompatibility -ne 'Microsoft' } | Select-Object -First 1).Name
   os_label = (Get-CimInstance Win32_OperatingSystem).Caption
} | ConvertTo-Json -Compress
"#;
        use base64::Engine;
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
        let output = super::super::said_bounded(
            "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
            &["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded],
            "/mnt/c/Windows",
            Duration::from_secs(3),
        )?;
        windows_inventory(&output)
    }

    fn windows_inventory(output: &str) -> Option<Hardware> {
        let fields: serde_json::Value = serde_json::from_str(output.trim()).ok()?;
        let text = |key: &str| fields.get(key)?.as_str().and_then(label);
        // Measure-Object returns doubles. Accept positive, whole counts only.
        let count = |key: &str| {
            let n = fields.get(key)?.as_f64()?;
            ((1.0..=f64::from(u32::MAX)).contains(&n) && n.fract() == 0.0).then_some(n as u64)
        };
        let result = Hardware {
            cpu_model: text("cpu_model"),
            physical_cores: count("physical_cores"),
            logical_threads: count("logical_threads"),
            total_ram_bytes: fields.get("total_ram_bytes").and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str()?.parse().ok())
                    .filter(|n| *n > 0)
            }),
            os_label: text("os_label"),
            gpu_model: text("gpu_model"),
            ..Hardware::default()
        };
        (result.os_label.is_some()
            || result.cpu_model.is_some()
            || result.total_ram_bytes.is_some())
        .then_some(result)
    }

    fn label(text: &str) -> Option<String> {
        let text: String = text
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        (!text.is_empty()).then_some(text)
    }

    #[cfg(target_arch = "x86_64")]
    fn x86_level(cpuinfo: &str) -> Option<String> {
        let lahf = cpuinfo
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim() == "flags")
            .is_some_and(|(_, flags)| flags.split_whitespace().any(|flag| flag == "lahf_lm"));
        use std::arch::is_x86_feature_detected as has;
        let level = if !(has!("cmpxchg16b")
            && has!("sse3")
            && has!("ssse3")
            && has!("sse4.1")
            && has!("sse4.2")
            && has!("popcnt")
            && lahf)
        {
            "x86-64-v1"
        } else if !(has!("avx")
            && has!("avx2")
            && has!("bmi1")
            && has!("bmi2")
            && has!("f16c")
            && has!("fma")
            && has!("lzcnt")
            && has!("movbe"))
        {
            "x86-64-v2"
        } else if !(has!("avx512f")
            && has!("avx512bw")
            && has!("avx512cd")
            && has!("avx512dq")
            && has!("avx512vl"))
        {
            "x86-64-v3"
        } else {
            "x86-64-v4"
        };
        Some(level.into())
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn x86_level(_cpuinfo: &str) -> Option<String> {
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn cpu_topology_counts_sockets_and_siblings() {
            let cpu = "processor: 0\nmodel name: Sample CPU\nphysical id: 0\ncore id: 0\n\nprocessor: 1\nphysical id: 0\ncore id: 0\n\nprocessor: 2\nphysical id: 1\ncore id: 0\n";
            let hw = linux_hardware(cpu, "MemTotal: 1024 kB\n", "PRETTY_NAME=\"Example Linux\"");
            assert_eq!(hw.cpu_model.as_deref(), Some("Sample CPU"));
            assert_eq!(hw.physical_cores, Some(2));
            assert_eq!(hw.logical_threads, Some(3));
            assert_eq!(hw.total_ram_bytes, Some(1 << 20));
            assert_eq!(hw.os_label.as_deref(), Some("Example Linux"));
            assert_eq!(
                linux_hardware("processor: 0\n", "", "").physical_cores,
                None
            );
        }

        #[test]
        fn driver_memory_matches_the_reported_adapter() {
            assert_eq!(
                nvidia_gpu("Sample GPU, 16384\nOther GPU, 8192"),
                Some(("Sample GPU".into(), Some(16 << 30)))
            );
            assert_eq!(
                nvidia_gpu("Sample GPU, [N/A]"),
                Some(("Sample GPU".into(), None))
            );
        }

        #[test]
        fn windows_inventory_accepts_cim_number_shapes() {
            let hw = windows_inventory(
                r#"{"cpu_model":"Sample CPU", "physical_cores":8.0,
                "logical_threads":16, "total_ram_bytes":"34359738368",
                "gpu_model":"Sample GPU", "os_label":"Windows"}"#,
            )
            .unwrap();
            assert_eq!(hw.physical_cores, Some(8));
            assert_eq!(hw.logical_threads, Some(16));
            assert_eq!(hw.total_ram_bytes, Some(32 << 30));
            assert_eq!(hw.gpu_model.as_deref(), Some("Sample GPU"));
            assert_eq!(hw.gpu_vram_bytes, None);
            assert!(windows_inventory("{}").is_none());
        }
    }
}

impl Hardware {
    #[cfg(target_os = "linux")]
    pub(super) fn observe(wsl: bool) -> Self {
        linux::observe(wsl)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn observe(_wsl: bool) -> Self {
        Self {
            os_label: Some(std::env::consts::OS.into()),
            ..Self::default()
        }
    }
}
