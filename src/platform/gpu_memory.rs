//! GPU memory of one process, from Windows' own performance counters
//! (`\GPU Process Memory(pid_N_*)\Dedicated Usage` and `Shared Usage`), the
//! numbers Task Manager shows. Used by Settings → Engine to show whether the
//! loaded model fits in VRAM or spills into system RAM over PCIe.

#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq)]
pub struct ProcessGpuMemory {
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
}

#[cfg(windows)]
pub fn process_gpu_memory(pid: u32) -> Option<ProcessGpuMemory> {
    use windows::core::HSTRING;
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_MORE_DATA,
    };

    // SAFETY: plain PDH calls on a query handle closed before returning; the
    // item buffer is sized by PDH itself and read within its bounds.
    unsafe fn sum_for(query: isize, counter: isize, pid: u32) -> Option<u64> {
        let (mut size, mut count) = (0u32, 0u32);
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, None) != PDH_MORE_DATA {
            return Some(0);
        }
        let _ = query;
        let items = size as usize / std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>() + 1;
        let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity(items);
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, Some(buf.as_mut_ptr())) != 0 {
            return None;
        }
        buf.set_len(count as usize);
        let prefix = format!("pid_{pid}_");
        Some(
            buf.iter()
                .filter(|it| it.szName.to_string().map(|n| n.starts_with(&prefix)).unwrap_or(false))
                .map(|it| it.FmtValue.Anonymous.largeValue.max(0) as u64)
                .sum(),
        )
    }

    unsafe {
        let mut query = 0isize;
        if PdhOpenQueryW(None, 0, &mut query) != 0 {
            return None;
        }
        let (mut ded, mut sh) = (0isize, 0isize);
        let ok = PdhAddEnglishCounterW(query, &HSTRING::from(r"\GPU Process Memory(*)\Dedicated Usage"), 0, &mut ded) == 0
            && PdhAddEnglishCounterW(query, &HSTRING::from(r"\GPU Process Memory(*)\Shared Usage"), 0, &mut sh) == 0
            && PdhCollectQueryData(query) == 0;
        let result = if ok {
            match (sum_for(query, ded, pid), sum_for(query, sh, pid)) {
                (Some(d), Some(s)) => Some(ProcessGpuMemory { dedicated_bytes: d, shared_bytes: s }),
                _ => None,
            }
        } else {
            None
        };
        PdhCloseQuery(query);
        result
    }
}

#[cfg(not(windows))]
pub fn process_gpu_memory(_pid: u32) -> Option<ProcessGpuMemory> {
    None
}
