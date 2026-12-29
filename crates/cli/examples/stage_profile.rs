//! Stage-by-stage high-resolution profiler for AER cold and warm execution.
use std::{env, fs, process::Command, time::Instant};

use aer_cli::{
    config::{OperatorConfig, resolve_config_path},
    engine::execute_request,
};
use aer_protocol::{Isolation, Limits, Network, Request, Requirements};
use aer_runtime::{CancellationToken, Runtime};

fn main() {
    let exe_dir = env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let aer_bin = exe_dir.join(if cfg!(windows) { "aer.exe" } else { "aer" });
    let temp = env::temp_dir().join(format!("aer-stage-prof-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp).unwrap();
    let cfg_path = temp.join("config.toml");

    assert!(
        Command::new(&aer_bin)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "init",
                "--trusted-local"
            ])
            .status()
            .unwrap()
            .success()
    );
    let mut approve = vec![
        "--config",
        cfg_path.to_str().unwrap(),
        "approve",
        "workload",
        "--exe",
        aer_bin.to_str().unwrap(),
        "--cwd",
        temp.to_str().unwrap(),
    ];
    if cfg!(windows) {
        approve.push("--with-system-root");
    }
    assert!(
        Command::new(&aer_bin)
            .args(approve)
            .status()
            .unwrap()
            .success()
    );

    // Warmup
    for _ in 0..3 {
        let _ = Command::new(&aer_bin).arg("--version").output().unwrap();
    }

    let n = 20;
    let mut direct_us = Vec::with_capacity(n);
    let mut load_us = Vec::with_capacity(n);
    let mut backend_new_us = Vec::with_capacity(n);
    let mut exec_warm_us = Vec::with_capacity(n);
    let mut exec_cold_inproc_us = Vec::with_capacity(n);
    let mut cli_cold_us = Vec::with_capacity(n);

    let cfg = OperatorConfig::load(&cfg_path).unwrap();
    let policy = cfg.policy.to_operator_policy();
    let prog = cfg.programs.get("workload").unwrap();
    let env_pairs: Vec<(String, String)> = prog
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    #[cfg(windows)]
    let warm_backend = aer_backend_windows::WindowsBackend::new(
        "workload".into(),
        prog.executable.clone(),
        prog.cwd.clone(),
        env_pairs.clone(),
    )
    .unwrap();
    #[cfg(unix)]
    let warm_backend = aer_backend_unix::UnixBackend::new(
        "workload".into(),
        prog.executable.clone(),
        prog.cwd.clone(),
        env_pairs.clone(),
    )
    .unwrap();

    let mut warm_runtime = Runtime::new(warm_backend, policy);
    let token = CancellationToken::default();

    let make_req = || Request {
        program: "workload".into(),
        args: vec!["--version".into()],
        requirements: Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        },
        limits: Limits::default(),
    };

    for _ in 0..n {
        let t = Instant::now();
        let out = Command::new(&aer_bin).arg("--version").output().unwrap();
        assert!(out.status.success());
        direct_us.push(t.elapsed().as_micros());

        let t = Instant::now();
        let resolved = resolve_config_path(Some(&cfg_path)).unwrap();
        let loaded = OperatorConfig::load(&resolved.path).unwrap();
        load_us.push(t.elapsed().as_micros());

        let t = Instant::now();
        #[cfg(windows)]
        let _b = aer_backend_windows::WindowsBackend::new(
            "workload".into(),
            prog.executable.clone(),
            prog.cwd.clone(),
            env_pairs.clone(),
        )
        .unwrap();
        #[cfg(unix)]
        let _b = aer_backend_unix::UnixBackend::new(
            "workload".into(),
            prog.executable.clone(),
            prog.cwd.clone(),
            env_pairs.clone(),
        )
        .unwrap();
        backend_new_us.push(t.elapsed().as_micros());

        let t = Instant::now();
        let r = warm_runtime.execute(make_req(), &token).unwrap();
        assert!(r.outcome().exited_zero());
        exec_warm_us.push(t.elapsed().as_micros());

        let t = Instant::now();
        let r = execute_request(&loaded, make_req(), &token).unwrap();
        assert!(r.outcome().exited_zero());
        exec_cold_inproc_us.push(t.elapsed().as_micros());

        let t = Instant::now();
        let out = Command::new(&aer_bin)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "run",
                "--",
                "workload",
                "--version",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        cli_cold_us.push(t.elapsed().as_micros());
    }

    let _ = fs::remove_dir_all(&temp);

    for (name, mut v) in [
        ("direct_native (Command::new)", direct_us),
        ("config_load (TOML+validate)", load_us),
        ("backend_new (canonicalize+env)", backend_new_us),
        ("warm_runtime.execute", exec_warm_us),
        ("inproc execute_request", exec_cold_inproc_us),
        ("full CLI `aer run`", cli_cold_us),
    ] {
        v.sort();
        let med = v[v.len() / 2] as f64 / 1000.0;
        let min = v[0] as f64 / 1000.0;
        let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)] as f64 / 1000.0;
        println!("{name:32} min={min:6.2}ms  median={med:6.2}ms  p95={p95:6.2}ms");
    }
}
