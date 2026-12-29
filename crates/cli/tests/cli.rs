use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aer-cli-test-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn config_path(&self) -> PathBuf {
        self.0.join("config.toml")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn aer(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aer"))
        .args(args)
        .env("AER_UNAPPROVED_HOST_SECRET", "must-not-leak")
        .output()
        .expect("launch aer CLI")
}

fn aer_with_cfg(cfg: &Path, args: &[&str]) -> Output {
    let mut full = vec!["--config", cfg.to_str().unwrap()];
    full.extend_from_slice(args);
    aer(&full)
}

#[cfg(feature = "test-fixtures")]
fn fixture_path() -> String {
    env!("CARGO_BIN_EXE_aer-cli-fixture").to_owned()
}

#[cfg(feature = "test-fixtures")]
fn init_and_approve_fixture(dir: &TempDir, alias: &str, cwd: &Path) {
    let cfg = dir.config_path();
    let init = aer_with_cfg(&cfg, &["init", "--trusted-local"]);
    assert!(init.status.success(), "{init:?}");
    let exe = fixture_path();
    let mut args = vec![
        "approve",
        alias,
        "--exe",
        &exe,
        "--cwd",
        cwd.to_str().unwrap(),
        "--env",
        "AER_CLI_TEST_ENV=explicit-val",
    ];
    if cfg!(windows) {
        args.push("--with-system-root");
    }
    let approved = aer_with_cfg(&cfg, &args);
    assert!(
        approved.status.success(),
        "approve failed: stdout={} stderr={}",
        String::from_utf8_lossy(&approved.stdout),
        String::from_utf8_lossy(&approved.stderr)
    );
}

#[test]
fn help_and_version_work() {
    let help = aer(&["--help"]);
    assert!(help.status.success());
    let stdout = String::from_utf8(help.stdout).unwrap();
    assert!(stdout.contains("doctor"));
    assert!(stdout.contains("approve"));
    assert!(stdout.contains("run"));

    let ver = aer(&["--version"]);
    assert!(ver.status.success());
    let vout = String::from_utf8(ver.stdout).unwrap();
    assert!(vout.contains("aer 0.1.0"));
    assert!(vout.contains("0.1-draft"));
}

#[test]
fn doctor_reports_honest_unconfigured_and_json_modes() {
    let dir = TempDir::new("doctor");
    let cfg = dir.config_path();
    let output = aer_with_cfg(&cfg, &["doctor"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("contract=0.1-draft"));
    assert!(stdout.contains("execution=unconfigured"));
    assert!(stdout.contains("ready_to_execute=false"));
    assert!(stdout.contains("isolation=unsupported"));
    assert!(stdout.contains("network_deny=unsupported"));

    let json_out = aer_with_cfg(&cfg, &["doctor", "--format", "json"]);
    assert!(json_out.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["ready_to_execute"], false);
    assert_eq!(parsed["execution_status"], "unconfigured");
    assert_eq!(parsed["filesystem_isolation"]["state"], "unsupported");
    assert_eq!(parsed["network_deny"]["state"], "unsupported");
}

#[test]
fn init_refuses_overwrite_without_force_and_config_path_resolves() {
    let dir = TempDir::new("init");
    let cfg = dir.config_path();

    let path_cmd = aer_with_cfg(&cfg, &["config", "path"]);
    assert!(path_cmd.status.success());
    assert_eq!(
        String::from_utf8(path_cmd.stdout).unwrap().trim(),
        cfg.display().to_string()
    );

    let first = aer_with_cfg(&cfg, &["init"]);
    assert!(first.status.success());
    assert!(cfg.is_file());

    // Default init must NOT authorize trusted-local execution.
    let doc = aer_with_cfg(&cfg, &["doctor", "--format", "json"]);
    let parsed: serde_json::Value = serde_json::from_slice(&doc.stdout).unwrap();
    assert_eq!(parsed["execution_status"], "not_authorized");
    assert_eq!(parsed["ready_to_execute"], false);

    // Repeated init without --force must fail closed with config_exists.
    let second = aer_with_cfg(&cfg, &["init", "--format", "json"]);
    assert_eq!(second.status.code(), Some(2));
    let err_json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["error"]["category"], "config_exists");

    // --force overwrites cleanly.
    let forced = aer_with_cfg(&cfg, &["init", "--trusted-local", "--force"]);
    assert!(forced.status.success());
}

#[test]
fn malformed_config_fails_closed_with_actionable_error() {
    let dir = TempDir::new("badcfg");
    let cfg = dir.config_path();
    fs::write(&cfg, "schema_version = 1\nunknown_field = true\n").unwrap();

    let out = aer_with_cfg(&cfg, &["run", "--format", "json", "--", "demo"]);
    assert_eq!(out.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["category"], "config_invalid");

    let doc = aer_with_cfg(&cfg, &["doctor", "--format", "json"]);
    assert!(doc.status.success());
    let doc_json: serde_json::Value = serde_json::from_slice(&doc.stdout).unwrap();
    assert_eq!(doc_json["config_status"], "misconfigured");
    assert_eq!(doc_json["ready_to_execute"], false);
}

#[test]
fn plan_validates_offline_without_echoing_secrets_or_starting_programs() {
    let dir = TempDir::new("plan-offline");
    let missing_cfg = dir.config_path();
    // Override AER_CONFIG to nonexistent path; plan without --config evaluates offline.
    let output = Command::new(env!("CARGO_BIN_EXE_aer"))
        .env("AER_CONFIG", &missing_cfg)
        .args(["plan", "aer-nonexistent-program-53e1", "secret-sentinel"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.trim(), "valid request; not admitted or executed");
    assert!(!stdout.contains("secret-sentinel"));

    let invalid = aer(&["plan", ""]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("EmptyProgram")
    );
}

#[test]
fn unknown_or_incomplete_commands_fail() {
    for args in [
        &[][..],
        &["run"][..],
        &["run", "git", "status"][..],
        &["run", "--"][..],
        &["plan"][..],
        &["doctor", "extra"][..],
        &["programs", "unknown"][..],
    ] {
        assert_eq!(aer(args).status.code(), Some(2), "args={args:?}");
    }
}

#[cfg(feature = "test-fixtures")]
#[test]
fn onboarding_approve_list_remove_and_config_show_redact_env_values() {
    let dir = TempDir::new("programs");
    let ws = dir.0.join("ws");
    fs::create_dir(&ws).unwrap();
    let cfg = dir.config_path();
    init_and_approve_fixture(&dir, "demo", &ws);

    // Duplicate approve without --replace fails with program_already_approved.
    let exe = fixture_path();
    let dup = aer_with_cfg(
        &cfg,
        &[
            "approve",
            "demo",
            "--exe",
            &exe,
            "--cwd",
            ws.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(dup.status.code(), Some(2));
    let dup_json: serde_json::Value = serde_json::from_slice(&dup.stdout).unwrap();
    assert_eq!(dup_json["error"]["category"], "program_already_approved");

    // `programs list` and `config show` must NEVER leak env values.
    let list = aer_with_cfg(&cfg, &["programs", "list", "--format", "json"]);
    assert!(list.status.success());
    let list_text = String::from_utf8(list.stdout).unwrap();
    assert!(list_text.contains("AER_CLI_TEST_ENV"));
    assert!(!list_text.contains("explicit-val"));

    let show = aer_with_cfg(&cfg, &["config", "show"]);
    assert!(show.status.success());
    let show_text = String::from_utf8(show.stdout).unwrap();
    assert!(show_text.contains("AER_CLI_TEST_ENV"));
    assert!(!show_text.contains("explicit-val"));

    // Doctor must now report ready_to_execute=true.
    let doc = aer_with_cfg(&cfg, &["doctor", "--format", "json"]);
    let doc_json: serde_json::Value = serde_json::from_slice(&doc.stdout).unwrap();
    assert_eq!(doc_json["ready_to_execute"], true);
    assert_eq!(doc_json["execution_status"], "ready");

    // Remove works and second remove fails with program_not_found.
    assert!(
        aer_with_cfg(&cfg, &["programs", "remove", "demo"])
            .status
            .success()
    );
    let rem2 = aer_with_cfg(&cfg, &["programs", "remove", "demo", "--format", "json"]);
    assert_eq!(rem2.status.code(), Some(2));
    let rem2_json: serde_json::Value = serde_json::from_slice(&rem2.stdout).unwrap();
    assert_eq!(rem2_json["error"]["category"], "program_not_found");
}

#[cfg(feature = "test-fixtures")]
#[test]
fn run_preserves_exact_args_unicode_binary_streams_env_cwd_and_exit_status() {
    let dir = TempDir::new("fidelity");
    let ws = dir.0.join("ws");
    fs::create_dir(&ws).unwrap();
    fs::write(ws.join("cwd-marker"), "ws-ok").unwrap();
    init_and_approve_fixture(&dir, "demo", &ws);
    let cfg = dir.config_path();

    // 1. Success text mode: pure workload stdout with zero AER contamination.
    let ok = aer_with_cfg(&cfg, &["run", "--", "demo", "ok"]);
    assert_eq!(ok.status.code(), Some(0));
    assert_eq!(ok.stdout, b"hello from aer\n");
    assert!(ok.stderr.is_empty());

    // 2. Exact literal arguments (empty, spaces, quotes, shell metachars, Unicode).
    let raw_args = ["", "a b", "; $HOME &", "日本語", r#"a\"b"#, "%PATH%"];
    let mut cmd_args = vec!["run", "--", "demo", "argv"];
    cmd_args.extend_from_slice(&raw_args);
    let argv = aer_with_cfg(&cfg, &cmd_args);
    assert_eq!(argv.status.code(), Some(0));
    let mut expected = Vec::new();
    for a in raw_args {
        expected.extend_from_slice(&(a.len() as u32).to_le_bytes());
        expected.extend_from_slice(a.as_bytes());
    }
    assert_eq!(argv.stdout, expected);
    assert!(argv.stderr.is_empty());

    // 3. Binary stdout + stderr + exact nonzero exit code (7) in both text and JSON.
    let bin = aer_with_cfg(&cfg, &["run", "--", "demo", "binary-exit"]);
    assert_eq!(bin.status.code(), Some(7));
    assert_eq!(bin.stdout, [0, 255, 10, 65]);
    assert_eq!(bin.stderr, [254, 0, 13, 66]);

    let bin_json = aer_with_cfg(
        &cfg,
        &["run", "--format", "json", "--", "demo", "binary-exit"],
    );
    assert_eq!(bin_json.status.code(), Some(7));
    let parsed: serde_json::Value = serde_json::from_slice(&bin_json.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["outcome"]["kind"], "exited");
    assert_eq!(parsed["outcome"]["exit_code"], 7);
    assert_eq!(parsed["cleanup"], "confirmed");
    assert_eq!(parsed["output"]["is_lossless"], true);
    assert!(parsed["output"]["stdout_utf8"].is_null());
    assert_eq!(parsed["output"]["stdout_base64"], "AP8KQQ==");
    assert_eq!(parsed["output"]["stderr_base64"], "/gANQg==");

    // 4. On Windows, DWORD exit code 256 is preserved in JSON and mapped to
    // nonzero CLI exit code 1 (never masked as 0). On Unix, process::exit
    // only keeps the low 8 bits, so test nonzero code 42 cross-platform.
    let code42 = aer_with_cfg(
        &cfg,
        &["run", "--format", "json", "--", "demo", "exit-code", "42"],
    );
    assert_eq!(code42.status.code(), Some(42));
    let p42: serde_json::Value = serde_json::from_slice(&code42.stdout).unwrap();
    assert_eq!(p42["ok"], false);
    assert_eq!(p42["outcome"]["exit_code"], 42);

    #[cfg(windows)]
    {
        let code256 = aer_with_cfg(
            &cfg,
            &["run", "--format", "json", "--", "demo", "exit-code", "256"],
        );
        assert_eq!(code256.status.code(), Some(1));
        let p256: serde_json::Value = serde_json::from_slice(&code256.stdout).unwrap();
        assert_eq!(p256["ok"], false);
        assert_eq!(p256["outcome"]["exit_code"], 256);
    }

    // 5. Explicit env, cwd, and closed stdin; host secret must NOT leak.
    let env_out = aer_with_cfg(&cfg, &["run", "--", "demo", "env-cwd"]);
    assert_eq!(env_out.status.code(), Some(0));
    assert_eq!(env_out.stdout, b"explicit-val:ws-ok");
}

#[cfg(feature = "test-fixtures")]
#[test]
fn run_enforces_output_budget_timeout_descendant_cleanup_and_rejects_unsupported_isolation() {
    let dir = TempDir::new("limits");
    let ws = dir.0.join("ws");
    fs::create_dir(&ws).unwrap();
    init_and_approve_fixture(&dir, "demo", &ws);
    let cfg = dir.config_path();

    // 1. Unsupported filesystem isolation MUST be rejected before launch (no silent downgrade).
    let iso = aer_with_cfg(
        &cfg,
        &[
            "run",
            "--isolation",
            "required",
            "--format",
            "json",
            "--",
            "demo",
            "ok",
        ],
    );
    assert_eq!(iso.status.code(), Some(2));
    let iso_json: serde_json::Value = serde_json::from_slice(&iso.stdout).unwrap();
    assert_eq!(iso_json["error"]["category"], "admission_rejected");

    // 2. Unsupported network denial MUST be rejected before launch.
    let net = aer_with_cfg(
        &cfg,
        &[
            "run",
            "--network",
            "deny",
            "--format",
            "json",
            "--",
            "demo",
            "ok",
        ],
    );
    assert_eq!(net.status.code(), Some(2));
    let net_json: serde_json::Value = serde_json::from_slice(&net.stdout).unwrap();
    assert_eq!(net_json["error"]["category"], "admission_rejected");

    // 3. Unapproved alias MUST be rejected with authorization_rejected.
    let unapproved = aer_with_cfg(&cfg, &["run", "--format", "json", "--", "not-approved"]);
    assert_eq!(unapproved.status.code(), Some(2));
    let un_json: serde_json::Value = serde_json::from_slice(&unapproved.stdout).unwrap();
    assert_eq!(un_json["error"]["category"], "authorization_rejected");

    // 4. Output budget enforcement reports explicit truncation & discarded bytes.
    let flood = aer_with_cfg(
        &cfg,
        &[
            "run",
            "--max-output",
            "1KiB",
            "--format",
            "json",
            "--",
            "demo",
            "flood",
        ],
    );
    assert_eq!(flood.status.code(), Some(0));
    let fl_json: serde_json::Value = serde_json::from_slice(&flood.stdout).unwrap();
    assert_eq!(fl_json["output"]["truncated"], true);
    assert_eq!(fl_json["output"]["streams_complete"], true);
    assert_eq!(fl_json["output"]["is_lossless"], false);
    assert!(fl_json["output"]["discarded_bytes"].as_u64().unwrap() > 0);

    // 5. Real timeout returns exit code 124 and confirmed cleanup.
    let started = Instant::now();
    let timed = aer_with_cfg(
        &cfg,
        &[
            "run",
            "--timeout",
            "400ms",
            "--format",
            "json",
            "--",
            "demo",
            "sleep",
        ],
    );
    assert_eq!(timed.status.code(), Some(124));
    assert!(started.elapsed() < Duration::from_secs(8));
    let t_json: serde_json::Value = serde_json::from_slice(&timed.stdout).unwrap();
    assert_eq!(t_json["outcome"]["kind"], "timed_out");
    assert_eq!(t_json["cleanup"], "confirmed");

    // 6. Descendant holding pipes is cleaned up and heartbeat stops.
    let desc = aer_with_cfg(
        &cfg,
        &["run", "--format", "json", "--", "demo", "descendant"],
    );
    let d_json: serde_json::Value = serde_json::from_slice(&desc.stdout).unwrap();
    assert_eq!(d_json["output"]["streams_complete"], true);
    let hb = fs::read(ws.join("heartbeat")).unwrap();
    thread::sleep(Duration::from_millis(250));
    assert_eq!(
        fs::read(ws.join("heartbeat")).unwrap(),
        hb,
        "descendant continued running after CLI returned"
    );

    // 7. Live cancellation through the reusable CLI dispatch pipeline returns 130.
    let token = aer_runtime::CancellationToken::default();
    let cancel_token = token.clone();
    let ready = ws.join("child-ready");
    let observer = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        while !ready.is_file() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        let started = ready.is_file();
        cancel_token.cancel();
        started
    });
    let dispatch_args: Vec<String> = [
        "--config",
        cfg.to_str().unwrap(),
        "run",
        "--timeout",
        "12s",
        "--",
        "demo",
        "ready-sleep",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let code = aer_cli::dispatch(&dispatch_args, &token);
    assert!(observer.join().unwrap(), "child never reached ready marker");
    assert_eq!(code, 130);

    // 8. Configured `plan` dry-run distinguishes admitted vs rejected without executing.
    let plan_ok = aer_with_cfg(&cfg, &["plan", "--format", "json", "--", "demo", "sleep"]);
    assert_eq!(plan_ok.status.code(), Some(0));
    let p_ok: serde_json::Value = serde_json::from_slice(&plan_ok.stdout).unwrap();
    assert_eq!(p_ok["ok"], true);
    assert_eq!(p_ok["status"], "admitted_and_authorized");

    let plan_bad = aer_with_cfg(
        &cfg,
        &[
            "plan",
            "--isolation",
            "required",
            "--format",
            "json",
            "--",
            "demo",
            "ok",
        ],
    );
    assert_eq!(plan_bad.status.code(), Some(2));
    let p_bad: serde_json::Value = serde_json::from_slice(&plan_bad.stdout).unwrap();
    assert_eq!(p_bad["ok"], false);
    assert_eq!(p_bad["status"], "rejected");
    assert_eq!(p_bad["error_category"], "admission_rejected");

    #[cfg(windows)]
    {
        let mut cfg_doc = aer_cli::config::OperatorConfig::load(&cfg).unwrap();
        cfg_doc.resources.windows.active_processes = Some(4);
        cfg_doc.resources.windows.committed_bytes = Some(256 * 1024 * 1024);
        cfg_doc.resources.windows.cpu_rate_percent = Some(50);
        cfg_doc.save(&cfg).unwrap();

        let res = aer_with_cfg(&cfg, &["run", "--format", "json", "--", "demo", "ok"]);
        assert_eq!(res.status.code(), Some(0));
        let parsed: serde_json::Value = serde_json::from_slice(&res.stdout).unwrap();
        assert_eq!(parsed["resources"]["config_status"], "configured");
        assert_eq!(parsed["resources"]["configured"]["max_tasks"], 4);
        assert_eq!(
            parsed["resources"]["configured"]["memory_bytes"],
            256 * 1024 * 1024
        );
        assert_eq!(parsed["resources"]["configured"]["cpu_rate_percent"], 50);
        assert_eq!(parsed["resources"]["observed_status"], "partial");
        assert!(parsed["resources"]["observed"]["cpu_usage_us"].is_u64());
        assert!(parsed["resources"]["observed"]["memory_oom_kill_events"].is_null());
    }
}

#[cfg(feature = "test-fixtures")]
#[test]
fn concurrent_cli_invocations_and_recoverable_failures_stay_isolated() {
    let dir = TempDir::new("concurrent");
    let ws = dir.0.join("ws");
    fs::create_dir(&ws).unwrap();
    fs::write(ws.join("cwd-marker"), "conc").unwrap();
    init_and_approve_fixture(&dir, "demo", &ws);
    let cfg = dir.config_path();

    // Launch failure (missing executable after approval) does not corrupt config or block valid alias.
    let gone = dir.0.join(if cfg!(windows) { "gone.exe" } else { "gone" });
    fs::copy(fixture_path(), &gone).unwrap();
    let mut approve_gone = vec![
        "approve",
        "gone",
        "--exe",
        gone.to_str().unwrap(),
        "--cwd",
        ws.to_str().unwrap(),
    ];
    if cfg!(windows) {
        approve_gone.push("--with-system-root");
    }
    assert!(aer_with_cfg(&cfg, &approve_gone).status.success());
    fs::remove_file(&gone).unwrap();

    let fail = aer_with_cfg(&cfg, &["run", "--format", "json", "--", "gone", "ok"]);
    assert_eq!(fail.status.code(), Some(2));

    // Concurrent CLI runs against the same config stay independent and valid.
    thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|idx| {
                let cfg = cfg.clone();
                scope.spawn(move || {
                    let arg = format!("worker-{idx}");
                    let out = aer_with_cfg(
                        &cfg,
                        &["run", "--format", "json", "--", "demo", "argv", &arg],
                    );
                    assert_eq!(out.status.code(), Some(0));
                    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
                    assert_eq!(parsed["ok"], true);
                    assert_eq!(parsed["cleanup"], "confirmed");
                    assert_eq!(parsed["output"]["is_lossless"], true);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    });
}
