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
use helios_pq::{Algorithm, CheckpointStatement, PublicKey, SecretKey, SignedCheckpoint};

#[derive(Args)]
pub struct PqArgs {
    #[command(subcommand)]
    command: PqCommand,
}

#[derive(Subcommand)]
enum PqCommand {
    /// Generate an ML-DSA key pair.
    ///
    /// Writes the secret key to <OUT> (mode 0600 on Unix) and the public key to <OUT>.pub.
    Keygen {
        /// Where to write the secret key.
        #[arg(long)]
        out: PathBuf,
        /// ML-DSA parameter set: mldsa44, mldsa65 or mldsa87.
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

pub fn run(args: PqArgs) -> Result<()> {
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
    }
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
    write_secret(out, &format!("{}\n", sk.to_text()))?;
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
        None => SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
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

/// Reads a secret key file.
fn read_secret(path: &Path) -> Result<SecretKey> {
    let text = fs::read_to_string(path).wrap_err_with(|| format!("reading {}", path.display()))?;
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
