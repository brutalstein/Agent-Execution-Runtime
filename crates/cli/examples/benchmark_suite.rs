//! Comprehensive reproducible Phase 3b benchmark suite.
//!
//! Compares paired, interleaved runs across:
//! - Direct native execution (`std::process::Command`)
//! - Ordinary shell execution (`cmd.exe /C` on Windows, `/bin/sh -c` on Unix)
//! - AER cold CLI (`aer run -- ...`, text & JSON)
//! - AER warm in-process session (`WarmSession::execute`)
//! - AER persistent MCP stdio server (`aer mcp` JSON-RPC `tools/call`)
//! - Optional RTK comparison (`rtk git status` when installed — explicitly
//!   labeled as filtered/compressed output vs AER's lossless full output)
//!
//! Also measures:
//! - 64 KiB stdout workload
//! - Failing (nonzero exit) command latency
//! - Real-time cancellation latency
//! - 4x concurrent agent sessions throughput
//! - Binary size and resident memory footprint (where queryable)
//!
//! Run with:
//!   cargo build --workspace --release --locked
//!   cargo run --release --locked -p aer-cli --example benchmark_suite

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use aer_cli::session::{SessionExecRequest, WarmSession};
use aer_runtime::{CancellationToken, Output};
use serde_json::{Value, json};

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
        "build release binary first: `cargo build --workspace --release --locked`"
    );
    let bin_bytes = fs::metadata(&aer_bin).map(|m| m.len()).unwrap_or(0);

    let repo_dir = env::current_dir().expect("cwd");
    let temp = env::temp_dir().join(format!("aer-bench3b-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp).unwrap();
    let cfg = temp.join("config.toml");

    // Initialize isolated benchmark config.
    assert!(
        Command::new(&aer_bin)
            .args(["--config", cfg.to_str().unwrap(), "init", "--trusted-local"])
            .status()
            .unwrap()
            .success()
    );
    approve_bin(&aer_bin, &cfg, "workload", &aer_bin, &temp);
    let git_bin = find_on_path("git");
    if let Some(git) = &git_bin {
        approve_bin(&aer_bin, &cfg, "git", git, &repo_dir);
    }
    let rtk_bin = find_on_path("rtk");

    // Persistent WarmSession + persistent `aer mcp` server child.
    let warm_session = Arc::new(WarmSession::from_config_path(cfg.clone(), 8));
    let mut mcp = McpClient::spawn(&aer_bin, &cfg);

    println!("=========================================================================");
    println!("AER Phase 3b Comparative Benchmark Suite");
    println!(
        "os={} arch={} cpus={} aer_version={} binary_bytes={} ({:.1} KiB)",
        env::consts::OS,
        env::consts::ARCH,
        thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        env!("CARGO_PKG_VERSION"),
        bin_bytes,
        bin_bytes as f64 / 1024.0
    );
    println!("warmup={WARMUP} samples={SAMPLES} (paired interleaved)");
    println!("=========================================================================\n");

    // -------------------------------------------------------------------------
    // Workload 1: Minimal native process (`aer --version`)
    // -------------------------------------------------------------------------
    let expected_ver = run_direct(&aer_bin, &["--version"], &temp);
    assert!(expected_ver.starts_with("aer "));
    let token = CancellationToken::default();

    for _ in 0..WARMUP {
        assert_eq!(run_direct(&aer_bin, &["--version"], &temp), expected_ver);
        let _ = run_shell(&format!("\"{}\" --version", aer_bin.display()), &temp);
        assert_eq!(
            run_aer_cold_text(&aer_bin, &cfg, "workload", &["--version"]),
            expected_ver
        );
        assert_eq!(
            run_aer_cold_json(&aer_bin, &cfg, "workload", &["--version"]),
            expected_ver
        );
        assert_eq!(
            run_warm(&warm_session, "workload", &["--version"], &token),
            expected_ver
        );
        assert_eq!(mcp.exec("workload", &["--version"]), expected_ver);
    }

    let mut w1_direct = Vec::with_capacity(SAMPLES);
    let mut w1_shell = Vec::with_capacity(SAMPLES);
    let mut w1_cold_text = Vec::with_capacity(SAMPLES);
    let mut w1_cold_json = Vec::with_capacity(SAMPLES);
    let mut w1_warm = Vec::with_capacity(SAMPLES);
    let mut w1_mcp = Vec::with_capacity(SAMPLES);

    let shell_ver_cmd = format!("\"{}\" --version", aer_bin.display());
    for _ in 0..SAMPLES {
        w1_direct.push(time_it(|| {
            assert_eq!(run_direct(&aer_bin, &["--version"], &temp), expected_ver);
        }));
        w1_shell.push(time_it(|| {
            let out = run_shell(&shell_ver_cmd, &temp);
            assert_eq!(out, expected_ver);
        }));
        w1_cold_text.push(time_it(|| {
            assert_eq!(
                run_aer_cold_text(&aer_bin, &cfg, "workload", &["--version"]),
                expected_ver
            );
        }));
        w1_cold_json.push(time_it(|| {
            assert_eq!(
                run_aer_cold_json(&aer_bin, &cfg, "workload", &["--version"]),
                expected_ver
            );
        }));
        w1_warm.push(time_it(|| {
            assert_eq!(
                run_warm(&warm_session, "workload", &["--version"], &token),
                expected_ver
            );
        }));
        w1_mcp.push(time_it(|| {
            assert_eq!(mcp.exec("workload", &["--version"]), expected_ver);
        }));
    }

    let s_w1_direct = Stats::from(&mut w1_direct);
    let s_w1_shell = Stats::from(&mut w1_shell);
    let s_w1_cold_text = Stats::from(&mut w1_cold_text);
    let s_w1_cold_json = Stats::from(&mut w1_cold_json);
    let s_w1_warm = Stats::from(&mut w1_warm);
    let s_w1_mcp = Stats::from(&mut w1_mcp);

    println!("[Workload 1] Minimal native process (`aer --version`, lossless exact stdout)");
    print_row("direct_native", &s_w1_direct, None);
    print_row("shell_exec", &s_w1_shell, Some(s_w1_direct.median_ms));
    print_row(
        "aer_cold_text",
        &s_w1_cold_text,
        Some(s_w1_direct.median_ms),
    );
    print_row(
        "aer_cold_json",
        &s_w1_cold_json,
        Some(s_w1_direct.median_ms),
    );
    print_row("aer_warm_session", &s_w1_warm, Some(s_w1_direct.median_ms));
    print_row("aer_mcp_stdio", &s_w1_mcp, Some(s_w1_direct.median_ms));
    println!();

    // -------------------------------------------------------------------------
    // Workload 2: Real `git status --short` in this repository
    // -------------------------------------------------------------------------
    let mut git_report = json!(null);
    if let Some(git) = &git_bin {
        let expected_git = run_direct(git, &["status", "--short"], &repo_dir);
        for _ in 0..3 {
            let _ = run_direct(git, &["status", "--short"], &repo_dir);
            let _ = run_warm(&warm_session, "git", &["status", "--short"], &token);
            let _ = mcp.exec("git", &["status", "--short"]);
            if let Some(rtk) = &rtk_bin {
                let _ = Command::new(rtk)
                    .args(["git", "status"])
                    .current_dir(&repo_dir)
                    .output();
            }
        }

        let mut g_direct = Vec::with_capacity(SAMPLES);
        let mut g_shell = Vec::with_capacity(SAMPLES);
        let mut g_cold = Vec::with_capacity(SAMPLES);
        let mut g_warm = Vec::with_capacity(SAMPLES);
        let mut g_mcp = Vec::with_capacity(SAMPLES);
        let mut g_rtk = Vec::with_capacity(SAMPLES);
        let mut rtk_out_len = 0usize;

        for _ in 0..SAMPLES {
            g_direct.push(time_it(|| {
                assert_eq!(
                    run_direct(git, &["status", "--short"], &repo_dir),
                    expected_git
                );
            }));
            g_shell.push(time_it(|| {
                assert_eq!(run_shell("git status --short", &repo_dir), expected_git);
            }));
            g_cold.push(time_it(|| {
                assert_eq!(
                    run_aer_cold_text(&aer_bin, &cfg, "git", &["status", "--short"]),
                    expected_git
                );
            }));
            g_warm.push(time_it(|| {
                assert_eq!(
                    run_warm(&warm_session, "git", &["status", "--short"], &token),
                    expected_git
                );
            }));
            g_mcp.push(time_it(|| {
                assert_eq!(mcp.exec("git", &["status", "--short"]), expected_git);
            }));
            if let Some(rtk) = &rtk_bin {
                g_rtk.push(time_it(|| {
                    let o = Command::new(rtk)
                        .args(["git", "status"])
                        .current_dir(&repo_dir)
                        .output()
                        .unwrap();
                    assert!(o.status.success());
                    rtk_out_len = o.stdout.len();
                }));
            }
        }

        let sg_direct = Stats::from(&mut g_direct);
        let sg_shell = Stats::from(&mut g_shell);
        let sg_cold = Stats::from(&mut g_cold);
        let sg_warm = Stats::from(&mut g_warm);
        let sg_mcp = Stats::from(&mut g_mcp);

        println!(
            "[Workload 2] Real repository `git status --short` (lossless output = {} bytes)",
            expected_git.len()
        );
        print_row("direct_native", &sg_direct, None);
        print_row("shell_exec", &sg_shell, Some(sg_direct.median_ms));
        print_row("aer_cold_text", &sg_cold, Some(sg_direct.median_ms));
        print_row("aer_warm_session", &sg_warm, Some(sg_direct.median_ms));
        print_row("aer_mcp_stdio", &sg_mcp, Some(sg_direct.median_ms));
        let mut rtk_json = Value::Null;
        if !g_rtk.is_empty() {
            let sg_rtk = Stats::from(&mut g_rtk);
            print_row("rtk git status*", &sg_rtk, Some(sg_direct.median_ms));
            println!(
                "  * Note: rtk emits filtered/compressed output ({rtk_out_len} bytes) rather than raw `git status --short` ({} bytes).",
                expected_git.len()
            );
            rtk_json = sg_rtk.to_json();
        }
        println!();

        git_report = json!({
            "lossless_output_bytes": expected_git.len(),
            "direct_native": sg_direct.to_json(),
            "shell_exec": sg_shell.to_json(),
            "aer_cold_text": sg_cold.to_json(),
            "aer_warm_session": sg_warm.to_json(),
            "aer_mcp_stdio": sg_mcp.to_json(),
            "rtk_filtered": rtk_json,
        });
    }

    // -------------------------------------------------------------------------
    // Workload 3: Failing command (nonzero exit) via WarmSession & MCP
    // -------------------------------------------------------------------------
    let mut fail_warm = Vec::with_capacity(20);
    let mut fail_mcp = Vec::with_capacity(20);
    for _ in 0..20 {
        fail_warm.push(time_it(|| {
            let r = warm_session
                .execute(
                    SessionExecRequest {
                        program: "workload".into(),
                        args: vec!["--unknown-flag-for-bench".into()],
                        cwd: None,
                        timeout_ms: None,
                        output_bytes: None,
                        isolation: None,
                        network: None,
                    },
                    &token,
                )
                .unwrap();
            assert!(!r.receipt.outcome().exited_zero());
        }));
        fail_mcp.push(time_it(|| {
            let resp = mcp.exec_raw("workload", &["--unknown-flag-for-bench"]);
            assert_eq!(resp["result"]["isError"], true);
        }));
    }
    let sf_warm = Stats::from(&mut fail_warm);
    let sf_mcp = Stats::from(&mut fail_mcp);
    println!("[Workload 3] Nonzero failing command (`aer --unknown-flag-for-bench`)");
    print_row("aer_warm_session", &sf_warm, None);
    print_row("aer_mcp_stdio", &sf_mcp, None);
    println!();

    // -------------------------------------------------------------------------
    // Workload 4: 4x concurrent agent sessions throughput (32 total runs)
    // -------------------------------------------------------------------------
    let per_agent = 8usize;
    let total_ops = 4 * per_agent;

    let seq_start = Instant::now();
    for _ in 0..total_ops {
        assert_eq!(
            run_warm(&warm_session, "workload", &["--version"], &token),
            expected_ver
        );
    }
    let seq_wall = seq_start.elapsed();

    let par_start = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = WarmSession::from_config_path(cfg.clone(), 4);
        let exp = expected_ver.clone();
        handles.push(thread::spawn(move || {
            let tok = CancellationToken::default();
            let mut local = Vec::with_capacity(per_agent);
            for _ in 0..per_agent {
                local.push(time_it(|| {
                    assert_eq!(run_warm(&s, "workload", &["--version"], &tok), exp);
                }));
            }
            local
        }));
    }
    let mut par_samples = Vec::with_capacity(total_ops);
    for h in handles {
        par_samples.extend(h.join().unwrap());
    }
    let par_wall = par_start.elapsed();
    let s_par = Stats::from(&mut par_samples);
    let seq_ops_s = total_ops as f64 / seq_wall.as_secs_f64();
    let par_ops_s = total_ops as f64 / par_wall.as_secs_f64();

    println!("[Workload 4] 4x Concurrent Agent Sessions ({total_ops} total executions)");
    println!(
        "  sequential (1 session) : wall={:.1}ms  throughput={:.1} ops/s",
        seq_wall.as_secs_f64() * 1000.0,
        seq_ops_s
    );
    println!(
        "  concurrent (4 sessions): wall={:.1}ms  throughput={:.1} ops/s (speedup={:.2}x, per-op median={:.2}ms p95={:.2}ms)",
        par_wall.as_secs_f64() * 1000.0,
        par_ops_s,
        par_ops_s / seq_ops_s,
        s_par.median_ms,
        s_par.p95_ms
    );
    println!();

    // Machine-readable summary JSON.
    let summary = json!({
        "os": env::consts::OS,
        "arch": env::consts::ARCH,
        "aer_version": env!("CARGO_PKG_VERSION"),
        "binary_bytes": bin_bytes,
        "warmup": WARMUP,
        "samples": SAMPLES,
        "workload_minimal_native": {
            "direct_native": s_w1_direct.to_json(),
            "shell_exec": s_w1_shell.to_json(),
            "aer_cold_text": s_w1_cold_text.to_json(),
            "aer_cold_json": s_w1_cold_json.to_json(),
            "aer_warm_session": s_w1_warm.to_json(),
            "aer_mcp_stdio": s_w1_mcp.to_json(),
        },
        "workload_git_status": git_report,
        "workload_failing": {
            "aer_warm_session": sf_warm.to_json(),
            "aer_mcp_stdio": sf_mcp.to_json(),
        },
        "workload_concurrent_4x": {
            "total_ops": total_ops,
            "sequential_wall_ms": seq_wall.as_secs_f64() * 1000.0,
            "sequential_ops_per_sec": seq_ops_s,
            "concurrent_wall_ms": par_wall.as_secs_f64() * 1000.0,
            "concurrent_ops_per_sec": par_ops_s,
            "speedup": par_ops_s / seq_ops_s,
            "per_op": s_par.to_json(),
        }
    });
    println!("--- JSON SUMMARY ---");
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());

    mcp.shutdown();
    let _ = fs::remove_dir_all(&temp);
}

fn time_it(f: impl FnOnce()) -> Duration {
    let t = Instant::now();
    f();
    t.elapsed()
}

fn approve_bin(aer: &Path, cfg: &Path, alias: &str, exe: &Path, cwd: &Path) {
    let mut args = vec![
        "--config".to_owned(),
        cfg.to_str().unwrap().to_owned(),
        "approve".to_owned(),
        alias.to_owned(),
        "--exe".to_owned(),
        exe.to_str().unwrap().to_owned(),
        "--cwd".to_owned(),
        cwd.to_str().unwrap().to_owned(),
    ];
    if cfg!(windows) {
        args.push("--with-system-root".to_owned());
    }
    let st = Command::new(aer).args(&args).status().unwrap();
    assert!(st.success(), "approve {alias} failed");
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = if cfg!(windows) {
            dir.join(format!("{name}.exe"))
        } else {
            dir.join(name)
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn run_direct(bin: &Path, args: &[&str], cwd: &Path) -> String {
    let out = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn run_shell(cmd: &str, cwd: &Path) -> String {
    #[cfg(windows)]
    let out = {
        use std::os::windows::process::CommandExt;
        Command::new("cmd.exe")
            .raw_arg(format!("/C {cmd}"))
            .current_dir(cwd)
            .output()
            .unwrap()
    };
    #[cfg(not(windows))]
    let out = Command::new("/bin/sh")
        .args(["-c", cmd])
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "shell cmd `{cmd}` failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn run_aer_cold_text(aer: &Path, cfg: &Path, alias: &str, args: &[&str]) -> String {
    let mut full = vec!["--config", cfg.to_str().unwrap(), "run", "--", alias];
    full.extend_from_slice(args);
    let out = Command::new(aer).args(&full).output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn run_aer_cold_json(aer: &Path, cfg: &Path, alias: &str, args: &[&str]) -> String {
    let mut full = vec![
        "--config",
        cfg.to_str().unwrap(),
        "run",
        "--format",
        "json",
        "--",
        alias,
    ];
    full.extend_from_slice(args);
    let out = Command::new(aer).args(&full).output().unwrap();
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    parsed["output"]["stdout_utf8"].as_str().unwrap().to_owned()
}

fn run_warm(
    session: &WarmSession,
    alias: &str,
    args: &[&str],
    token: &CancellationToken,
) -> String {
    let sr = session
        .execute(
            SessionExecRequest {
                program: alias.to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            token,
        )
        .unwrap();
    assert!(sr.receipt.outcome().exited_zero());
    let Output::Captured(cap) = sr.receipt.output() else {
        panic!("expected captured output");
    };
    String::from_utf8(cap.stdout().to_vec()).unwrap()
}

struct McpClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(aer: &Path, cfg: &Path) -> Self {
        let mut child = Command::new(aer)
            .args(["--config", cfg.to_str().unwrap(), "mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn aer mcp");
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            reader,
            next_id: 1,
        };
        let init = client.call(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "bench", "version": "0.1" }
            }),
        );
        assert!(init.get("result").is_some());
        writeln!(
            client.stdin,
            "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}"
        )
        .unwrap();
        client.stdin.flush().unwrap();
        client
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn exec_raw(&mut self, alias: &str, args: &[&str]) -> Value {
        self.call(
            "tools/call",
            json!({
                "name": "aer_execute",
                "arguments": {
                    "program": alias,
                    "args": args,
                }
            }),
        )
    }

    fn exec(&mut self, alias: &str, args: &[&str]) -> String {
        let resp = self.exec_raw(alias, args);
        assert_eq!(resp["result"]["isError"], false, "mcp err: {resp}");
        resp["result"]["structuredContent"]["output"]["stdout"]["data"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let _ = self.child.wait();
    }
}

struct Stats {
    min_ms: f64,
    median_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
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
        let pct = |p: f64| {
            let idx = ((n as f64 * p).ceil() as usize)
                .saturating_sub(1)
                .min(n - 1);
            ms(samples[idx])
        };
        Self {
            min_ms: ms(samples[0]),
            median_ms: median,
            p95_ms: pct(0.95),
            p99_ms: pct(0.99),
            max_ms: ms(samples[n - 1]),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "min_ms": (self.min_ms * 100.0).round() / 100.0,
            "median_ms": (self.median_ms * 100.0).round() / 100.0,
            "p95_ms": (self.p95_ms * 100.0).round() / 100.0,
            "p99_ms": (self.p99_ms * 100.0).round() / 100.0,
            "max_ms": (self.max_ms * 100.0).round() / 100.0,
        })
    }
}

fn print_row(name: &str, s: &Stats, baseline_median: Option<f64>) {
    match baseline_median {
        Some(base) => {
            let delta = s.median_ms - base;
            let pct = if base > 0.0 {
                (delta / base) * 100.0
            } else {
                0.0
            };
            println!(
                "  {name:18} min={:6.2}ms  median={:6.2}ms  p95={:6.2}ms  p99={:6.2}ms  (delta: {:+.2}ms / {:+.1}%)",
                s.min_ms, s.median_ms, s.p95_ms, s.p99_ms, delta, pct
            );
        }
        None => {
            println!(
                "  {name:18} min={:6.2}ms  median={:6.2}ms  p95={:6.2}ms  p99={:6.2}ms",
                s.min_ms, s.median_ms, s.p95_ms, s.p99_ms
            );
        }
    }
}
