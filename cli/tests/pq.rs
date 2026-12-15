use std::{fs, process::Command};

use helios_pq::{PublicKey, SecretKey};

const HELIOS: &str = env!("CARGO_BIN_EXE_helios");

#[test]
fn keygen_writes_a_matching_pair() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("signer");
    let status = Command::new(HELIOS)
        .args(["pq", "keygen", "--alg", "mldsa44", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );

    let sk = SecretKey::from_text(&fs::read_to_string(&out).unwrap()).unwrap();
    let pk: PublicKey = fs::read_to_string(dir.path().join("signer.pub"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(sk.public_key(), pk);
    assert!(String::from_utf8_lossy(&status.stdout).contains(&pk.key_id()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn keygen_refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("k");
    fs::write(&out, "keep me").unwrap();
    let res = Command::new(HELIOS)
        .args(["pq", "keygen", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("--force"));
    assert_eq!(fs::read_to_string(&out).unwrap(), "keep me");

    let res = Command::new(HELIOS)
        .args(["pq", "keygen", "--force", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(res.status.success());
    assert!(SecretKey::from_text(&fs::read_to_string(&out).unwrap()).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "an overwritten key file must not keep looser permissions"
        );
    }
}

#[test]
fn unknown_algorithm_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let res = Command::new(HELIOS)
        .args(["pq", "keygen", "--alg", "rsa2048", "--out"])
        .arg(dir.path().join("k"))
        .output()
        .unwrap();
    assert!(!res.status.success());
}
