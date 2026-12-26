//! One source for benchmark process counters. Failed samples cannot count as zero use.
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

/// Sizes in MiB. Faults include soft faults on every thread of the process.
pub struct Usage {
    pub working: f64,
    pub private: f64,
    pub peak: f64,
    pub faults: u32,
}

pub fn usage(h: HANDLE) -> Result<Usage, String> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: m is writable for the entire call and size describes its actual layout.
    let ok = unsafe { K32GetProcessMemoryInfo(h, (&raw mut m).cast(), size) };
    sample(ok.as_bool(), m)
}

fn sample(ok: bool, m: PROCESS_MEMORY_COUNTERS_EX) -> Result<Usage, String> {
    if !ok || m.WorkingSetSize == 0 || m.PrivateUsage == 0 {
        return Err("無法取得記憶體用量".into());
    }
    let mb = |n: usize| n as f64 / 1048576.0;
    Ok(Usage {
        working: mb(m.WorkingSetSize),
        private: mb(m.PrivateUsage),
        peak: mb(m.PeakWorkingSetSize),
        faults: m.PageFaultCount,
    })
}

pub fn own_usage() -> Result<Usage, String> {
    // SAFETY: a pseudo handle to this process that must not be closed.
    usage(unsafe { GetCurrentProcess() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_or_empty_samples_are_not_accepted_as_low_memory_use() {
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            WorkingSetSize: 1 << 20,
            PrivateUsage: 2 << 20,
            PeakWorkingSetSize: 3 << 20,
            PageFaultCount: 123,
            ..Default::default()
        };
        assert!(sample(false, m).is_err());
        let u = sample(true, m).unwrap();
        assert_eq!((u.working, u.private, u.peak, u.faults), (1.0, 2.0, 3.0, 123));
        m.WorkingSetSize = 0;
        assert!(sample(true, m).is_err());
        m.WorkingSetSize = 1;
        m.PrivateUsage = 0;
        assert!(sample(true, m).is_err());
        let actual = own_usage().unwrap();
        assert!(actual.working > 0.0 && actual.peak >= actual.working && actual.private > 0.0);
    }
}
