//! What this computer has, as its server is told once in `Hello` (`Hardware`): the OS, the CPU,
//! its memory, and each GPU. Read once at startup; what can't be read is left empty or 0.
//!
//! - **CPU and memory:** macOS `sysctl` (`machdep.cpu.brand_string`, `hw.memsize`); Linux
//!   `/proc/cpuinfo` and `/proc/meminfo`; Windows the registry's `ProcessorNameString` and
//!   `GlobalMemoryStatusEx`.
//! - **GPUs:** `nvidia-smi` where there is one; on Apple silicon, the chip with all the memory,
//!   which its GPU shares.

use director_machine::protocol::{Gpu, Hardware};
use std::time::Duration;

/// Longest a command that reads the hardware, or a condition of `free`'s, may take.
const COMMAND_WAIT: Duration = Duration::from_secs(5);

pub(crate) async fn read() -> Hardware {
    let mut hardware = Hardware {
        os: std::env::consts::OS.to_owned(),
        cpu: String::new(),
        cores: std::thread::available_parallelism()
            .map_or(0, |cores| u32::try_from(cores.get()).unwrap_or(u32::MAX)),
        memory_bytes: 0,
        gpus: Vec::new(),
    };
    read_cpu_and_memory(&mut hardware).await;
    let listed = command_output(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )
    .await;
    hardware.gpus = listed.as_deref().map(nvidia_gpus).unwrap_or_default();
    if hardware.gpus.is_empty()
        && let Some(gpu) = apple_gpu(&hardware.cpu, hardware.memory_bytes)
    {
        hardware.gpus.push(gpu);
    }
    hardware
}

/// `hardware` in a line, for `status`: "macos, Apple M4 Max, 16 cores, 128 GB; GPU: Apple M4 Max
/// (128 GB)".
pub(crate) fn describe(hardware: &Hardware) -> String {
    let gb = |bytes: u64| format!("{} GB", (bytes + (1 << 29)) >> 30);
    let mut parts = vec![hardware.os.clone()];
    if !hardware.cpu.is_empty() {
        parts.push(hardware.cpu.clone());
    }
    if hardware.cores > 0 {
        parts.push(format!("{} cores", hardware.cores));
    }
    if hardware.memory_bytes > 0 {
        parts.push(gb(hardware.memory_bytes));
    }
    let mut line = parts.join(", ");
    for gpu in &hardware.gpus {
        line.push_str(&format!("; GPU: {} ({})", gpu.name, gb(gpu.memory_bytes)));
    }
    line
}

/// What `program` printed, if it ran within `COMMAND_WAIT` and exited 0; `None` if it isn't
/// there, failed or hung (it is killed).
pub(crate) async fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let output = tokio::time::timeout(COMMAND_WAIT, command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "macos")]
async fn read_cpu_and_memory(hardware: &mut Hardware) {
    const SYSCTL: &str = "/usr/sbin/sysctl";
    if let Some(cpu) = command_output(SYSCTL, &["-n", "machdep.cpu.brand_string"]).await {
        hardware.cpu = cpu.trim().to_owned();
    }
    if let Some(bytes) = command_output(SYSCTL, &["-n", "hw.memsize"]).await {
        hardware.memory_bytes = bytes.trim().parse().unwrap_or(0);
    }
}

#[cfg(target_os = "linux")]
async fn read_cpu_and_memory(hardware: &mut Hardware) {
    if let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") {
        hardware.cpu = cpu_from_cpuinfo(&text).unwrap_or_default();
    }
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        hardware.memory_bytes = memory_from_meminfo(&text).unwrap_or(0);
    }
}

#[cfg(windows)]
async fn read_cpu_and_memory(hardware: &mut Hardware) {
    hardware.cpu = windows::cpu_name().unwrap_or_default();
    hardware.memory_bytes = windows::memory_bytes().unwrap_or(0);
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
async fn read_cpu_and_memory(_: &mut Hardware) {}

/// `/proc/cpuinfo`'s first `model name` (x86; ARM boards often have none).
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn cpu_from_cpuinfo(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim() == "model name")
        .map(|(_, name)| name.trim().to_owned())
}

/// `/proc/meminfo`'s `MemTotal`, which it gives in kB.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn memory_from_meminfo(text: &str) -> Option<u64> {
    let total = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    let kb: u64 = total.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kb * 1024)
}

/// `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits`: a line per GPU, its
/// memory in MiB. A line that doesn't read is skipped.
fn nvidia_gpus(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, mib) = line.rsplit_once(',')?;
            let mib: u64 = mib.trim().parse().ok()?;
            Some(Gpu {
                name: name.trim().to_owned(),
                memory_bytes: mib << 20,
            })
        })
        .filter(|gpu| !gpu.name.is_empty())
        .collect()
}

/// Apple silicon's GPU is on the chip, sharing all the memory: the chip as a GPU.
fn apple_gpu(cpu: &str, memory_bytes: u64) -> Option<Gpu> {
    (cpu.starts_with("Apple ") && memory_bytes > 0).then(|| Gpu {
        name: cpu.to_owned(),
        memory_bytes,
    })
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// The registry's `ProcessorNameString` for the first processor.
    pub(super) fn cpu_name() -> Option<String> {
        let key = wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
        let value = wide("ProcessorNameString");
        let mut buffer = [0u16; 256];
        let mut size = u32::try_from(size_of_val(&buffer)).ok()?;
        // SAFETY: both names end in a NUL, and `size` is the buffer's own size in bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]).trim().to_owned())
    }

    pub(super) fn memory_bytes() -> Option<u64> {
        let mut status = MEMORYSTATUSEX {
            dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).ok()?,
            ..MEMORYSTATUSEX::default()
        };
        // SAFETY: a local struct whose `dwLength` is its size, as the call requires.
        let read = unsafe { GlobalMemoryStatusEx(&mut status) };
        (read != 0).then_some(status.ullTotalPhys)
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_and_memory_read_from_linux_proc_files() {
        let cpuinfo = "processor\t: 0\nvendor_id\t: AuthenticAMD\nmodel name\t: AMD RYZEN AI MAX+ \
                       395 w/ Radeon 8060S\nflags\t\t: fpu vme\n\nprocessor\t: 1\nmodel name\t: \
                       AMD RYZEN AI MAX+ 395 w/ Radeon 8060S\n";
        assert_eq!(
            cpu_from_cpuinfo(cpuinfo).as_deref(),
            Some("AMD RYZEN AI MAX+ 395 w/ Radeon 8060S")
        );
        // An ARM board's has no model name.
        assert_eq!(
            cpu_from_cpuinfo("processor\t: 0\nBogoMIPS\t: 108.00\n"),
            None
        );
        let meminfo = "MemTotal:       131072000 kB\nMemFree:        1000 kB\n";
        assert_eq!(memory_from_meminfo(meminfo), Some(131_072_000 * 1024));
        assert_eq!(memory_from_meminfo("MemFree: 1 kB\n"), None);
    }

    #[test]
    fn gpus_read_from_nvidia_smi_and_apple_silicon() {
        let listed = "NVIDIA GeForce RTX 4090, 24564\nNVIDIA RTX A2000, [N/A]\n\n";
        assert_eq!(
            nvidia_gpus(listed),
            vec![Gpu {
                name: "NVIDIA GeForce RTX 4090".to_owned(),
                memory_bytes: 24_564 << 20,
            }]
        );
        assert!(nvidia_gpus("").is_empty());
        assert_eq!(
            apple_gpu("Apple M5 Max", 128 << 30),
            Some(Gpu {
                name: "Apple M5 Max".to_owned(),
                memory_bytes: 128 << 30,
            })
        );
        assert_eq!(apple_gpu("Intel(R) Core(TM) i9-9980HK", 32 << 30), None);
        assert_eq!(apple_gpu("Apple M1", 0), None);
    }

    #[test]
    fn status_describes_the_hardware_in_a_line() {
        let tower = Hardware {
            os: "windows".to_owned(),
            cpu: "AMD Ryzen 9 7950X 16-Core Processor".to_owned(),
            cores: 32,
            memory_bytes: 64 << 30,
            gpus: vec![Gpu {
                name: "NVIDIA GeForce RTX 4090".to_owned(),
                memory_bytes: 24_564 << 20,
            }],
        };
        assert_eq!(
            describe(&tower),
            "windows, AMD Ryzen 9 7950X 16-Core Processor, 32 cores, 64 GB; GPU: NVIDIA GeForce \
             RTX 4090 (24 GB)"
        );
        let unread = Hardware {
            os: "freebsd".to_owned(),
            cpu: String::new(),
            cores: 0,
            memory_bytes: 0,
            gpus: vec![],
        };
        assert_eq!(describe(&unread), "freebsd");
    }
}
