//! One place to get HTTP client builders from.
//!
//! By default these are plain `reqwest` builders. An application can install its own once at
//! startup, for example to pick a different TLS configuration, and every HTTP client Helios
//! creates afterwards uses it.
//!
//! There are two because the workspace links two `reqwest` majors: Helios' own code (consensus
//! RPC, checkpoint fallback) is on 0.12, while alloy, which carries execution RPC traffic, is on
//! 0.13.

use std::sync::OnceLock;

/// The `reqwest` version alloy's HTTP transport uses.
pub use reqwest_alloy;

type Hook = Box<dyn Fn() -> reqwest::ClientBuilder + Send + Sync>;
type AlloyHook = Box<dyn Fn() -> reqwest_alloy::ClientBuilder + Send + Sync>;

static HOOK: OnceLock<Hook> = OnceLock::new();
static ALLOY_HOOK: OnceLock<AlloyHook> = OnceLock::new();

/// Returned when a builder was already installed.
#[derive(Debug, thiserror::Error)]
#[error("an HTTP client builder is already installed")]
pub struct AlreadySet;

/// Installs `hook` as the source of client builders for Helios' own HTTP requests. Can only be
/// done once per process, and should happen before any client is built.
pub fn set_client_builder(
    hook: impl Fn() -> reqwest::ClientBuilder + Send + Sync + 'static,
) -> Result<(), AlreadySet> {
    HOOK.set(Box::new(hook)).map_err(|_| AlreadySet)
}

/// Same as [`set_client_builder`], for the clients handed to alloy (execution RPC).
pub fn set_alloy_client_builder(
    hook: impl Fn() -> reqwest_alloy::ClientBuilder + Send + Sync + 'static,
) -> Result<(), AlreadySet> {
    ALLOY_HOOK.set(Box::new(hook)).map_err(|_| AlreadySet)
}

/// Whether either builder has been replaced.
pub fn has_custom_client_builder() -> bool {
    HOOK.get().is_some() || ALLOY_HOOK.get().is_some()
}

/// A fresh client builder for Helios' own requests.
pub fn client_builder() -> reqwest::ClientBuilder {
    match HOOK.get() {
        Some(hook) => hook(),
        None => reqwest::Client::builder(),
    }
}

/// A fresh client builder for alloy's HTTP transport.
pub fn alloy_client_builder() -> reqwest_alloy::ClientBuilder {
    match ALLOY_HOOK.get() {
        Some(hook) => hook(),
        None => reqwest_alloy::Client::builder(),
    }
}
