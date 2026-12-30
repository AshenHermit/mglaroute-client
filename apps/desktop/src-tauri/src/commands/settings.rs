use serde::Serialize;
use tauri::State;

use super::{AppState, CommandError, ConnectionStatus};
use crate::storage::models::Settings;
use crate::storage::repos::settings_repo;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPayload {
    pub auto_refetch_enabled: bool,
    pub refetch_interval_minutes: i64,
    pub auto_test_enabled: bool,
    pub test_interval_minutes: i64,
    pub test_current_server_enabled: bool,
    pub test_current_server_interval_seconds: i64,
    pub test_timeout_ms: i64,
    pub probe_core_retries: i64,
    pub probe_retry_delay_ms: i64,
    pub xray_startup_timeout_ms: i64,
    pub service_probe_body_bytes: i64,
    pub service_success_status_codes: String,
    #[serde(rename = "serviceDeepProbeEnabled")]
    pub service_probe_deep_enabled: bool,
    pub test_concurrency: i64,
    pub auto_reconnect_enabled: bool,
    pub reconnect_cooldown_seconds: i64,
    pub reconnect_instant_on_failed_test: bool,
    pub reconnect_failed_test_threshold: i64,
    pub reconnect_recovery_threshold: i64,
    pub reconnect_switch_tolerance_ms: i64,
    pub ping_url: String,
    pub local_proxy_port: i64,
    pub proxy_exclusions: String,
    pub system_proxy_enabled: bool,
    pub connection_host: String,
    pub remote_dns_enabled: bool,
    pub remote_dns_servers: Vec<String>,
}

impl From<Settings> for SettingsPayload {
    fn from(value: Settings) -> Self {
        Self {
            auto_refetch_enabled: value.auto_refetch_enabled,
            refetch_interval_minutes: value.refetch_interval_minutes,
            auto_test_enabled: value.auto_test_enabled,
            test_interval_minutes: value.test_interval_minutes,
            test_current_server_enabled: value.test_current_server_enabled,
            test_current_server_interval_seconds: value.test_current_server_interval_seconds,
            test_timeout_ms: value.test_timeout_ms,
            probe_core_retries: value.probe_core_retries,
            probe_retry_delay_ms: value.probe_retry_delay_ms,
            xray_startup_timeout_ms: value.xray_startup_timeout_ms,
            service_probe_body_bytes: value.service_probe_body_bytes,
            service_success_status_codes: value.service_success_status_codes,
            service_probe_deep_enabled: value.service_probe_deep_enabled,
            test_concurrency: value.test_concurrency,
            auto_reconnect_enabled: value.auto_reconnect_enabled,
            reconnect_cooldown_seconds: value.reconnect_cooldown_seconds,
            reconnect_instant_on_failed_test: value.reconnect_instant_on_failed_test,
            reconnect_failed_test_threshold: value.reconnect_failed_test_threshold,
            reconnect_recovery_threshold: value.reconnect_recovery_threshold,
            reconnect_switch_tolerance_ms: value.reconnect_switch_tolerance_ms,
            ping_url: value.ping_url,
            local_proxy_port: value.local_proxy_port,
            proxy_exclusions: value.proxy_exclusions,
            system_proxy_enabled: value.system_proxy_enabled,
            connection_host: value.connection_host,
            remote_dns_enabled: value.remote_dns_enabled,
            remote_dns_servers: value.remote_dns_servers,
        }
    }
}

#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> Result<SettingsPayload, CommandError> {
    let conn = state.inner.conn.lock().await;
    Ok(settings_repo::get(&conn)?.into())
}

fn clamp_current_server_interval(input: i64) -> i64 {
    input.clamp(1, 86_400)
}

fn clamp_service_probe_body_bytes(input: i64) -> i64 {
    input.clamp(0, 1_048_576)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn settings_update(
    state: State<'_, AppState>,
    auto_refetch_enabled: Option<bool>,
    refetch_interval_minutes: Option<i64>,
    auto_test_enabled: Option<bool>,
    test_interval_minutes: Option<i64>,
    test_current_server_enabled: Option<bool>,
    test_current_server_interval_seconds: Option<i64>,
    test_timeout_ms: Option<i64>,
    probe_core_retries: Option<i64>,
    probe_retry_delay_ms: Option<i64>,
    xray_startup_timeout_ms: Option<i64>,
    service_probe_body_bytes: Option<i64>,
    service_success_status_codes: Option<String>,
    service_deep_probe_enabled: Option<bool>,
    test_concurrency: Option<i64>,
    auto_reconnect_enabled: Option<bool>,
    reconnect_cooldown_seconds: Option<i64>,
    reconnect_instant_on_failed_test: Option<bool>,
    reconnect_failed_test_threshold: Option<i64>,
    reconnect_recovery_threshold: Option<i64>,
    reconnect_switch_tolerance_ms: Option<i64>,
    ping_url: Option<String>,
    local_proxy_port: Option<i64>,
    proxy_exclusions: Option<String>,
    system_proxy_enabled: Option<bool>,
    connection_host: Option<String>,
    remote_dns_enabled: Option<bool>,
    remote_dns_servers: Option<Vec<String>>,
) -> Result<SettingsPayload, CommandError> {
    settings_update_impl(
        &state,
        auto_refetch_enabled,
        refetch_interval_minutes,
        auto_test_enabled,
        test_interval_minutes,
        test_current_server_enabled,
        test_current_server_interval_seconds,
        test_timeout_ms,
        probe_core_retries,
        probe_retry_delay_ms,
        xray_startup_timeout_ms,
        service_probe_body_bytes,
        service_success_status_codes,
        service_deep_probe_enabled,
        test_concurrency,
        auto_reconnect_enabled,
        reconnect_cooldown_seconds,
        reconnect_instant_on_failed_test,
        reconnect_failed_test_threshold,
        reconnect_recovery_threshold,
        reconnect_switch_tolerance_ms,
        ping_url,
        local_proxy_port,
        proxy_exclusions,
        system_proxy_enabled,
        connection_host,
        remote_dns_enabled,
        remote_dns_servers,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn settings_update_impl(
    state: &AppState,
    auto_refetch_enabled: Option<bool>,
    refetch_interval_minutes: Option<i64>,
    auto_test_enabled: Option<bool>,
    test_interval_minutes: Option<i64>,
    test_current_server_enabled: Option<bool>,
    test_current_server_interval_seconds: Option<i64>,
    test_timeout_ms: Option<i64>,
    probe_core_retries: Option<i64>,
    probe_retry_delay_ms: Option<i64>,
    xray_startup_timeout_ms: Option<i64>,
    service_probe_body_bytes: Option<i64>,
    service_success_status_codes: Option<String>,
    service_deep_probe_enabled: Option<bool>,
    test_concurrency: Option<i64>,
    auto_reconnect_enabled: Option<bool>,
    reconnect_cooldown_seconds: Option<i64>,
    reconnect_instant_on_failed_test: Option<bool>,
    reconnect_failed_test_threshold: Option<i64>,
    reconnect_recovery_threshold: Option<i64>,
    reconnect_switch_tolerance_ms: Option<i64>,
    ping_url: Option<String>,
    local_proxy_port: Option<i64>,
    proxy_exclusions: Option<String>,
    system_proxy_enabled: Option<bool>,
    connection_host: Option<String>,
    remote_dns_enabled: Option<bool>,
    remote_dns_servers: Option<Vec<String>>,
) -> Result<SettingsPayload, CommandError> {
    let _permit = state.permit()?;
    let previous_settings = {
        let conn = state.inner.conn.lock().await;
        settings_repo::get(&conn)?
    };

    for value in [
        refetch_interval_minutes,
        test_interval_minutes,
        test_timeout_ms,
        reconnect_cooldown_seconds,
    ] {
        if value.is_some_and(|value| value <= 0) {
            return Err(CommandError::InvalidInput);
        }
    }
    if test_concurrency.is_some_and(|value| !(1..=20).contains(&value)) {
        return Err(CommandError::InvalidInput);
    }
    validate_hysteresis_settings(
        reconnect_failed_test_threshold,
        reconnect_recovery_threshold,
        reconnect_switch_tolerance_ms,
    )?;
    if local_proxy_port.is_some_and(|port| !(1..=65535).contains(&port)) {
        return Err(CommandError::InvalidInput);
    }
    validate_connection_host(connection_host.as_deref())?;
    validate_remote_dns_servers(remote_dns_servers.as_deref())?;
    if probe_core_retries.is_some_and(|value| !(0..=10).contains(&value))
        || probe_retry_delay_ms.is_some_and(|value| !(0..=10_000).contains(&value))
        || xray_startup_timeout_ms.is_some_and(|value| !(100..=60_000).contains(&value))
    {
        return Err(CommandError::InvalidInput);
    }

    let mut value = {
        let conn = state.inner.conn.lock().await;
        settings_repo::get(&conn)?
    };
    let was_current_server_testing = value.test_current_server_enabled;
    if let Some(input) = auto_refetch_enabled {
        value.auto_refetch_enabled = input;
    }
    if let Some(input) = refetch_interval_minutes {
        value.refetch_interval_minutes = input;
    }
    if let Some(input) = auto_test_enabled {
        value.auto_test_enabled = input;
    }
    if let Some(input) = test_interval_minutes {
        value.test_interval_minutes = input;
    }
    if let Some(input) = test_current_server_enabled {
        value.test_current_server_enabled = input;
    }
    if let Some(input) = test_current_server_interval_seconds {
        value.test_current_server_interval_seconds = clamp_current_server_interval(input);
    }
    if let Some(input) = test_timeout_ms {
        value.test_timeout_ms = input;
    }
    if let Some(input) = probe_core_retries {
        value.probe_core_retries = input;
    }
    if let Some(input) = probe_retry_delay_ms {
        value.probe_retry_delay_ms = input;
    }
    if let Some(input) = xray_startup_timeout_ms {
        value.xray_startup_timeout_ms = input;
    }
    if let Some(input) = service_probe_body_bytes {
        value.service_probe_body_bytes = clamp_service_probe_body_bytes(input);
    }
    if let Some(input) = service_success_status_codes {
        value.service_success_status_codes = input;
    }
    if let Some(input) = service_deep_probe_enabled {
        value.service_probe_deep_enabled = input;
    }
    if let Some(input) = test_concurrency {
        value.test_concurrency = input;
    }
    if let Some(input) = auto_reconnect_enabled {
        value.auto_reconnect_enabled = input;
    }
    if let Some(input) = reconnect_cooldown_seconds {
        value.reconnect_cooldown_seconds = input;
    }
    if let Some(input) = reconnect_instant_on_failed_test {
        value.reconnect_instant_on_failed_test = input;
    }
    if let Some(input) = reconnect_failed_test_threshold {
        value.reconnect_failed_test_threshold = input;
    }
    if let Some(input) = reconnect_recovery_threshold {
        value.reconnect_recovery_threshold = input;
    }
    if let Some(input) = reconnect_switch_tolerance_ms {
        value.reconnect_switch_tolerance_ms = input;
    }
    if let Some(input) = ping_url {
        value.ping_url = input;
    }
    if let Some(input) = local_proxy_port {
        value.local_proxy_port = input;
    }
    if let Some(input) = proxy_exclusions {
        value.proxy_exclusions = input;
    }
    if let Some(input) = system_proxy_enabled {
        value.system_proxy_enabled = input;
    }
    if let Some(input) = connection_host {
        value.connection_host = input;
    }
    if let Some(input) = remote_dns_enabled {
        value.remote_dns_enabled = input;
    }
    if let Some(input) = remote_dns_servers {
        value.remote_dns_servers = input;
    }
    {
        let conn = state.inner.conn.lock().await;
        settings_repo::update(&conn, &value)?;
    }
    state.reset_sample_streak();
    if !was_current_server_testing && value.test_current_server_enabled {
        state.reset_current_server_schedule();
    } else if was_current_server_testing && !value.test_current_server_enabled {
        // Feature turned off: stop any in-flight current-server probe. This is
        // the current domain's own cancel, independent of the mass cycle.
        state.cancel_current_probe();
    }
    let connection_affecting_change = previous_settings.connection_host != value.connection_host
        || previous_settings.remote_dns_enabled != value.remote_dns_enabled
        || previous_settings.remote_dns_servers != value.remote_dns_servers;
    if connection_affecting_change && !state.inner.android {
        let _connection_permit = state.connection_permit()?;
        // Re-read the live profile after taking the connection permit: a
        // reconnect may have switched servers between the start of this update
        // and here.
        let live_profile_id = {
            let runtime = state.inner.runtime.lock().await;
            matches!(
                runtime.connection.status,
                ConnectionStatus::Connected | ConnectionStatus::Connecting
            )
            .then(|| runtime.connection.profile_id.clone())
            .flatten()
        };
        if let Some(profile_id) = live_profile_id {
            // Snapshot the live runtime before the swap so a failure can restore
            // the exact child, config, relay and proxy ownership.
            let live_runtime = {
                let mut runtime = state.inner.runtime.lock().await;
                let child = runtime.child.take();
                let relay = runtime.auth_relay.take();
                let previous = runtime.previous.take();
                let config_path = runtime.config_path.take();
                let connection = runtime.connection.clone();
                (child, relay, previous, config_path, connection)
            };
            if let Err(error) =
                crate::commands::connection::connect_impl(&state, Some(profile_id.clone())).await
            {
                // Roll back SQLite, then restore the exact live runtime so the
                // old core, relay and proxy ownership survive a failed swap.
                {
                    let conn = state.inner.conn.lock().await;
                    if settings_repo::update(&conn, &previous_settings).is_err() {
                        return Err(CommandError::Storage);
                    }
                }
                {
                    let mut runtime = state.inner.runtime.lock().await;
                    let (child, relay, previous, config_path, connection) = live_runtime;
                    if child.is_none() {
                        return Err(error);
                    }
                    runtime.child = child;
                    runtime.auth_relay = relay;
                    runtime.previous = previous;
                    runtime.config_path = config_path;
                    runtime.connection = connection.clone();
                    crate::commands::shared::emit_connection(&connection);
                }
                return Err(error);
            }
            // Swap succeeded: stop the replaced core and relay and remove its
            // temp config so no orphaned xray process survives the swap.
            let (mut old_child, old_relay, _, old_config, _) = live_runtime;
            drop(old_relay);
            crate::commands::shared::stop_child(&mut old_child);
            crate::commands::shared::remove_config(&old_config);
        }
    }
    Ok(value.into())
}

fn validate_connection_host(input: Option<&str>) -> Result<(), CommandError> {
    if let Some(host) = input {
        if host != "127.0.0.1" && host != "0.0.0.0" {
            return Err(CommandError::InvalidInput);
        }
    }
    Ok(())
}

fn validate_remote_dns_servers(input: Option<&[String]>) -> Result<(), CommandError> {
    let Some(servers) = input else {
        return Ok(());
    };
    if servers.is_empty() {
        return Err(CommandError::InvalidInput);
    }
    let mut seen = std::collections::HashSet::new();
    for server in servers {
        let Some(rest) = server.strip_prefix("https://") else {
            return Err(CommandError::InvalidInput);
        };
        if rest.is_empty()
            || rest.starts_with('/')
            || rest.contains('@')
            || rest.contains('?')
            || rest.contains('#')
            || rest.contains(char::is_whitespace)
        {
            return Err(CommandError::InvalidInput);
        }
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        if host.is_empty() || path.is_empty() || host.contains(':') && host.matches(':').count() > 1 {
            return Err(CommandError::InvalidInput);
        }
        if let Some((_, port)) = host.rsplit_once(':') {
            if port.is_empty() || port.parse::<u16>().map(|p| p == 0).unwrap_or(true) {
                return Err(CommandError::InvalidInput);
            }
        }
        if !seen.insert(server.as_str()) {
            return Err(CommandError::InvalidInput);
        }
    }
    Ok(())
}

fn validate_hysteresis_settings(
    failed_threshold: Option<i64>,
    recovery_threshold: Option<i64>,
    switch_tolerance_ms: Option<i64>,
) -> Result<(), CommandError> {
    if failed_threshold.is_some_and(|value| !(1..=10).contains(&value))
        || recovery_threshold.is_some_and(|value| !(1..=10).contains(&value))
        || switch_tolerance_ms.is_some_and(|value| !(0..=5_000).contains(&value))
    {
        return Err(CommandError::InvalidInput);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{clamp_current_server_interval, clamp_service_probe_body_bytes, SettingsPayload};
    use crate::storage::models::Settings;

    #[test]
    fn service_probe_body_bytes_patch_is_clamped() {
        assert_eq!(clamp_service_probe_body_bytes(-5), 0);
        assert_eq!(clamp_service_probe_body_bytes(0), 0);
        assert_eq!(clamp_service_probe_body_bytes(32768), 32768);
        assert_eq!(clamp_service_probe_body_bytes(1_048_577), 1_048_576);
    }

    #[test]
    fn current_server_interval_patch_is_clamped() {
        assert_eq!(clamp_current_server_interval(0), 1);
        assert_eq!(clamp_current_server_interval(-5), 1);
        assert_eq!(clamp_current_server_interval(30), 30);
        assert_eq!(clamp_current_server_interval(86_401), 86_400);
    }

    #[test]
    fn settings_payload_uses_contract_field_name_for_deep_probe() {
        let payload = SettingsPayload::from(Settings::default());
        let value = serde_json::to_value(payload).unwrap();

        assert_eq!(value["serviceDeepProbeEnabled"], serde_json::json!(true));
        assert!(value.get("serviceProbeDeepEnabled").is_none());
    }

    #[test]
    fn settings_update_arg_keys_match_contract_schema() {
        let source = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../packages/contracts/src/schemas.ts"
        ));
        let schema_start = source
            .find("export const SettingsSchema = z.object({")
            .expect("SettingsSchema must exist");
        let schema_end = source[schema_start..]
            .find("});")
            .expect("SettingsSchema must close");
        let schema = &source[schema_start..schema_start + schema_end];
        let expected: std::collections::BTreeSet<String> = schema
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let key = trimmed.split(':').next()?.trim();
                (!key.is_empty()
                    && !key.starts_with("//")
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .then(|| key.to_string())
            })
            .collect();

        let command = include_str!("settings.rs");
        let fn_start = command
            .find("pub async fn settings_update(")
            .expect("settings_update must exist");
        let fn_end = command[fn_start..]
            .find(") -> Result<SettingsPayload, CommandError>")
            .expect("settings_update signature must close");
        let signature = &command[fn_start..fn_start + fn_end];
        let mut actual = std::collections::BTreeSet::new();
        for line in signature.lines().skip(1) {
            let trimmed = line.trim();
            let Some(name) = trimmed.split(':').next().map(str::trim) else {
                continue;
            };
            if name == "state" {
                continue;
            }
            let mut camel = String::new();
            let mut upper = false;
            for c in name.chars() {
                if c == '_' {
                    upper = true;
                } else if upper {
                    camel.extend(c.to_uppercase());
                    upper = false;
                } else {
                    camel.push(c);
                }
            }
            if !camel.is_empty() {
                actual.insert(camel);
            }
        }

        assert_eq!(
            actual, expected,
            "settings_update Rust arg keys (camelCase) must match SettingsSchema keys"
        );
        assert!(actual.contains("serviceDeepProbeEnabled"));
        assert!(actual.contains("reconnectFailedTestThreshold"));
        assert!(actual.contains("reconnectRecoveryThreshold"));
        assert!(actual.contains("reconnectSwitchToleranceMs"));
        assert!(actual.contains("probeCoreRetries"));
        assert!(actual.contains("probeRetryDelayMs"));
        assert!(actual.contains("xrayStartupTimeoutMs"));
    }

    #[test]
    fn validates_connection_host_and_remote_dns_servers() {
        use super::{validate_connection_host, validate_remote_dns_servers};
        use crate::commands::CommandError;
        assert!(validate_connection_host(Some("127.0.0.1")).is_ok());
        assert!(validate_connection_host(Some("0.0.0.0")).is_ok());
        for bad in ["localhost", "::", "192.168.0.1", ""] {
            assert_eq!(
                validate_connection_host(Some(bad)),
                Err(CommandError::InvalidInput)
            );
        }
        assert!(validate_remote_dns_servers(Some(&[
            "https://doh.pub/dns-query".to_string(),
            "https://dns.google/dns-query".to_string(),
        ]))
        .is_ok());
        for bad in [
            vec!["http://dns.google/dns-query".to_string()],
            vec!["https://dns.google/dns-query?x=1".to_string()],
            vec!["https://user:pw@dns.google/dns-query".to_string()],
            vec!["https://dns.google/dns-query#frag".to_string()],
            vec!["8.8.8.8".to_string()],
            vec!["https://".to_string()],
            vec![],
        ] {
            assert_eq!(
                validate_remote_dns_servers(Some(&bad)),
                Err(CommandError::InvalidInput)
            );
        }
    }

    #[test]
    fn settings_update_rejects_out_of_range_hysteresis_values() {
        use super::validate_hysteresis_settings;
        use crate::commands::CommandError;

        for (failed, recovery, tolerance) in [
            (Some(0), None, None),
            (Some(11), None, None),
            (None, Some(0), None),
            (None, Some(11), None),
            (None, None, Some(-1)),
            (None, None, Some(5_001)),
        ] {
            assert!(matches!(
                validate_hysteresis_settings(failed, recovery, tolerance),
                Err(CommandError::InvalidInput)
            ));
        }
        assert!(validate_hysteresis_settings(Some(1), Some(10), Some(0)).is_ok());
        assert!(validate_hysteresis_settings(Some(10), Some(1), Some(5_000)).is_ok());
        assert!(validate_hysteresis_settings(None, None, None).is_ok());
    }
}
