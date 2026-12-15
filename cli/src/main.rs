use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::{
    path::PathBuf,
    process::exit,
    str::FromStr,
    sync::{Arc, Mutex},
};

use alloy::primitives::hex;
use alloy::primitives::B256;
use clap::{Args, Parser, Subcommand};
use dirs::home_dir;
use eyre::Result;
use figment::providers::Serialized;
use figment::value::Value;
use futures::executor::block_on;
use tracing::{error, info};
use tracing_subscriber::filter::{EnvFilter, LevelFilter};
use tracing_subscriber::FmtSubscriber;
use url::Url;

use helios_common::network_spec::NetworkSpec;
use helios_core::client::HeliosClient;
use helios_ethereum::config::{cli::CliConfig, Config as EthereumConfig};
use helios_ethereum::{EthereumClient, EthereumClientBuilder};
use helios_opstack::{config::Config as OpStackConfig, OpStackClient, OpStackClientBuilder};

mod pq;
mod tui;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Command::Pq(args) = cli.command {
        if let Err(err) = pq::run_async(args).await {
            eprintln!("error: {err:#}");
            exit(1);
        }
        return Ok(());
    }

    if !cli.tui {
        enable_tracer();
    }

    match cli.command {
        Command::Ethereum(ethereum) => {
            let client = ethereum.make_client().await;
            if cli.tui {
                if let Err(e) = tui::run(client).await {
                    error!(target: "helios::tui", "TUI error: {}", e);
                    exit(1);
                }
            } else {
                register_shutdown_handler(client);
                std::future::pending().await
            }
        }
        Command::OpStack(opstack) => {
            let client = opstack.make_client();
            if cli.tui {
                if let Err(e) = tui::run(client).await {
                    error!(target: "helios::tui", "TUI error: {}", e);
                    exit(1);
                }
            } else {
                register_shutdown_handler(client);
                std::future::pending().await
            }
        }
        Command::Pq(_) => unreachable!("handled above"),
    }

    Ok(())
}

fn enable_tracer() {
    let env_filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env()
        .expect("invalid env filter");

    let subscriber = FmtSubscriber::builder()
        .with_env_filter(env_filter)
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("subscriber set failed");
}

fn register_shutdown_handler<N: NetworkSpec>(client: HeliosClient<N>) {
    let shutdown_counter = Arc::new(Mutex::new(0));

    ctrlc::set_handler(move || {
        let mut counter = shutdown_counter.lock().unwrap();
        *counter += 1;

        let counter_value = *counter;

        if counter_value == 3 {
            info!(target: "helios::runner", "forced shutdown");
            exit(0);
        }

        info!(
            target: "helios::runner",
            "shutting down... press ctrl-c {} more times to force quit",
            3 - counter_value
        );

        if counter_value == 1 {
            let client = client.clone();
            std::thread::spawn(move || {
                block_on(client.shutdown());
                exit(0);
            });
        }
    })
    .expect("could not register shutdown handler");
}

#[derive(Parser)]
#[command(version, about)]
/// Helios is a fast, secure, and portable multichain light client
struct Cli {
    #[command(subcommand)]
    command: Command,

    #[arg(long, global = true, help = "Enable terminal user interface")]
    tui: bool,
}

#[derive(Subcommand)]
enum Command {
    #[command(name = "ethereum")]
    Ethereum(EthereumArgs),
    #[command(name = "opstack")]
    OpStack(OpStackArgs),
    /// Experimental post-quantum key and checkpoint tools.
    #[command(name = "pq")]
    Pq(pq::PqArgs),
}

#[derive(Args)]
struct EthereumArgs {
    #[arg(short, long, default_value = "mainnet")]
    network: String,
    #[arg(short = 'b', long, env)]
    rpc_bind_ip: Option<IpAddr>,
    #[arg(short = 'p', long, env)]
    rpc_port: Option<u16>,
    #[arg(short = 'w', long, env)]
    checkpoint: Option<B256>,
    #[arg(short, long, env, value_parser = parse_url)]
    execution_rpc: Option<Url>,
    #[arg(short, long, env, value_parser = parse_url)]
    consensus_rpc: Option<Url>,
    #[arg(short, long, env)]
    data_dir: Option<String>,
    #[arg(short = 'f', long, env, value_parser = parse_url)]
    fallback: Option<Url>,
    #[arg(short = 'l', long, env)]
    load_external_fallback: bool,
    #[arg(short = 's', long, env)]
    strict_checkpoint_age: bool,
    /// Experimental: start from the checkpoint in this ML-DSA signed checkpoint file or
    /// http(s) URL (see `helios pq sign-checkpoint`). Requires --checkpoint-signer.
    #[arg(long, env)]
    signed_checkpoint: Option<String>,
    /// Experimental: a public key trusted to sign checkpoints, inline or a path to a .pub
    /// file. Repeat for several keys.
    #[arg(long = "checkpoint-signer")]
    checkpoint_signers: Vec<String>,
    /// Experimental: how many distinct trusted keys must have signed the checkpoint.
    #[arg(long)]
    checkpoint_signer_threshold: Option<usize>,
    /// Experimental: maximum age in seconds of a signed checkpoint statement.
    #[arg(long)]
    signed_checkpoint_max_age: Option<u64>,
    /// Experimental: use rustls for all RPC traffic with hybrid post-quantum key exchange
    /// (X25519MLKEM768). `prefer` falls back to classical key exchange, `require` refuses
    /// servers that don't support it. Certificates are checked against the Mozilla root store.
    #[arg(long, env = "HELIOS_PQ_TLS")]
    pq_tls: Option<helios_pq::tls::PqTlsPolicy>,
    /// Experimental: refuse to start unless ~/.helios/helios.toml has a valid signature in
    /// helios.toml.sig from this key (see `helios pq sign-file`). Repeat for several keys.
    #[arg(long = "config-signer")]
    config_signers: Vec<String>,
}

impl EthereumArgs {
    async fn make_client(&self) -> EthereumClient {
        install_pq_tls_or_exit(self.pq_tls);
        let config_path = home_dir().unwrap().join(".helios/helios.toml");
        let toml = load_config_or_exit(&config_path, &self.config_signers);
        let mut cli_config = self.as_cli_config();
        match self.signed_checkpoint(&toml).await {
            Ok(Some(checkpoint)) => {
                info!(target: "helios::runner", %checkpoint, "using ML-DSA signed checkpoint");
                cli_config.checkpoint = Some(checkpoint);
            }
            Ok(None) => {}
            Err(err) => {
                error!(target: "helios::runner", "{err:#}");
                exit(1);
            }
        }
        let config = EthereumConfig::from_toml(&toml, &self.network, &cli_config);

        match EthereumClientBuilder::new()
            .with_file_db()
            .config(config)
            .build()
        {
            Ok(client) => client,
            Err(err) => {
                error!(target: "helios::runner", error = %err);
                exit(1);
            }
        }
    }

    async fn signed_checkpoint(&self, toml: &str) -> Result<Option<B256>> {
        let flags = pq::SignedCheckpointSettings {
            signed_checkpoint: self.signed_checkpoint.clone(),
            checkpoint_signers: self.checkpoint_signers.clone(),
            checkpoint_signer_threshold: self.checkpoint_signer_threshold,
            signed_checkpoint_max_age: self.signed_checkpoint_max_age,
        };
        pq::SignedCheckpointSettings::from_toml(toml, &self.network)?
            .merge(flags)
            .resolve(&self.network, self.checkpoint, pq::unix_now()?)
            .await
    }

    fn as_cli_config(&self) -> CliConfig {
        CliConfig {
            checkpoint: self.checkpoint,
            execution_rpc: self.execution_rpc.clone(),
            consensus_rpc: self.consensus_rpc.clone(),
            data_dir: self
                .data_dir
                .as_ref()
                .map(|s| PathBuf::from_str(s).expect("cannot find data dir")),
            rpc_bind_ip: self.rpc_bind_ip,
            rpc_port: self.rpc_port,
            fallback: self.fallback.clone(),
            load_external_fallback: true_or_none(self.load_external_fallback),
            strict_checkpoint_age: true_or_none(self.strict_checkpoint_age),
        }
    }
}

#[derive(Args, Debug)]
struct OpStackArgs {
    #[arg(short, long)]
    network: String,
    #[arg(short = 'b', long, env, default_value = "127.0.0.1")]
    rpc_bind_ip: Option<IpAddr>,
    #[arg(short = 'p', long, env, default_value = "8545")]
    rpc_port: Option<u16>,
    #[arg(short, long, env, value_parser = parse_url)]
    execution_rpc: Option<Url>,
    #[arg(short, long, env, value_parser = parse_url)]
    consensus_rpc: Option<Url>,
    #[arg(
        short = 'w',
        long = "ethereum-checkpoint",
        env = "ETHEREUM_CHECKPOINT",
        help = "Set custom weak subjectivity checkpoint for chosen Ethereum network. Helios uses this to sync and trustlessly fetch the correct unsafe signer address used by <NETWORK>"
    )]
    checkpoint: Option<B256>,
    #[arg(
        short = 'l',
        long = "ethereum-load-external-fallback",
        env = "ETHEREUM_LOAD_EXTERNAL_FALLBACK",
        help = "Enable fallback for weak subjectivity checkpoint. Use if --ethereum-checkpoint fails."
    )]
    load_external_fallback: bool,
    /// Experimental: use rustls for all RPC traffic with hybrid post-quantum key exchange
    /// (X25519MLKEM768). See `helios ethereum --help`.
    #[arg(long, env = "HELIOS_PQ_TLS")]
    pq_tls: Option<helios_pq::tls::PqTlsPolicy>,
    /// Experimental: refuse to start unless ~/.helios/helios.toml has a valid signature in
    /// helios.toml.sig from this key (see `helios pq sign-file`). Repeat for several keys.
    #[arg(long = "config-signer")]
    config_signers: Vec<String>,
}

impl OpStackArgs {
    fn make_client(&self) -> OpStackClient {
        install_pq_tls_or_exit(self.pq_tls);
        let config_path = home_dir().unwrap().join(".helios/helios.toml");
        let toml = load_config_or_exit(&config_path, &self.config_signers);
        let cli_provider = self.as_provider();
        let config = OpStackConfig::from_toml(&toml, &self.network, cli_provider);

        match OpStackClientBuilder::new().config(config).build() {
            Ok(client) => client,
            Err(err) => {
                error!(target: "helios::runner", error = %err);
                exit(1);
            }
        }
    }

    fn as_provider(&self) -> Serialized<HashMap<&str, Value>> {
        let mut user_dict = HashMap::new();

        if let Some(rpc) = &self.execution_rpc {
            user_dict.insert("execution_rpc", Value::from(rpc.to_string()));
        }

        if let Some(rpc) = &self.consensus_rpc {
            user_dict.insert("consensus_rpc", Value::from(rpc.to_string()));
        }

        if let (Some(ip), Some(port)) = (self.rpc_bind_ip, self.rpc_port) {
            let rpc_socket = SocketAddr::new(ip, port);
            user_dict.insert("rpc_socket", Value::from(rpc_socket.to_string()));
        }

        if let Some(ip) = self.rpc_bind_ip {
            user_dict.insert("rpc_bind_ip", Value::from(ip.to_string()));
        }

        if let Some(port) = self.rpc_port {
            user_dict.insert("rpc_port", Value::from(port));
        }

        if self.load_external_fallback {
            user_dict.insert("load_external_fallback", Value::from(true));
        }

        if let Some(checkpoint) = self.checkpoint {
            user_dict.insert("checkpoint", Value::from(hex::encode(checkpoint)));
        }

        Serialized::from(user_dict, &self.network)
    }
}

fn install_pq_tls_or_exit(policy: Option<helios_pq::tls::PqTlsPolicy>) {
    let Some(policy) = policy else { return };
    if let Err(err) = pq::install_pq_tls(policy, helios_pq::tls::webpki_roots()) {
        error!(target: "helios::runner", "{err:#}");
        exit(1);
    }
    info!(target: "helios::runner", %policy, "using rustls with post-quantum key exchange");
}

/// Reads helios.toml once, checking `--config-signer` against the same bytes.
fn load_config_or_exit(config_path: &std::path::Path, signers: &[String]) -> String {
    match pq::load_config(config_path, signers) {
        Ok(toml) => toml,
        Err(err) => {
            error!(target: "helios::runner", "{err:#}");
            exit(1);
        }
    }
}

fn true_or_none(b: bool) -> Option<bool> {
    if b {
        Some(b)
    } else {
        None
    }
}

fn parse_url(s: &str) -> Result<Url, url::ParseError> {
    Url::parse(s)
}
