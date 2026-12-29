#![cfg(feature = "test-fixtures")]

use std::process::{Command, Stdio};

use aer_runtime::{CaptureBuffer, Stream};

fn fixture(args: &[&str]) -> std::process::Output {
    // Only the bounded, deterministic fixture above is executed. This is
    // deliberately not a general-purpose supervisor or backend.
    Command::new(env!("CARGO_BIN_EXE_aer-test-fixture"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("launch native fixture")
}

#[test]
fn native_argument_vector_round_trips_without_shell() {
    let arguments = [
        "",
        "a b",
        "; $HOME &",
        "日本語",
        r#"a\"b"#,
        r"C:\path\",
        "%PATH%",
    ];
    let mut args = vec!["argv"];
    args.extend(arguments);
    let output = fixture(&args);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let mut expected = Vec::new();
    for arg in arguments {
        let bytes = arg.as_bytes();
        expected.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
        expected.extend_from_slice(bytes);
    }
    assert_eq!(output.stdout, expected);
}

#[test]
fn native_exit_status_and_binary_streams_are_preserved() {
    let output = fixture(&["exit"]);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, [0, 255, 10]);
    assert_eq!(output.stderr, [254, 0, 13]);

    let mut buffer = CaptureBuffer::new(4).unwrap();
    buffer.push(Stream::Stdout, &output.stdout);
    buffer.push(Stream::Stderr, &output.stderr);
    let capture = buffer.finish(true);
    assert_eq!(capture.stdout(), [0, 255, 10]);
    assert_eq!(capture.stderr(), [254]);
    assert!(capture.truncated());
    assert!(!capture.is_lossless());
}
