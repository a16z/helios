//! `helios pq ...`: experimental post-quantum key tools.

use std::{fs, io::Write, path::Path, path::PathBuf};

use clap::{Args, Subcommand};
use eyre::{eyre, Result, WrapErr};
use helios_pq::{Algorithm, SecretKey};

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
}

pub fn run(args: PqArgs) -> Result<()> {
    match args.command {
        PqCommand::Keygen { out, alg, force } => keygen(&out, alg, force),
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
