use std::process::Command;

/// An unmanaged executable must be rejected before update discovery, including check mode.
#[test]
fn unmanaged_self_update_fails_without_network_access() {
    for args in [
        &["self-update"][..],
        &["self-update", "--check"][..],
        &["self-update", "--force"][..],
        &["self-update", "--recover"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(args)
            .env("RUST_LOG", "off")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("managed by install.ps1"), "{error}");
        assert!(error.starts_with("error: "), "{error:?}");
        assert_eq!(error.lines().count(), 1, "{error:?}");
        assert!(!error.contains('\x1b'), "{error:?}");
    }
}

/// An explicit root cannot redirect self-update to another Dokan installation.
#[test]
fn self_update_rejects_root_override_before_running() {
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["--root"])
        .arg(temp.path())
        .args(["self-update", "--check"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--root with self-update"),
        "{output:?}"
    );
}
