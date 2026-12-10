use crate::platform::paths::RuntimePaths;
use crate::profile::config::AppConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GpuDeviceInfo {
    pub name: String,
    pub vendor: String,
    pub vram_bytes: u64,
    pub free_vram_bytes: Option<u64>,
    /// llama.cpp device ID (`Vulkan0`, `CUDA0`, …) and the engine that lists it.
    pub device: Option<String>,
    pub engine: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareInfo {
    pub cpu_physical_cores: usize,
    pub cpu_logical_cores: usize,
    pub ram_total_bytes: u64,
    pub ram_available_bytes: u64,
    pub gpus: Vec<GpuDeviceInfo>,
}

pub fn probe_hardware(paths: &RuntimePaths, cfg: &AppConfig) -> HardwareInfo {
    let cpu_logical_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let cpu_physical_cores = query_physical_cores().unwrap_or(cpu_logical_cores);
    let (ram_total_bytes, ram_available_bytes) = query_memory_bytes();
    let mut gpus = query_dxgi_gpus();

    // Every engine's devices (04-inference §2.1); one GPU can show up in
    // several engines, the first one names it.
    let devices: Vec<(String, String, String, u64, u64)> = crate::inference::engines::catalog(paths, cfg)
        .into_iter()
        .flat_map(|e| {
            let name = e.name.clone();
            e.devices.into_iter().map(move |d| (name.clone(), d.id, d.name, d.total_mb * 1024 * 1024, d.free_mb * 1024 * 1024))
        })
        .collect();
    for (engine, dev_id, dev_name, total_bytes, free_bytes) in devices {
        let lower_vk = dev_name.to_lowercase();
        if let Some(existing) = gpus.iter_mut().find(|g| {
            let gn = g.name.to_lowercase();
            gn == lower_vk || gn.contains(&lower_vk) || lower_vk.contains(&gn)
        }) {
            if existing.device.is_some() {
                continue;
            }
            existing.device = Some(dev_id);
            existing.engine = Some(engine);
            existing.free_vram_bytes = Some(free_bytes);
            if existing.vram_bytes == 0 {
                existing.vram_bytes = total_bytes;
            }
        } else {
            let vendor = infer_vendor_from_name(&dev_name);
            gpus.push(GpuDeviceInfo {
                name: dev_name,
                vendor,
                vram_bytes: total_bytes,
                free_vram_bytes: Some(free_bytes),
                device: Some(dev_id),
                engine: Some(engine),
            });
        }
    }

    HardwareInfo {
        cpu_physical_cores,
        cpu_logical_cores,
        ram_total_bytes,
        ram_available_bytes,
        gpus,
    }
}

fn infer_vendor_from_name(name: &str) -> String {
    let low = name.to_lowercase();
    if low.contains("amd") || low.contains("radeon") {
        "AMD".to_string()
    } else if low.contains("nvidia")
        || low.contains("geforce")
        || low.contains("rtx")
        || low.contains("gtx")
    {
        "NVIDIA".to_string()
    } else if low.contains("intel")
        || low.contains("arc")
        || low.contains("uhd")
        || low.contains("iris")
    {
        "Intel".to_string()
    } else {
        "Unknown".to_string()
    }
}

fn query_memory_bytes() -> (u64, u64) {
    #[cfg(windows)]
    {
        use std::mem::size_of;
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
            return (status.ullTotalPhys, status.ullAvailPhys);
        }
        (0, 0)
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo").map(|t| parse_meminfo(&t)).unwrap_or((0, 0))
    }
    #[cfg(target_os = "macos")]
    {
        let run = |cmd: &str, args: &[&str]| {
            std::process::Command::new(cmd).args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let total = run("sysctl", &["-n", "hw.memsize"]).and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let avail = run("vm_stat", &[]).map(|t| parse_vm_stat(&t)).unwrap_or(0);
        (total, avail)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        (0, 0)
    }
}

/// Total and available RAM on this machine, bytes; 0 = unknown (04-inference §3.4).
pub fn memory_bytes() -> (u64, u64) {
    query_memory_bytes()
}

/// `/proc/meminfo`: `MemTotal` and `MemAvailable`, in kB.
pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.trim_start_matches(':').split_whitespace().next()?.parse::<u64>().ok())
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    };
    (field("MemTotal"), field("MemAvailable"))
}

/// `vm_stat`: free, inactive and speculative pages times the page size.
pub fn parse_vm_stat(text: &str) -> u64 {
    let page = text
        .lines()
        .next()
        .and_then(|l| l.split("page size of ").nth(1))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(4096);
    let pages = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.trim_start_matches(':').trim().trim_end_matches('.').parse::<u64>().ok())
            .unwrap_or(0)
    };
    (pages("Pages free") + pages("Pages inactive") + pages("Pages speculative")) * page
}

fn query_physical_cores() -> Option<usize> {
    #[cfg(windows)]
    {
        use std::ptr::null_mut;
        use windows::Win32::System::SystemInformation::{
            GetLogicalProcessorInformationEx, RelationProcessorCore,
            SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
        };

        let mut len: u32 = 0;
        unsafe {
            let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
        }
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let ptr = buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
        if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(ptr), &mut len) }
            .is_err()
        {
            return None;
        }

        let mut count = 0usize;
        let mut offset = 0usize;
        while offset + std::mem::size_of::<u32>() * 2 <= len as usize {
            let info = unsafe {
                &*(buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
            };
            if info.Size == 0 {
                break;
            }
            count += 1;
            offset += info.Size as usize;
        }
        if count > 0 {
            Some(count)
        } else {
            let _ = null_mut::<u8>();
            None
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn query_dxgi_gpus() -> Vec<GpuDeviceInfo> {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
        };

        let mut out = Vec::new();
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return out;
        };

        let mut idx = 0u32;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
            idx += 1;
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                continue;
            }
            if desc.VendorId == 0x1414 && desc.DeviceId == 0x008c {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end])
                .trim()
                .to_string();
            let vendor = match desc.VendorId {
                0x1002 => "AMD".to_string(),
                0x10DE => "NVIDIA".to_string(),
                0x8086 => "Intel".to_string(),
                other => format!("0x{other:04X}"),
            };
            out.push(GpuDeviceInfo {
                name,
                vendor,
                vram_bytes: desc.DedicatedVideoMemory as u64,
                free_vram_bytes: None,
                device: None,
                engine: None,
            });
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}
