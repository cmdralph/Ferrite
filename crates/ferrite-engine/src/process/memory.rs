//! How much memory a renderer process uses, as the operating system tells
//! it: nothing in the standard library limits a child's memory, so the
//! watchdog measures instead ([`MemorySampler`]) and kills what is over its
//! limit.
//!
//! One question for all renderers at once: `ps` on Unix, `/proc` on Linux,
//! `tasklist` on Windows. What the tools print is parsed by pure functions
//! ([`parse_ps`], [`parse_proc_status`], [`parse_tasklist`]), which have
//! tests for each platform's output.

use std::collections::HashMap;
use std::io;
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
use std::process::Command;

/// Resident memory of processes, in bytes.
pub(crate) trait MemorySampler: Send + Sync {
    /// The resident size of each of `pids` that was found (a process that
    /// has gone is missing). An error means the tool is not usable.
    fn resident(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>>;
}

/// The operating system's own tool.
pub(crate) struct SystemSampler;

impl MemorySampler for SystemSampler {
    fn resident(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        if pids.is_empty() {
            return Ok(HashMap::new());
        }
        sample(pids)
    }
}

#[cfg(target_os = "linux")]
fn sample(pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    let mut found = HashMap::new();
    for &pid in pids {
        // A process that has gone has no file.
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status"))
            && let Some(bytes) = parse_proc_status(&status)
        {
            found.insert(pid, bytes);
        }
    }
    Ok(found)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn sample(pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // `ps` exits with a failure when one of the processes has gone, and
    // still prints the others.
    let output = Command::new("ps")
        .args(["-o", "pid=,rss=", "-p", &list])
        .output()?;
    Ok(parse_ps(&String::from_utf8_lossy(&output.stdout)))
}

#[cfg(windows)]
fn sample(pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW
    let output = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(0x0800_0000)
        .output()?;
    let mut all = parse_tasklist(&String::from_utf8_lossy(&output.stdout));
    all.retain(|pid, _| pids.contains(pid));
    Ok(all)
}

#[cfg(not(any(unix, windows)))]
fn sample(_pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no way to measure a process's memory on this platform",
    ))
}

/// Output of `ps -o pid=,rss= -p ...` (macOS, BSD, Linux procps): one line
/// per process, the pid and the resident size in KiB. Lines that are not
/// two numbers (a header, an error message) are skipped.
#[cfg(any(test, all(unix, not(target_os = "linux"))))]
pub(crate) fn parse_ps(output: &str) -> HashMap<u32, u64> {
    let mut found = HashMap::new();
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(rss), None) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(kib)) = (pid.parse::<u32>(), rss.parse::<u64>()) {
            found.insert(pid, kib.saturating_mul(1024));
        }
    }
    found
}

/// `VmRSS:` of `/proc/<pid>/status` (Linux), in KiB.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_status(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
    let kib = line.split_whitespace().next()?.parse::<u64>().ok()?;
    Some(kib.saturating_mul(1024))
}

/// Output of `tasklist /FO CSV /NH` (Windows): `"image","pid","session
/// name","session#","mem usage"`, where the memory is like `12,345 K`: the
/// separator and the unit depend on the language, so only the digits count.
#[cfg(any(test, windows))]
pub(crate) fn parse_tasklist(output: &str) -> HashMap<u32, u64> {
    let mut found = HashMap::new();
    for line in output.lines() {
        let fields = csv_fields(line);
        let (Some(pid), Some(mem)) = (fields.get(1), fields.get(4)) else {
            continue;
        };
        let digits: String = mem.chars().filter(char::is_ascii_digit).collect();
        if let (Ok(pid), Ok(kib)) = (pid.trim().parse::<u32>(), digits.parse::<u64>()) {
            found.insert(pid, kib.saturating_mul(1024));
        }
    }
    found
}

/// The fields of a line of quoted CSV (`""` is a quote inside a field).
#[cfg(any(test, windows))]
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.trim_end().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    fields.push(current);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_output_on_macos_and_linux() {
        // macOS: right-aligned numbers, no header with `pid=,rss=`.
        let macos = "  501  18240\n12345 4194304\n";
        let found = parse_ps(macos);
        assert_eq!(found[&501], 18240 * 1024);
        assert_eq!(found[&12345], 4 << 30);
        // Linux procps prints the same; a header or a message is skipped.
        let linux = "    PID   RSS\n  77  1024\nps: something odd here\n";
        assert_eq!(parse_ps(linux), HashMap::from([(77, 1 << 20)]));
        assert!(parse_ps("").is_empty());
        assert!(parse_ps("1 2 3\nx y\n-5 3\n").is_empty());
    }

    #[test]
    fn proc_status_on_linux() {
        let status = "Name:\tferrite\nVmPeak:\t  900000 kB\nVmRSS:\t   51200 kB\nThreads:\t4\n";
        assert_eq!(parse_proc_status(status), Some(51200 * 1024));
        assert_eq!(parse_proc_status("Name:\tx\n"), None);
        assert_eq!(parse_proc_status("VmRSS:\tlots kB\n"), None);
    }

    #[test]
    fn tasklist_output_on_windows_in_any_language() {
        let english = "\"ferrite.exe\",\"4242\",\"Console\",\"1\",\"123,456 K\"\r\n\
                       \"System\",\"4\",\"Services\",\"0\",\"144 K\"\r\n";
        let found = parse_tasklist(english);
        assert_eq!(found[&4242], 123_456 * 1024);
        assert_eq!(found[&4], 144 * 1024);
        // German: a dot as the separator; French: a no-break space.
        let german = "\"ferrite.exe\",\"7\",\"Console\",\"1\",\"1.234.567 K\"\n";
        assert_eq!(parse_tasklist(german)[&7], 1_234_567 * 1024);
        let french = "\"ferrite.exe\",\"8\",\"Console\",\"1\",\"1\u{a0}234 Ko\"\n";
        assert_eq!(parse_tasklist(french)[&8], 1234 * 1024);
        // An image name with a comma and a quote in it.
        let odd = "\"a,\"\"b\"\".exe\",\"9\",\"Services\",\"0\",\"10 K\"\n";
        assert_eq!(parse_tasklist(odd)[&9], 10 * 1024);
        // Not a process line (the tool's own message, "N/A").
        assert!(parse_tasklist("INFO: No tasks are running.\n").is_empty());
        assert!(parse_tasklist("\"x.exe\",\"1\",\"c\",\"1\",\"N/A\"\n").is_empty());
    }

    #[test]
    fn the_system_tool_sees_this_process() {
        let me = std::process::id();
        let found = SystemSampler.resident(&[me]).unwrap();
        assert!(found[&me] > 1 << 20, "{found:?}");
        assert!(SystemSampler.resident(&[]).unwrap().is_empty());
    }
}
