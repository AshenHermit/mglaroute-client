//! Probe cycle: parallel per-server xray probes with per-server events and
//! watch-based cancellation, result persistence and sorting. Testable via
//! [`ProbeTransport`] injection.

use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{watch, Semaphore};

use crate::core::config::build_probe_config_with_asset_dir;
use crate::core::job::JobHandle;
use crate::core::snapshot::ConfigSnapshot;
use crate::core::supervisor::{spawn_with_dir, wait_for_port, ChildGuard};
use crate::probe::service_urls::resolve_service_urls;
use crate::probe::temp::ProbeTempFiles;
use crate::probe::delay::{median_latency, ping_once};
use crate::probe::check_service_profile;
use crate::service_profiles::decode_test_urls;
use crate::storage::models::{Profile, ServiceProfile, Settings};
use crate::storage::repos::{profile_repo, service_profile_repo};

/// Default startup timeout for a temporary core accepting its loopback inbound.
/// Runtime value comes from `settings.xray_startup_timeout_ms`.
pub const XRAY_STARTUP_TIMEOUT_MS: u64 = 2000;

/// Default infrastructure retry count for a failed core startup (port timeout,
/// spawn error). Network-level results are never retried. Runtime value comes
/// from `settings.probe_core_retries`.
pub const PROBE_CORE_RETRIES: usize = 2;
/// Default delay between startup retries (`settings.probe_retry_delay_ms`).
pub const PROBE_RETRY_DELAY_MS: u64 = 200;
/// Gap between the two status-only ping GETs.
const PROBE_PING_GAP_MS: u64 = 100;

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("probe cancelled")]
    Cancelled,
    #[error("storage failure: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("config failure: {0}")]
    Config(#[from] crate::core::config::ConfigError),
    #[error("serialization failure: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("supervisor failure: {0}")]
    Supervisor(#[from] crate::core::supervisor::SupervisorError),
}

pub type Result<T> = std::result::Result<T, ProbeError>;

/// Command result; serialized to the TS `ProbeResult` (`finishedAt`, `cancelled`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeOutcome {
    pub tested: usize,
    pub sorted: usize,
    pub finished_at: DateTime<Utc>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeServerStatus {
    Testing,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeServiceResult {
    pub service_profile_id: String,
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub failure_code: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeServerEvent {
    pub profile_id: String,
    pub status: ProbeServerStatus,
    pub latency_ms: Option<u64>,
    pub service_results: Vec<ProbeServiceResult>,
    /// `current` events patch only their row; `mass` events drive run state.
    #[serde(default)]
    pub scope: ProbeScope,
}

impl Default for ProbeServerEvent {
    fn default() -> Self {
        Self {
            profile_id: String::new(),
            status: ProbeServerStatus::Testing,
            latency_ms: None,
            service_results: Vec::new(),
            scope: ProbeScope::Mass,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeScope {
    #[default]
    Mass,
    Current,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeSample {
    pub profile_id: String,
    pub latency_ms: Option<u64>,
    pub service_results: Vec<ProbeServiceResult>,
}

/// Shared, immutable inputs to one profile probe. `job` contains every
/// temporary core of this cycle; `cancel` is observed before spawn and after
/// the port wait so a stop never leaves a fresh core running.
#[derive(Clone, Copy)]
pub struct ProbeContext<'a> {
    pub cancel: &'a watch::Receiver<bool>,
    pub job: &'a JobHandle,
    /// Probe config/PID base. `None` uses the system temp dir (Windows);
    /// Android injects the app cache dir at bootstrap.
    pub temp_dir: Option<&'a std::path::Path>,
    /// Executable xray dir. Without it the Android resolver falls back to a
    /// build-machine path that does not exist on device, so every probe fails
    /// before the core listens. Android: the nativeLibraryDir holding
    /// `libxray.so`.
    pub binaries_dir: Option<&'a std::path::Path>,
    /// Geo `*.dat` dir for `XRAY_LOCATION_ASSET`. Android: filesDir/binaries.
    /// Falls back to `binaries_dir` when unset (desktop keeps them together).
    pub asset_dir: Option<&'a std::path::Path>,
}

pub type StageFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// One temporary probe core kept alive across the three staged waves.
pub trait ProbeSession: Send + Sync {
    fn proxy_url(&self) -> &str;
    fn stop(&mut self) -> Result<()>;
}

/// Boundary between the staged cycle and slow/external work. Production owns
/// one `CoreSession` per server; tests inject a session-backed double.
pub trait ProbeTransport: Send + Sync {
    fn start_session<'a>(
        &'a self,
        profile: &'a Profile,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Box<dyn ProbeSession>>;

    fn stage1_ping<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Option<u64>>;

    fn stage2_ping<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Option<u64>>;

    fn check_services<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        services: &'a [ServiceProfile],
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Vec<ProbeServiceResult>>;
}

/// Terminal state of one profile probe. `status: None` means the future never
/// started a core (cancelled before its permit was acquired), so no terminal
/// event or progress is emitted for it.
struct WaveOutcome {
    profile_id: String,
    terminal: Option<ProbeSample>,
    status: Option<ProbeServerStatus>,
}

pub trait ProbeProgress: Send + Sync {
    fn on_server(&self, event: &ProbeServerEvent);
    fn on_progress(&self, tested: usize, total: usize);
    fn on_cancelled(&self);
    /// Called after sample writes and sorting, before `on_finished`.
    fn on_persisted(&self) {}
    /// Called when sample writes or sorting fail, so buffered terminal events
    /// can be released instead of stranding the UI in a testing state.
    fn on_persist_failed(&self) {}
    fn on_finished(&self, outcome: &ProbeOutcome);
}

pub struct SilentProgress;

impl ProbeProgress for SilentProgress {
    fn on_server(&self, _event: &ProbeServerEvent) {}
    fn on_progress(&self, _tested: usize, _total: usize) {}
    fn on_cancelled(&self) {}
    fn on_finished(&self, _outcome: &ProbeOutcome) {}
}

pub async fn run_probe_cycle(conn: &mut Connection, settings: &Settings) -> Result<ProbeOutcome> {
    run_probe_cycle_with(conn, settings, &XrayProbeTransport, &TauriProgress).await
}
/// Slow/network phase only. Takes owned inputs so callers can release the
/// SQLite mutex while xray is running; a stalled probe must never block
/// unrelated reads such as `settings_get`. Each profile runs all three staged
/// checks on one live core (status-only GETs to `ping_url`, then service
/// checks), bounded by `test_concurrency` live sessions. Terminal events and
/// progress fire as each profile settles; cancelled profiles are excluded.
pub async fn probe_cycle_detached(
    profiles: &[Profile],
    services: &[ServiceProfile],
    settings: &Settings,
    transport: &dyn ProbeTransport,
    progress: &dyn ProbeProgress,
    cancel: watch::Receiver<bool>,
    temp_dir: Option<&std::path::Path>,
    binaries_dir: Option<&std::path::Path>,
    asset_dir: Option<&std::path::Path>,
) -> Result<Vec<ProbeSample>> {
    let total = profiles.len();
    let job = JobHandle::create()?;
    let ctx = ProbeContext {
        cancel: &cancel,
        job: &job,
        temp_dir,
        binaries_dir,
        asset_dir,
    };
    let limit = settings.test_concurrency.clamp(1, 20) as usize;
    let permits = Arc::new(Semaphore::new(limit));
    let mut samples = Vec::with_capacity(total);
    let mut tested = 0usize;
    // Futures are lazy: building them all up front costs nothing and gives
    // `buffer_unordered` a concrete future type. Each future acquires an owned
    // permit covering all three stages, so live cores stay <= `limit` while
    // terminal events and progress arrive incrementally instead of waiting for
    // a whole batch barrier.
    let futures: Vec<_> = profiles
        .iter()
        .map(|profile| {
            run_staged_profile(
                profile,
                services,
                settings,
                transport,
                progress,
                ctx,
                permits.clone(),
            )
        })
        .collect();
    let mut ordered = stream::iter(futures).buffer_unordered(limit);

    if *cancel.borrow() {
        return Ok(samples);
    }
    while let Some(outcome) = ordered.next().await {
        settle_outcome(outcome, progress, &mut samples, &mut tested, total);
        // A stop request becomes effective before the next queued future is
        // polled, so one click prevents further temp-core spawns.
        if *cancel.borrow() {
            break;
        }
    }
    // `probe-cancelled` is emitted by `probe_cancel` when the stop is accepted,
    // so a late cancel cannot race this loop and lose the event.
    Ok(samples)
}

/// Emit one terminal event and record the sample.
fn settle_outcome(
    outcome: WaveOutcome,
    progress: &dyn ProbeProgress,
    samples: &mut Vec<ProbeSample>,
    tested: &mut usize,
    total: usize,
) {
    let WaveOutcome {
        profile_id,
        terminal,
        status,
    } = outcome;
    if let Some(status) = status {
        let sample = terminal.clone();
        progress.on_server(&ProbeServerEvent {
            profile_id: profile_id.clone(),
            status,
            latency_ms: sample.as_ref().and_then(|sample| sample.latency_ms),
            service_results: sample
                .as_ref()
                .map(|sample| sample.service_results.clone())
                .unwrap_or_default(),
            ..Default::default()
        });
        *tested += 1;
        progress.on_progress(*tested, total);
    }
    if let Some(sample) = terminal {
        samples.push(sample);
    }
}

async fn start_session_with_retry(
    transport: &dyn ProbeTransport,
    profile: &Profile,
    settings: &Settings,
    ctx: ProbeContext<'_>,
    max_retries: usize,
    retry_delay: Duration,
) -> Result<Option<Box<dyn ProbeSession>>> {
    let mut attempt = 0;
    loop {
        let mut cancel = (*ctx.cancel).clone();
        if *cancel.borrow() {
            return Ok(None);
        }
        let result = cancelable_stage(
            Box::pin(transport.start_session(profile, settings, ctx)),
            cancel.clone(),
        )
        .await;
        match result {
            None => return Ok(None),
            Some(Ok(session)) => return Ok(Some(session)),
            Some(Err(ProbeError::Cancelled)) => return Ok(None),
            Some(Err(error)) => {
                attempt += 1;
                if attempt > max_retries || *ctx.cancel.borrow() {
                    return Err(error);
                }
                crate::logging::debug_error("probe_core_retry", &error);
                tokio::time::sleep(retry_delay).await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_staged_profile<'a>(
    profile: &'a Profile,
    services: &'a [ServiceProfile],
    settings: &'a Settings,
    transport: &'a dyn ProbeTransport,
    progress: &'a dyn ProbeProgress,
    ctx: ProbeContext<'a>,
    permits: Arc<Semaphore>,
) -> WaveOutcome {
    let profile_id = profile.id.clone();
    let mut cancel = (*ctx.cancel).clone();
    if *cancel.borrow() {
        return WaveOutcome {
            profile_id,
            terminal: None,
            status: None,
        };
    }
    let permit = match permits.clone().acquire_owned().await {
        Ok(permit) => permit,
        Err(_) => {
            return WaveOutcome {
                profile_id,
                terminal: None,
                status: None,
            }
        }
    };
    if *cancel.borrow() {
        return WaveOutcome {
            profile_id,
            terminal: None,
            status: None,
        };
    }

    progress.on_server(&ProbeServerEvent {
        profile_id: profile_id.clone(),
        status: ProbeServerStatus::Testing,
        latency_ms: None,
        service_results: Vec::new(),
        ..Default::default()
    });
    let max_retries = settings.probe_core_retries as usize;
    let retry_delay = Duration::from_millis(settings.probe_retry_delay_ms as u64);
    let mut session = match start_session_with_retry(transport, profile, settings, ctx, max_retries, retry_delay).await {
        Ok(Some(session)) => session,
        Ok(None) => {
            return WaveOutcome {
                profile_id,
                terminal: None,
                status: Some(ProbeServerStatus::Cancelled),
            }
        }
        Err(_) => {
            return WaveOutcome {
                profile_id,
                terminal: Some(failed_sample(profile, services)),
                status: Some(ProbeServerStatus::Failed),
            }
        }
    };
    let mut ping_samples: Vec<u64> = Vec::new();

    // Stage 1: status-only GET to the ping URL.
    let ping = cancelable_stage(
        Box::pin(transport.stage1_ping(session.as_ref(), settings, ctx)),
        cancel.clone(),
    )
    .await;
    match ping {
        Some(Ok(Some(ms))) => ping_samples.push(ms),
        Some(Ok(None)) | None => {
            let _ = session.stop();
            let cancelled = ping.is_none();
            return WaveOutcome {
                profile_id,
                terminal: if cancelled {
                    None
                } else {
                    Some(not_tested_sample(profile, services, None))
                },
                status: Some(if cancelled {
                    ProbeServerStatus::Cancelled
                } else {
                    ProbeServerStatus::Failed
                }),
            };
        }
        Some(Err(_)) => {
            let _ = session.stop();
            return WaveOutcome {
                profile_id,
                terminal: Some(failed_sample(profile, services)),
                status: Some(ProbeServerStatus::Failed),
            };
        }
    }

    // Stage 2: one more status-only GET, ~100 ms after stage 1.
    if *cancel.borrow() {
        let _ = session.stop();
        return WaveOutcome {
            profile_id,
            terminal: None,
            status: Some(ProbeServerStatus::Cancelled),
        };
    }
    tokio::select! {
        _ = cancel.changed() => {
            if *cancel.borrow() {
                let _ = session.stop();
                return WaveOutcome {
                    profile_id,
                    terminal: None,
                    status: Some(ProbeServerStatus::Cancelled),
                };
            }
        }
        _ = tokio::time::sleep(Duration::from_millis(PROBE_PING_GAP_MS)) => {}
    }
    let ping = cancelable_stage(
        Box::pin(transport.stage2_ping(session.as_ref(), settings, ctx)),
        cancel.clone(),
    )
    .await;
    match ping {
        Some(Ok(Some(ms))) => ping_samples.push(ms),
        Some(Ok(None)) | None => {
            let _ = session.stop();
            let cancelled = ping.is_none();
            return WaveOutcome {
                profile_id,
                terminal: if cancelled {
                    None
                } else {
                    Some(not_tested_sample(profile, services, ping_samples.first().copied()))
                },
                status: Some(if cancelled {
                    ProbeServerStatus::Cancelled
                } else {
                    ProbeServerStatus::Failed
                }),
            };
        }
        Some(Err(_)) => {
            let _ = session.stop();
            return WaveOutcome {
                profile_id,
                terminal: Some(failed_sample(profile, services)),
                status: Some(ProbeServerStatus::Failed),
            };
        }
    }

    // Stage 3: deep-probe service checks on the same live core.
    let stage = cancelable_stage(
        Box::pin(transport.check_services(session.as_ref(), services, settings, ctx)),
        cancel.clone(),
    )
    .await;
    let _ = session.stop();
    drop(permit);
    match stage {
        Some(Ok(service_results)) => {
            let latency_ms = median_probe_latency(&ping_samples, &service_results);
            let status = if latency_ms.is_some() {
                ProbeServerStatus::Done
            } else {
                ProbeServerStatus::Failed
            };
            WaveOutcome {
                profile_id: profile_id.clone(),
                terminal: Some(ProbeSample {
                    profile_id,
                    latency_ms,
                    service_results,
                }),
                status: Some(status),
            }
        }
        Some(Err(_)) => WaveOutcome {
            profile_id,
            terminal: Some(failed_sample(profile, services)),
            status: Some(ProbeServerStatus::Failed),
        },
        None => WaveOutcome {
            profile_id,
            terminal: None,
            status: Some(ProbeServerStatus::Cancelled),
        },
    }
}

/// Observe cancellation while an individual stage is in flight. A `None`
/// result means the stop flag flipped before the stage completed.
async fn cancelable_stage<'a, T>(
    stage: StageFuture<'a, T>,
    mut cancel: watch::Receiver<bool>,
) -> Option<Result<T>> {
    let mut stage = Box::pin(stage);
    loop {
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() {
                    return Some(stage.await);
                }
                if *cancel.borrow() {
                    return None;
                }
            }
            result = &mut stage => return Some(result),
        }
    }
}

fn not_tested_sample(
    profile: &Profile,
    services: &[ServiceProfile],
    latency_ms: Option<u64>,
) -> ProbeSample {
    ProbeSample {
        profile_id: profile.id.clone(),
        latency_ms,
        service_results: services
            .iter()
            .map(|service| ProbeServiceResult {
                service_profile_id: service.id.clone(),
                reachable: false,
                latency_ms: None,
                failure_code: Some("not_tested".to_string()),
                message: Some("No saved result for this service".to_string()),
            })
            .collect(),
    }
}

/// Persistence options. A stopped cycle writes partial samples but skips the
/// global re-sort so untested profiles keep their previous `sort_index`.
#[derive(Debug, Clone, Copy)]
pub struct PersistOptions {
    pub sort: bool,
    pub cancelled: bool,
}

/// Short DB phase: persist samples, optionally re-sort and emit `finished`.
pub fn persist_probe_samples(
    conn: &mut Connection,
    samples: &[ProbeSample],
    progress: &dyn ProbeProgress,
    options: PersistOptions,
) -> Result<ProbeOutcome> {
    let result = (|| -> Result<ProbeOutcome> {
        let checked_at = Utc::now();
        for sample in samples {
            let passes = passes_all(sample);
            profile_repo::set_result(
                conn,
                &sample.profile_id,
                sample.latency_ms,
                passes,
                checked_at,
            )?;
            for result in &sample.service_results {
                // `not_tested` is a UI synthesis for skipped stages, not a
                // measurement: never overwrite previously saved service details.
                if result.failure_code.as_deref() == Some("not_tested") {
                    continue;
                }
                profile_repo::upsert_service_result(
                    conn,
                    &sample.profile_id,
                    &result.service_profile_id,
                    result.reachable,
                    result.latency_ms.map(|value| value as i64),
                    result.failure_code.as_deref(),
                    result.message.as_deref(),
                    checked_at,
                )?;
            }
        }

        let sorted = if options.sort {
            // Passing profiles first by ascending delay; every failed profile last.
            let mut ranked: Vec<(String, Option<u64>, bool)> = samples
                .iter()
                .map(|sample| {
                    (
                        sample.profile_id.clone(),
                        sample.latency_ms,
                        passes_all(sample),
                    )
                })
                .collect();
            ranked.sort_by(|left, right| {
                (!left.2, left.1.unwrap_or(u64::MAX), left.0.as_str()).cmp(&(
                    !right.2,
                    right.1.unwrap_or(u64::MAX),
                    right.0.as_str(),
                ))
            });
            let ordered_ids: Vec<String> = ranked.into_iter().map(|entry| entry.0).collect();
            profile_repo::sort_all(conn, &ordered_ids)?;
            ordered_ids.len()
        } else {
            0
        };

        Ok(ProbeOutcome {
            tested: samples.len(),
            sorted,
            finished_at: checked_at,
            cancelled: options.cancelled,
        })
    })();

    match &result {
        Ok(outcome) => {
            progress.on_persisted();
            progress.on_finished(outcome);
        }
        Err(_) => progress.on_persist_failed(),
    }
    result
}

pub async fn run_probe_cycle_with(
    conn: &mut Connection,
    settings: &Settings,
    transport: &dyn ProbeTransport,
    progress: &dyn ProbeProgress,
) -> Result<ProbeOutcome> {
    let profiles = profile_repo::list_present_enabled(conn)?;
    let services = service_profile_repo::list_enabled(conn)?;
    let (_tx, rx) = watch::channel(false);
    let samples = probe_cycle_detached(
        &profiles,
        &services,
        settings,
        transport,
        progress,
        rx,
        None,
        None,
        None,
    )
    .await?;
    persist_probe_samples(
        conn,
        &samples,
        progress,
        PersistOptions {
            sort: true,
            cancelled: false,
        },
    )
}

fn passes_all(sample: &ProbeSample) -> bool {
    sample.latency_ms.is_some() && sample.service_results.iter().all(|result| result.reachable)
}

/// Median of positive ping samples and one positive aggregate latency per
/// reachable service profile. No positive ping means no server delay,
/// regardless of service outcomes. Failed service elapsed values are never
/// included.
fn median_probe_latency(
    ping_samples: &[u64],
    service_results: &[ProbeServiceResult],
) -> Option<u64> {
    if !ping_samples.iter().any(|ms| *ms > 0) {
        return None;
    }
    let mut samples: Vec<u64> = ping_samples.iter().copied().filter(|ms| *ms > 0).collect();
    samples.extend(
        service_results
            .iter()
            .filter(|result| result.reachable)
            .filter_map(|result| result.latency_ms)
            .filter(|ms| *ms > 0),
    );
    median_latency(&samples)
}


/// Reserve one ephemeral loopback port without logging it. The listener is
/// returned to the caller and kept bound while the config is prepared, so two
/// concurrent futures cannot be handed the same port. It is released just
/// before spawn so the core itself can bind.
fn reserve_port() -> Result<(TcpListener, u16)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn failed_sample(profile: &Profile, services: &[ServiceProfile]) -> ProbeSample {
    ProbeSample {
        profile_id: profile.id.clone(),
        latency_ms: None,
        service_results: services
            .iter()
            .map(|service| ProbeServiceResult {
                service_profile_id: service.id.clone(),
                reachable: false,
                latency_ms: None,
                failure_code: Some("core_error".to_string()),
                message: Some("Probe core failed".to_string()),
            })
            .collect(),
    }
}

/// Real transport: one temporary xray core and one loopback port per profile,
/// explicit proxy for every HTTP request. A `CoreSession` owns the child and
/// both sidecars until `stop()` or `Drop`.
pub struct XrayProbeTransport;

struct CoreSession {
    guard: ChildGuard,
    files: ProbeTempFiles,
    proxy_url: String,
    stopped: bool,
}

impl ProbeSession for CoreSession {
    fn proxy_url(&self) -> &str {
        &self.proxy_url
    }

    fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        let stopped = self.guard.stop();
        self.files.cleanup();
        stopped.map_err(Into::into)
    }
}

impl Drop for CoreSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

async fn start_core_session(
    profile: &Profile,
    settings: &Settings,
    ctx: ProbeContext<'_>,
) -> Result<Option<Box<dyn ProbeSession>>> {
    if *ctx.cancel.borrow() {
        return Ok(None);
    }
    let (listener, port) = reserve_port()?;
    let asset_dir = ctx.asset_dir.or(ctx.binaries_dir);
    let config = build_probe_config_with_asset_dir(profile, port, asset_dir)?;

    let system_temp = std::env::temp_dir();
    let files = ProbeTempFiles::new_in(ctx.temp_dir.unwrap_or(system_temp.as_path()))?;
    let config_json = serde_json::to_string(&config)?;
    if let Err(error) = std::fs::write(&files.config_path, config_json) {
        files.cleanup();
        return Err(error.into());
    }
    let snapshot = ConfigSnapshot {
        subscription_id: profile.subscription_id.clone(),
        profile: profile.clone(),
        proxy_port: port,
        config_path: files.config_path.clone(),
        anti_dpi: None,
        listen_host: "127.0.0.1".to_string(),
        inbound_auth: None,
        remote_dns: None,
    };
    // The reservation ends here so xray can bind the port. It covered config
    // preparation throughout, so a concurrent probe could not claim this port.
    drop(listener);
    // The cycle's job owns this core tree; the command builder null-redirects
    // stdout/stderr so config bytes never reach a log.
    let mut guard = match spawn_with_dir(&snapshot, Some(ctx.job), None, ctx.binaries_dir) {
        Ok(guard) => guard,
        Err(error) => {
            files.cleanup();
            return Err(error.into());
        }
    };

    let startup: Result<()> = async {
        files.write_pid(guard.id())?;
        wait_for_port(port, Duration::from_millis(settings.xray_startup_timeout_ms as u64))?;
        Ok(())
    }
    .await;
    if let Err(error) = startup {
        let _ = guard.stop();
        files.cleanup();
        return Err(error);
    }
    if *ctx.cancel.borrow() {
        let _ = guard.stop();
        files.cleanup();
        return Ok(None);
    }
    Ok(Some(Box::new(CoreSession {
        guard,
        files,
        proxy_url: format!("http://127.0.0.1:{port}"),
        stopped: false,
    })))
}

fn request_timeout(settings: &Settings) -> Duration {
    Duration::from_millis(settings.test_timeout_ms.max(1) as u64)
}

impl ProbeTransport for XrayProbeTransport {
    fn start_session<'a>(
        &'a self,
        profile: &'a Profile,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Box<dyn ProbeSession>> {
        Box::pin(async move {
            match start_core_session(profile, settings, ctx).await? {
                Some(session) => Ok(session),
                None => Err(ProbeError::Cancelled),
            }
        })
    }

    fn stage1_ping<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Option<u64>> {
        Box::pin(async move {
            if *ctx.cancel.borrow() {
                return Ok(None);
            }
            let outcome = ping_once(
                session.proxy_url(),
                &settings.ping_url,
                request_timeout(settings),
            )
            .await;
            Ok(if outcome.ok { outcome.elapsed_ms } else { None })
        })
    }

    fn stage2_ping<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Option<u64>> {
        Box::pin(async move {
            if *ctx.cancel.borrow() {
                return Ok(None);
            }
            let outcome = ping_once(
                session.proxy_url(),
                &settings.ping_url,
                request_timeout(settings),
            )
            .await;
            Ok(if outcome.ok { outcome.elapsed_ms } else { None })
        })
    }

    fn check_services<'a>(
        &'a self,
        session: &'a dyn ProbeSession,
        services: &'a [ServiceProfile],
        settings: &'a Settings,
        ctx: ProbeContext<'a>,
    ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
        Box::pin(async move {
            if *ctx.cancel.borrow() {
                return Ok(Vec::new());
            }
            let timeout = request_timeout(settings);
            let checks = services.iter().map(|service| async move {
                // Malformed stored JSON yields no URLs; the check then fails
                // the service without exposing its contents.
                let entries = decode_test_urls(&service.test_urls);
                let resolved = resolve_service_urls(&entries, settings);
                let outcome =
                    check_service_profile(&resolved, session.proxy_url(), timeout).await;
                ProbeServiceResult {
                    service_profile_id: service.id.clone(),
                    reachable: outcome.reachable,
                    latency_ms: outcome.latency_ms,
                    failure_code: outcome.failure_code.map(str::to_string),
                    message: outcome.message.map(str::to_string),
                }
            });
            // Checks run concurrently so N stalled service profiles fail at ~T,
            // not N * T; each URL is still bounded by one `timeout` budget.
            Ok(futures::future::join_all(checks).await)
        })
    }
}

/// Emit progress/server/cancel/finished events through Tauri when the handle
/// was installed. Payloads contain no link, credential, raw or generated config.
pub struct TauriProgress;

impl ProbeProgress for TauriProgress {
    fn on_server(&self, event: &ProbeServerEvent) {
        crate::state::emit("probe-server", event.clone());
    }

    fn on_progress(&self, tested: usize, total: usize) {
        crate::state::emit(
            "probe-progress",
            json!({ "tested": tested, "total": total }),
        );
    }

    fn on_cancelled(&self) {
        // `probe_cancel` owns this event and emits it exactly once when the
        // stop is accepted. Keep the trait method but never emit here, so a
        // future caller cannot resurrect a duplicate `probe-cancelled`.
    }

    fn on_finished(&self, outcome: &ProbeOutcome) {
        crate::state::emit("probe-finished", outcome.clone());
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use serde_json::json;
    use tokio::sync::watch;

    use super::*;
    use crate::storage::migrate;
    use crate::storage::models::Subscription;
    use crate::storage::repos::{profile_repo, service_profile_repo, subscription_repo};

    /// Session-backed double with deterministic per-stage ping values.
    struct FakeSession {
        proxy_url: String,
        stops: Mutex<Vec<()>>,
    }

    impl ProbeSession for FakeSession {
        fn proxy_url(&self) -> &str {
            &self.proxy_url
        }
        fn stop(&mut self) -> Result<()> {
            self.stops.lock().expect("lock stops").push(());
            Ok(())
        }
    }

    struct FakeTransport {
        delays: Mutex<VecDeque<Option<u64>>>,
        stage1: Mutex<VecDeque<Option<u64>>>,
        stage2: Mutex<VecDeque<Option<u64>>>,
        fail_stage1: bool,
        fail_stage2: bool,
        fail_services: bool,
        fail_start: bool,
        services_reachable: bool,
        sessions_started: AtomicUsize,
        sessions_stopped: AtomicUsize,
        stage1_calls: AtomicUsize,
        stage2_calls: AtomicUsize,
        stage3_calls: AtomicUsize,
    }

    impl Default for FakeTransport {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                delays: Mutex::new(VecDeque::new()),
                stage1: Mutex::new(VecDeque::new()),
                stage2: Mutex::new(VecDeque::new()),
                fail_stage1: false,
                fail_stage2: false,
                fail_services: false,
                fail_start: false,
                services_reachable: true,
                sessions_started: AtomicUsize::new(0),
                sessions_stopped: AtomicUsize::new(0),
                stage1_calls: AtomicUsize::new(0),
                stage2_calls: AtomicUsize::new(0),
                stage3_calls: AtomicUsize::new(0),
            }
        }
    }

    impl ProbeTransport for FakeTransport {
        fn start_session<'a>(
            &'a self,
            profile: &'a Profile,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            self.sessions_started.fetch_add(1, Ordering::SeqCst);
            let _ = profile;
            Box::pin(async move {
                if self.fail_start {
                    return Err(ProbeError::Io(std::io::Error::other("core failed")));
                }
                Ok(Box::new(FakeSession {
                    proxy_url: format!("http://127.0.0.1:{}", 10000 + profile.id.len()),
                    stops: Mutex::new(Vec::new()),
                }) as Box<dyn ProbeSession>)
            })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if self.fail_stage1 {
                    return Err(ProbeError::Io(std::io::Error::other("stage1 failed")));
                }
                Ok(self
                    .stage1
                    .lock()
                    .expect("lock stage1")
                    .pop_front()
                    .flatten()
                    .or_else(|| self.delays.lock().expect("lock delays").pop_front().flatten()))
            })
        }

        fn stage2_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage2_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if self.fail_stage2 {
                    return Err(ProbeError::Io(std::io::Error::other("stage2 failed")));
                }
                Ok(self.stage2.lock().expect("lock stage2").pop_front().flatten())
            })
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            self.stage3_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if self.fail_services {
                    return Err(ProbeError::Io(std::io::Error::other("services failed")));
                }
                Ok(services
                    .iter()
                    .map(|service| ProbeServiceResult {
                        service_profile_id: service.id.clone(),
                        reachable: self.services_reachable,
                        latency_ms: if self.services_reachable { Some(10) } else { None },
                        failure_code: if self.services_reachable {
                            None
                        } else {
                            Some("timeout".to_string())
                        },
                        message: if self.services_reachable {
                            None
                        } else {
                            Some("Service check timed out".to_string())
                        },
                    })
                    .collect())
            })
        }
    }

    fn test_service(id: &str) -> ServiceProfile {
        ServiceProfile {
            id: id.to_string(),
            name: format!("svc-{id}"),
            is_enabled: true,
            ..Default::default()
        }
    }

    fn assert_not_tested_services(
        results: &[ProbeServiceResult],
        expected_ids: &[&str],
    ) {
        assert_eq!(results.len(), expected_ids.len());
        for (result, expected_id) in results.iter().zip(expected_ids.iter()) {
            assert_eq!(result.service_profile_id, *expected_id);
            assert!(!result.reachable);
            assert_eq!(result.latency_ms, None);
            assert_eq!(result.failure_code.as_deref(), Some("not_tested"));
            assert_eq!(
                result.message.as_deref(),
                Some("No saved result for this service")
            );
        }
    }

    /// Tracks peak concurrency and fails every stage for `p-1`. A `Notify` keeps
    /// live stage calls parked until `test_concurrency` of them overlap, so the
    /// peak is deterministic instead of depending on `yield_now` scheduling.
    struct CountingTransport {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        limit: usize,
        release: tokio::sync::Notify,
    }

    impl CountingTransport {
        fn new(limit: usize) -> Self {
            Self {
                in_flight: AtomicUsize::new(0),
                max_in_flight: AtomicUsize::new(0),
                limit,
                release: tokio::sync::Notify::new(),
            }
        }

        fn max_in_flight(&self) -> usize {
            self.max_in_flight.load(Ordering::SeqCst)
        }
    }

    struct CountingSession {
        proxy_url: String,
    }

    impl CountingSession {
        fn local() -> Self {
            Self {
                proxy_url: "http://127.0.0.1:1".to_string(),
            }
        }
    }

    impl ProbeSession for CountingSession {
        fn proxy_url(&self) -> &str {
            &self.proxy_url
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl ProbeTransport for CountingTransport {
        fn start_session<'a>(
            &'a self,
            profile: &'a Profile,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            Box::pin(async move {
                if profile.id == "p-1" {
                    return Err(ProbeError::Io(std::io::Error::other("core failed")));
                }
                Ok(Box::new(CountingSession::local()) as Box<dyn ProbeSession>)
            })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            Box::pin(async move {
                let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(current, Ordering::SeqCst);
                // Wait for all permitted slots to be occupied (or a short
                // timeout when fewer than `limit` profiles remain).
                if current < self.limit {
                    tokio::select! {
                        _ = self.release.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                self.release.notify_waiters();
                Ok(Some(1))
            })
        }

        fn stage2_ping<'a>(
            &'a self,
            session: &'a dyn ProbeSession,
            settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_ping(session, settings, ctx)
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Simulates one temporary core per profile. Sidecars hold only a decimal
    /// PID; every started core is stopped exactly once and both files removed.
    #[derive(Default)]
    struct CancellingTransport {
        started: Mutex<Vec<(PathBuf, PathBuf)>>,
        stops: std::sync::Arc<Mutex<Vec<String>>>,
    }

    struct SidecarSession {
        profile_id: String,
        config: PathBuf,
        pid: PathBuf,
        stops: std::sync::Arc<Mutex<Vec<String>>>,
    }

    impl ProbeSession for SidecarSession {
        fn proxy_url(&self) -> &str {
            "http://127.0.0.1:1"
        }
        fn stop(&mut self) -> Result<()> {
            self.stops.lock().expect("lock stops").push(self.profile_id.clone());
            let _ = std::fs::remove_file(&self.config);
            let _ = std::fs::remove_file(&self.pid);
            Ok(())
        }
    }

    impl ProbeTransport for CancellingTransport {
        fn start_session<'a>(
            &'a self,
            profile: &'a Profile,
            _settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            Box::pin(async move {
                if *ctx.cancel.borrow() {
                    return Err(ProbeError::Io(std::io::Error::other("cancelled")));
                }
                let system_temp = std::env::temp_dir();
                let files = ProbeTempFiles::new_in(
                    ctx.temp_dir.unwrap_or(system_temp.as_path()),
                )
                .expect("temp files");
                std::fs::write(&files.config_path, "{}").expect("write config");
                files.write_pid(4242).expect("write pid");
                self.started
                    .lock()
                    .expect("lock started")
                    .push((files.config_path.clone(), files.pid_path.clone()));
                tokio::task::yield_now().await; // stand-in for the port wait
                let cancelled = *ctx.cancel.borrow();
                if cancelled {
                    let _ = std::fs::remove_file(&files.config_path);
                    let _ = std::fs::remove_file(&files.pid_path);
                    return Err(ProbeError::Io(std::io::Error::other("cancelled")));
                }
                Ok(Box::new(SidecarSession {
                    profile_id: profile.id.clone(),
                    config: files.config_path,
                    pid: files.pid_path,
                    stops: std::sync::Arc::clone(&self.stops),
                }) as Box<dyn ProbeSession>)
            })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            Box::pin(async { Ok(Some(7)) })
        }

        fn stage2_ping<'a>(
            &'a self,
            session: &'a dyn ProbeSession,
            settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_ping(session, settings, ctx)
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Every profile fails at the transport boundary (stand-in for a port
    /// timeout, spawn failure or stopped core).
    struct FailingTransport;

    struct FailingSession;

    impl ProbeSession for FailingSession {
        fn proxy_url(&self) -> &str {
            "http://127.0.0.1:1"
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl ProbeTransport for FailingTransport {
        fn start_session<'a>(
            &'a self,
            _profile: &'a Profile,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            Box::pin(async { Err(ProbeError::Io(std::io::Error::other("core failed"))) })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            Box::pin(async { Ok(None) })
        }

        fn stage2_ping<'a>(
            &'a self,
            session: &'a dyn ProbeSession,
            settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_ping(session, settings, ctx)
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A transient startup failure: the first N attempts for a profile fail,
    /// subsequent attempts return a healthy session. Counts every attempt so
    /// the test can assert the retry boundary.
    struct RetryTransport {
        failures_left: Mutex<usize>,
        attempts: AtomicUsize,
    }

    impl ProbeTransport for RetryTransport {
        fn start_session<'a>(
            &'a self,
            _profile: &'a Profile,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let fail = {
                let mut left = self.failures_left.lock().expect("lock failures");
                if *left > 0 {
                    *left -= 1;
                    true
                } else {
                    false
                }
            };
            Box::pin(async move {
                if fail {
                    return Err(ProbeError::Io(std::io::Error::other("core not ready")));
                }
                Ok(Box::new(CountingSession::local()) as Box<dyn ProbeSession>)
            })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            Box::pin(async { Ok(Some(12)) })
        }

        fn stage2_ping<'a>(
            &'a self,
            session: &'a dyn ProbeSession,
            settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_ping(session, settings, ctx)
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct RecordingProgress {
        servers: Mutex<Vec<ProbeServerEvent>>,
        progress: Mutex<Vec<(usize, usize)>>,
        cancelled: AtomicUsize,
        persisted: AtomicUsize,
        persist_order: Mutex<Vec<&'static str>>,
        finished: Mutex<Vec<ProbeOutcome>>,
        cancel_on_done: Option<watch::Sender<bool>>,
    }

    impl RecordingProgress {
        fn new() -> Self {
            Self {
                servers: Mutex::new(Vec::new()),
                progress: Mutex::new(Vec::new()),
                cancelled: AtomicUsize::new(0),
                persisted: AtomicUsize::new(0),
                persist_order: Mutex::new(Vec::new()),
                finished: Mutex::new(Vec::new()),
                cancel_on_done: None,
            }
        }

        fn cancelling(tx: watch::Sender<bool>) -> Self {
            Self {
                cancel_on_done: Some(tx),
                ..Self::new()
            }
        }
    }

    impl ProbeProgress for RecordingProgress {
        fn on_server(&self, event: &ProbeServerEvent) {
            if event.status == ProbeServerStatus::Done {
                if let Some(tx) = &self.cancel_on_done {
                    let _ = tx.send(true);
                }
            }
            self.servers
                .lock()
                .expect("lock servers")
                .push(event.clone());
        }

        fn on_progress(&self, tested: usize, total: usize) {
            self.progress
                .lock()
                .expect("lock progress")
                .push((tested, total));
        }

        fn on_cancelled(&self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }

        fn on_persisted(&self) {
            self.persisted.fetch_add(1, Ordering::SeqCst);
            self.persist_order
                .lock()
                .expect("lock persist order")
                .push("persisted");
        }

        fn on_finished(&self, outcome: &ProbeOutcome) {
            self.persist_order
                .lock()
                .expect("lock persist order")
                .push("finished");
            self.finished
                .lock()
                .expect("lock finished")
                .push(outcome.clone());
        }
    }

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        migrate(&conn).expect("migrate");
        conn
    }

    fn seeded_conn() -> Connection {
        let conn = test_conn();
        subscription_repo::insert(
            &conn,
            &Subscription {
                id: "sub-1".to_string(),
                name: "test".to_string(),
                url: "https://example.test/sub".to_string(),
                enabled: true,
                ..Default::default()
            },
        )
        .expect("insert subscription");
        profile_repo::upsert_many(
            &conn,
            &[
                test_profile("p-failed", "failed", 10),
                test_profile("p-slow", "slow", 20),
                test_profile("p-fast", "fast", 30),
            ],
        )
        .expect("insert profiles");
        service_profile_repo::insert(
            &conn,
            &ServiceProfile {
                id: "svc-1".to_string(),
                name: "test-service".to_string(),
                test_urls: json!(["https://service.test"]).to_string(),
                is_enabled: true,
                ..Default::default()
            },
        )
        .expect("insert service profile");
        conn
    }

    fn fake_transport() -> FakeTransport {
        let mut transport = FakeTransport::new();
        // stage1 + service (10 ms) median per profile, list order:
        // failed (no ping), slow -> 34, fast -> 20.
        *transport.stage1.lock().expect("lock stage1") =
            VecDeque::from([None, Some(817), Some(34)]);
        *transport.stage2.lock().expect("lock stage2") =
            VecDeque::from([Some(817), Some(34)]);
        transport
    }

    fn test_profile(id: &str, server_id: &str, sort_index: i64) -> Profile {
        Profile {
            id: id.to_string(),
            subscription_id: "sub-1".to_string(),
            server_id: server_id.to_string(),
            link: format!("vless://{server_id}@node.example.com:443#node"),
            protocol: Some("vless".to_string()),
            address: Some("node.example.com".to_string()),
            port: Some(443),
            raw_config: json!({"security": "none", "type": "raw"}).to_string(),
            sort_index,
            ..Default::default()
        }
    }

    fn sort_indices(conn: &Connection) -> Vec<(String, i64)> {
        profile_repo::list_present(conn)
            .expect("list profiles")
            .iter()
            .map(|profile| (profile.id.clone(), profile.sort_index))
            .collect()
    }

    #[tokio::test]
    async fn parallel_cycle_caps_concurrency_and_isolates_failures() {
        let profiles: Vec<Profile> = (0..25)
            .map(|index| {
                test_profile(
                    &format!("p-{index}"),
                    &format!("srv-{index}"),
                    index as i64,
                )
            })
            .collect();
        let settings = Settings {
            test_concurrency: 3,
            ..Settings::default()
        };
        let transport = CountingTransport::new(settings.test_concurrency as usize);
        let (tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &[],
            &settings,
            &transport,
            &SilentProgress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(transport.max_in_flight(), 3);
        assert_eq!(samples.len(), 25);
        assert_eq!(
            samples
                .iter()
                .find(|sample| sample.profile_id == "p-1")
                .expect("failed sample is still returned")
                .latency_ms,
            None
        );
        assert!(
            samples
                .iter()
                .filter(|sample| sample.profile_id != "p-1")
                .all(|sample| sample.latency_ms.is_some())
        );
        let _ = tx;
    }

    #[tokio::test]
    async fn per_profile_errors_become_failed_samples_without_aborting_cycle() {
        let profiles: Vec<Profile> = (0..3)
            .map(|index| {
                test_profile(
                    &format!("p-{index}"),
                    &format!("srv-{index}"),
                    index as i64,
                )
            })
            .collect();
        let services = vec![ServiceProfile {
            id: "svc-1".to_string(),
            name: "test-service".to_string(),
            test_urls: json!(["https://service.test"]).to_string(),
            is_enabled: true,
            ..Default::default()
        }];
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &Settings::default(),
            &FailingTransport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("a failing profile must not abort the cycle");

        assert_eq!(samples.len(), 3);
        assert!(samples.iter().all(|sample| sample.latency_ms.is_none()));
        assert!(
            samples
                .iter()
                .all(|sample| sample.service_results.iter().all(|result| !result.reachable))
        );
        assert_eq!(
            progress.progress.lock().expect("lock progress").last(),
            Some(&(3, 3))
        );
        let events = progress.servers.lock().expect("lock servers");
        for profile in &profiles {
            let statuses: Vec<ProbeServerStatus> = events
                .iter()
                .filter(|event| event.profile_id == profile.id)
                .map(|event| event.status.clone())
                .collect();
            assert_eq!(
                statuses,
                vec![ProbeServerStatus::Testing, ProbeServerStatus::Failed]
            );
        }
    }

    #[tokio::test]
    async fn wave1_failure_short_circuits_and_synthesizes_not_tested() {
        let mut transport = FakeTransport::new();
        *transport.stage1.lock().expect("lock stage1") = VecDeque::from([None]);
        let profiles = vec![test_profile("p-1", "srv-1", 0)];
        let services = vec![test_service("svc-1"), test_service("svc-2")];
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &Settings::default(),
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].latency_ms, None);
        assert_not_tested_services(&samples[0].service_results, &["svc-1", "svc-2"]);
        assert_eq!(transport.stage1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.stage2_calls.load(Ordering::SeqCst), 0);
        assert_eq!(transport.stage3_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            progress.servers.lock().expect("lock servers").as_slice(),
            &[
                ProbeServerEvent {
                    profile_id: "p-1".to_string(),
                    status: ProbeServerStatus::Testing,
                    latency_ms: None,
                    service_results: Vec::new(),
                    scope: ProbeScope::Mass,
                },
                ProbeServerEvent {
                    profile_id: "p-1".to_string(),
                    status: ProbeServerStatus::Failed,
                    latency_ms: None,
                    service_results: samples[0].service_results.clone(),
                    scope: ProbeScope::Mass,
                },
            ]
        );
        assert_eq!(
            progress.progress.lock().expect("lock progress").as_slice(),
            &[(1, 1)]
        );
    }

    #[tokio::test]
    async fn wave2_failure_keeps_stage1_sample_and_skips_services() {
        let mut transport = FakeTransport::new();
        *transport.stage1.lock().expect("lock stage1") = VecDeque::from([Some(40)]);
        *transport.stage2.lock().expect("lock stage2") = VecDeque::from([None]);
        let profiles = vec![test_profile("p-1", "srv-1", 0)];
        let services = vec![test_service("svc-1"), test_service("svc-2")];
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &Settings::default(),
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].latency_ms, Some(40));
        assert_not_tested_services(&samples[0].service_results, &["svc-1", "svc-2"]);
        assert_eq!(transport.stage1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.stage2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.stage3_calls.load(Ordering::SeqCst), 0);
        let events = progress.servers.lock().expect("lock servers");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].status, ProbeServerStatus::Testing);
        assert_eq!(events[1].status, ProbeServerStatus::Failed);
        assert_eq!(events[1].latency_ms, Some(40));
        assert_eq!(events[1].service_results, samples[0].service_results);
    }

    #[tokio::test]
    async fn both_ping_stages_contribute_distinct_samples_to_final_median() {
        let mut transport = FakeTransport::new();
        *transport.stage1.lock().expect("lock stage1") = VecDeque::from([Some(20)]);
        *transport.stage2.lock().expect("lock stage2") = VecDeque::from([Some(60)]);
        let profiles = vec![test_profile("p-1", "srv-1", 0)];
        let services = Vec::new();
        let settings = Settings::default();
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(samples.len(), 1);
        // Median of [20, 60] with integer floor-average = 40, not 20 or 60.
        assert_eq!(samples[0].latency_ms, Some(40));
        assert_eq!(transport.stage1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.stage2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.stage3_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn not_tested_synthesis_preserves_saved_service_details() {
        let mut conn = test_conn();
        subscription_repo::insert(
            &conn,
            &Subscription {
                id: "sub-1".to_string(),
                ..Default::default()
            },
        )
        .expect("insert subscription");
        let service = test_service("svc-1");
        service_profile_repo::insert(&conn, &service).expect("insert service");
        let profile = test_profile("p-1", "srv-1", 0);
        profile_repo::upsert_many(&conn, std::slice::from_ref(&profile)).expect("upsert profile");
        let before = Utc::now() - chrono::Duration::seconds(30);
        profile_repo::upsert_service_result(
            &mut conn,
            "p-1",
            "svc-1",
            true,
            Some(12),
            None,
            None,
            before,
        )
        .expect("seed saved result");

        let mut transport = FakeTransport::new();
        *transport.stage1.lock().expect("lock stage1") = VecDeque::from([None]);
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);
        let samples = probe_cycle_detached(
            std::slice::from_ref(&profile),
            &[service],
            &Settings::default(),
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");
        assert_not_tested_services(&samples[0].service_results, &["svc-1"]);

        persist_probe_samples(
            &mut conn,
            &samples,
            &progress,
            PersistOptions {
                sort: false,
                cancelled: false,
            },
        )
        .expect("persist samples");

        let stored = profile_repo::list_service_results(&conn).expect("list results");
        assert_eq!(stored.len(), 1);
        assert!(stored[0].reachable);
        assert_eq!(stored[0].latency_ms, Some(12));
    }

    #[tokio::test]
    async fn one_core_per_server_and_live_core_cap() {
        /// Holds one live session per profile across all three stages, with a
        /// short yield in each stage so peak live sessions are observable.
        struct LiveSessionTransport {
            live: Arc<AtomicUsize>,
            peak: Arc<AtomicUsize>,
            starts: Arc<AtomicUsize>,
            stops: Arc<AtomicUsize>,
            stage3_calls: Arc<AtomicUsize>,
        }

        struct LiveSession {
            live: Arc<AtomicUsize>,
            stops: Arc<AtomicUsize>,
        }

        impl ProbeSession for LiveSession {
            fn proxy_url(&self) -> &str {
                "http://127.0.0.1:1"
            }
            fn stop(&mut self) -> Result<()> {
                self.live.fetch_sub(1, Ordering::SeqCst);
                self.stops.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        impl ProbeTransport for LiveSessionTransport {
            fn start_session<'a>(
                &'a self,
                _profile: &'a Profile,
                _settings: &'a Settings,
                _ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Box<dyn ProbeSession>> {
                self.starts.fetch_add(1, Ordering::SeqCst);
                let live = Arc::clone(&self.live);
                let peak = Arc::clone(&self.peak);
                let stops = Arc::clone(&self.stops);
                Box::pin(async move {
                    let current = live.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    Ok(Box::new(LiveSession { live, stops }) as Box<dyn ProbeSession>)
                })
            }

            fn stage1_ping<'a>(
                &'a self,
                _session: &'a dyn ProbeSession,
                _settings: &'a Settings,
                _ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Option<u64>> {
                Box::pin(async {
                    tokio::task::yield_now().await;
                    Ok(Some(25))
                })
            }

            fn stage2_ping<'a>(
                &'a self,
                session: &'a dyn ProbeSession,
                settings: &'a Settings,
                ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Option<u64>> {
                self.stage1_ping(session, settings, ctx)
            }

            fn check_services<'a>(
                &'a self,
                _session: &'a dyn ProbeSession,
                services: &'a [ServiceProfile],
                _settings: &'a Settings,
                _ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
                self.stage3_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    Ok(services
                        .iter()
                        .map(|service| ProbeServiceResult {
                            service_profile_id: service.id.clone(),
                            reachable: true,
                            latency_ms: Some(10),
                            failure_code: None,
                            message: None,
                        })
                        .collect())
                })
            }
        }

        let profiles: Vec<Profile> = (0..6)
            .map(|index| {
                test_profile(&format!("p-{index}"), &format!("srv-{index}"), index)
            })
            .collect();
        let services = vec![test_service("svc-1")];
        let settings = Settings {
            test_concurrency: 2,
            ..Settings::default()
        };
        let transport = LiveSessionTransport {
            live: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            starts: Arc::new(AtomicUsize::new(0)),
            stops: Arc::new(AtomicUsize::new(0)),
            stage3_calls: Arc::new(AtomicUsize::new(0)),
        };
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(samples.len(), 6);
        assert_eq!(transport.starts.load(Ordering::SeqCst), 6);
        assert_eq!(transport.stops.load(Ordering::SeqCst), 6);
        assert_eq!(transport.live.load(Ordering::SeqCst), 0);
        assert_eq!(transport.stage3_calls.load(Ordering::SeqCst), 6);
        assert!(
            transport.peak.load(Ordering::SeqCst) <= 2,
            "live cores must never exceed test_concurrency"
        );
        assert_eq!(transport.peak.load(Ordering::SeqCst), 2);
        assert!(samples.iter().all(|sample| sample.latency_ms.is_some()));
    }

    #[tokio::test]
    async fn cancellation_between_waves_stops_live_sessions_and_cleans_sidecars() {
        /// Cancels after the first `Done` event; queued profiles must start no
        /// new cores, live sessions must stop exactly once and sidecars must be
        /// removed. `Drop` mirrors `CoreSession::Drop` so cleanup is asserted
        /// even when a session is dropped without an explicit `stop()`.
        struct BetweenWaveTransport {
            started: Mutex<Vec<(PathBuf, PathBuf)>>,
            stops: std::sync::Arc<Mutex<Vec<String>>>,
        }

        struct BetweenWaveSession {
            profile_id: String,
            config: PathBuf,
            pid: PathBuf,
            stops: std::sync::Arc<Mutex<Vec<String>>>,
            stopped: bool,
        }

        impl BetweenWaveSession {
            fn stop_once(&mut self) {
                if self.stopped {
                    return;
                }
                self.stopped = true;
                self.stops
                    .lock()
                    .expect("lock stops")
                    .push(self.profile_id.clone());
                let _ = std::fs::remove_file(&self.config);
                let _ = std::fs::remove_file(&self.pid);
            }
        }

        impl ProbeSession for BetweenWaveSession {
            fn proxy_url(&self) -> &str {
                "http://127.0.0.1:1"
            }
            fn stop(&mut self) -> Result<()> {
                self.stop_once();
                Ok(())
            }
        }

        impl Drop for BetweenWaveSession {
            fn drop(&mut self) {
                self.stop_once();
            }
        }

        impl ProbeTransport for BetweenWaveTransport {
            fn start_session<'a>(
                &'a self,
                profile: &'a Profile,
                _settings: &'a Settings,
                ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Box<dyn ProbeSession>> {
                Box::pin(async move {
                    if *ctx.cancel.borrow() {
                        return Err(ProbeError::Io(std::io::Error::other("cancelled")));
                    }
                    let system_temp = std::env::temp_dir();
                    let files = ProbeTempFiles::new_in(
                        ctx.temp_dir.unwrap_or(system_temp.as_path()),
                    )
                    .expect("temp files");
                    std::fs::write(&files.config_path, "{}").expect("write config");
                    files.write_pid(4242).expect("write pid");
                    self.started
                        .lock()
                        .expect("lock started")
                        .push((files.config_path.clone(), files.pid_path.clone()));
                    tokio::task::yield_now().await;
                    if *ctx.cancel.borrow() {
                        let _ = std::fs::remove_file(&files.config_path);
                        let _ = std::fs::remove_file(&files.pid_path);
                        return Err(ProbeError::Io(std::io::Error::other("cancelled")));
                    }
                    Ok(Box::new(BetweenWaveSession {
                        profile_id: profile.id.clone(),
                        config: files.config_path,
                        pid: files.pid_path,
                        stops: std::sync::Arc::clone(&self.stops),
                        stopped: false,
                    }) as Box<dyn ProbeSession>)
                })
            }

            fn stage1_ping<'a>(
                &'a self,
                _session: &'a dyn ProbeSession,
                _settings: &'a Settings,
                _ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Option<u64>> {
                Box::pin(async { Ok(Some(7)) })
            }

            fn stage2_ping<'a>(
                &'a self,
                session: &'a dyn ProbeSession,
                settings: &'a Settings,
                ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Option<u64>> {
                self.stage1_ping(session, settings, ctx)
            }

            fn check_services<'a>(
                &'a self,
                _session: &'a dyn ProbeSession,
                services: &'a [ServiceProfile],
                _settings: &'a Settings,
                _ctx: ProbeContext<'a>,
            ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
                Box::pin(async move {
                    Ok(services
                        .iter()
                        .map(|service| ProbeServiceResult {
                            service_profile_id: service.id.clone(),
                            reachable: true,
                            latency_ms: Some(10),
                            failure_code: None,
                            message: None,
                        })
                        .collect())
                })
            }
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let profiles: Vec<Profile> = (0..4)
            .map(|index| {
                test_profile(&format!("p-{index}"), &format!("srv-{index}"), index)
            })
            .collect();
        let services = vec![test_service("svc-1")];
        let settings = Settings {
            test_concurrency: 2,
            ..Settings::default()
        };
        let (tx, rx) = watch::channel(false);
        let transport = BetweenWaveTransport {
            started: Mutex::new(Vec::new()),
            stops: std::sync::Arc::new(Mutex::new(Vec::new())),
        };
        let progress = RecordingProgress::cancelling(tx);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            Some(dir.path()),
            None,
            None,
        )
        .await
        .expect("probe cycle");

        let started = transport.started.lock().expect("lock started");
        assert!(
            started.len() <= 2,
            "queued profiles must not start cores after cancellation"
        );
        assert!(!started.is_empty());
        for (config, pid) in started.iter() {
            assert!(!config.exists(), "config sidecar removed");
            assert!(!pid.exists(), "pid sidecar removed");
        }
        let stops = transport.stops.lock().expect("lock stops");
        assert_eq!(
            stops.len(),
            started.len(),
            "every live session stopped exactly once"
        );
        // No terminal event or progress may be emitted for a profile whose
        // core never started after the stop flag flipped.
        let events = progress.servers.lock().expect("lock servers");
        let testing: Vec<_> = events
            .iter()
            .filter(|event| event.status == ProbeServerStatus::Testing)
            .collect();
        let terminal: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(
                    event.status,
                    ProbeServerStatus::Done
                        | ProbeServerStatus::Failed
                        | ProbeServerStatus::Cancelled
                )
            })
            .collect();
        assert!(
            terminal.iter().all(|event| {
                testing
                    .iter()
                    .any(|start| start.profile_id == event.profile_id)
            }),
            "every terminal event is preceded by testing"
        );
        assert!(
            testing.len() <= started.len() + 1,
            "at most one testing event for a profile cancelled before spawn"
        );
        let progress_entries = progress.progress.lock().expect("lock progress");
        assert!(
            progress_entries.len() <= samples.len(),
            "cancelled profiles are excluded from progress"
        );
    }

    #[tokio::test]
    async fn transient_startup_failure_retries_and_returns_healthy_sample() {
        let conn = seeded_conn();
        let profiles = profile_repo::list_present_enabled(&conn).expect("list enabled");
        let services = service_profile_repo::list_enabled(&conn).expect("list services");
        let settings = Settings {
            test_concurrency: 1,
            probe_core_retries: PROBE_CORE_RETRIES as i64,
            probe_retry_delay_ms: 0,
            ..Settings::default()
        };
        let transport = RetryTransport {
            failures_left: Mutex::new(PROBE_CORE_RETRIES),
            attempts: AtomicUsize::new(0),
        };
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");

        assert_eq!(samples.len(), profiles.len());
        assert!(samples.iter().all(|sample| sample.latency_ms == Some(12)));
        let expected_attempts = profiles.len() + PROBE_CORE_RETRIES;
        let actual_attempts = transport.attempts.load(Ordering::SeqCst);
        assert_eq!(
            actual_attempts, expected_attempts,
            "attempts={actual_attempts}, expected={expected_attempts}, profiles={}",
            profiles.len()
        );
        let events = progress.servers.lock().expect("lock servers");
        for profile in &profiles {
            let statuses: Vec<ProbeServerStatus> = events
                .iter()
                .filter(|event| event.profile_id == profile.id)
                .map(|event| event.status.clone())
                .collect();
            assert_eq!(
                statuses,
                vec![ProbeServerStatus::Testing, ProbeServerStatus::Done]
            );
        }
    }

    #[tokio::test]
    async fn cancel_before_start_starts_no_profiles() {
        let conn = seeded_conn();
        let profiles = profile_repo::list_present_enabled(&conn).expect("list enabled");
        let services = service_profile_repo::list_enabled(&conn).expect("list services");
        let settings = Settings {
            test_concurrency: 1,
            ..Settings::default()
        };
        let (tx, rx) = watch::channel(true);
        let transport = FailingTransport;
        let progress = RecordingProgress::new();

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");
        assert!(samples.is_empty(), "stop request before start must be immediate");
        assert!(
            progress.servers.lock().expect("lock servers").is_empty(),
            "no profile may be marked Testing after a pre-start stop"
        );
    }

    #[tokio::test]
    async fn cancelled_cycle_persists_partial_samples_without_sorting() {
        let mut conn = seeded_conn();
        let profiles = profile_repo::list_present_enabled(&conn).expect("list enabled");
        let services = service_profile_repo::list_enabled(&conn).expect("list services");
        let before = sort_indices(&conn);
        let settings = Settings {
            test_concurrency: 1,
            ..Settings::default()
        };
        let (tx, rx) = watch::channel(false);
        let transport = CancellingTransport::default();
        let progress = RecordingProgress::cancelling(tx);

        let samples = probe_cycle_detached(
            &profiles,
            &services,
            &settings,
            &transport,
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");
        assert_eq!(samples.len(), 1, "only the completed profile is returned");

        let outcome = persist_probe_samples(
            &mut conn,
            &samples,
            &progress,
            PersistOptions {
                sort: false,
                cancelled: true,
            },
        )
        .expect("persist partial samples");
        assert_eq!(outcome.tested, 1);
        assert_eq!(outcome.sorted, 0);
        assert!(outcome.cancelled);
        assert_eq!(sort_indices(&conn), before, "sort must be skipped");
        assert!(
            profile_repo::list_service_results(&conn)
                .expect("list service results")
                .is_empty(),
            "cancelled profiles must not gain new service details"
        );
        assert_eq!(
            progress.progress.lock().expect("lock progress").as_slice(),
            &[(1, 3)],
            "progress counts real samples only"
        );
        assert_eq!(
            progress.cancelled.load(Ordering::SeqCst),
            0,
            "the cycle must not emit probe-cancelled; probe_cancel does"
        );
        assert_eq!(
            progress.persisted.load(Ordering::SeqCst),
            1,
            "persistence hook runs once after all writes"
        );
        assert_eq!(
            progress
                .persist_order
                .lock()
                .expect("lock persist order")
                .as_slice(),
            &["persisted", "finished"],
            "finished runs after all writes"
        );

        let events = progress.servers.lock().expect("lock servers");
        let tested_id = profiles.first().expect("at least one profile").id.clone();
        for profile in &profiles {
            let statuses: Vec<ProbeServerStatus> = events
                .iter()
                .filter(|event| event.profile_id == profile.id)
                .map(|event| event.status.clone())
                .collect();
            let expected = if profile.id == tested_id {
                vec![ProbeServerStatus::Testing, ProbeServerStatus::Done]
            } else {
                Vec::new()
            };
            assert_eq!(statuses, expected, "a queued probe must not start after stop");
        }
        drop(events);

        let started = transport.started.lock().expect("lock started");
        assert_eq!(started.len(), 1, "only one core was started");
        for (config, pid) in started.iter() {
            assert!(!config.exists(), "config sidecar removed");
            assert!(!pid.exists(), "pid sidecar removed");
        }
        let stops = transport.stops.lock().expect("lock stops");
        assert_eq!(stops.len(), 1, "started core stopped exactly once");
    }

    #[tokio::test]
    async fn events_are_testing_then_done_and_progress_reaches_total() {
        let profiles: Vec<Profile> = (0..4)
            .map(|index| {
                test_profile(
                    &format!("p-{index}"),
                    &format!("srv-{index}"),
                    index as i64,
                )
            })
            .collect();
        let progress = RecordingProgress::new();
        let (_tx, rx) = watch::channel(false);

        let samples = probe_cycle_detached(
            &profiles,
            &[],
            &Settings::default(),
            &CountingTransport::new(Settings::default().test_concurrency as usize),
            &progress,
            rx,
            None,
            None,
            None,
        )
        .await
        .expect("probe cycle");
        assert_eq!(samples.len(), 4);

        let events = progress.servers.lock().expect("lock servers");
        for profile in &profiles {
            let statuses: Vec<ProbeServerStatus> = events
                .iter()
                .filter(|event| event.profile_id == profile.id)
                .map(|event| event.status.clone())
                .collect();
            assert_eq!(statuses.len(), 2, "one testing and one terminal event");
            assert_eq!(statuses[0], ProbeServerStatus::Testing);
            assert!(
                statuses[1] == ProbeServerStatus::Done || statuses[1] == ProbeServerStatus::Failed
            );
        }
        assert_eq!(
            progress.progress.lock().expect("lock progress").last(),
            Some(&(4, 4))
        );
    }

    #[tokio::test]
    async fn probe_cycle_sorts_failed_last_and_median_before_legacy_min() {
        let mut conn = seeded_conn();
        let outcome =
            run_probe_cycle_with(&mut conn, &Settings::default(), &fake_transport(), &SilentProgress)
                .await
                .expect("probe cycle");

        assert_eq!(outcome.tested, 3);
        assert_eq!(outcome.sorted, 3);
        assert!(!outcome.cancelled);

        let profiles = profile_repo::list_present(&conn).expect("list profiles");
        let ids: Vec<&str> = profiles.iter().map(|profile| profile.id.as_str()).collect();
        assert_eq!(ids, vec!["p-fast", "p-slow", "p-failed"]);
        let sort_indices: Vec<i64> = profiles.iter().map(|profile| profile.sort_index).collect();
        assert_eq!(sort_indices, vec![10, 20, 30]);
        let latencies: Vec<Option<i64>> =
            profiles.iter().map(|profile| profile.latency_ms).collect();
        assert_eq!(latencies, vec![Some(34), Some(817), None]);
    }

    #[tokio::test]
    async fn probe_cycle_writes_service_results() {
        let mut conn = seeded_conn();
        let mut transport = FakeTransport::new();
        *transport.stage1.lock().expect("lock stage1") =
            VecDeque::from([Some(34), Some(20), Some(25)]);
        *transport.stage2.lock().expect("lock stage2") =
            VecDeque::from([Some(34), Some(20), Some(25)]);
        run_probe_cycle_with(
            &mut conn,
            &Settings::default(),
            &transport,
            &SilentProgress,
        )
        .await
        .expect("probe cycle");

        let results = profile_repo::list_service_results(&conn).expect("list service results");
        assert_eq!(results.len(), 3);
        assert!(
            results
                .iter()
                .all(|result| result.service_profile_id == "svc-1" && result.reachable),
            "every probed profile must store its active service result"
        );
    }

    #[tokio::test]
    async fn probe_cycle_reports_progress() {
        let mut conn = seeded_conn();
        let progress = RecordingProgress::new();
        let outcome = run_probe_cycle_with(
            &mut conn,
            &Settings::default(),
            &fake_transport(),
            &progress,
        )
        .await
        .expect("probe cycle");

        assert_eq!(
            progress.progress.lock().expect("lock progress").as_slice(),
            &[(1, 3), (2, 3), (3, 3)]
        );
        assert_eq!(
            progress.finished.lock().expect("lock finished").as_slice(),
            &[outcome]
        );
    }

    /// A stop fired while a stage is in flight must abort promptly instead of
    /// waiting out `test_timeout_ms` per core.
    #[tokio::test]
    async fn cancellation_during_http_phase_aborts_probe() {
        use crate::probe::test_support::spawn_mock_proxy;

        // `silent` proxy accepts the connection but never replies, so the HTTP
        // phase cannot finish on its own within the test's deadline.
        let proxy = spawn_mock_proxy(&[], true);
        let settings = Settings {
            test_timeout_ms: 5000,
            ..Settings::default()
        };
        let profile = test_profile("p-1", "srv-1", 0);
        let (tx, rx) = watch::channel(false);
        let stopper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            tx.send(true).expect("send cancellation");
        });

        let transport = XrayProbeTransport;
        let session: Box<dyn ProbeSession> = Box::new(CountingSession {
            proxy_url: proxy.clone(),
        });
        let result = tokio::time::timeout(
            Duration::from_millis(400),
            cancelable_stage(
                Box::pin(transport.stage1_ping(session.as_ref(), &settings, ProbeContext {
                    cancel: &rx,
                    job: &JobHandle::create().expect("job"),
                    temp_dir: None,
                    binaries_dir: None,
                    asset_dir: None,
                })),
                rx.clone(),
            ),
        )
        .await
        .expect("HTTP phase must observe cancellation promptly");
        assert!(result.is_none(), "cancelled HTTP phase yields no sample");
        stopper.await.expect("stopper task");
    }

    struct DetailTransport;

    impl ProbeTransport for DetailTransport {
        fn start_session<'a>(
            &'a self,
            _profile: &'a Profile,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Box<dyn ProbeSession>> {
            Box::pin(async { Ok(Box::new(CountingSession::local()) as Box<dyn ProbeSession>) })
        }

        fn stage1_ping<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            Box::pin(async { Ok(Some(321)) })
        }

        fn stage2_ping<'a>(
            &'a self,
            session: &'a dyn ProbeSession,
            settings: &'a Settings,
            ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Option<u64>> {
            self.stage1_ping(session, settings, ctx)
        }

        fn check_services<'a>(
            &'a self,
            _session: &'a dyn ProbeSession,
            _services: &'a [ServiceProfile],
            _settings: &'a Settings,
            _ctx: ProbeContext<'a>,
        ) -> StageFuture<'a, Vec<ProbeServiceResult>> {
            Box::pin(async {
                Ok(vec![ProbeServiceResult {
                    service_profile_id: "svc-1".to_string(),
                    reachable: false,
                    latency_ms: Some(123),
                    failure_code: Some("body_too_short".to_string()),
                    message: Some("Response body was too short".to_string()),
                }])
            })
        }
    }

    #[tokio::test]
    async fn probe_cycle_emits_and_persists_service_failure_details() {
        let mut conn = seeded_conn();
        let progress = RecordingProgress::new();
        run_probe_cycle_with(
            &mut conn,
            &Settings::default(),
            &DetailTransport,
            &progress,
        )
        .await
        .expect("probe cycle");

        let events = progress.servers.lock().expect("lock events");
        let done = events
            .iter()
            .find(|event| event.status == ProbeServerStatus::Done)
            .expect("done event");
        let detail = &done.service_results[0];
        assert_eq!(detail.latency_ms, Some(123));
        assert_eq!(detail.failure_code.as_deref(), Some("body_too_short"));
        assert_eq!(detail.message.as_deref(), Some("Response body was too short"));
        drop(events);

        let results = profile_repo::list_service_results(&conn).expect("list service results");
        let saved = results
            .iter()
            .find(|result| result.service_profile_id == "svc-1")
            .expect("saved service result");
        assert_eq!(saved.latency_ms, Some(123));
        assert_eq!(saved.failure_code.as_deref(), Some("body_too_short"));
        assert_eq!(saved.message.as_deref(), Some("Response body was too short"));
    }

    fn reachable_service(id: &str, latency_ms: u64) -> ProbeServiceResult {
        ProbeServiceResult {
            service_profile_id: id.to_string(),
            reachable: true,
            latency_ms: Some(latency_ms),
            failure_code: None,
            message: None,
        }
    }

    #[test]
    fn median_probe_latency_mixes_ping_and_reachable_service() {
        let services = [reachable_service("svc-1", 1600)];
        assert_eq!(median_probe_latency(&[34], &services), Some(817));
    }

    #[test]
    fn median_probe_latency_uses_middle_of_three_samples() {
        let services = [reachable_service("svc-1", 1600)];
        assert_eq!(median_probe_latency(&[34, 33], &services), Some(34));
    }

    #[test]
    fn median_probe_latency_includes_one_sample_per_reachable_service() {
        let services = [
            reachable_service("svc-1", 1600),
            reachable_service("svc-2", 1600),
        ];
        assert_eq!(median_probe_latency(&[34], &services), Some(1600));
    }

    #[test]
    fn median_probe_latency_without_services_uses_ping_samples() {
        let services: [ProbeServiceResult; 0] = [];
        assert_eq!(median_probe_latency(&[34, 33], &services), Some(33));
    }

    #[test]
    fn median_probe_latency_excludes_failed_service_elapsed() {
        let services = [ProbeServiceResult {
            service_profile_id: "svc-1".to_string(),
            reachable: false,
            latency_ms: Some(1600),
            failure_code: Some("timeout".to_string()),
            message: Some("Request timed out".to_string()),
        }];
        let sample = ProbeSample {
            profile_id: "p-1".to_string(),
            latency_ms: median_probe_latency(&[34], &services),
            service_results: services.to_vec(),
        };
        assert_eq!(sample.latency_ms, Some(34));
        assert!(!passes_all(&sample));
    }

    #[test]
    fn median_probe_latency_requires_positive_ping() {
        let services = [reachable_service("svc-1", 1600)];
        let sample = ProbeSample {
            profile_id: "p-1".to_string(),
            latency_ms: median_probe_latency(&[], &services),
            service_results: services.to_vec(),
        };
        assert_eq!(sample.latency_ms, None);
        assert!(!passes_all(&sample));
    }

    #[test]
    fn median_probe_latency_all_zero_pings_with_reachable_service_is_none() {
        let services = [reachable_service("svc-1", 1600)];
        let sample = ProbeSample {
            profile_id: "p-1".to_string(),
            latency_ms: median_probe_latency(&[0, 0], &services),
            service_results: services.to_vec(),
        };
        assert_eq!(sample.latency_ms, None);
        assert!(!passes_all(&sample));
    }
}
