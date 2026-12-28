# Connection Host, Remote DNS and Connection Auth Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make desktop xray listen host configurable (default `127.0.0.1`, optional `0.0.0.0`), add opt-in Remote DNS with the four DoH defaults from the spec, and add per-profile unique inbound authentication shared by the local proxy URL, system proxy and generated xray config.

**Architecture:** Three additive global settings in `defaults.json`/SQLite (`connection_host`, `remote_dns_enabled`, `remote_dns_servers`) plus a derived per-profile secret stored on `profiles.inbound_auth_id` / `profiles.inbound_auth_password` and applied to the desktop xray `mixed` inbound `auth` object. `ProxyBackend::apply` takes the host so OS proxy and xray bind agree; Remote DNS injects `dns` + `dns-out` routing only into connection configs, never probe configs; inbound auth never reaches logs, sidecars or frontend settings. Every task keeps the desktop config contract and all existing tests green.

**Tech Stack:** Rust (Tauri v2, rusqlite, serde_json), TypeScript strict (Zod contracts, React 19, Zustand 5), pnpm/Nx, vitest.

**Spec:** `docs/backlog/2026-12-29-connection-host-remote-dns-ready-spec.md`

## Global Constraints

- `connectionHost` TS camelCase / `connection_host` Rust+SQLite, default `"127.0.0.1"`, allowed values exact `"127.0.0.1"` and `"0.0.0.0"` (invalid → `InvalidInput`). Desktop only; probe cores stay `127.0.0.1` with ephemeral ports; Android ignores it (TUN inbound).
- `remoteDnsEnabled` (default `false`) and `remoteDnsServers` TS camelCase / `remote_dns_enabled`, `remote_dns_servers` Rust+SQLite, default list exactly `["https://doh.pub/dns-query", "https://dns.alidns.com/dns-query", "https://cloudflare-dns.com/dns-query", "https://dns.google/dns-query"]`. `remoteDnsServers` accepts only `https://` DoH URLs (`https://host/path`, optional `:port`, no userinfo/query/fragment); empty or invalid → `InvalidInput`.
- Remote DNS applies only to desktop connection configs when enabled: `dns.servers`, `dns.tag = "dns_out"`, `routing.rules` first rule `{"inboundTag":["dns_out"],"outboundTag":"dns-out"}`, `outbounds` entry `{"tag":"dns-out","protocol":"dns"}`. Probe configs, Android configs and disabled state carry no `dns` key and no `dns-out`.
- Per-profile inbound auth: `profiles.inbound_auth_id` / `profiles.inbound_auth_password` (TEXT, generated once by Rust with CSPRNG, never empty, never overwritten on refetch). xray `mixed` inbound on desktop gets `"auth": {"username": <authId>, "password": <authPassword>}` when credentials exist. Proxy URL and `ProxyBackend::apply` carry `http://<authId>:<authPassword>@<host>:<port>`; bypasses keep their shape. Credentials are never logged, echoed in errors, persisted to `proxy_previous.json`, or placed in events/sidecars.
- Schema `PRAGMA user_version = 13` (v12 → v13 additive migration); `defaults.json` is the single authoritative default; `packages/contracts/src/schemas.ts` imports it and mirrors defaults in Zod.
- `SAFE_CODES` unchanged; no new Tauri commands; command count stays 40; `packages/contracts/src/errors.test.ts` drift test stays green.
- Logs: no subscription URL, credential, auth value, raw config or DoH credential in `op=... code=...` lines.
- All verification commands use `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'` for `cargo test` on Windows when no real xray binary is staged; append `-- --test-threads=1` because `EVENT_SINK` in `state.rs` is process-global.

## Review Focus

1. **DoH URL validation rejects `https://dns.google/dns-query?foo=bar` and `http://...`** instead of emitting an exploitable or loop-prone config — Task 2 test `remote_dns_servers_rejects_non_doh_urls`.
2. **`connection_host = "0.0.0.0"` with system proxy on** must not publish `http://0.0.0.0:10808` as a browser proxy (unroutable on Windows) — Task 5 test `apply_uses_loopback_for_system_proxy_when_host_is_wildcard` plus Task 7 integration.
3. **Per-profile auth credentials survive subscription refetch** and are never replaced by a new random pair, otherwise the live proxy breaks on refresh — Task 3 test `upsert_many_preserves_inbound_auth_for_existing_profiles`.
4. **Remote DNS DoH host domain must resolve through direct Freedom** to prevent a bootstrapping loop when all DNS goes remote — Task 6 test `remote_dns_config_routes_doh_hosts_direct_and_dns_queries_to_dns_out`.
5. **Changing `connectionHost` or `remoteDnsEnabled` must not leave a stale running core** (old bind, missing dns-out) — Task 7 test `settings_update_reconnects_live_desktop_core_when_connection_settings_change`.

---

### Task 1: Storage schema, defaults and settings plumbing

**Files:**
- Modify: `apps/desktop/src-tauri/src/storage/defaults.json`
- Modify: `apps/desktop/src-tauri/src/storage/schema.sql`
- Modify: `apps/desktop/src-tauri/src/storage/mod.rs`
- Modify: `apps/desktop/src-tauri/src/storage/models.rs`
- Modify: `apps/desktop/src-tauri/src/storage/repos.rs`
- Modify: `apps/desktop/src-tauri/src/commands/settings.rs`
- Modify: `docs/backlog/2026-12-29-connection-host-remote-dns-ready-spec.md` (append implementation status section)

**Interfaces:**
- Consumes: `Settings`, `SettingsDefaults`, `settings_repo::get/update`, `SettingsPayload`, `SettingsUpdatePatch`, `migrate`.
- Produces:
  - `Settings.connection_host: String`, `remote_dns_enabled: bool`, `remote_dns_servers: Vec<String>` (JSON text column `remote_dns_servers`).
  - `SettingsPayload` / `SettingsUpdatePatch` camelCase `connectionHost`, `remoteDnsEnabled`, `remoteDnsServers`.
  - `Profile.inbound_auth_id: Option<String>`, `inbound_auth_password: Option<String>`.
  - `PRAGMA user_version = 13`.
  - Validators `validate_connection_host`, `validate_remote_dns_servers`.

- [ ] **Step 1: Add failing storage + settings tests**

In `apps/desktop/src-tauri/src/storage/mod.rs` tests, add:
```rust
#[test]
fn migrates_v12_to_v13_connection_host_remote_dns_and_inbound_auth() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("v12.db")).unwrap();
    conn.execute_batch(
        "PRAGMA user_version = 12;
         CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1),
           auto_refetch_enabled INTEGER NOT NULL DEFAULT 0, refetch_interval_minutes INTEGER NOT NULL DEFAULT 15,
           auto_test_enabled INTEGER NOT NULL DEFAULT 0, test_interval_minutes INTEGER NOT NULL DEFAULT 15,
           test_timeout_ms INTEGER NOT NULL DEFAULT 5000, service_probe_body_bytes INTEGER NOT NULL DEFAULT 32768,
           service_success_status_codes TEXT NOT NULL DEFAULT '', service_probe_deep_enabled INTEGER NOT NULL DEFAULT 1,
           test_concurrency INTEGER NOT NULL DEFAULT 10, auto_reconnect_enabled INTEGER NOT NULL DEFAULT 0,
           reconnect_cooldown_seconds INTEGER NOT NULL DEFAULT 60, reconnect_instant_on_failed_test INTEGER NOT NULL DEFAULT 0,
           test_current_server_enabled INTEGER NOT NULL DEFAULT 0, test_current_server_interval_seconds INTEGER NOT NULL DEFAULT 30,
           reconnect_failed_test_threshold INTEGER NOT NULL DEFAULT 2, reconnect_recovery_threshold INTEGER NOT NULL DEFAULT 2,
           reconnect_switch_tolerance_ms INTEGER NOT NULL DEFAULT 50, ping_url TEXT NOT NULL DEFAULT 'https://www.google.com/generate_204',
           local_proxy_port INTEGER NOT NULL DEFAULT 10808, proxy_exclusions TEXT NOT NULL DEFAULT '[]',
           system_proxy_enabled INTEGER NOT NULL DEFAULT 1);
         INSERT INTO settings (id) VALUES (1);
         CREATE TABLE profiles (id TEXT PRIMARY KEY, subscription_id TEXT NOT NULL, server_id TEXT NOT NULL,
           link TEXT NOT NULL, raw_config TEXT NOT NULL DEFAULT '{}', present INTEGER NOT NULL DEFAULT 1,
           blacklisted INTEGER NOT NULL DEFAULT 0, sort_index INTEGER NOT NULL DEFAULT 0);
         INSERT INTO profiles (id, subscription_id, server_id, link) VALUES ('p-1', 's-1', 'p-1', 'vless://x@y:443');",
    ).unwrap();
    migrate(&conn).unwrap();
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 13);
    let settings = super::repos::settings_repo::get(&conn).unwrap();
    assert_eq!(settings.connection_host, "127.0.0.1");
    assert!(!settings.remote_dns_enabled);
    assert_eq!(settings.remote_dns_servers, vec![
        "https://doh.pub/dns-query",
        "https://dns.alidns.com/dns-query",
        "https://cloudflare-dns.com/dns-query",
        "https://dns.google/dns-query",
    ]);
    let profile = super::repos::profile_repo::get(&conn, "p-1").unwrap().unwrap();
    assert_eq!(profile.inbound_auth_id, None);
    assert_eq!(profile.inbound_auth_password, None);
    migrate(&conn).unwrap();
}
```
In `apps/desktop/src-tauri/src/commands/settings.rs` tests, add:
```rust
#[test]
fn validates_connection_host_and_remote_dns_servers() {
    assert!(validate_connection_host(Some("127.0.0.1")).is_ok());
    assert!(validate_connection_host(Some("0.0.0.0")).is_ok());
    for bad in ["localhost", "::", "192.168.0.1", ""] {
        assert_eq!(validate_connection_host(Some(bad)), Err(CommandError::InvalidInput));
    }
    assert!(validate_remote_dns_servers(Some(&[
        "https://doh.pub/dns-query".to_string(),
        "https://dns.google/dns-query".to_string(),
    ])).is_ok());
    for bad in [
        vec!["http://dns.google/dns-query".to_string()],
        vec!["https://dns.google/dns-query?x=1".to_string()],
        vec!["https://user:pw@dns.google/dns-query".to_string()],
        vec!["https://dns.google/dns-query#frag".to_string()],
        vec!["8.8.8.8".to_string()],
        vec!["https://".to_string()],
    ] {
        assert_eq!(validate_remote_dns_servers(Some(&bad)), Err(CommandError::InvalidInput));
    }
    assert!(validate_remote_dns_servers(Some(&[])).is_err());
}
```
- [ ] **Step 2: Run tests to verify they fail**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib migrates_v12_to_v13 -- --test-threads=1`
Expected: FAIL (columns/methods missing).
- [ ] **Step 3: Implement schema v13, defaults and validation**

Add to `defaults.json`: `"connection_host": "127.0.0.1"`, `"remote_dns_enabled": false`, `"remote_dns_servers": ["https://doh.pub/dns-query", "https://dns.alidns.com/dns-query", "https://cloudflare-dns.com/dns-query", "https://dns.google/dns-query"]`.
Set `schema.sql` `PRAGMA user_version = 13`, add `connection_host TEXT NOT NULL DEFAULT '127.0.0.1'`, `remote_dns_enabled INTEGER NOT NULL DEFAULT 0`, `remote_dns_servers TEXT NOT NULL DEFAULT '[]'` to `settings`, and `inbound_auth_id TEXT`, `inbound_auth_password TEXT` to `profiles`.
In `migrate`, after v12 block add a v12→v13 additive `ALTER TABLE` block guarded by `PRAGMA table_info` for the four columns, then `PRAGMA user_version = 13;`. Historical v1..v12 assertions in tests expect 12 — update those assertions to 13.
Extend `SettingsDefaults`, `Settings`, `settings_from_row`, `settings_repo::insert_row/update_row`, `profile_from_row`, `SettingsPayload` and `SettingsUpdatePatch`. Implement `validate_connection_host(Option<&str>) -> Result<(), CommandError>` (only exact loopback/wildcard) and `validate_remote_dns_servers(Option<&[String]>) -> Result<(), CommandError>` (non-empty, each parses as `https://` URL with host, `/`-path, no userinfo/query/fragment, no duplicate); call both from `settings_update` before persisting, and normalize `remote_dns_servers` through serde_json on write/read.
- [ ] **Step 4: Run tests to verify they pass**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS (all existing + new tests).
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri/src/storage apps/desktop/src-tauri/src/commands/settings.rs; git commit -m "feat: add connection host, remote DNS and inbound auth columns"`

---

### Task 2: TypeScript contracts and Settings UI

**Files:**
- Modify: `packages/contracts/src/schemas.ts`
- Modify: `apps/desktop/src/features/settings-form/SettingsForm.tsx`

**Interfaces:**
- Consumes: `defaults.json` (imported in `schemas.ts`).
- Produces: `SettingsSchema` / `SettingsPatchSchema` fields `connectionHost: z.enum(["127.0.0.1", "0.0.0.0"])`, `remoteDnsEnabled: z.boolean()`, `remoteDnsServers: z.array(z.string())` with defaults from `defaults.json`; Settings UI controls for all three.

- [ ] **Step 1: Write failing contract test**

Create `packages/contracts/src/settings-connection.test.ts`:
```ts
import { describe, expect, it } from "vitest";
import { SettingsPatchSchema, SettingsSchema } from "./schemas";
import defaults from "../../../apps/desktop/src-tauri/src/storage/defaults.json";

describe("connection settings contracts", () => {
  it("defaults connectionHost and remote DNS from defaults.json", () => {
    const patch = SettingsPatchSchema.parse({});
    expect(patch.connectionHost).toBe("127.0.0.1");
    expect(patch.remoteDnsEnabled).toBe(false);
    expect(patch.remoteDnsServers).toEqual(defaults.remote_dns_servers);
  });
  it("accepts wildcard host and rejects arbitrary hosts", () => {
    expect(SettingsSchema.shape.connectionHost.parse("0.0.0.0")).toBe("0.0.0.0");
    expect(() => SettingsSchema.shape.connectionHost.parse("192.168.0.1")).toThrow();
  });
});
```
- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm vitest run packages/contracts/src/settings-connection.test.ts`
Expected: FAIL (`connectionHost` missing).
- [ ] **Step 3: Implement schemas + UI**

Add the three fields to `SettingsSchema` and `SettingsPatchSchema` using `defaults.connection_host`, `defaults.remote_dns_enabled`, `defaults.remote_dns_servers` (mirror Rust validation with Zod `.url()` + `startsWith("https://")` on each entry, non-empty).
In `SettingsForm.tsx`: extend `TextField` with `"connectionHost"` and `"remoteDnsServers"`, `BooleanField` with `"remoteDnsEnabled"`; add a `Connection host` select (`127.0.0.1` = local only, `0.0.0.0` = LAN access, with note that firewall must restrict LAN clients) and a `Remote DNS` group with enable switch plus a newline/comma-separated `DoH servers` textarea/input (one URL per line, prefilled with defaults, disabled when off). Use existing `SettingGroup`/`SettingRow`/`Input`/`Switch` primitives; persist via `saveAll` (text field state) and `toggle` (switch state with rollback). Never display auth credentials.
- [ ] **Step 4: Run tests to verify they pass**

Run: `pnpm vitest run packages/contracts/src/settings-connection.test.ts` and `pnpm test`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add packages/contracts apps/desktop/src/features/settings-form/SettingsForm.tsx; git commit -m "feat: expose connection host and remote DNS in settings"`

---

### Task 3: Per-profile inbound auth generation and persistence

**Files:**
- Modify: `apps/desktop/src-tauri/Cargo.toml`
- Modify: `apps/desktop/src-tauri/src/storage/repos.rs`
- Modify: `apps/desktop/src-tauri/src/commands/probe.rs` (only if seeding needed on new profiles; verify `upsert_many` is the single insertion path)

**Interfaces:**
- Consumes: `Profile`, `profile_repo::upsert_many`.
- Produces: `profile_repo::ensure_inbound_auth(conn, id) -> rusqlite::Result<(String, String)>` (returns existing or freshly generated credentials), `auth_id: String` and `auth_password: String` non-empty on every desktop profile inserted through `upsert_many`.

- [ ] **Step 1: Write failing tests**

In `apps/desktop/src-tauri/src/storage/repos.rs` tests:
```rust
#[test]
fn upsert_many_preserves_inbound_auth_for_existing_profiles() {
    let conn = test_conn();
    subscription_repo::insert(&conn, &test_subscription("s-1")).unwrap();
    let first = Profile { id: "p-1".to_string(), subscription_id: "s-1".to_string(),
        server_id: "p-1".to_string(), link: "vless://a@b:443#p-1".to_string(), ..Default::default() };
    profile_repo::upsert_many(&conn, &[first.clone()]).unwrap();
    let (id, password) = profile_repo::ensure_inbound_auth(&conn, "p-1").unwrap();
    assert!(!id.is_empty() && !password.is_empty());
    assert_ne!(id, password);
    profile_repo::upsert_many(&conn, &[Profile { remarks: Some("renamed".to_string()), ..first }]).unwrap();
    let updated = profile_repo::get(&conn, "p-1").unwrap().unwrap();
    assert_eq!(updated.inbound_auth_id.as_deref(), Some(id.as_str()));
    assert_eq!(updated.inbound_auth_password.as_deref(), Some(password.as_str()));
}
```
- [ ] **Step 2: Run test to verify it fails**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib upsert_many_preserves_inbound_auth -- --test-threads=1`
Expected: FAIL (`ensure_inbound_auth` missing).
- [ ] **Step 3: Implement credential generation**

Add `rand = "0.8"` (or `getrandom = "0.3"` + hex formatting — pick one crate already in `Cargo.lock` if present to avoid new dependency) to `Cargo.toml`. Generate 16 random bytes hex-encoded for `auth_id` and 24 random bytes hex-encoded for `auth_password` (URL-safe hex, no percent-encoding needed). `upsert_many` preserves existing `inbound_auth_id`/`inbound_auth_password` on `ON CONFLICT(id) DO UPDATE` (never touches credential columns) and seeds credentials for newly inserted rows using `ensure_inbound_auth` per inserted profile inside the same transaction; `ensure_inbound_auth` is idempotent and returns existing values first. No credentials in logs or errors.
- [ ] **Step 4: Run test to verify it passes**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri; git commit -m "feat: generate stable per-profile inbound credentials"`

---

### Task 4: Config builder — listen host, inbound auth, Remote DNS

**Files:**
- Modify: `apps/desktop/src/core/snapshot.rs`
- Modify: `apps/desktop/src/core/config.rs`
- Modify: `apps/desktop/src-tauri/src/commands/connection.rs`

**Interfaces:**
- Consumes: `ConfigSnapshot` with new fields `listen_host: String`, `inbound_auth: Option<(String, String)>`, `remote_dns: Option<Vec<String>>`; `build_connection_config_with_catch_all`, `build_connection_config_for`.
- Produces: `snapshot_for(profile, port, dir, listen_host, remote_dns)` (or an explicit builder that the existing callers pass), desktop inbound at `listen_host:<port>` with `auth` when credentials exist, and `dns`/`dns-out` when `remote_dns` is `Some(non-empty)`. Probe configs remain unchanged.

- [ ] **Step 1: Write failing config tests**

In `apps/desktop/src-tauri/src/core/config.rs` tests add:
```rust
#[test]
fn desktop_config_honors_host_auth_and_remote_dns() {
    let profile = test_profile_with_auth("auth-user", "auth-pass");
    let snapshot = snapshot_for(&profile, 10808, Path::new("/tmp"), "0.0.0.0", Some(vec!["https://doh.pub/dns-query".into()]));
    let config = build_connection_config_with_catch_all(&snapshot, &[], &[], None, ConnectionPlatform::Desktop, "proxy").unwrap();
    let inbound = &config["inbounds"][0];
    assert_eq!(inbound["listen"], "0.0.0.0");
    assert_eq!(inbound["auth"]["username"], "auth-user");
    assert_eq!(inbound["auth"]["password"], "auth-pass");
    assert_eq!(config["dns"]["tag"], "dns_out");
    assert_eq!(config["dns"]["servers"][0], "https://doh.pub/dns-query");
    assert_eq!(config["routing"]["rules"][0]["inboundTag"][0], "dns_out");
    assert_eq!(config["routing"]["rules"][0]["outboundTag"], "dns-out");
    assert!(config["outbounds"].as_array().unwrap().iter().any(|o| o["tag"] == "dns-out" && o["protocol"] == "dns"));
}
```
- [ ] **Step 2: Run test to verify it fails**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib desktop_config_honors_host_auth_and_remote_dns -- --test-threads=1`
Expected: FAIL (new snapshot signature / fields missing).
- [ ] **Step 3: Implement snapshot + config changes**

Extend `ConfigSnapshot` with `listen_host`, `inbound_auth`, `remote_dns`; extend `snapshot_for` accordingly and update all test/construction sites (tests in `core/config.rs`, `commands/connection.rs`, `commands/probe.rs`, `commands/platform.rs`). In `desktop_inbound` (or equivalent) set `listen` from `snapshot.listen_host`, `listen` default `"127.0.0.1"` for probes, inject `"auth": {"username", "password"}` only when `snapshot.inbound_auth.is_some()`. When `snapshot.remote_dns` is `Some(servers)` with non-empty servers, add `"dns": {"servers": [...], "tag": "dns_out"}` and prepend routing rule `{"type":"field","inboundTag":["dns_out"],"outboundTag":"dns-out"}` plus `{"tag":"dns-out","protocol":"dns"}` outbound; also prepend `hosts` entries mapping each DoH server's host to its literal IP when the host is an IP literal (avoid resolution loops). Never add `dns` when `None` (existing desktop/no-DNS test stays green). Android config path unchanged (uses physical DNS upstreams).
- [ ] **Step 4: Run test to verify it passes**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri; git commit -m "feat: apply listen host, inbound auth and remote DNS in xray config"`

---

### Task 5: Proxy backend host/auth propagation

**Files:**
- Modify: `apps/desktop/src-tauri/src/platform/proxy.rs`
- Modify: `apps/desktop/src-tauri/src/platform/proxy_windows.rs`
- Modify: `apps/desktop/src-tauri/src/platform/proxy_linux.rs`
- Modify: `apps/desktop/src-tauri/src/commands/mod.rs`
- Modify: `apps/desktop/src-tauri/src/commands/connection.rs`

**Interfaces:**
- Consumes: `ProxyBackend::apply(port, exclusions)` and `proxy_string(port)`.
- Produces: `ProxyBackend::apply(&self, proxy_url: &str, exclusions: &[String]) -> Result<()>`; helper `proxy_url(host: &str, port: u16, auth: Option<(&str, &str)>) -> String` always emits loopback `127.0.0.1` for OS proxy when host is `0.0.0.0`, and embeds `user:pass@` when auth exists. `PreviousProxy` serialization shape unchanged (no credentials persisted).

- [ ] **Step 1: Write failing tests**

In `apps/desktop/src-tauri/src/platform/proxy.rs` tests:
```rust
#[test]
fn proxy_url_embeds_auth_and_uses_loopback_for_wildcard() {
    assert_eq!(proxy_url("127.0.0.1", 10808, None), "127.0.0.1:10808");
    assert_eq!(proxy_url("0.0.0.0", 10808, None), "127.0.0.1:10808");
    assert_eq!(proxy_url("0.0.0.0", 10808, Some(("u", "p"))), "u:p@127.0.0.1:10808");
}
```
- [ ] **Step 2: Run test to verify it fails**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib proxy_url_embeds_auth -- --test-threads=1`
Expected: FAIL (`proxy_url` missing).
- [ ] **Step 3: Implement backend signature + URL builder**

Replace `proxy_string(port)` with `proxy_url(host, port, auth)`; keep `proxy_string` only if needed for tests. Change `ProxyBackend::apply` to take the formatted server string (`&str`) instead of `u16`, update `WindowsProxy`, `LinuxProxy`, `InMemoryProxy`, `commands/connection.rs` call sites and all tests. `proxy_url` maps `0.0.0.0` to `127.0.0.1` for OS proxy, keeps `127.0.0.1` otherwise, and prepends `{id}:{password}@` when auth is supplied. Update `All` proxy registry/bypass logic to pass the new URL verbatim; no credentials in `proxy_previous.json`.
- [ ] **Step 4: Run test to verify it passes**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri; git commit -m "feat: propagate proxy auth and safe loopback host to system proxy"`

---

### Task 6: Remote DNS config integration and default seed

**Files:**
- Modify: `apps/desktop/src-tauri/src/core/config.rs`
- Modify: `apps/desktop/src-tauri/src/commands/connection.rs`

**Interfaces:**
- Consumes: `Settings.remote_dns_enabled`, `Settings.remote_dns_servers`, `Settings.connection_host`, `Profile.inbound_auth_id/password`, `snapshot_for`, `ProxyBackend::apply`.
- Produces: `connect_impl` builds desktop snapshot with those values and applies OS proxy with auth; `remote_dns_config_routes_doh_hosts_direct_and_dns_queries_to_dns_out` test.

- [ ] **Step 1: Write failing integration test**

In `apps/desktop/src-tauri/src/commands/connection.rs` tests add a test using the desktop harness (or directly calling `connect_impl` with `InMemoryProxy` and a seeded settings row) asserting the written config at `xray-p-1-10808.json` contains `dns.servers` equal to the four defaults, `dns_out` routing, `dns-out` outbound, `hosts` mapping the DoH hostnames to `127.0.0.1`-free direct resolution, and that `runtime.proxy.state()` (if manual) contains the auth-prefixed loopback proxy. Also assert `connect_impl` with `remote_dns_enabled = false` produces no `dns` key.
- [ ] **Step 2: Run test to verify it fails**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib remote_dns_config -- --test-threads=1`
Expected: FAIL (settings not wired into connect_impl).
- [ ] **Step 3: Wire connection settings into connect_impl**

In `connect_impl`, read `settings.connection_host`, `settings.remote_dns_enabled`, `settings.remote_dns_servers`; call `profile_repo::ensure_inbound_auth` for the selected profile under the connection permit (before building snapshot); construct `snapshot_for(&profile, port, &config_dir, host, remote_dns_servers_if_enabled, auth)`; pass `proxy_url(host, port, auth)` to `runtime.proxy.apply(...)` (loopback for OS proxy when host is wildcard). In `connect_impl_android`, pass `listen_host = "127.0.0.1"`, `remote_dns = None`, `inbound_auth = None` (TUN owns DNS/routing). Ensure `probes` still use `127.0.0.1` and no auth.
- [ ] **Step 4: Run test to verify it passes**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri; git commit -m "feat: wire connection host, remote DNS and auth into connect"`

---

### Task 7: Live reconnect on connection-affecting settings change

**Files:**
- Modify: `apps/desktop/src-tauri/src/commands/settings.rs`
- Modify: `apps/desktop/src-tauri/src/commands/connection.rs`

**Interfaces:**
- Consumes: `settings_update`, `connect_impl`, `disconnect_impl`, `connection_permit`.
- Produces: `settings_update` applies the new connection-affecting settings to the live desktop core by taking the connection permit and calling `connect_impl` for the current `profile_id` when connected; no other setting triggers a reconnect.

- [ ] **Step 1: Write failing test**

In `apps/desktop/src-tauri/src/commands/settings.rs` tests, add a test with a desktop `AppState` (InMemoryProxy + TestLauncher) where a live connection exists with `connection_host = "127.0.0.1"` and `remote_dns_enabled = false`; call `settings_update` with `{ connection_host: Some("0.0.0.0") }` and assert the newly written config has `"listen": "0.0.0.0"` and a single live child; repeat for `remote_dns_enabled: Some(true)` and assert `dns` appears. Also assert updating `ping_url` does not restart the core.
- [ ] **Step 2: Run test to verify it fails**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib settings_update_reconnects_live_desktop_core -- --test-threads=1`
Expected: FAIL.
- [ ] **Step 3: Implement reconnect trigger**

In `settings_update`, capture `before` settings and `runtime.connection` under locks; after writing settings, if `!state.inner.android` and status is `Connected` or `Connecting`, and any of `connection_host`, `remote_dns_enabled`, `remote_dns_servers` changed, take `state.connection_permit()` and call `connect_impl(&state, current_profile_id)` (which swaps the core in place, preserving desired-on and system proxy ownership). On `mutation_busy` from the permit, leave the setting saved and emit a safe `InvalidInput`/`MutationBusy`? **Decision:** return the existing `CommandError::MutationBusy` so UI shows "Could not save settings" and the user retries after the connection operation; do not roll back the DB write. On `connect_impl` error, restore the old setting values in one transaction before returning the error so UI and config stay consistent.
- [ ] **Step 4: Run test to verify it passes**

Run: `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1`
Expected: PASS.
- [ ] **Step 5: Commit**

`git add apps/desktop/src-tauri; git commit -m "feat: apply connection-affecting settings to live core"`

---

### Task 8: Documentation and full verification

**Files:**
- Modify: `AGENTS.md`
- Modify: `docs/e2e-checklist.md`
- Modify: `docs/backlog/2026-12-29-connection-host-remote-dns-ready-spec.md`

**Interfaces:**
- Consumes: implemented behaviour from Tasks 1–7.
- Produces: updated `AGENTS.md` status/contracts/limitations, manual checklist items for LAN host, DoH remote DNS and inbound auth, spec status `implemented`.

- [ ] **Step 1: Update docs**

Add a status paragraph to `AGENTS.md` summarizing `connectionHost`, `remoteDnsEnabled`/`remoteDnsServers`, per-profile inbound auth, v13 migration, and the safe-proxy-loopback rule. Add manual checks to `docs/e2e-checklist.md`: connect with `0.0.0.0` + LAN client using auth URL; toggle Remote DNS and verify DNS leak tests show DoH; subscription refetch preserves auth. Append an implementation note to the spec marking it implemented and linking the plan.
- [ ] **Step 2: Full verification**

Run:
```powershell
$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib -- --test-threads=1
pnpm test
```
Expected: both PASS; `packages/contracts/src/errors.test.ts` drift test PASS.
- [ ] **Step 3: Commit**

`git add AGENTS.md docs/e2e-checklist.md docs/backlog/2026-12-29-connection-host-remote-dns-ready-spec.md; git commit -m "docs: record connection host, remote DNS and auth pass"`
