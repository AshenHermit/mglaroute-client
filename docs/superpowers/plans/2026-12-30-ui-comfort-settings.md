# Implementation Plan — UI comfort settings (2026-12-30)

Source spec: `docs/backlog/2026-12-30-ui-comfort-settings-ready-spec.md` (READY, all risks resolved).
Order follows the spec's explicit decision: Items 1/2/5 in `SettingsForm.tsx` first, then Item 3, then Item 4's `react-hook-form` migration on top once.

## Files

Backend/contracts (Item 2):
- `packages/contracts/src/schemas.ts`, `packages/contracts/src/schemas.test.ts`
- `apps/desktop/src-tauri/src/storage/{models.rs,repos.rs,defaults.json,schema.sql,mod.rs}`
- `apps/desktop/src-tauri/src/commands/settings.rs`, `apps/desktop/src-tauri/src/probe/cycle.rs`

Frontend:
- `apps/desktop/src/components/ui/{unit-input.tsx,collapsible.tsx,radix-wrappers.test.tsx}`
- `apps/desktop/src/features/settings-form/{SettingsForm.tsx,settings-form.test.tsx}`
- `apps/desktop/src/features/subscription-list/{SubscriptionList.tsx,SubscriptionDialog.tsx,subscription-dialog.test.tsx,subscription-list.test.tsx}`
- `apps/desktop/src/features/service-profile-editor/{ServiceProfileDialog.tsx,service-profile-editor.test.tsx,ServiceProfileEditor.test.tsx}`
- `apps/desktop/src/features/routing-editor/{RoutingProfileDialog.tsx,routing-editor.test.tsx}`
- `apps/desktop/src/features/updates/{use-update-check.ts,UpdatePanel.tsx,use-update-check.test.tsx,UpdatePanel.test.tsx}`
- `apps/desktop/package.json`, `pnpm-lock.yaml`
- `AGENTS.md`

## Step 1 — Item 2: persist three tuning settings (SQLite v13 → v14)

1. `packages/contracts/src/schemas.ts`: add `probeCoreRetries` (int `0..=10`, default `2`), `probeRetryDelayMs` (`0..=10000`, default `200`), `xrayStartupTimeoutMs` (`100..=60000`, default `2000`) to `SettingsSchema` (and thus `SettingsPatchSchema`). Update `packages/contracts/src/schemas.test.ts` key-drift lists.
2. `storage/schema.sql`: `PRAGMA user_version = 14;` + three `settings` columns (`probe_core_retries`, `probe_retry_delay_ms`, `xray_startup_timeout_ms`) with the defaults.
3. `storage/models.rs`: add fields to `Settings` and `SettingsDefaults` with clamping (`0..=10`, `0..=10000`, `100..=60000`); clamp in `Settings::default()`.
4. `storage/repos.rs`: read new columns in `settings_from_row` with defaults + clamping; write them in settings upsert.
5. `storage/mod.rs`: add v13→v14 additive migration with `PRAGMA table_info(settings)` guards, guarded by `PRAGMA user_version = 14` at the end; add migration test (fresh DB and v13→v14 upgrade get 2/200/2000).
6. `commands/settings.rs`: add three fields to `SettingsPayload` and three `Option<i64>` args to `settings_update` / `settings_update_impl` with the same clamp ranges; update `settings_update_arg_keys_match_contract_schema` and round-trip tests.
7. `probe/cycle.rs`: `start_session_with_retry` reads `settings.probe_core_retries` and `settings.probe_retry_delay_ms`; `start_core_session` reads `settings.xray_startup_timeout_ms`; keep `XRAY_STARTUP_TIMEOUT_MS`, `PROBE_CORE_RETRIES`, `PROBE_RETRY_DELAY_MS` as default constants (used in defaults/tests). Add test verifying non-default settings drive retry count/delay.
8. Validation: `cargo test` (see final command) and `pnpm --filter @mglaroute/contracts test`.

## Step 2 — Item 5: Collapsible wrapper + detailed descriptions

1. Add `apps/desktop/src/components/ui/collapsible.tsx` wrapping `@animate-ui/react/primitives/radix-ui/collapsible` (`Collapsible`, `CollapsibleTrigger`, `CollapsibleContent`) matching existing Radix wrapper style. Add render/toggle test in `components/ui/radix-wrappers.test.tsx`.
2. In `SettingsForm.tsx`, extend `SettingRow` with `details?: ReactNode`, rendering a `text-xs` muted `Details` / `Hide details` trigger in a `Collapsible` (closed by default, keyboard accessible) beneath the short `CardDescription`.
3. Write concise short description + accurate `details` for every General Settings row from `storage/defaults.json`, `commands/settings.rs`, `probe/cycle.rs` and `AGENTS.md`: include default, clamp range, immediate vs next-probe/next-connect effect, and warnings (`0.0.0.0` LAN exposure, body bytes `0`, `https://`-only DoH, `proxyExclusions` format, reconnect hysteresis, status-code parsing, retry/timeout distinctions).

## Step 3 — Item 1: visible units on every numeric settings input

1. Extract shared `apps/desktop/src/components/ui/unit-input.tsx`: `<Input type="number">` in a `relative` wrapper with a muted suffix span outside the number spinner (`pr-14` / right padding on input), plus optional `hint`.
2. `SettingsForm.tsx`: use `unit` for every `NumberInput`: `min`, `s`, `ms`, `bytes`, `cores`, `s`, `failed tests`, `passing tests`, `ms`, `port`, `attempts`, `ms`, `ms`. Include unit in accessible name where missing.
3. `SubscriptionList.tsx` (refetch interval → `min`), `SubscriptionDialog.tsx` (feed limit → `results`), `ServiceProfileDialog.tsx` (body bytes → `bytes`): use the shared component.
4. Tests assert visible unit text for key fields in settings, subscription and service-profile suites.

## Step 4 — Item 3: manual "Check for updates"

1. `use-update-check.ts`: extract `checkNow()` (shared with timer), return it from `useUpdateCheck` (or expose via a store action); keep quiet failure handling and once-per-session announcement; avoid racing `setUpdate` between timer and manual check.
2. `UpdatePanel.tsx`: add `Check for updates` button visible on both update and no-update cards, disabled while in flight or `updateInstalling`, label `Checking…` while in flight. On click call the shared check path; on `null` show neutral `No update found or check failed` (no native error text, no false "Up to date"), on info keep existing `Update available: <version>` notice and panel result.
3. Tests: `use-update-check.test.tsx` (manual trigger, no duplicate announcement), `UpdatePanel.test.tsx` (success, no-update/failure, disabled while installing/in-flight).

## Step 5 — Item 4: install react-hook-form + dirty-aware Save

1. `pnpm --filter @mglaroute/desktop add react-hook-form` (updates `package.json` + `pnpm-lock.yaml`).
2. Migrate in order, updating each test file in the same step:
   - `SettingsForm.tsx`: `useForm<Settings>` with `reset(settings)` on load/save/immediate toggle rollback; immediate toggles call `settings_update` then `reset(saved)` so baseline stays clean; numeric/text fields via `Controller`/`register`; Save `variant={isDirty && !saving ? "primary" : "secondary"}`, `disabled={!isDirty || saving}`.
   - `SubscriptionDialog.tsx`: `useForm` for URL tab + feed tab fields; `canSubmit = isDirty` (Edit) or required fields non-empty (Add); `reset(saved)` on save.
   - `ServiceProfileDialog.tsx`: `useForm` for name + `ServiceTestUrlDraft[]`; `canSubmit = isDirty` (Edit) or name + at least one non-empty URL (Add); `reset(saved)` on save.
   - `RoutingProfileDialog.tsx`: `useForm` for name, `catchAllOutbound`, rule draft list; keep `save()` orchestration and immediate saved-rule toggles unchanged; `reset` baseline after immediate rule toggle; `canSubmit = isDirty` (Edit) or non-empty name (Add).
3. Document exclusions (`ServerDetailsDialog` tag input, `RoutingEditor` inline activation switches, connection panel) in code comments.
4. Update `settings-form.test.tsx`, `subscription-dialog.test.tsx`, `subscription-list.test.tsx`, `routing-editor.test.tsx`, `service-profile-editor.test.tsx`, `ServiceProfileEditor.test.tsx`; add pristine/dirty/reset assertions without weakening existing assertions.

## Step 6 — Verification and documentation

1. `pnpm test`
2. `$env:NX_DAEMON='false'; pnpm build`
3. `$env:TAURI_CONFIG='{"bundle":{"externalBin":[],"resources":[]}}'; cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml -- --test-threads=1`
4. Update `AGENTS.md` Status + contracts notes: new settings, clamp ranges, migration `PRAGMA user_version = 14`, manual update check, RHF dirty-aware forms, Collapsible details, units.
