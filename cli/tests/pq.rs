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

const ROOT: &str = "0x2b7f4ec4cb4d3e8d0f6cbe2c1c6d1fd81c8f9b5e0f4f4a3b1f7f0e6e1d2c3b4a";

fn keygen(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let out = dir.join(name);
    let res = Command::new(HELIOS)
        .args(["pq", "keygen", "--alg", "mldsa44", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(res.status.success());
    out
}

fn pub_of(secret: &std::path::Path) -> std::path::PathBuf {
    let mut s = secret.as_os_str().to_owned();
    s.push(".pub");
    s.into()
}

#[test]
fn sign_then_verify_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "a");
    let file = dir.path().join("cp.json");

    let res = Command::new(HELIOS)
        .args(["pq", "sign-checkpoint", "--network", "mainnet"])
        .args(["--checkpoint", ROOT, "--issued-at", "1700000000", "--key"])
        .arg(&key)
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let signed =
        helios_pq::SignedCheckpoint::from_json(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(signed.statement.issued_at, 1_700_000_000);
    assert_eq!(signed.signatures.len(), 1);

    // Trusted key given as a path.
    let res = Command::new(HELIOS)
        .args(["pq", "verify-checkpoint", "--network", "mainnet", "--file"])
        .arg(&file)
        .arg("--trusted")
        .arg(pub_of(&key))
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&res.stdout).trim(), ROOT);

    // And inline.
    let inline = fs::read_to_string(pub_of(&key)).unwrap();
    let res = Command::new(HELIOS)
        .args(["pq", "verify-checkpoint", "--network", "mainnet", "--file"])
        .arg(&file)
        .args(["--trusted", inline.trim()])
        .output()
        .unwrap();
    assert!(res.status.success());
}

#[test]
fn verify_checkpoint_rejects_untrusted_and_wrong_network() {
    let dir = tempfile::tempdir().unwrap();
    let signer = keygen(dir.path(), "signer");
    let other = keygen(dir.path(), "other");
    let file = dir.path().join("cp.json");
    let res = Command::new(HELIOS)
        .args([
            "pq",
            "sign-checkpoint",
            "--network",
            "sepolia",
            "--checkpoint",
            ROOT,
            "--key",
        ])
        .arg(&signer)
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(res.status.success());

    let verify = |network: &str, trusted: &std::path::Path| {
        Command::new(HELIOS)
            .args(["pq", "verify-checkpoint", "--network", network, "--file"])
            .arg(&file)
            .arg("--trusted")
            .arg(pub_of(trusted))
            .output()
            .unwrap()
    };

    let res = verify("sepolia", &other);
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("no valid signature"));

    let res = verify("mainnet", &signer);
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("expected `mainnet`"));

    assert!(verify("sepolia", &signer).status.success());
}

#[test]
fn verify_checkpoint_rejects_tampered_root() {
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let res = Command::new(HELIOS)
        .args([
            "pq",
            "sign-checkpoint",
            "--network",
            "mainnet",
            "--checkpoint",
            ROOT,
            "--key",
        ])
        .arg(&key)
        .output()
        .unwrap();
    assert!(res.status.success());
    let tampered = String::from_utf8(res.stdout)
        .unwrap()
        .replace(&ROOT[2..], &format!("{}00", &ROOT[2..64]));
    let file = dir.path().join("cp.json");
    fs::write(&file, tampered).unwrap();

    let res = Command::new(HELIOS)
        .args(["pq", "verify-checkpoint", "--network", "mainnet", "--file"])
        .arg(&file)
        .arg("--trusted")
        .arg(pub_of(&key))
        .output()
        .unwrap();
    assert!(!res.status.success());
}

#[test]
fn cosign_then_verify_two_of_three() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        keygen(dir.path(), "a"),
        keygen(dir.path(), "b"),
        keygen(dir.path(), "c"),
    );
    let file = dir.path().join("cp.json");
    let res = Command::new(HELIOS)
        .args([
            "pq",
            "sign-checkpoint",
            "--network",
            "mainnet",
            "--checkpoint",
            ROOT,
            "--key",
        ])
        .arg(&a)
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(res.status.success());

    let verify = || {
        let mut cmd = Command::new(HELIOS);
        cmd.args([
            "pq",
            "verify-checkpoint",
            "--network",
            "mainnet",
            "--threshold",
            "2",
        ])
        .arg("--file")
        .arg(&file);
        for k in [&a, &b, &c] {
            cmd.arg("--trusted").arg(pub_of(k));
        }
        cmd.output().unwrap()
    };

    let res = verify();
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("only 1 of the required 2"));

    let res = Command::new(HELIOS)
        .args(["pq", "cosign-checkpoint", "--file"])
        .arg(&file)
        .arg("--key")
        .arg(&c)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let res = verify();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&res.stdout).trim(), ROOT);
}

#[test]
fn ethereum_refuses_to_start_from_an_untrusted_signed_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let signer = keygen(dir.path(), "signer");
    let other = keygen(dir.path(), "other");
    let file = dir.path().join("cp.json");
    let res = Command::new(HELIOS)
        .args([
            "pq",
            "sign-checkpoint",
            "--network",
            "mainnet",
            "--checkpoint",
            ROOT,
            "--key",
        ])
        .arg(&signer)
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(res.status.success());

    // HOME points at an empty dir so no real helios.toml is read. The client must exit before
    // touching the network.
    let res = Command::new(HELIOS)
        .env("HOME", dir.path())
        .args([
            "ethereum",
            "--consensus-rpc",
            "http://127.0.0.1:9",
            "--signed-checkpoint",
        ])
        .arg(&file)
        .arg("--checkpoint-signer")
        .arg(pub_of(&other))
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(1));
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(
        out.contains("no valid signature from a trusted key"),
        "{out}"
    );
}

#[test]
fn tls_check_reports_plain_http_and_fails_it_only_under_require() {
    let res = Command::new(HELIOS)
        .args(["pq", "tls-check", "http://127.0.0.1:9/"])
        .output()
        .unwrap();
    assert!(res.status.success());
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(out.contains("plain http, no TLS"), "{out}");

    let res = Command::new(HELIOS)
        .args(["pq", "tls-check", "--require", "http://127.0.0.1:9/"])
        .output()
        .unwrap();
    assert!(!res.status.success());
}

#[test]
fn tls_check_network_uses_helios_toml() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".helios")).unwrap();
    fs::write(
        home.path().join(".helios/helios.toml"),
        "[mainnet]\nconsensus_rpc = \"http://127.0.0.1:9\"\nexecution_rpc = \"http://127.0.0.1:10\"\n",
    )
    .unwrap();
    let res = Command::new(HELIOS)
        .env("HOME", home.path())
        .args(["pq", "tls-check", "--network", "mainnet"])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(out.contains("http://127.0.0.1:9: plain http"), "{out}");
    assert!(out.contains("http://127.0.0.1:10: plain http"), "{out}");
}

#[test]
fn pq_tls_flag_is_validated() {
    for sub in ["ethereum", "opstack"] {
        let help = Command::new(HELIOS).args([sub, "--help"]).output().unwrap();
        assert!(String::from_utf8_lossy(&help.stdout).contains("--pq-tls"));
    }
    let res = Command::new(HELIOS)
        .args(["opstack", "--network", "op-mainnet", "--pq-tls", "always"])
        .output()
        .unwrap();
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("unknown PQ TLS policy"));
}

#[test]
fn slh_dsa_and_ml_dsa_signers_can_share_a_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let ml = keygen(dir.path(), "ml");
    let slh = dir.path().join("slh");
    let res = Command::new(HELIOS)
        .args(["pq", "keygen", "--alg", "slhdsa-sha2-128s", "--out"])
        .arg(&slh)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(fs::read_to_string(pub_of(&slh))
        .unwrap()
        .starts_with("slhdsa-sha2-128s:"));

    let file = dir.path().join("cp.json");
    let res = Command::new(HELIOS)
        .args([
            "pq",
            "sign-checkpoint",
            "--network",
            "mainnet",
            "--checkpoint",
            ROOT,
        ])
        .arg("--key")
        .arg(&ml)
        .arg("--key")
        .arg(&slh)
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let res = Command::new(HELIOS)
        .args([
            "pq",
            "verify-checkpoint",
            "--network",
            "mainnet",
            "--threshold",
            "2",
            "--file",
        ])
        .arg(&file)
        .arg("--trusted")
        .arg(pub_of(&ml))
        .arg("--trusted")
        .arg(pub_of(&slh))
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(String::from_utf8_lossy(&res.stderr).contains("slhdsa-sha2-128s key"));
}

#[test]
fn sign_file_and_verify_file() {
    let dir = tempfile::tempdir().unwrap();
    let key = keygen(dir.path(), "k");
    let toml = dir.path().join("helios.toml");
    fs::write(
        &toml,
        "[mainnet]\nconsensus_rpc = \"https://example.org\"\n",
    )
    .unwrap();

    let run = |args: &[&str]| {
        Command::new(HELIOS)
            .args(["pq"])
            .args(args)
            .arg("--file")
            .arg(&toml)
            .output()
            .unwrap()
    };
    let key_s = key.to_str().unwrap();
    let pub_s = pub_of(&key).to_str().unwrap().to_owned();
    assert!(run(&["sign-file", "--key", key_s]).status.success());
    assert!(dir.path().join("helios.toml.sig").exists());
    let res = run(&["verify-file", "--trusted", &pub_s]);
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    fs::write(
        &toml,
        "[mainnet]\nconsensus_rpc = \"https://evil.example\"\n",
    )
    .unwrap();
    let res = run(&["verify-file", "--trusted", &pub_s]);
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("does not match"));
}

#[test]
fn config_signer_blocks_startup_on_unsigned_or_mis_signed_config() {
    let home = tempfile::tempdir().unwrap();
    let helios_dir = home.path().join(".helios");
    fs::create_dir_all(&helios_dir).unwrap();
    let toml = helios_dir.join("helios.toml");
    fs::write(&toml, "[mainnet]\nconsensus_rpc = \"http://127.0.0.1:9\"\n").unwrap();
    let trusted = keygen(home.path(), "trusted");
    let other = keygen(home.path(), "other");

    let start = || {
        Command::new(HELIOS)
            .env("HOME", home.path())
            .args(["ethereum", "--config-signer"])
            .arg(pub_of(&trusted))
            .output()
            .unwrap()
    };

    // No signature file at all.
    let res = start();
    assert_eq!(res.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&res.stdout).contains("helios.toml.sig"));

    // Signed, but by a key that isn't trusted.
    let res = Command::new(HELIOS)
        .args(["pq", "sign-file", "--key"])
        .arg(&other)
        .arg("--file")
        .arg(&toml)
        .output()
        .unwrap();
    assert!(res.status.success());
    let res = start();
    assert_eq!(res.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&res.stdout).contains("not trusted"));
}
