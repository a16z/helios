//! `helios pq ...`: experimental post-quantum key tools.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use alloy::primitives::B256;
use clap::{Args, Subcommand};
use eyre::{eyre, Result, WrapErr};
use helios_pq::{
    Algorithm, CheckpointPolicy, CheckpointStatement, DetachedSignature, PublicKey, SecretKey,
    SignedCheckpoint,
};
use serde::Deserialize;
use zeroize::Zeroizing;

#[derive(Args)]
pub struct PqArgs {
    #[command(subcommand)]
    command: PqCommand,
}

#[derive(Subcommand)]
enum PqCommand {
    /// Generate a post-quantum signing key pair (ML-DSA or SLH-DSA).
    ///
    /// Writes the secret key to <OUT> (mode 0600 on Unix) and the public key to <OUT>.pub.
    Keygen {
        /// Where to write the secret key.
        #[arg(long)]
        out: PathBuf,
        /// Parameter set: mldsa44, mldsa65, mldsa87, or slhdsa-sha2-128s (hash-based; much
        /// larger signatures and slower signing, but the most conservative assumption).
        #[arg(long, default_value = "mldsa65")]
        alg: Algorithm,
        /// Overwrite existing files.
        #[arg(long)]
        force: bool,
    },
    /// Sign a checkpoint block root and write a signed checkpoint file (JSON).
    SignCheckpoint {
        /// Secret key file from `helios pq keygen`. Repeat to add several signatures.
        #[arg(long = "key", required = true)]
        keys: Vec<PathBuf>,
        /// Network the checkpoint belongs to, e.g. mainnet.
        #[arg(long)]
        network: String,
        /// Beacon block root, 0x-prefixed hex.
        #[arg(long)]
        checkpoint: B256,
        /// Unix time to record as `issued_at`. Defaults to now.
        #[arg(long)]
        issued_at: Option<u64>,
        /// Output file. Prints to stdout if omitted.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Verify a signed checkpoint file against a set of trusted public keys.
    ///
    /// Prints the checkpoint on success and exits non-zero otherwise.
    VerifyCheckpoint {
        /// Signed checkpoint file.
        #[arg(long)]
        file: PathBuf,
        /// Network the checkpoint must be for.
        #[arg(long)]
        network: String,
        /// Trusted public key, either inline (`mldsa65:<hex>`) or a path to a `.pub` file.
        /// Repeat for several keys.
        #[arg(long = "trusted", required = true)]
        trusted: Vec<String>,
        /// How many distinct trusted keys must have signed.
        #[arg(long, default_value_t = 1)]
        threshold: usize,
    },
    /// Check whether HTTPS endpoints negotiate a hybrid post-quantum key exchange.
    ///
    /// Only the TLS handshake is performed; nothing is sent over HTTP. Exits non-zero if any
    /// endpoint fails the handshake, or with --require if any uses a classical key exchange.
    TlsCheck {
        /// https URLs to check, e.g. your consensus and execution RPCs.
        #[arg(required_unless_present = "network")]
        urls: Vec<String>,
        /// Also check the RPC endpoints configured for this network: the consensus, execution
        /// and fallback URLs from ~/.helios/helios.toml, or Helios' built-in default consensus
        /// RPC if the file doesn't set one.
        #[arg(long)]
        network: Option<String>,
        /// Fail unless every endpoint negotiates X25519MLKEM768.
        #[arg(long)]
        require: bool,
    },
    /// Write a detached signature for a file (e.g. helios.toml) to <FILE>.sig.
    SignFile {
        #[arg(long)]
        file: PathBuf,
        /// Secret key file to sign with.
        #[arg(long)]
        key: PathBuf,
    },
    /// Check <FILE>.sig against trusted keys.
    VerifyFile {
        #[arg(long)]
        file: PathBuf,
        /// Trusted public key, inline or a path to a `.pub` file. Repeat for several keys.
        #[arg(long = "trusted", required = true)]
        trusted: Vec<String>,
    },
    /// Add a signature to an existing signed checkpoint file, in place.
    CosignCheckpoint {
        /// Signed checkpoint file to update.
        #[arg(long)]
        file: PathBuf,
        /// Secret key file to sign with.
        #[arg(long)]
        key: PathBuf,
    },
}

fn run(args: PqArgs) -> Result<()> {
    match args.command {
        PqCommand::Keygen { out, alg, force } => keygen(&out, alg, force),
        PqCommand::SignCheckpoint {
            keys,
            network,
            checkpoint,
            issued_at,
            out,
        } => sign_checkpoint(&keys, network, checkpoint, issued_at, out.as_deref()),
        PqCommand::VerifyCheckpoint {
            file,
            network,
            trusted,
            threshold,
        } => verify_checkpoint(&file, &network, &trusted, threshold),
        PqCommand::CosignCheckpoint { file, key } => cosign_checkpoint(&file, &key),
        PqCommand::SignFile { file, key } => sign_file(&file, &key),
        PqCommand::VerifyFile { file, trusted } => {
            let pk = verify_file(&file, &trusted)?;
            println!(
                "{} signed by {} key {}",
                file.display(),
                pk.algorithm(),
                pk.key_id()
            );
            Ok(())
        }
        PqCommand::TlsCheck { .. } => unreachable!("async, handled by run_async"),
    }
}

/// Entry point for subcommands that need the async runtime.
pub async fn run_async(args: PqArgs) -> Result<()> {
    match args.command {
        PqCommand::TlsCheck {
            mut urls,
            network,
            require,
        } => {
            if let Some(network) = network {
                let config = dirs::home_dir()
                    .ok_or_else(|| eyre!("no home directory"))?
                    .join(".helios/helios.toml");
                urls.extend(configured_rpcs(&config, &network)?);
            }
            tls_check(&urls, require).await
        }
        _ => run(args),
    }
}

/// RPC URLs configured for `network`, in the order consensus, execution, fallback.
fn configured_rpcs(config: &Path, network: &str) -> Result<Vec<String>> {
    use figment::{
        providers::{Format, Toml},
        Figment,
    };
    #[derive(Deserialize, Default)]
    struct Rpcs {
        consensus_rpc: Option<String>,
        execution_rpc: Option<String>,
        fallback: Option<String>,
    }
    let rpcs: Rpcs = Figment::new()
        .merge(Toml::file(config).nested())
        .select(network)
        .extract()
        .wrap_err_with(|| format!("reading {}", config.display()))?;
    let default_consensus = || {
        network
            .parse::<helios_ethereum::config::networks::Network>()
            .ok()
            .and_then(|n| n.to_base_config().consensus_rpc)
            .map(|u| u.to_string())
    };
    let urls: Vec<String> = [
        rpcs.consensus_rpc.or_else(default_consensus),
        rpcs.execution_rpc,
        rpcs.fallback,
    ]
    .into_iter()
    .flatten()
    .collect();
    if urls.is_empty() {
        return Err(eyre!("no RPC URLs configured for `{network}`"));
    }
    Ok(urls)
}

async fn tls_check(urls: &[String], require: bool) -> Result<()> {
    use helios_pq::tls::{probe, webpki_roots, PqTlsPolicy};
    let mut failed = 0;
    for url in urls {
        if url.starts_with("http://") {
            // Common for a local node. There is no TLS to check, so it only fails --require.
            println!("{url}: plain http, no TLS");
            if require {
                failed += 1;
            }
            continue;
        }
        // Probe offering both kinds of group, so a classical server still gets reported.
        match probe(url, PqTlsPolicy::Prefer, webpki_roots()).await {
            Ok(info) => {
                println!("{url}: {info}");
                if require && !info.post_quantum {
                    failed += 1;
                }
            }
            Err(err) => {
                println!("{url}: handshake failed: {err}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(eyre!(
            "{failed} of {} endpoints failed the check",
            urls.len()
        ));
    }
    Ok(())
}

fn keygen(out: &Path, alg: Algorithm, force: bool) -> Result<()> {
    let pub_path = public_path(out);
    if !force {
        for path in [out, pub_path.as_path()] {
            if path.exists() {
                return Err(eyre!(
                    "{} already exists; pass --force to overwrite",
                    path.display()
                ));
            }
        }
    }
    let sk = SecretKey::generate(alg)?;
    let pk = sk.public_key();
    write_secret(out, &Zeroizing::new(format!("{}\n", sk.to_text().as_str())))?;
    fs::write(&pub_path, format!("{}\n", pk.to_text()))
        .wrap_err_with(|| format!("writing {}", pub_path.display()))?;
    println!("{alg} key {}", pk.key_id());
    println!("secret key: {}", out.display());
    println!("public key: {}", pub_path.display());
    Ok(())
}

fn sign_checkpoint(
    keys: &[PathBuf],
    network: String,
    checkpoint: B256,
    issued_at: Option<u64>,
    out: Option<&Path>,
) -> Result<()> {
    let keys = keys
        .iter()
        .map(|p| read_secret(p))
        .collect::<Result<Vec<_>>>()?;
    let issued_at = match issued_at {
        Some(t) => t,
        None => unix_now()?,
    };
    let statement = CheckpointStatement::new(network, checkpoint.0, issued_at);
    let signed = SignedCheckpoint::sign(statement, &keys.iter().collect::<Vec<_>>())?;
    let json = format!("{}\n", signed.to_json());
    match out {
        Some(path) => {
            fs::write(path, json).wrap_err_with(|| format!("writing {}", path.display()))?
        }
        None => print!("{json}"),
    }
    Ok(())
}

fn read_signed(file: &Path) -> Result<SignedCheckpoint> {
    let text = fs::read_to_string(file).wrap_err_with(|| format!("reading {}", file.display()))?;
    SignedCheckpoint::from_json(&text).wrap_err_with(|| format!("parsing {}", file.display()))
}

fn cosign_checkpoint(file: &Path, key: &Path) -> Result<()> {
    let mut signed = read_signed(file)?;
    let sk = read_secret(key)?;
    signed.add_signature(&sk)?;
    fs::write(file, format!("{}\n", signed.to_json()))
        .wrap_err_with(|| format!("writing {}", file.display()))?;
    eprintln!(
        "added {} signature from key {} ({} total)",
        sk.algorithm(),
        sk.public_key().key_id(),
        signed.signatures.len()
    );
    Ok(())
}

fn verify_checkpoint(
    file: &Path,
    network: &str,
    trusted: &[String],
    threshold: usize,
) -> Result<()> {
    let signed = read_signed(file)?;
    let trusted = trusted
        .iter()
        .map(|t| parse_trusted(t))
        .collect::<Result<Vec<_>>>()?;
    let checkpoint = signed.verify_threshold(network, &trusted, threshold)?;
    let signers = signed.valid_signers(&trusted)?;
    println!("{}", B256::from(checkpoint));
    for pk in signers {
        eprintln!("signed by {} key {}", pk.algorithm(), pk.key_id());
    }
    Ok(())
}

/// `<path>.sig`.
fn sig_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

fn sign_file(file: &Path, key: &Path) -> Result<()> {
    let contents = fs::read(file).wrap_err_with(|| format!("reading {}", file.display()))?;
    let sig = DetachedSignature::sign(&read_secret(key)?, &contents)?;
    let out = sig_path(file);
    fs::write(&out, format!("{}\n", sig.to_json()))
        .wrap_err_with(|| format!("writing {}", out.display()))?;
    eprintln!("wrote {}", out.display());
    Ok(())
}

/// Checks `<file>.sig` over `file` against `trusted` and returns the signing key.
pub(crate) fn verify_file(file: &Path, trusted: &[String]) -> Result<PublicKey> {
    let contents = fs::read(file).wrap_err_with(|| format!("reading {}", file.display()))?;
    verify_bytes(file, &contents, trusted)
}

/// Checks `<file>.sig` against `contents`, which the caller has already read from `file`.
fn verify_bytes(file: &Path, contents: &[u8], trusted: &[String]) -> Result<PublicKey> {
    let trusted = trusted
        .iter()
        .map(|t| parse_trusted(t))
        .collect::<Result<Vec<_>>>()?;
    let sig_file = sig_path(file);
    let sig = fs::read_to_string(&sig_file)
        .wrap_err_with(|| format!("reading {}", sig_file.display()))?;
    let sig = DetachedSignature::from_json(&sig)
        .wrap_err_with(|| format!("parsing {}", sig_file.display()))?;
    let pk = sig
        .verify(contents, &trusted)
        .wrap_err_with(|| format!("{} does not match {}", sig_file.display(), file.display()))?;
    Ok(pk.clone())
}

/// Reads helios.toml once and returns its contents. With `--config-signer`, the file must exist
/// and carry a valid signature from one of the signers, and it is the same bytes that were
/// verified that get returned, so the file can't change between the check and its use.
/// Without signers, a missing file gives an empty config, as before.
pub(crate) fn load_config(config: &Path, signers: &[String]) -> Result<String> {
    let bytes = match fs::read(config) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && signers.is_empty() => {
            return Ok(String::new())
        }
        Err(err) => {
            return Err(err).wrap_err_with(|| format!("reading {}", config.display()));
        }
    };
    if !signers.is_empty() {
        let pk = verify_bytes(config, &bytes, signers)?;
        tracing::info!(
            target: "helios::runner",
            key = %pk.key_id(),
            "config signature verified"
        );
    }
    String::from_utf8(bytes).wrap_err_with(|| format!("{} is not valid UTF-8", config.display()))
}

/// Default for `signed_checkpoint_max_age`, matching Helios' 14 day `max_checkpoint_age`.
pub(crate) const DEFAULT_SIGNED_CHECKPOINT_MAX_AGE: u64 = 1_209_600;

/// Signed checkpoint settings for `helios ethereum`. Each field can come from a flag or from the
/// network's section of helios.toml; flags win.
#[derive(Debug, Default, Deserialize, PartialEq)]
pub(crate) struct SignedCheckpointSettings {
    /// Path or http(s) URL of a signed checkpoint file.
    pub signed_checkpoint: Option<String>,
    /// Trusted keys, inline or as paths to `.pub` files.
    #[serde(default)]
    pub checkpoint_signers: Vec<String>,
    pub checkpoint_signer_threshold: Option<usize>,
    pub signed_checkpoint_max_age: Option<u64>,
}

impl SignedCheckpointSettings {
    /// Reads the settings from the `[<network>]` table of helios.toml contents. Missing keys
    /// simply give empty settings.
    pub(crate) fn from_toml(toml: &str, network: &str) -> Result<Self> {
        use figment::{
            providers::{Format, Toml},
            Figment,
        };
        Figment::new()
            .merge(Toml::string(toml).nested())
            .select(network)
            .extract()
            .wrap_err("reading signed checkpoint settings from helios.toml")
    }

    /// Overlays `flags` on top of `self`.
    pub(crate) fn merge(mut self, flags: SignedCheckpointSettings) -> Self {
        if flags.signed_checkpoint.is_some() {
            self.signed_checkpoint = flags.signed_checkpoint;
        }
        if !flags.checkpoint_signers.is_empty() {
            self.checkpoint_signers = flags.checkpoint_signers;
        }
        if flags.checkpoint_signer_threshold.is_some() {
            self.checkpoint_signer_threshold = flags.checkpoint_signer_threshold;
        }
        if flags.signed_checkpoint_max_age.is_some() {
            self.signed_checkpoint_max_age = flags.signed_checkpoint_max_age;
        }
        self
    }

    /// If a signed checkpoint is configured, verifies it and returns the checkpoint to start
    /// from. `explicit` is a checkpoint given with `--checkpoint`; it has to agree.
    pub(crate) async fn resolve(
        &self,
        network: &str,
        explicit: Option<B256>,
        now: u64,
    ) -> Result<Option<B256>> {
        let Some(source) = &self.signed_checkpoint else {
            if !self.checkpoint_signers.is_empty() {
                return Err(eyre!(
                    "checkpoint signers are configured but no signed checkpoint file was given"
                ));
            }
            return Ok(None);
        };
        if self.checkpoint_signers.is_empty() {
            return Err(eyre!(
                "a signed checkpoint needs at least one trusted key (--checkpoint-signer)"
            ));
        }
        let trusted = self
            .checkpoint_signers
            .iter()
            .map(|t| parse_trusted(t))
            .collect::<Result<Vec<_>>>()?;
        let policy = CheckpointPolicy {
            network: network.to_owned(),
            trusted,
            threshold: self.checkpoint_signer_threshold.unwrap_or(1),
            max_age_secs: self
                .signed_checkpoint_max_age
                .unwrap_or(DEFAULT_SIGNED_CHECKPOINT_MAX_AGE),
        };
        let signed = load_signed(source).await?;
        let checkpoint = B256::from(
            policy
                .check(&signed, now)
                .wrap_err_with(|| format!("rejecting signed checkpoint from {source}"))?,
        );
        if let Some(explicit) = explicit {
            if explicit != checkpoint {
                return Err(eyre!(
                    "--checkpoint {explicit} disagrees with the signed checkpoint {checkpoint}"
                ));
            }
        }
        Ok(Some(checkpoint))
    }
}

/// Largest signed checkpoint document we will download. A file with a few dozen ML-DSA-87
/// signatures is well under this.
const MAX_SIGNED_CHECKPOINT_BYTES: usize = 1 << 20;

/// Loads a signed checkpoint from a file path or an http(s) URL. Plain http is acceptable here:
/// the document is only trusted if its signatures check out.
async fn load_signed(source: &str) -> Result<SignedCheckpoint> {
    if !(source.starts_with("http://") || source.starts_with("https://")) {
        return read_signed(Path::new(source));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let mut resp = client
        .get(source)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .wrap_err_with(|| format!("fetching {source}"))?;
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_SIGNED_CHECKPOINT_BYTES {
            return Err(eyre!(
                "{source} is larger than {MAX_SIGNED_CHECKPOINT_BYTES} bytes"
            ));
        }
    }
    let text = String::from_utf8(body).wrap_err_with(|| format!("{source} is not UTF-8"))?;
    SignedCheckpoint::from_json(&text).wrap_err_with(|| format!("parsing {source}"))
}

/// Makes every HTTP client Helios builds from now on use rustls with `policy`, trusting
/// `roots`. Must be called before the client is built.
pub(crate) fn install_pq_tls(
    policy: helios_pq::tls::PqTlsPolicy,
    roots: rustls::RootCertStore,
) -> Result<()> {
    use helios_pq::tls::{alloy_reqwest_client_builder, reqwest_client_builder};
    // Fail now on a bad config rather than inside the hooks.
    let _ = reqwest_client_builder(policy, roots.clone())?;
    let alloy_roots = roots.clone();
    helios_common::http::set_client_builder(move || {
        reqwest_client_builder(policy, roots.clone()).expect("checked above")
    })?;
    helios_common::http::set_alloy_client_builder(move || {
        alloy_reqwest_client_builder(policy, alloy_roots.clone()).expect("checked above")
    })?;
    Ok(())
}

pub(crate) fn unix_now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// Reads a secret key file.
fn read_secret(path: &Path) -> Result<SecretKey> {
    let text = Zeroizing::new(
        fs::read_to_string(path).wrap_err_with(|| format!("reading {}", path.display()))?,
    );
    SecretKey::from_text(&text).wrap_err_with(|| format!("parsing {}", path.display()))
}

/// Accepts a public key in text form, or a path to a file holding one.
fn parse_trusted(value: &str) -> Result<PublicKey> {
    if let Ok(pk) = value.parse::<PublicKey>() {
        return Ok(pk);
    }
    let text = fs::read_to_string(value)
        .wrap_err_with(|| format!("`{value}` is neither a public key nor a readable file"))?;
    text.parse::<PublicKey>()
        .wrap_err_with(|| format!("parsing public key in {value}"))
}

/// `<path>.pub`, keeping any existing extension.
fn public_path(secret: &Path) -> PathBuf {
    let mut s = secret.as_os_str().to_owned();
    s.push(".pub");
    PathBuf::from(s)
}

fn write_secret(path: &Path, contents: &str) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .wrap_err_with(|| format!("writing {}", path.display()))?;
    // `mode` only applies when the file is created, so tighten an existing one too, before
    // anything secret is written to it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(contents.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;

    struct Fixture {
        dir: tempfile::TempDir,
        file: PathBuf,
        signers: Vec<String>,
        root: B256,
    }

    fn fixture(network: &str, issued_at: u64) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let keys: Vec<_> = (1..=2u8)
            .map(|i| SecretKey::from_seed(Algorithm::MlDsa44, [i; 32]))
            .collect();
        let root = B256::repeat_byte(0xab);
        let signed = SignedCheckpoint::sign(
            CheckpointStatement::new(network, root.0, issued_at),
            &[&keys[0]],
        )
        .unwrap();
        let file = dir.path().join("cp.json");
        fs::write(&file, signed.to_json()).unwrap();
        let signers = keys.iter().map(|k| k.public_key().to_text()).collect();
        Fixture {
            dir,
            file,
            signers,
            root,
        }
    }

    fn settings(f: &Fixture) -> SignedCheckpointSettings {
        SignedCheckpointSettings {
            signed_checkpoint: Some(f.file.display().to_string()),
            checkpoint_signers: f.signers.clone(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn nothing_configured_means_no_override() {
        let s = SignedCheckpointSettings::default();
        assert_eq!(s.resolve("mainnet", None, NOW).await.unwrap(), None);
    }

    #[tokio::test]
    async fn valid_signed_checkpoint_is_used() {
        let f = fixture("mainnet", NOW - 60);
        let s = settings(&f);
        assert_eq!(s.resolve("mainnet", None, NOW).await.unwrap(), Some(f.root));
        assert_eq!(
            s.resolve("mainnet", Some(f.root), NOW).await.unwrap(),
            Some(f.root)
        );
    }

    fn err(s: &SignedCheckpointSettings, explicit: Option<B256>) -> String {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        format!(
            "{:#}",
            rt.block_on(s.resolve("mainnet", explicit, NOW))
                .unwrap_err()
        )
    }

    #[test]
    fn rejections() {
        let f = fixture("mainnet", NOW - 60);
        let s = settings(&f);

        assert!(err(&s, Some(B256::ZERO)).contains("disagrees"));

        let mut two = settings(&f);
        two.checkpoint_signer_threshold = Some(2);
        assert!(err(&two, None).contains("only 1 of the required 2"));

        let mut short = settings(&f);
        short.signed_checkpoint_max_age = Some(30);
        assert!(err(&short, None).contains("older than the allowed 30s"));

        let mut no_signers = settings(&f);
        no_signers.checkpoint_signers.clear();
        assert!(err(&no_signers, None).contains("at least one trusted key"));

        let mut no_file = settings(&f);
        no_file.signed_checkpoint = None;
        assert!(err(&no_file, None).contains("no signed checkpoint file"));

        let other = fixture("sepolia", NOW);
        assert!(err(&settings(&other), None).contains("expected `mainnet`"));
    }

    #[test]
    fn reads_toml_and_flags_win() {
        let f = fixture("mainnet", NOW);
        let toml = f.dir.path().join("helios.toml");
        fs::write(
            &toml,
            format!(
                "[mainnet]\nconsensus_rpc = \"http://x\"\nsigned_checkpoint = {:?}\ncheckpoint_signers = [{:?}]\ncheckpoint_signer_threshold = 1\n\n[sepolia]\ncheckpoint_signer_threshold = 5\n",
                f.file.display().to_string(),
                f.signers[0],
            ),
        )
        .unwrap();
        let from_file =
            SignedCheckpointSettings::from_toml(&fs::read_to_string(&toml).unwrap(), "mainnet")
                .unwrap();
        assert_eq!(
            from_file.signed_checkpoint,
            Some(f.file.display().to_string())
        );
        assert_eq!(from_file.checkpoint_signers, vec![f.signers[0].clone()]);

        let merged = from_file.merge(SignedCheckpointSettings {
            checkpoint_signer_threshold: Some(2),
            ..Default::default()
        });
        assert_eq!(merged.checkpoint_signer_threshold, Some(2));
        assert_eq!(merged.checkpoint_signers.len(), 1);

        let empty = SignedCheckpointSettings::from_toml("", "mainnet");
        assert_eq!(empty.unwrap(), SignedCheckpointSettings::default());

        let other_network = SignedCheckpointSettings::from_toml("[sepolia]\nfoo = 1\n", "mainnet");
        assert_eq!(other_network.unwrap(), SignedCheckpointSettings::default());
    }

    /// Serves `body` once on a local port and returns the URL.
    fn serve_once(status: &str, body: String) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_owned();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        format!("http://{addr}/checkpoint.json")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetches_signed_checkpoint_over_http() {
        let f = fixture("mainnet", NOW);
        let mut s = settings(&f);
        s.signed_checkpoint = Some(serve_once("200 OK", fs::read_to_string(&f.file).unwrap()));
        assert_eq!(s.resolve("mainnet", None, NOW).await.unwrap(), Some(f.root));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tampered_download_is_rejected() {
        let f = fixture("mainnet", NOW);
        let body = fs::read_to_string(&f.file)
            .unwrap()
            .replace(&"ab".repeat(32), &"cd".repeat(32));
        let mut s = settings(&f);
        s.signed_checkpoint = Some(serve_once("200 OK", body));
        let err = format!("{:#}", s.resolve("mainnet", None, NOW).await.unwrap_err());
        assert!(err.contains("no valid signature"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn http_errors_are_reported() {
        let f = fixture("mainnet", NOW);
        let mut s = settings(&f);
        s.signed_checkpoint = Some(serve_once("404 Not Found", String::new()));
        let err = format!("{:#}", s.resolve("mainnet", None, NOW).await.unwrap_err());
        assert!(err.contains("404"), "{err}");
    }

    /// A local TLS server offering only `groups`, with a root store that trusts it.
    async fn tls_server(
        groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>,
    ) -> (String, rustls::RootCertStore) {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = rustls::crypto::CryptoProvider {
            kx_groups: groups,
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acceptor.accept(tcp).await {
                        // Read the request first; answering early confuses HTTP clients.
                        let mut buf = [0u8; 4096];
                        let _ = tls.read(&mut buf).await;
                        let _ = tls
                            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                            .await;
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        (format!("https://localhost:{port}/"), roots)
    }

    // The hooks are process-wide, so everything about them lives in this one test.
    #[tokio::test(flavor = "multi_thread")]
    async fn pq_tls_require_applies_to_both_http_stacks() {
        use rustls::crypto::aws_lc_rs::kx_group::{X25519, X25519MLKEM768};

        let (pq_url, pq_roots) = tls_server(vec![X25519MLKEM768]).await;
        let (classic_url, classic_roots) = tls_server(vec![X25519]).await;
        let mut roots = pq_roots;
        roots.roots.extend(classic_roots.roots);

        install_pq_tls(helios_pq::tls::PqTlsPolicy::Require, roots).unwrap();
        assert!(install_pq_tls(
            helios_pq::tls::PqTlsPolicy::Prefer,
            rustls::RootCertStore::empty()
        )
        .is_err());

        let client = helios_common::http::client_builder().build().unwrap();
        assert_eq!(
            client
                .get(&pq_url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok"
        );
        assert!(client.get(&classic_url).send().await.is_err());

        let alloy = helios_common::http::alloy_client_builder().build().unwrap();
        assert_eq!(
            alloy
                .get(&pq_url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok"
        );
        assert!(alloy.get(&classic_url).send().await.is_err());
    }

    #[test]
    fn load_config_verifies_the_bytes_it_returns() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("helios.toml");
        let key = SecretKey::from_seed(Algorithm::MlDsa44, [1; 32]);
        let trusted = vec![key.public_key().to_text()];
        let contents = "[mainnet]\nconsensus_rpc = \"https://example.org\"\n";

        // No file and no signers: empty config. No file but signers: an error.
        assert_eq!(load_config(&toml, &[]).unwrap(), "");
        assert!(load_config(&toml, &trusted).is_err());

        fs::write(&toml, contents).unwrap();
        // Unsigned, and no signers asked for: fine.
        assert_eq!(load_config(&toml, &[]).unwrap(), contents);
        // Signers asked for but no .sig.
        assert!(format!("{:#}", load_config(&toml, &trusted).unwrap_err()).contains(".sig"));

        let sig = DetachedSignature::sign(&key, contents.as_bytes()).unwrap();
        fs::write(sig_path(&toml), sig.to_json()).unwrap();
        assert_eq!(load_config(&toml, &trusted).unwrap(), contents);

        // Edited after signing.
        fs::write(&toml, format!("{contents}# edited\n")).unwrap();
        assert!(
            format!("{:#}", load_config(&toml, &trusted).unwrap_err()).contains("does not match")
        );
    }

    #[test]
    fn configured_rpcs_reads_toml_and_falls_back_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("helios.toml");
        fs::write(
            &toml,
            "[mainnet]\nexecution_rpc = \"https://exec.example\"\n\n[sepolia]\nconsensus_rpc = \"https://cons.example\"\nfallback = \"https://fb.example\"\n",
        )
        .unwrap();

        let mainnet = configured_rpcs(&toml, "mainnet").unwrap();
        assert_eq!(mainnet.len(), 2);
        assert!(
            mainnet[0].starts_with("https://"),
            "built-in default: {mainnet:?}"
        );
        assert_eq!(mainnet[1], "https://exec.example");

        assert_eq!(
            configured_rpcs(&toml, "sepolia").unwrap(),
            ["https://cons.example", "https://fb.example"]
        );
        assert!(configured_rpcs(&toml, "holesky").is_err());
    }
}
