//! Reproducible baseline overhead benchmark comparing direct native execution
//! against `aer run` (text and JSON modes) on identical local workloads.
//!
//! Run with:
//!   cargo build --workspace --release --locked
//!   cargo run --release --locked -p aer-cli --example baseline_bench
//!
//! Makes no comparative claims about Fastsh or RTK; measures AER's own CLI
//! startup, config loading, authorization, backend setup, launch, capture,
//! and receipt overhead against raw `std::process::Command`.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const WARMUP: usize = 5;
const SAMPLES: usize = 30;

fn main() {
    let exe_dir = env::current_exe()
        .expect("current_exe")
        .parent()
        .expect("examples dir")
        .parent()
        .expect("release dir")
        .to_path_buf();
    let aer_bin = exe_dir.join(if cfg!(windows) { "aer.exe" } else { "aer" });
    assert!(
        aer_bin.is_file(),
        "build release binary first: `cargo build --workspace --release --locked` (missing {})",
        aer_bin.display()
    );

    let temp = env::temp_dir().join(format!("aer-bench-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp).expect("create bench dir");
    let cfg = temp.join("config.toml");

    // Use `aer --version` as a deterministic, zero-external-dependency native
    // workload that runs identically on Windows, Linux, and macOS.
    let init = Command::new(&aer_bin)
        .args(["--config", cfg.to_str().unwrap(), "init", "--trusted-local"])
        .status()
        .expect("init");
    assert!(init.success());

    let mut approve_args = vec![
        "--config".to_owned(),
        cfg.to_str().unwrap().to_owned(),
        "approve".to_owned(),
        "workload".to_owned(),
        "--exe".to_owned(),
        aer_bin.to_str().unwrap().to_owned(),
        "--cwd".to_owned(),
        temp.to_str().unwrap().to_owned(),
    ];
    if cfg!(windows) {
        approve_args.push("--with-system-root".to_owned());
    }
    let approved = Command::new(&aer_bin)
        .args(&approve_args)
        .status()
        .expect("approve");
    assert!(approved.success());

    let expected = run_direct(&aer_bin);
    assert!(
        expected.starts_with("aer "),
        "unexpected baseline output: {expected:?}"
    );

    for _ in 0..WARMUP {
        assert_eq!(run_direct(&aer_bin), expected);
        assert_eq!(run_aer_text(&aer_bin, &cfg), expected);
        assert_eq!(run_aer_json(&aer_bin, &cfg), expected);
    }

    let mut direct_times = Vec::with_capacity(SAMPLES);
    let mut text_times = Vec::with_capacity(SAMPLES);
    let mut json_times = Vec::with_capacity(SAMPLES);

    // Paired interleaved execution to reduce host thermal/scheduling drift.
    for _ in 0..SAMPLES {
        let t0 = Instant::now();
        assert_eq!(run_direct(&aer_bin), expected);
        direct_times.push(t0.elapsed());

        let t1 = Instant::now();
        assert_eq!(run_aer_text(&aer_bin, &cfg), expected);
        text_times.push(t1.elapsed());

        let t2 = Instant::now();
        assert_eq!(run_aer_json(&aer_bin, &cfg), expected);
        json_times.push(t2.elapsed());
    }

    let _ = fs::remove_dir_all(&temp);

    let direct_stats = Stats::from(&mut direct_times);
    let text_stats = Stats::from(&mut text_times);
    let json_stats = Stats::from(&mut json_times);

    println!("AER Baseline Overhead Benchmark");
    println!(
        "os={} arch={} cpus={}",
        env::consts::OS,
        env::consts::ARCH,
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0)
    );
    println!(
        "aer_version={} warmup={} samples={}",
        env!("CARGO_PKG_VERSION"),
        WARMUP,
        SAMPLES
    );
    println!("workload=native `aer --version` (paired interleaved, exact stdout+exit verified)");
    println!(
        "direct_native : min={:.2}ms median={:.2}ms p95={:.2}ms max={:.2}ms",
        direct_stats.min_ms, direct_stats.median_ms, direct_stats.p95_ms, direct_stats.max_ms
    );
    println!(
        "aer_run_text  : min={:.2}ms median={:.2}ms p95={:.2}ms max={:.2}ms (median delta: {:+.2}ms)",
        text_stats.min_ms,
        text_stats.median_ms,
        text_stats.p95_ms,
        text_stats.max_ms,
        text_stats.median_ms - direct_stats.median_ms
    );
    println!(
        "aer_run_json  : min={:.2}ms median={:.2}ms p95={:.2}ms max={:.2}ms (median delta: {:+.2}ms)",
        json_stats.min_ms,
        json_stats.median_ms,
        json_stats.p95_ms,
        json_stats.max_ms,
        json_stats.median_ms - direct_stats.median_ms
    );
}

fn run_direct(bin: &PathBuf) -> String {
    let out = Command::new(bin).arg("--version").output().expect("direct");
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn run_aer_text(bin: &PathBuf, cfg: &Path) -> String {
    let out = Command::new(bin)
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "run",
            "--",
            "workload",
            "--version",
        ])
        .output()
        .expect("aer text");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn run_aer_json(bin: &PathBuf, cfg: &Path) -> String {
    let out = Command::new(bin)
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "run",
            "--format",
            "json",
            "--",
            "workload",
            "--version",
        ])
        .output()
        .expect("aer json");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["cleanup"], "confirmed");
    parsed["output"]["stdout_utf8"].as_str().unwrap().to_owned()
}

struct Stats {
    min_ms: f64,
    median_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

impl Stats {
    fn from(samples: &mut [Duration]) -> Self {
        samples.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let n = samples.len();
        let median = if n % 2 == 1 {
            ms(samples[n / 2])
        } else {
            (ms(samples[n / 2 - 1]) + ms(samples[n / 2])) / 2.0
        };
        let p95_idx = ((n as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1);
        Self {
            min_ms: ms(samples[0]),
            median_ms: median,
            p95_ms: ms(samples[p95_idx]),
            max_ms: ms(samples[n - 1]),
        }
    }
}
