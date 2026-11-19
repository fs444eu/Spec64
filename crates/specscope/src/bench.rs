//! Benchmarks — throughput of small memory / CPU loops (same tests as the Python app),
//! and the CPU burner of the System Stability Test.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use sha2::{Digest, Sha256};

const BENCH_MB: usize = 256;
/// Seconds per test.
const BENCH_TIME: f64 = 1.5;

/// id, unit divisor, unit label
pub const BENCHMARKS: &[(&str, f64, &str)] = &[
    ("mem_read", 1e9, "GB/s"),
    ("mem_write", 1e9, "GB/s"),
    ("mem_copy", 1e9, "GB/s"),
    ("sha256", 1e6, "MB/s"),
    ("sha256_mt", 1e6, "MB/s"),
    ("zlib", 1e6, "MB/s"),
    ("zlib_mt", 1e6, "MB/s"),
];

pub fn unit(id: &str) -> &'static str {
    BENCHMARKS.iter().find(|b| b.0 == id).map(|b| b.2).unwrap_or("")
}

/// Run `f` until BENCH_TIME elapsed (after one warm-up); bytes per second.
fn repeat(mut f: impl FnMut(), nbytes: usize) -> f64 {
    f();
    let start = Instant::now();
    let mut done = 0usize;
    loop {
        f();
        done += nbytes;
        let elapsed = start.elapsed().as_secs_f64();
        if elapsed >= BENCH_TIME {
            return done as f64 / elapsed;
        }
    }
}

/// Random-looking bytes without a dependency (xorshift).
fn noise(n: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15 ^ (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1));
    let mut out = vec![0u8; n];
    for chunk in out.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let b = x.to_le_bytes();
        chunk.copy_from_slice(&b[..chunk.len()]);
    }
    out
}

fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

fn mem_read() -> f64 {
    let buf = vec![0u8; BENCH_MB << 20]; // zeros: the scan goes through it all
    repeat(|| {
        std::hint::black_box(memchr::memchr(1, std::hint::black_box(&buf)));
    }, buf.len())
}

fn mem_write() -> f64 {
    let mut buf = vec![0u8; BENCH_MB << 20];
    let n = buf.len();
    repeat(|| {
        std::hint::black_box(&mut buf).fill(0xA5);
    }, n)
}

fn mem_copy() -> f64 {
    let one = noise(1 << 20);
    let src: Vec<u8> = one.iter().copied().cycle().take(BENCH_MB << 20).collect();
    let mut dst = vec![0u8; src.len()];
    let n = src.len();
    repeat(|| {
        std::hint::black_box(&mut dst).copy_from_slice(std::hint::black_box(&src));
    }, n)
}

fn sha256() -> f64 {
    let block = noise(32 << 20);
    repeat(|| {
        std::hint::black_box(Sha256::digest(&block));
    }, block.len())
}

fn sha256_mt() -> f64 {
    let n = threads();
    let block = noise(16 << 20);
    repeat(|| {
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| std::hint::black_box(Sha256::digest(&block)));
            }
        });
    }, block.len() * n)
}

fn compressible(repeat_count: usize) -> Vec<u8> {
    let mut unit = b"SpecScope benchmark ".to_vec();
    unit.extend(noise(12));
    unit.iter().copied().cycle().take(unit.len() * repeat_count).collect()
}

fn zlib6(data: &[u8]) -> usize {
    let mut e = flate2::write::ZlibEncoder::new(Vec::with_capacity(data.len() / 4), flate2::Compression::new(6));
    e.write_all(data).unwrap();
    e.finish().unwrap().len()
}

fn zlib() -> f64 {
    let text = compressible(1 << 18); // ~8 MB, compressible
    repeat(|| {
        std::hint::black_box(zlib6(&text));
    }, text.len())
}

fn zlib_mt() -> f64 {
    let n = threads();
    let text = compressible(1 << 17);
    repeat(|| {
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| std::hint::black_box(zlib6(&text)));
            }
        });
    }, text.len() * n)
}

/// (value in the test's unit, unit label)
pub fn run(id: &str) -> Result<(f64, &'static str), String> {
    let (_, div, unit) = BENCHMARKS.iter().find(|b| b.0 == id).ok_or_else(|| format!("unknown benchmark {id}"))?;
    let bytes_per_s = match id {
        "mem_read" => mem_read(),
        "mem_write" => mem_write(),
        "mem_copy" => mem_copy(),
        "sha256" => sha256(),
        "sha256_mt" => sha256_mt(),
        "zlib" => zlib(),
        "zlib_mt" => zlib_mt(),
        _ => unreachable!(),
    };
    Ok((bytes_per_s / div, unit))
}

/// One CPU-burning thread per logical processor until `stop` is set.
pub fn start_stress(stop: Arc<AtomicBool>) {
    for _ in 0..threads() {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let block = noise(4 << 20);
            while !stop.load(Ordering::Relaxed) {
                std::hint::black_box(Sha256::digest(&block));
            }
        });
    }
}
