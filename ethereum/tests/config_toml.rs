use helios_ethereum::config::{cli::CliConfig, Config};

const TOML: &str = "[mainnet]\nexecution_rpc = \"https://exec.example\"\nmax_checkpoint_age = 42\n";

#[test]
fn from_toml_and_from_file_agree() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helios.toml");
    std::fs::write(&path, TOML).unwrap();
    let cli = CliConfig::default();

    let a = Config::from_toml(TOML, "mainnet", &cli);
    let b = Config::from_file(&path, "mainnet", &cli);
    assert_eq!(
        a.execution_rpc.as_ref().unwrap().as_str(),
        "https://exec.example/"
    );
    assert_eq!(a.max_checkpoint_age, 42);
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
}

#[test]
fn missing_file_is_an_empty_config() {
    let dir = tempfile::tempdir().unwrap();
    let cli = CliConfig::default();
    let a = Config::from_toml("", "mainnet", &cli);
    let b = Config::from_file(&dir.path().join("nope.toml"), "mainnet", &cli);
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    assert!(a.execution_rpc.is_none());
}
