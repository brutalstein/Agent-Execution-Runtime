use std::process::Command;

fn aer(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_aer"))
        .args(args)
        .output()
        .expect("launch phase-0 CLI")
}

#[test]
fn doctor_reports_unavailable_capabilities() {
    let output = aer(&["doctor"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("contract=0.1-draft"));
    assert!(stdout.contains("execution=unavailable"));
    assert!(stdout.contains("isolation=unavailable"));
}

#[test]
fn plan_validates_without_starting_a_program() {
    let output = aer(&["plan", "aer-nonexistent-program-53e1", "secret-sentinel"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.trim(), "valid request; not admitted or executed");
    assert!(!stdout.contains("secret-sentinel"));
}

#[test]
fn invalid_plan_fails() {
    let output = aer(&["plan", ""]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("EmptyProgram")
    );
}

#[test]
fn unknown_or_incomplete_commands_fail() {
    for args in [&[][..], &["run"][..], &["plan"][..], &["doctor", "x"][..]] {
        assert_eq!(aer(args).status.code(), Some(2));
    }
}
