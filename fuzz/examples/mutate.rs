//! A stand-in for libFuzzer on a machine without the nightly toolchain: it
//! mutates the seeds of one target at random (bit and byte flips, interesting
//! values, inserts, deletes, copies and splices between seeds) and runs every
//! result through the target's harness, for a given time. It has no coverage
//! feedback, so it is far weaker than `cargo fuzz`; it finds shallow crashes,
//! hangs and invariant failures in the hostile-input paths and is
//! deterministic for a given seed. A failing input is written to
//! `fuzz/artifacts/<target>/<kind>-<hash>` (kinds: `crash`, `slow`).
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example mutate -- \
//!     ipc_decode 300 [RNG_SEED] [MAX_LEN]
//! ```

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Inputs slower than this are reported (and saved) as `slow`.
const SLOW: Duration = Duration::from_secs(2);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

const INTERESTING: [u8; 12] = [
    0, 1, 2, 0x7f, 0x80, 0x81, 0xfe, 0xff, 0x3f, 0x40, 0xc0, 0x20,
];

fn mutate(rng: &mut Rng, data: &mut Vec<u8>, other: &[u8], max_len: usize) {
    for _ in 0..=rng.below(4) {
        let len = data.len();
        match rng.below(9) {
            0 if len > 0 => {
                let i = rng.below(len);
                data[i] ^= 1 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len);
                data[i] = rng.next() as u8;
            }
            2 if len > 0 => {
                let i = rng.below(len);
                data[i] = INTERESTING[rng.below(INTERESTING.len())];
            }
            3 => {
                let i = rng.below(len + 1);
                data.insert(i, INTERESTING[rng.below(INTERESTING.len())]);
            }
            4 if len > 0 => {
                let i = rng.below(len);
                let n = 1 + rng.below(8.min(len - i));
                data.drain(i..i + n);
            }
            5 if len > 0 => {
                // Copy a block elsewhere in the input.
                let from = rng.below(len);
                let n = 1 + rng.below(32.min(len - from));
                let block: Vec<u8> = data[from..from + n].to_vec();
                let at = rng.below(len + 1);
                data.splice(at..at, block);
            }
            6 if !other.is_empty() => {
                // Splice a block of another seed in.
                let from = rng.below(other.len());
                let n = 1 + rng.below(64.min(other.len() - from));
                let at = rng.below(len + 1);
                data.splice(at..at, other[from..from + n].iter().copied());
            }
            7 if len > 0 => {
                // A big varint (an announced length) in place.
                let i = rng.below(len);
                for (k, b) in [0xff, 0xff, 0xff, 0xff, 0x0f].iter().enumerate() {
                    if let Some(slot) = data.get_mut(i + k) {
                        *slot = *b;
                    }
                }
            }
            8 if len > 1 => {
                let i = rng.below(len);
                data.truncate(i.max(1));
            }
            _ => {}
        }
    }
    data.truncate(max_len);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(target) = args.first() else {
        eprintln!("usage: mutate TARGET SECONDS [RNG_SEED] [MAX_LEN]");
        std::process::exit(2);
    };
    let Some(harness) = ferrite_fuzz::harness(target) else {
        eprintln!("unknown target {target}");
        std::process::exit(2);
    };
    let seconds: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(60);
    let mut rng = Rng(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1) | 1);
    let max_len: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(16_384);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("corpus").join(target)) {
        let mut paths: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if let Ok(data) = fs::read(path) {
                seeds.push(data);
            }
        }
    }
    if seeds.is_empty() {
        seeds.push(vec![0]);
    }
    ferrite_fuzz::known::set_strict(true);
    // The panic message is the finding; the default hook prints it.
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let (mut runs, mut failures, mut slowest) = (0u64, 0u32, Duration::ZERO);
    while Instant::now() < deadline {
        let mut data = seeds[rng.below(seeds.len())].clone();
        let other = &seeds[rng.below(seeds.len())];
        mutate(&mut rng, &mut data, other, max_len);
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| harness(&data)));
        let took = start.elapsed();
        slowest = slowest.max(took);
        runs += 1;
        let kind = match (&result, took > SLOW) {
            (Err(_), _) => Some("crash"),
            (Ok(()), true) => Some("slow"),
            _ => None,
        };
        if let Some(kind) = kind {
            failures += 1;
            let hash = data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            });
            let dir = root.join("artifacts").join(target);
            let _ = fs::create_dir_all(&dir);
            let path = dir.join(format!("{kind}-{hash:016x}"));
            let _ = fs::write(&path, &data);
            eprintln!(
                "{kind} ({took:.2?}, {} bytes): {}",
                data.len(),
                path.display()
            );
            if failures >= 20 {
                break;
            }
        }
        // Inputs that work are kept as seeds, so mutations build on each
        // other (no coverage feedback: any survivor of a different length).
        if result.is_ok() && seeds.len() < 4096 && rng.below(64) == 0 {
            seeds.push(data);
        }
    }
    println!(
        "{target}: {runs} runs in {seconds} s, {failures} failures, slowest input {slowest:.2?}"
    );
}
