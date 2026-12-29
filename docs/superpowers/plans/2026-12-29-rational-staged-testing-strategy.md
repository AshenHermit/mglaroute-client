# Rational Staged Testing Strategy Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the monolithic per-profile probe with a three-wave staged pipeline where cheap `generate_204` checks short-circuit unreachable/failing servers before deep-probe service checks, with one temporary core per server and per-check timeouts.

**Architecture:** `ProbeTransport` becomes a session/stage trait (`start_session`, `stage1_ping`, `stage2_ping`, `check_services`, `stop_session`). `probe_cycle_detached` runs three waves over shared live sessions with a `Semaphore` of `test_concurrency` permits held for a core's full lifetime, emitting `testing` once at session start and one terminal event when the profile settles. `XrayProbeTransport` owns a `CoreSession` whose `stop()`/`Drop` stops the child and removes `.json`/`.pid` sidecars; startup retries still wrap `start_session` only.

**Tech Stack:** Rust / Tauri v2, `tokio` (`sync::watch`, `sync::Semaphore`, `select!`), `futures::stream::buffer_unordered`, `reqwest`, existing `probe::delay` / `probe::service_check` helpers.

**Spec:** `docs/backlog/2026-12-29-rational-staged-testing-strategy-ready-spec.md`

## Global Constraints

- `limit = settings.test_concurrency.clamp(1, 20)`; no more than `limit` live temp cores at any time, including cores held between waves.
- One temp core per server starts once and lives until the server fails a stage or finishes stage 3.
- Stage 1 and stage 2: one GET each to `settings.ping_url`, status-only 2xx pass, 100 ms gap between them, per-request `testTimeoutMs` (`Duration::from_millis(test_timeout_ms.max(1))`).
- `testTimeoutMs` bounds each single GET and each single deep-probe URL check (request + status + body read), never the sum across checks for one server.
- `XRAY_STARTUP_TIMEOUT_MS = 2000`, `PROBE_CORE_RETRIES = 2`, `PROBE_RETRY_DELAY_MS = 200` unchanged; retries apply only to core startup.
- Skipped services get `ProbeServiceResult { reachable: false, latency_ms: None, failure_code: Some("not_tested"), message: Some("No saved result for this service") }`.
- `ProbeServerEvent` shape, safe-code vocabulary, latency median formula, `passes_all`, sorting, SQLite persistence, reconnect gating, `current` scope, and `COMMANDS` (40) unchanged. No new settings keys, columns, migrations, events, or commands.
- No subscription URL, test URL, body, credential, or native error text in logs, events, or sidecars.
- Cancellation (`Stop test`) observed between waves, between GETs, and while requests are in flight; stop terminates live cores, cleans sidecars, emits no new starts, and excludes cancelled profiles from samples/progress.

## Review Focus

1. **Live-core accounting across waves:** a queued wave-1 profile must not acquire a permit while all `limit` slots are held by passers; test with `limit = 1` / `2` and slow waves asserting peak live sessions <= `limit` and one start per server.
2. **Stage-2 failure latency + `not_tested` synthesis:** stage-1 positive sample is kept, stage-2 fail yields terminal event with all enabled services `not_tested`, no wave-3 checks, core stopped and sidecars gone.
3. **Per-check timeout with multiple service profiles and slow body read:** N stalled service checks fail at ~T, not N*T; a stalled body read stops at T.
4. **Non-2xx `ping_url`:** status-only stage 1/2 turns a previously "positive sample" non-2xx response into a failure (intended); document in `AGENTS.md` and `docs/e2e-checklist.md`.
5. **Cancellation at every boundary:** between waves, between GETs, and mid-request; stopped profiles produce no samples/progress, all live sessions and sidecars are cleaned up, no further waves/core starts.

---

### Task 1: Status-only single-GET ping helper

**Files:**
- Modify: `apps/desktop/src-tauri/src/probe/delay.rs`
- Test: `apps/desktop/src-tauri/src/probe/delay.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: existing `spawn_mock_proxy`, `median_latency`, `measure_delay_samples` (keep intact for compat).
- Produces:
  - `pub struct PingOutcome { pub ok: bool, pub elapsed_ms: Option<u64> }`
  - `pub async fn ping_once(proxy_url: &str, ping_url: &str, timeout: Duration) -> PingOutcome`

- [ ] **Step 1: Write failing tests**

In `apps/desktop/src-tauri/src/probe/delay.rs` tests add:
- `ping_once_status_only_2xx_passes`: `spawn_mock_proxy(&[], false)`, call `ping_once(&proxy, "http://probe.example/generate_204", Duration::from_millis(1000))`; assert `ok == true` and `elapsed_ms.is_some()`.
- `ping_once_non_2xx_fails`: `spawn_mock_proxy(&["/generate_204"], false)`, assert `ok == false` and `elapsed_ms == None` (even though HTTP responded quickly).
- `ping_once_timeout_fails`: `spawn_mock_proxy(&[], true)`, timeout 150 ms, assert `ok == false`, `elapsed_ms == None`, and elapsed wall time < 600 ms.

- [ ] **Step 2: Run tests to verify they fail**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::delay -- --test-threads=1`
Expected: FAIL (cannot find `ping_once` / `PingOutcome`).

- [ ] **Step 3: Implement `PingOutcome` and `ping_once`**

In `probe/delay.rs`: build one `reqwest::Client` with `.no_proxy().proxy(proxy)` and `.timeout(timeout)` exactly as `measure_delay_samples`, do one `client.get(ping_url).send().await`, return `PingOutcome { ok: response.status().is_success(), elapsed_ms: (elapsed > 0).then(|| elapsed as u64) }`; on error log `debug_error("measure_delay_reqwest", &chain)` as today and return `PingOutcome { ok: false, elapsed_ms: None }`. No URL logging.

- [ ] **Step 4: Run tests to verify they pass**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::delay -- --test-threads=1`
Expected: PASS (including all existing delay tests).

- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri/src/probe/delay.rs && git commit -m "feat(probe): add status-only single-GET ping helper"`

---

### Task 2: Per-check timeout regression tests

**Files:**
- Modify: `apps/desktop/src-tauri/src/probe/service_check.rs` (tests only)
- Test: `apps/desktop/src-tauri/src/probe/service_check.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `check_service_profile`, `ResolvedServiceUrl`, existing `spawn_body_proxy` / mock proxy helpers in `probe::test_support` or `service_check.rs` tests.
- Produces: tests pinning per-URL timeout semantics; no production API change.

- [ ] **Step 1: Write failing tests**

In `probe/service_check.rs` tests add:
- `service_check_timeout_is_per_url_not_aggregate`: with 3 resolved URLs pointing at a silent/stalled proxy and `timeout = Duration::from_millis(150)`, assert `outcome.failure_code == Some("timeout")`, `outcome.reachable == false`, and wall time < 600 ms (not 3*150 ms).
- `service_check_slow_body_read_stops_at_timeout`: reuse/extend the body mock proxy so it sends 200 headers plus a few bytes then stalls; configure `body_bytes: 32768` and `timeout = Duration::from_millis(150)`; assert `outcome.failure_code == Some("timeout")` and wall time < 600 ms.

- [ ] **Step 2: Run tests to verify they fail**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::service_check -- --test-threads=1`
Expected: FAIL with actual code `body_too_short` / `request_failed` or wall time exceeding 600 ms before implementation adjustment.

- [ ] **Step 3: Adjust implementation if needed**

`check_service_profile` already wraps each URL in `tokio::time::timeout(timeout, ...)` over request+status+body read and joins URLs concurrently. If a test reveals a gap (e.g. global client timeout absent or body read not covered), add `.timeout(timeout)` on the per-client builder and/or extend the `tokio::time::timeout` scope to cover the whole body read without changing safe codes/messages.

- [ ] **Step 4: Run tests to verify they pass**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::service_check -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri/src/probe/service_check.rs && git commit -m "test(probe): pin per-check timeout semantics"`

---

### Task 3: Session/stage `ProbeTransport` and `CoreSession`

**Files:**
- Modify: `apps/desktop/src-tauri/src/probe/cycle.rs`

**Interfaces:**
- Consumes: `ping_once`, `median_probe_latency`, `check_service_profile`, `resolve_service_urls`, `decode_test_urls`, `ProbeTempFiles`, `JobHandle`, `spawn_with_dir`, `wait_for_port`.
- Produces (all in `probe::cycle`):
  - `pub type StageFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;`
  - `pub trait ProbeSession: Send { fn proxy_url(&self) -> &str; fn stop(&mut self) -> Result<()>; }`
  - `pub trait ProbeTransport: Send + Sync { fn start_session<'a>(&'a self, profile: &'a Profile, settings: &'a Settings, ctx: ProbeContext<'a>) -> StageFuture<'a, Box<dyn ProbeSession>>; fn stage1_ping<'a>(&'a self, session: &'a dyn ProbeSession, settings: &'a Settings, ctx: ProbeContext<'a>) -> StageFuture<'a, Option<u64>>; fn stage2_ping<'a>(&'a self, session: &'a dyn ProbeSession, settings: &'a Settings, ctx: ProbeContext<'a>) -> StageFuture<'a, Option<u64>>; fn check_services<'a>(&'a self, session: &'a dyn ProbeSession, services: &'a [ServiceProfile], settings: &'a Settings, ctx: ProbeContext<'a>) -> StageFuture<'a, Vec<ProbeServiceResult>>; }`
  - `struct CoreSession` implementing `ProbeSession`: owns `ChildGuard`, `ProbeTempFiles`, `port`, `proxy_url`; `stop()` stops child + cleans sidecars once; `Drop` calls `stop()` as backstop.
  - `XrayProbeTransport` implementing `ProbeTransport` with `PROBE_CORE_RETRIES` applied inside `start_session` only (startup errors only), no retries for HTTP stages.

- [ ] **Step 1: Write failing test for startup retry semantics**

Add `RetryTransport` implementing the new `ProbeTransport` trait (first `PROBE_CORE_RETRIES` `start_session` calls return `ProbeError::Io`, subsequent succeed) and test `transient_startup_failure_retries_and_returns_healthy_sample` asserting attempt count is `PROBE_CORE_RETRIES + 1` and final sample passes. Also add `core_session_stop_removes_sidecars` (using a fake session or `CoreSession`-equivalent sidecar assertion) checking `.json`/`.pid` removed after `stop()`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::cycle -- --test-threads=1`
Expected: FAIL (compile error — new trait methods missing).

- [ ] **Step 3: Replace `ProbeTransport`/`probe_core_once`/`probe_http_phase` with session + stage implementation**

In `probe/cycle.rs`:
- Define `ProbeSession`, `ProbeTransport` as above; delete `probe_profile`, `probe_profile_with_core`, `probe_core_once`, `probe_http_phase`, `probe_with_retry`.
- `CoreSession::start(profile, settings, ctx)` takes the exact spawn/wait sequence from `probe_core_once` (port reservation, config JSON, `ProbeTempFiles`, `ConfigSnapshot`, `spawn_with_dir`, `write_pid`, `wait_for_port`), checks `*ctx.cancel.borrow()` after port wait, and returns `Err` cleaning sidecars on any failure. Retries wrap only this startup step.
- `XrayProbeTransport::stage1_ping` / `stage2_ping` call `ping_once(session.proxy_url(), &settings.ping_url, timeout)` and return `outcome.elapsed_ms` when `outcome.ok`, else `None`; register `ctx.cancel` with `select!` so cancel returns `None` immediately. `stage2_ping` sleeps 100 ms (cancelable) before the second GET.
- `XrayProbeTransport::check_services` loops enabled services with `decode_test_urls` + `resolve_service_urls` + `check_service_profile`, producing `ProbeServiceResult` with the existing mapping, cancelable via `select!`.
- Keep `failed_sample` with `core_error` for startup failures.

- [ ] **Step 4: Run tests to verify they pass**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::cycle -- --test-threads=1`
Expected: PASS (after test doubles are updated in Task 4; at this point compile-only check `cargo check` may be used to confirm library code builds).

- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri/src/probe/cycle.rs && git commit -m "feat(probe): split core session from staged transport hooks"`

---

### Task 4: Wave pipeline in `probe_cycle_detached`

**Files:**
- Modify: `apps/desktop/src-tauri/src/probe/cycle.rs` (implementation + tests)

**Interfaces:**
- Consumes: `ProbeTransport` with `start_session`, `stage1_ping`, `stage2_ping`, `check_services`; `ProbeSession::stop()`.
- Produces: `probe_cycle_detached` signature unchanged (`Result<Vec<ProbeSample>>`), with wave semantics and `tracked_probe` replaced by `run_staged_profile`.

- [ ] **Step 1: Write failing tests**

Replace old `FakeTransport`/`CountingTransport`/`CancellingTransport`/`FailingTransport`/`RetryTransport` with session-based doubles and add:
- `wave1_failure_short_circuits_and_synthesizes_not_tested`: stage-1 returns `None`; assert `latency_ms: None`, every service `reachable: false`, `failure_code: Some("not_tested")`, `message: Some("No saved result for this service")`, `stage2_ping`/`check_services` call counts 0, one `testing` + one `failed` event, one `probe-progress`.
- `wave2_failure_keeps_stage1_sample_and_skips_services`: stage-1 passes (`Some(40)`), stage-2 `None`; assert `latency_ms: Some(40)`, services `not_tested`, `check_services` count 0, one `testing` + one `failed` event.
- `one_core_per_server_and_live_core_cap`: `limit = 2`, 6 profiles, slow sessions; assert total `start_session` calls == 6, max concurrent live sessions <= 2, all succeeded profiles reach `check_services` exactly once.
- `cancellation_between_waves_stops_live_sessions_and_cleans_sidecars`: fake sessions create `.json`/`.pid` files; cancel on wave-1 completion; assert `stop()` called for all live sessions, no wave-2 waves started, sidecars removed, cancelled profiles excluded from samples/progress.
- Keep equivalent coverage for: concurrency cap, per-profile errors become `failed_sample` with `core_error`, startup retries, cancel-before-start, partial persistence without sorting, event ordering `testing` -> `done`/`failed`, progress reach total, sorting failed-last, service results, cancellation during HTTP phase.

- [ ] **Step 2: Run tests to verify they fail**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml probe::cycle -- --test-threads=1`
Expected: FAIL (old event/short-circuit/cap assertions break against new behavior).

- [ ] **Step 3: Implement wave orchestration**

In `probe_cycle_detached`:
- Create `JobHandle`, `ProbeContext`, `limit`, `Semaphore::new(limit)` shared across all waves, `Mutex`/`Arc` state for each profile (`testing` emitted once at session start, terminal event emitted once when settled).
- Phase A (wave 1): `stream::iter(profiles.iter().map(...)).buffer_unordered(limit)` with `run_staged_profile(..., Stage::One)`: acquires `Arc<Semaphore>::acquire_owned()` (cancelable via `select!`), emits `testing`, calls `start_session` (retry startup only), on `Err` emits terminal `failed` with `failed_sample` and releases permit; on `Ok(None)` emits `cancelled` and releases permit; on `Ok(session)` calls `stage1_ping` (cancelable); on `None` calls `session.stop()`, emits terminal `failed` with `not_tested` services, releases permit; on `Some(ms)` stores live session + first ping sample and keeps permit, returns `Stage1Passed`.
- Barrier: check `*cancel.borrow()`; if true stop all live sessions, clean sidecars, return partial `samples`.
- Phase B (wave 2): `buffer_unordered(limit)` over stage-1 passers only, reusing their live sessions (permits already held). 100 ms gap handled in `stage2_ping`. On `None`: `session.stop()`, release permit, emit terminal `failed` keeping first positive ping sample + `not_tested` services. On `Some(ms)`: record second ping sample, keep session, return `Stage2Passed`.
- Barrier + cancel check.
- Phase C (wave 3): `buffer_unordered(limit)` over stage-2 passers, `check_services` on live sessions; `session.stop()` + release permit always; compute `latency_ms = median_probe_latency(&ping_samples, &service_results)`; emit terminal `done` if `latency_ms.is_some()` else `failed`; return final `ProbeSample`.
- On cancellation at any wave/boundary: drop/stop every live session (so sidecars are cleaned) and skip remaining waves; cancelled profiles emit `cancelled` terminal as today and are excluded from `samples` and `progress.on_progress`.
- `progress.on_progress(tested, total)` increments once per fully settled profile, using `total = profiles.len()`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri/src/probe/cycle.rs && git commit -m "feat(probe): staged wave pipeline with shared core pool"`

---

### Task 5: UI wording, docs, manual checklist

**Files:**
- Modify: `apps/desktop/src/features/settings-form/SettingsForm.tsx` (line ~332 wording only)
- Modify: `docs/e2e-checklist.md` (manual staged/timeout checks)
- Modify: `AGENTS.md` (behavior summary, status-only ping note)

**Interfaces:**
- Consumes: staged behavior from Tasks 1–4.
- Produces: updated setting description `"Maximum time for each individual ping or deep-probe check."`, manual pass additions, repo docs.

- [ ] **Step 1: Update wording and docs**

`SettingsForm.tsx`: change `"Maximum time for each delay or service check."` to `"Maximum time for each individual ping or deep-probe check."`
`docs/e2e-checklist.md`: add checks for unreachable (no second GET/service requests), stage-2 failure (no service requests), `testTimeoutMs = 500` with 3+ service profiles (one stalled check fails at ~500 ms), and Stop test during wave 1 / wave 3 (no new cores, sidecars removed).
`AGENTS.md`: note status-only 2xx stage 1/2 (non-2xx ping response now fails), three-wave pipeline with one core per server and per-check timeout.

- [ ] **Step 2: Verify full suites**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml -- --test-threads=1`
Run: `cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml`
Run: `pnpm test`
Expected: all PASS.

- [ ] **Step 3: Commit**

`git add apps/desktop/src/features/settings-form/SettingsForm.tsx docs/e2e-checklist.md AGENTS.md && git commit -m "docs(probe): describe staged testing and per-check timeout"`

---

## Execution Handoff

Plan complete and saved to `docs/superpowers/plans/2026-12-29-rational-staged-testing-strategy.md`. Please review. Native execution in this session is authorized by the operator request ("приступай к написанию планов и реализации").
