use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::storage::models::Profile;

/// Immutable input for one xray process: everything needed to generate and run
/// a connection config. Cloning or rebuilding from the same inputs yields the
/// same serialized value; nothing is mutated after construction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub subscription_id: String,
    pub profile: Profile,
    pub proxy_port: u16,
    pub config_path: PathBuf,
    /// Reserved for the deferred anti-DPI service. Always `None` in MVP.
    pub anti_dpi: Option<()>,
    /// Desktop mixed inbound listen host (`127.0.0.1` or `0.0.0.0`).
    pub listen_host: String,
    /// Optional per-profile inbound credentials `(username, password)`.
    pub inbound_auth: Option<(String, String)>,
    /// Optional remote DoH server list for desktop connection configs.
    pub remote_dns: Option<Vec<String>>,
}

/// Build a snapshot from a profile, listen port and config directory.
///
/// The path is derived only from the profile identity, port and directory so
/// repeated calls are value-equal (no timestamps, random ids or side effects).
pub fn snapshot_for(profile: &Profile, port: u16, dir: &Path) -> ConfigSnapshot {
    snapshot_for_connection(profile, port, dir, "0.0.0.0", None, None)
}

/// Build a desktop connection snapshot with listen host, inbound credentials
/// and optional remote DNS servers. Probe callers keep using [`snapshot_for`].
pub fn snapshot_for_connection(
    profile: &Profile,
    port: u16,
    dir: &Path,
    listen_host: &str,
    inbound_auth: Option<(String, String)>,
    remote_dns: Option<Vec<String>>,
) -> ConfigSnapshot {
    let stem = if profile.id.is_empty() {
        &profile.server_id
    } else {
        &profile.id
    };
    ConfigSnapshot {
        subscription_id: profile.subscription_id.clone(),
        profile: profile.clone(),
        proxy_port: port,
        config_path: dir.join(format!("xray-{stem}-{port}.json")),
        anti_dpi: None,
        listen_host: listen_host.to_string(),
        inbound_auth,
        remote_dns: remote_dns.filter(|servers| !servers.is_empty()),
    }
}
