//! How much memory a renderer process uses, as the operating system tells
//! it: nothing in the standard library limits a child's memory, so the
//! watchdog measures instead ([`MemorySampler`]) and kills what is over its
//! limit.
//!
//! What is counted matters, because the limit is needed most when the
//! machine is short of memory, and that is when the system compresses and
//! swaps a page's memory out of the resident set: a renderer can fill
//! memory and still show a small resident size (measured on a Mac with
//! 12.9 of 13.3 GB of swap in use: a child that had written 3 GB showed 0 to
//! 700 MB resident, and a footprint of 3 GB).
//!
//! - **macOS:** the physical footprint, which counts compressed and swapped
//!   memory, from `/usr/bin/footprint` (ships with the system; it reads
//!   the kernel's ledger, so it needs no privilege and no signature for a
//!   process of the same user). Measured on a loaded 10-core Mac, per call,
//!   with 1, 10, 24 and 50 processes: 11, 28, 62 and 120 ms of wall time and
//!   9, 47, 100 and 190 ms of CPU. That is some 3.7 ms of CPU for each
//!   process (50 tabs every second would take a fifth of a core), so one
//!   call looks at no more than [`FOOTPRINT_BATCH`] processes, in turn;
//!   `ps` (the resident size, 9 ms for any number) looks at all of them
//!   every time and is the floor and the fallback: a process that
//!   `footprint` does not report (it has gone, the tool is missing, it
//!   hangs) counts as its resident size. A page that fills memory is
//!   therefore noticed within `ceil(tabs / FOOTPRINT_BATCH)` rounds.
//! - **Linux:** `VmRSS` plus `VmSwap` of `/proc/<pid>/status`. Zram and
//!   zswap pages are counted as swap.
//! - **Other Unix:** `ps`, the resident size only.
//! - **Windows:** `tasklist` reports the working set only. Pages that
//!   Windows has trimmed, compressed or paged out are missing, so a page
//!   can fill memory under pressure and stay below the limit. This is a
//!   known limit. The private bytes of a process are in `Get-Process` and
//!   in `GetProcessMemoryInfo`, but starting PowerShell costs too much for
//!   a sample every few seconds, and the API needs `unsafe` calls into the
//!   system.
//!
//! Every tool is started under the browser's one spawn lock (`host.rs`), so
//! that its pipe is not inherited by a renderer that starts at the same
//! time, nor theirs by it.
//!
//! Every tool is run by its absolute path (`PATH` is somebody else's: a
//! browser must not run a program that someone put there), with a deadline,
//! as a tool that waits for a thrashing machine would stop the watchdog,
//! which also pings the pages and ends them.
//!
//! What the tools print is parsed by pure functions ([`parse_ps`],
//! [`parse_footprint`], [`parse_proc_status`], [`parse_tasklist`]), which
//! have tests for each platform's output.

use std::collections::HashMap;
use std::io;
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
use std::io::Read;
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
use std::time::Duration;

/// Memory in use by processes, in bytes.
pub(crate) trait MemorySampler: Send + Sync {
    /// The memory of each of `pids` that was found (a process that has gone
    /// is missing): the resident size, plus what the system has swapped or
    /// compressed where it says so (see the module docs). An error means
    /// the tool is not usable.
    fn resident(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>>;
}

/// How long a measuring tool may take: a machine in trouble is slow, not
/// stuck.
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
const TOOL_DEADLINE: Duration = Duration::from_secs(3);

/// How long `footprint` may take (8 times what 50 processes need): the
/// watchdog counts no round as longer than [`MAX_STEP`], so a round that
/// waits for a tool delays the detection of a page that does not answer.
///
/// [`MAX_STEP`]: super::watchdog::MAX_STEP
#[cfg(target_os = "macos")]
const FOOTPRINT_DEADLINE: Duration = Duration::from_secs(1);

/// How many rounds go without `footprint` after it did not answer in time
/// (a machine that thrashes): its resident sizes stand in for it.
#[cfg(target_os = "macos")]
const FOOTPRINT_PAUSE: usize = 2;

/// The most that is read from a tool: its output is a few KiB.
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
const MAX_OUTPUT: u64 = 4 << 20;

/// How many processes one call of `footprint` looks at (about 45 ms of wall
/// time and 65 ms of CPU): all of them every second, while a ping is
/// unanswered, would take a fifth of a core for 50 tabs.
#[cfg(any(test, target_os = "macos"))]
const FOOTPRINT_BATCH: usize = 16;

/// The operating system's own tool.
#[derive(Default)]
pub(crate) struct SystemSampler {
    /// Where the next batch of `footprint` starts.
    #[cfg(target_os = "macos")]
    cursor: AtomicUsize,
    /// Rounds that remain without `footprint`, after it was too slow.
    #[cfg(target_os = "macos")]
    footprint_pause: AtomicUsize,
    /// `footprint` has failed (and was said): once is enough.
    #[cfg(target_os = "macos")]
    footprint_failed: AtomicBool,
}

impl MemorySampler for SystemSampler {
    fn resident(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        if pids.is_empty() {
            return Ok(HashMap::new());
        }
        self.sample(pids)
    }
}

#[cfg(target_os = "linux")]
impl SystemSampler {
    fn sample(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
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
}

#[cfg(all(unix, not(target_os = "linux")))]
impl SystemSampler {
    fn sample(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        let mut found = resident_with_ps(pids)?;
        #[cfg(target_os = "macos")]
        {
            let paused = self
                .footprint_pause
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |rounds| {
                    rounds.checked_sub(1)
                })
                .is_ok();
            if !paused {
                match footprint(&footprint_batch(pids, &self.cursor)) {
                    Ok(sizes) => {
                        for (pid, bytes) in sizes {
                            let size = found.entry(pid).or_insert(0);
                            *size = (*size).max(bytes);
                        }
                    }
                    // The resident sizes stand in for it.
                    Err(error) => {
                        if error.kind() == io::ErrorKind::TimedOut {
                            self.footprint_pause
                                .store(FOOTPRINT_PAUSE, Ordering::Relaxed);
                        }
                        if !self.footprint_failed.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                "cannot measure the footprint of page processes, using their resident size: {error}"
                            );
                        }
                    }
                }
            }
        }
        Ok(found)
    }
}

#[cfg(windows)]
impl SystemSampler {
    fn sample(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        let mut command = Command::new(tasklist_path());
        command
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(0x0800_0000);
        let mut all = parse_tasklist(&run_tool(command, TOOL_DEADLINE)?);
        all.retain(|pid, _| pids.contains(pid));
        Ok(all)
    }
}

#[cfg(not(any(unix, windows)))]
impl SystemSampler {
    fn sample(&self, _pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no way to measure a process's memory on this platform",
        ))
    }
}

/// `tasklist` of the system directory.
#[cfg(windows)]
fn tasklist_path() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot")
        .filter(|root| !root.is_empty())
        .map_or_else(|| "C:\\Windows".into(), std::path::PathBuf::from);
    root.join("System32").join("tasklist.exe")
}

/// The resident size of `pids` by `ps`.
#[cfg(all(unix, not(target_os = "linux")))]
fn resident_with_ps(pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // `ps` exits with a failure when one of the processes has gone, and
    // still prints the others.
    let mut command = Command::new("/bin/ps");
    command.args(["-o", "pid=,rss=", "-p", &list]);
    Ok(parse_ps(&run_tool(command, TOOL_DEADLINE)?))
}

/// The physical footprint (compressed and swapped memory included) of
/// `pids`, by `footprint`. A process that is not found (it has gone) is
/// missing; the tool exits with a failure when none is found, and that is
/// not an error here.
#[cfg(target_os = "macos")]
fn footprint(pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
    if pids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut command = Command::new("/usr/bin/footprint");
    command.args(["-f", "bytes", "--noCategories"]);
    for pid in pids {
        command.arg("-p").arg(pid.to_string());
    }
    let mut found = parse_footprint(&run_tool(command, FOOTPRINT_DEADLINE)?);
    // Only the processes that were asked for (a number can also match a
    // name).
    found.retain(|pid, _| pids.contains(pid));
    Ok(found)
}

/// The processes for one call of `footprint`: at most [`FOOTPRINT_BATCH`],
/// the next ones in turn.
#[cfg(any(test, target_os = "macos"))]
fn pick_batch(pids: &[u32], start: usize) -> Vec<u32> {
    let mut sorted = pids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() <= FOOTPRINT_BATCH {
        return sorted;
    }
    let start = start % sorted.len();
    sorted.rotate_left(start);
    sorted.truncate(FOOTPRINT_BATCH);
    sorted
}

#[cfg(target_os = "macos")]
fn footprint_batch(pids: &[u32], cursor: &AtomicUsize) -> Vec<u32> {
    pick_batch(pids, cursor.fetch_add(FOOTPRINT_BATCH, Ordering::Relaxed))
}

/// What `command` printed on stdout (its status and its messages do not
/// matter), within `deadline`; a tool that takes longer is ended.
#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
fn run_tool(mut command: Command, deadline: Duration) -> io::Result<String> {
    use std::sync::mpsc::channel;

    // Under the browser's one spawn lock (`host.rs`): the tool's pipe must
    // not be inherited by a renderer that starts at the same time, nor the
    // renderers' by the tool.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = super::host::spawn_command(&mut command)?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("the tool has no output"));
    };
    let (sender, receiver) = channel();
    let reader = std::thread::Builder::new()
        .name("ferrite-memory-tool".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.by_ref().take(MAX_OUTPUT).read_to_end(&mut bytes);
            let _ = sender.send(bytes);
            // A tool that has more to say gets a broken pipe here.
            drop(stdout);
        });
    if let Err(error) = reader {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    match receiver.recv_timeout(deadline) {
        Ok(bytes) => {
            let _ = child.wait();
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the tool did not answer in time",
            ))
        }
    }
}

/// Output of `footprint -f bytes --noCategories -p ...` (macOS): per
/// process a header like `name [pid]: 64-bit    Footprint: 1081584 B
/// (16384 bytes per page)`, then `Auxiliary data:`, and for several
/// processes a `Summary Footprint:` line. A process that was not found is
/// a message on stderr and nothing here. The name can have any character, so
/// the header is read from its end.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn parse_footprint(output: &str) -> HashMap<u32, u64> {
    let mut found = HashMap::new();
    for line in output.lines() {
        let Some((head, tail)) = line.rsplit_once("Footprint: ") else {
            continue;
        };
        let Some(bytes) = tail
            .split_once(" B")
            .and_then(|(number, _)| number.trim().parse::<u64>().ok())
        else {
            continue;
        };
        // `name [pid]: 64-bit    `
        let Some(close) = head.rfind("]:") else {
            continue;
        };
        let Some(open) = head[..close].rfind('[') else {
            continue;
        };
        if let Ok(pid) = head[open + 1..close].trim().parse::<u32>() {
            found.insert(pid, bytes);
        }
    }
    found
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

/// `VmRSS:` plus `VmSwap:` of `/proc/<pid>/status` (Linux), in KiB. A
/// kernel without swap accounting has no `VmSwap:`: nothing is added then.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_status(status: &str) -> Option<u64> {
    let field = |name: &str| {
        let line = status.lines().find_map(|l| l.strip_prefix(name))?;
        line.split_whitespace().next()?.parse::<u64>().ok()
    };
    let rss = field("VmRSS:")?;
    let swap = field("VmSwap:").unwrap_or(0);
    Some(rss.saturating_add(swap).saturating_mul(1024))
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
    fn proc_status_on_linux_counts_swap() {
        let status = "Name:\tferrite\nVmPeak:\t  900000 kB\nVmRSS:\t   51200 kB\nVmSwap:\t  1024 kB\nThreads:\t4\n";
        assert_eq!(parse_proc_status(status), Some((51200 + 1024) * 1024));
        // No swap accounting in the kernel: the resident size alone.
        let no_swap = "Name:\tferrite\nVmRSS:\t   51200 kB\nThreads:\t4\n";
        assert_eq!(parse_proc_status(no_swap), Some(51200 * 1024));
        // A process that is mostly swapped out.
        let swapped = "Name:\tferrite\nVmRSS:\t       0 kB\nVmSwap:\t 3145728 kB\n";
        assert_eq!(parse_proc_status(swapped), Some(3 << 30));
        // A kernel thread or a zombie has neither.
        assert_eq!(parse_proc_status("Name:\tx\n"), None);
        assert_eq!(parse_proc_status("VmRSS:\tlots kB\n"), None);
        assert_eq!(
            parse_proc_status("VmRSS:\t5 kB\nVmSwap:\tlots kB\n"),
            Some(5 * 1024)
        );
    }

    /// Captured from `footprint -f bytes --noCategories` on macOS 26.
    #[test]
    fn footprint_output_on_macos() {
        let two = "\
======================================================================
sleep [52625]: 64-bit    Footprint: 1081584 B (16384 bytes per page)
======================================================================

Auxiliary data:
    phys_footprint: 1081584 B
    phys_footprint_peak: 1114352 B

======================================================================
sleep [52623]: 64-bit    Footprint: 1065200 B (16384 bytes per page)
======================================================================

Auxiliary data:
    phys_footprint: 1065200 B
    phys_footprint_peak: 1097968 B

======================================================================
Summary Footprint: 2146784 B
======================================================================
";
        assert_eq!(
            parse_footprint(two),
            HashMap::from([(52625, 1_081_584), (52623, 1_065_200)])
        );
        // One of the processes has gone: only a message on stderr, which
        // is not read, and the other one is still there.
        let one = "======\nsleep [52623]: 64-bit    Footprint: 1081584 B (16384 bytes per page)\n======\n";
        assert_eq!(parse_footprint(one), HashMap::from([(52623, 1_081_584)]));
        // None found: the tool says so on stderr and prints nothing.
        assert!(parse_footprint("").is_empty());
        // A name with spaces, brackets and the tool's own words.
        let odd = "Chrome Helper [Footprint: 5 B] (x): y [7]: 64-bit    Footprint: 3221225472 B (16384 bytes per page)\n";
        assert_eq!(parse_footprint(odd), HashMap::from([(7, 3 << 30)]));
        // Lines that are not a header.
        assert!(parse_footprint("Summary Footprint: 12 B\nfoo [x]: Footprint: 5 B\n").is_empty());
        assert!(
            parse_footprint("a [4294967296]: Footprint: 5 B\n[5]: Footprint: lots B\n").is_empty()
        );
    }

    #[test]
    fn footprint_looks_at_a_batch_in_turn_and_every_process_gets_its_turn() {
        let few: Vec<u32> = vec![30, 10, 20, 10];
        assert_eq!(pick_batch(&few, 12345), [10, 20, 30]);
        assert!(pick_batch(&[], 0).is_empty());
        let many: Vec<u32> = (100..150).rev().collect();
        let mut seen = std::collections::HashSet::new();
        let mut cursor = 0;
        let rounds = many.len().div_ceil(FOOTPRINT_BATCH);
        for _ in 0..rounds {
            let batch = pick_batch(&many, cursor);
            assert_eq!(batch.len(), FOOTPRINT_BATCH);
            seen.extend(batch);
            cursor += FOOTPRINT_BATCH;
        }
        assert_eq!(
            seen.len(),
            many.len(),
            "{rounds} rounds reach every process"
        );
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
        let found = SystemSampler::default().resident(&[me]).unwrap();
        assert!(found[&me] > 1 << 20, "{found:?}");
        assert!(SystemSampler::default().resident(&[]).unwrap().is_empty());
    }

    /// A tool that does not answer is ended at the deadline, and one that
    /// does is read in full.
    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn a_tool_that_hangs_is_ended_at_the_deadline() {
        use std::process::Command;
        use std::time::Instant;

        let begun = Instant::now();
        let mut hang = Command::new("/bin/sleep");
        hang.arg("60");
        let error = run_tool(hang, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(begun.elapsed() < Duration::from_secs(10));
        let mut echo = Command::new("/bin/echo");
        echo.arg("hello");
        assert_eq!(run_tool(echo, TOOL_DEADLINE).unwrap(), "hello\n");
        // A tool that never stops talking is not read to its end.
        let mut endless = Command::new("/usr/bin/yes");
        endless.arg("x");
        let said = run_tool(endless, Duration::from_secs(30)).unwrap();
        assert_eq!(said.len() as u64, MAX_OUTPUT);
    }

    #[cfg(unix)]
    struct Child(std::process::Child);

    #[cfg(unix)]
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A process of ours that has ended and been collected.
    #[cfg(unix)]
    fn gone_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// `footprint` itself, not `ps` standing in for it: for this process
    /// (an unsigned test binary of an ordinary user), for a child of it, and
    /// for a process that has gone.
    #[cfg(target_os = "macos")]
    #[test]
    fn footprint_measures_a_child_and_skips_the_process_that_has_gone() {
        let me = std::process::id();
        let sleeper = Child(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap(),
        );
        let child = sleeper.0.id();
        let gone = gone_pid();
        let found = footprint(&[me, child, gone]).unwrap();
        assert!(found[&me] > 1 << 20, "{found:?}");
        assert!(found[&child] > 100 << 10, "{found:?}");
        assert!(!found.contains_key(&gone), "{found:?}");
        // Nothing found at all: the tool fails, and this is no error.
        assert!(footprint(&[gone]).unwrap().is_empty());
        assert!(footprint(&[]).unwrap().is_empty());
    }

    /// A child that has written 192 MiB of the same byte (memory that the
    /// system compresses to nothing when it is short of memory, and that
    /// then hardly shows in the resident size) is counted in full by
    /// `footprint`. The test does not make the machine short of memory (it
    /// cannot, reliably): it shows that the tool counts all of it, and
    /// that the sampler passes it on. Under pressure, measured by hand,
    /// such a child had 681 of its 3002 MiB resident, and `footprint` 3002.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_with_compressible_pages_is_measured_in_full() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        const MIB: u64 = 192;
        let mut child = Child(
            Command::new("/usr/bin/perl")
                .args([
                    "-e",
                    &format!(
                        "$| = 1; my $x = 'a' x ({MIB} * 1024 * 1024); print qq(ready\\n); sleep 120;"
                    ),
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        let pid = child.0.id();
        let least = (MIB * 95 / 100) << 20;
        let found = footprint(&[pid]).unwrap();
        assert!(found[&pid] >= least, "{found:?}");
        let found = SystemSampler::default().resident(&[pid]).unwrap();
        assert!(found[&pid] >= least, "{found:?}");
    }
}
