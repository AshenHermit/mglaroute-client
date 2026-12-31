import { type Settings, type SettingsPatch } from "@mglaroute/contracts";
import { DEFAULT_SETTINGS } from "@mglaroute/contracts";
import { useEffect, useState, type ReactNode } from "react";
import { type DefaultValues, useForm, useWatch } from "react-hook-form";
import { Button } from "../../components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
import { Input } from "../../components/ui/input";
import { UnitInput } from "../../components/ui/unit-input";
import { SettingDetails } from "./setting-details";
import { Select, Textarea } from "../../components/ui/field";
import { Switch } from "../../components/ui/switch";
import { commandErrorCode, invoke } from "../../lib/invoke";
import { useAppStore } from "../../stores/app.store";
import {
  SERVICE_PROBE_FIELD_LABELS,
  serviceProbeTogglePatch,
} from "./service-probe-fields";

type BooleanField =
  | "autoRefetchEnabled"
  | "autoTestEnabled"
  | "testCurrentServerEnabled"
  | "autoReconnectEnabled"
  | "systemProxyEnabled"
  | "reconnectInstantOnFailedTest"
  | "serviceDeepProbeEnabled"
  | "remoteDnsEnabled";

// `refetchIntervalMinutes` stays in the settings contract/storage but is not
// surfaced here: refetch cadence is per subscription (`autoRefetchMinutes`).
type NumberField =
  | "testIntervalMinutes"
  | "testCurrentServerIntervalSeconds"
  | "testTimeoutMs"
  | "probeCoreRetries"
  | "probeRetryDelayMs"
  | "xrayStartupTimeoutMs"
  | "serviceProbeBodyBytes"
  | "testConcurrency"
  | "reconnectCooldownSeconds"
  | "reconnectFailedTestThreshold"
  | "reconnectRecoveryThreshold"
  | "reconnectSwitchToleranceMs"
  | "localProxyPort";

const NUMBER_FIELDS: readonly NumberField[] = [
  "testIntervalMinutes",
  "testCurrentServerIntervalSeconds",
  "testTimeoutMs",
  "probeCoreRetries",
  "probeRetryDelayMs",
  "xrayStartupTimeoutMs",
  "serviceProbeBodyBytes",
  "testConcurrency",
  "reconnectCooldownSeconds",
  "reconnectFailedTestThreshold",
  "reconnectRecoveryThreshold",
  "reconnectSwitchToleranceMs",
  "localProxyPort",
];

type TextField =
  | "pingUrl"
  | "proxyExclusions"
  | "serviceSuccessStatusCodes";

/** Split the textarea draft into trimmed non-empty DoH URLs. */
function parseDohServers(value: string): string[] {
  return value
    .split(/[\n,]+/)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

function slug(value: string): string {
  return value.toLowerCase().replace(/[^a-z0-9]+/g, "-");
}

function SettingGroup({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card>
      <CardHeader className="mb-3">
        <CardTitle>{title}</CardTitle>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  );
}

function SettingRow({
  title,
  description,
  details,
  children,
  htmlFor,
}: {
  title: string;
  description: string;
  details?: ReactNode;
  children: ReactNode;
  htmlFor?: string;
}) {
  return (
    <div
      data-slot="setting-row"
      data-setting={htmlFor ?? slug(title)}
      className="grid gap-3 border-b border-border py-3 first:pt-0 last:border-b-0 @lg:grid-cols-2 @lg:items-center"
    >
      <div className="min-w-0">
        {htmlFor ? (
          <label htmlFor={htmlFor} className="block text-sm font-semibold text-foreground">
            {title}
          </label>
        ) : (
          <p className="text-sm font-semibold text-foreground">{title}</p>
        )}
        <CardDescription className="mt-1">{description}</CardDescription>
        {details ? <SettingDetails>{details}</SettingDetails> : null}
      </div>
      <div className="flex min-w-0 flex-wrap items-center justify-end gap-2">
        {children}
      </div>
    </div>
  );
}

function SettingSwitch({
  checked,
  label,
  onCheckedChange,
}: {
  checked: boolean;
  label: string;
  onCheckedChange: (checked: boolean) => void;
}) {
  return (
    <Switch
      checked={checked}
      aria-label={label}
      onCheckedChange={onCheckedChange}
    />
  );
}

type RhfSettings = Omit<Settings, NumberField> &
  Partial<Record<NumberField, string>> & {
    remoteDnsServersText?: string;
  };

function settingsToForm(settings: Settings): RhfSettings {
  return {
    ...settings,
    remoteDnsServersText: settings.remoteDnsServers.join("\n"),
  } as unknown as RhfSettings;
}

function formToPatch(values: RhfSettings): SettingsPatch {
  const patch: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(values)) {
    if (key === "remoteDnsServersText") {
      patch.remoteDnsServers = parseDohServers(
        typeof value === "string" ? value : (value as string[]).join("\n"),
      );
      continue;
    }
    if (key === "remoteDnsServers" && typeof value === "string") {
      patch.remoteDnsServers = parseDohServers(value);
      continue;
    }
    if (value === undefined) continue;
    if (NUMBER_FIELDS.includes(key as NumberField)) {
      const parsed = Number.parseInt(String(value), 10);
      if (Number.isNaN(parsed)) continue;
      patch[key] = parsed;
      continue;
    }
    patch[key] = value;
  }
  return patch as SettingsPatch;
}

export function SettingsForm() {
  const setSettings = useAppStore((store) => store.setSettings);
  const setNotice = useAppStore((store) => store.setNotice);
  const [loaded, setLoaded] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [clearingProxy, setClearingProxy] = useState(false);

  const {
    control,
    handleSubmit,
    reset,
    resetField,
    setValue,
    getValues,
    formState: { isDirty },
  } = useForm<RhfSettings>({
    defaultValues: settingsToForm(DEFAULT_SETTINGS) as DefaultValues<RhfSettings>,
  });
  // Partial<RhfSettings>: RHF's useWatch returns field values that may be
  // undefined before load; UI renders only after `loaded` is true.
  const form = useWatch({ control }) as RhfSettings;

  const load = () => {
    setLoadFailed(false);
    void invoke("settings_get")
      .then((settings) => {
        reset(settingsToForm(settings));
        setSettings(settings);
        setLoaded(true);
      })
      .catch(() => {
        setLoadFailed(true);
        setNotice("Could not load settings");
      });
  };

  useEffect(() => {
    load();
    // Mount-only load; Retry calls the same loader explicitly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const persist = async (patch: SettingsPatch, resetForm = true) => {
    try {
      // Immediate toggles send only the toggled field so unsaved drafts stay
      // out of the partial patch; full Save sends the normalized snapshot.
      const saved = await invoke("settings_update", patch);
      setSettings(saved);
      if (resetForm) {
        reset(settingsToForm(saved));
      } else {
        for (const [key, value] of Object.entries(patch)) {
          if (key === "remoteDnsServers") continue;
          const formKey = key as keyof RhfSettings;
          if (formKey === "remoteDnsServersText") {
            setValue(formKey, (value as string[]).join("\n"), { shouldDirty: false });
          } else {
            setValue(formKey, value as never, { shouldDirty: false });
          }
        }
      }
      return true;
    } catch {
      setNotice("Could not save settings");
      return false;
    }
  };

  const saveAll = handleSubmit(async (values) => {
    await persist(formToPatch(values));
  });

  if (loadFailed) {
    return (
      <Card>
        <CardHeader>
          <CardTitle>Settings</CardTitle>
        </CardHeader>
        <CardContent>
          <p role="alert" className="text-sm text-destructive">
            Could not load settings. Try again once other operations finish.
          </p>
          <Button className="mt-3" onClick={load}>
            Retry
          </Button>
        </CardContent>
      </Card>
    );
  }

  if (!loaded || !form) {
    return <p className="text-sm text-muted-foreground">Loading settings…</p>;
  }

  const toggle = (field: BooleanField) => (checked: boolean) => {
    const before = getValues();
    setValue(field, checked, { shouldDirty: true });
    const patch =
      field === "serviceDeepProbeEnabled"
        ? serviceProbeTogglePatch(checked)
        : { [field]: checked };
    void persist(patch, false).then((success) => {
      if (!success) {
        setValue(field, before[field] as never, { shouldDirty: true });
        return;
      }
      // Immediate toggle is already persisted: make the saved value the new
      // baseline so the Save button stays clean without touching other drafts.
      resetField(field, { defaultValue: checked });
    });
  };

  const setNumber = (field: NumberField) => (value: string) => {
    setValue(field, value, { shouldDirty: true, shouldValidate: true });
  };

  const setText = (field: TextField) => (value: string) => {
    setValue(field, value, { shouldDirty: true, shouldValidate: true });
  };

  const clearSystemProxy = async () => {
    setClearingProxy(true);
    try {
      await invoke("system_proxy_clear");
      setNotice("System proxy cleared");
    } catch (error) {
      if (commandErrorCode(error) === "connection_busy") {
        setNotice("Connection operation in progress");
      } else {
        setNotice("Proxy clear failed");
      }
    } finally {
      setClearingProxy(false);
    }
  };

  const setConnectionHost = (value: string) => {
    if (value !== "127.0.0.1" && value !== "0.0.0.0") return;
    setValue("connectionHost", value, { shouldDirty: true });
  };

  const setRemoteDnsDraft = (value: string) => {
    setValue("remoteDnsServers", parseDohServers(value), { shouldDirty: true });
    setValue("remoteDnsServersText", value, { shouldDirty: true });
  };

  const numberValue = (field: NumberField) =>
    form[field] === undefined ? "" : String(form[field]);

  const remoteDnsValue = form.remoteDnsServersText ??
    (Array.isArray(form.remoteDnsServers)
      ? form.remoteDnsServers.join("\n")
      : form.remoteDnsServers);

  return (
    <Card className="max-h-full grid grid-rows-[auto_1fr]">
      <CardHeader>
        <div>
          <CardTitle>Settings</CardTitle>
          <CardDescription className="mt-1">
            Configure fetching, testing and connection behaviour. Open Details
            under any setting for defaults, limits and effects.
          </CardDescription>
        </div>
      </CardHeader>
      <CardContent className="overflow-y-auto max-h-full">
        <div className="@container flex flex-col gap-4">
          <SettingGroup title="Subscriptions">
            <SettingRow
              title="Auto refetch enabled"
              description="Fetch enabled subscriptions on their configured schedule."
              details={BOOLEAN_DETAILS["Auto refetch enabled"]}
            >
              <SettingSwitch
                checked={form.autoRefetchEnabled}
                label="Auto refetch enabled"
                onCheckedChange={toggle("autoRefetchEnabled")}
              />
            </SettingRow>
          </SettingGroup>

          <SettingGroup title="Testing">
            <SettingRow
              title="Automatic testing"
              description="Probe servers on a timer and sort by measured delay."
              details={BOOLEAN_DETAILS["Automatic testing"]}
            >
              <SettingSwitch
                checked={form.autoTestEnabled}
                label="Auto test enabled"
                onCheckedChange={toggle("autoTestEnabled")}
              />
              <NumberInput
                field="testIntervalMinutes"
                label="Test interval (minutes)"
                ariaLabel="Test interval (minutes)"
                placeholder="e.g. 15 minutes"
                value={numberValue("testIntervalMinutes")}
                onChange={setNumber("testIntervalMinutes")}
              />
            </SettingRow>
            <SettingRow
              title="Test current server"
              description="Keep probing the active connection while it stays up."
              details={BOOLEAN_DETAILS["Test current server"]}
            >
              <SettingSwitch
                checked={form.testCurrentServerEnabled}
                label="Test current server"
                onCheckedChange={toggle("testCurrentServerEnabled")}
              />
              <NumberInput
                field="testCurrentServerIntervalSeconds"
                label="Current server probe interval (seconds)"
                ariaLabel="Current server probe interval (seconds)"
                placeholder="e.g. 30 seconds"
                value={numberValue("testCurrentServerIntervalSeconds")}
                onChange={setNumber("testCurrentServerIntervalSeconds")}
                min={1}
                max={86400}
                disabled={!form.testCurrentServerEnabled}
              />
            </SettingRow>
            <SettingRow
              title="Test timeout (ms)"
              description="Maximum time for each individual ping or deep-probe check."
              details={NUMBER_DETAILS.testTimeoutMs}
              htmlFor={slug("Test timeout (ms)")}
            >
              <NumberInput
                field="testTimeoutMs"
                label="Test timeout (ms)"
                placeholder="e.g. 2000 ms"
                value={numberValue("testTimeoutMs")}
                onChange={setNumber("testTimeoutMs")}
              />
            </SettingRow>
            <SettingRow
              title="Probe core retries"
              description="Restart attempts when a temporary probe core fails to start (0-10)."
              details={NUMBER_DETAILS.probeCoreRetries}
              htmlFor={slug("Probe core retries")}
            >
              <NumberInput
                field="probeCoreRetries"
                label="Probe core retries"
                placeholder="0-10"
                value={numberValue("probeCoreRetries")}
                onChange={setNumber("probeCoreRetries")}
                min={0}
                max={10}
              />
            </SettingRow>
            <SettingRow
              title="Probe retry delay (ms)"
              description="Wait between probe core startup retries (0-10000)."
              details={NUMBER_DETAILS.probeRetryDelayMs}
              htmlFor={slug("Probe retry delay (ms)")}
            >
              <NumberInput
                field="probeRetryDelayMs"
                label="Probe retry delay (ms)"
                placeholder="0-10000"
                value={numberValue("probeRetryDelayMs")}
                onChange={setNumber("probeRetryDelayMs")}
                min={0}
                max={10000}
              />
            </SettingRow>
            <SettingRow
              title="Xray startup timeout (ms)"
              description="Time to wait for a probe core's local inbound port (100-60000)."
              details={NUMBER_DETAILS.xrayStartupTimeoutMs}
              htmlFor={slug("Xray startup timeout (ms)")}
            >
              <NumberInput
                field="xrayStartupTimeoutMs"
                label="Xray startup timeout (ms)"
                placeholder="100-60000"
                value={numberValue("xrayStartupTimeoutMs")}
                onChange={setNumber("xrayStartupTimeoutMs")}
                min={100}
                max={60000}
              />
            </SettingRow>
            <SettingRow
              title={SERVICE_PROBE_FIELD_LABELS.deepProbeEnabled}
              description="When off, service URLs are checked by HTTP status only"
              details={BOOLEAN_DETAILS["Deep probe enabled"]}
            >
              <SettingSwitch
                checked={form.serviceDeepProbeEnabled}
                label={SERVICE_PROBE_FIELD_LABELS.deepProbeEnabled}
                onCheckedChange={toggle("serviceDeepProbeEnabled")}
              />
            </SettingRow>
            <SettingRow
              title={SERVICE_PROBE_FIELD_LABELS.bodyBytes}
              description="Required response body bytes for a service check; 0 disables body read."
              details={NUMBER_DETAILS.serviceProbeBodyBytes}
              htmlFor={slug(SERVICE_PROBE_FIELD_LABELS.bodyBytes)}
            >
              <NumberInput
                field="serviceProbeBodyBytes"
                label={SERVICE_PROBE_FIELD_LABELS.bodyBytes}
                placeholder="32768"
                hint="Per-URL custom bytes override this"
                value={numberValue("serviceProbeBodyBytes")}
                onChange={setNumber("serviceProbeBodyBytes")}
                min={0}
                max={1048576}
              />
            </SettingRow>
            <SettingRow
              title={SERVICE_PROBE_FIELD_LABELS.successCodes}
              description="Accepted status codes for service profile checks only."
              details={TEXT_DETAILS.serviceSuccessStatusCodes}
              htmlFor="service-success-status-codes"
            >
              <div className="flex min-w-0 flex-col">
                <Input
                  id="service-success-status-codes"
                  className="min-w-0"
                  value={form.serviceSuccessStatusCodes}
                  onChange={(event) => setText("serviceSuccessStatusCodes")(event.target.value)}
                  placeholder="200,204,301,302"
                />
                <p className="mt-1 text-xs text-muted-foreground">
                  Comma-separated, empty = any 2xx
                  <br />
                  Per-URL custom codes override this
                </p>
              </div>
            </SettingRow>
            <SettingRow
              title="Test concurrency"
              description="Temporary probe cores to run in parallel, from 1 to 20."
              details={NUMBER_DETAILS.testConcurrency}
              htmlFor={slug("Test concurrency")}
            >
              <NumberInput
                field="testConcurrency"
                label="Test concurrency"
                placeholder="1-20"
                value={numberValue("testConcurrency")}
                onChange={setNumber("testConcurrency")}
                min={1}
                max={20}
              />
            </SettingRow>
          </SettingGroup>

          <SettingGroup title="Connection">
            <SettingRow
              title="Automatic reconnect"
              description="Switch to the best passing server after each test cycle."
              details={BOOLEAN_DETAILS["Auto reconnect enabled"]}
            >
              <SettingSwitch
                checked={form.autoReconnectEnabled}
                label="Auto reconnect enabled"
                onCheckedChange={toggle("autoReconnectEnabled")}
              />
              <NumberInput
                field="reconnectCooldownSeconds"
                label="Reconnect cooldown (seconds)"
                ariaLabel="Reconnect cooldown (seconds)"
                placeholder="e.g. 60 seconds"
                value={numberValue("reconnectCooldownSeconds")}
                onChange={setNumber("reconnectCooldownSeconds")}
              />
            </SettingRow>
            <SettingRow
              title="Reconnect instantly on failed test"
              description="Main gate for repeated automatic recovery and failed-server switching. Disabled leaves a failed current server in place."
              details={BOOLEAN_DETAILS["Reconnect instantly on failed test"]}
            >
              <SettingSwitch
                checked={form.reconnectInstantOnFailedTest}
                label="Reconnect instantly on failed test"
                onCheckedChange={toggle("reconnectInstantOnFailedTest")}
              />
            </SettingRow>
            <SettingRow
              title="Failed test threshold"
              description="Consecutive failed samples for the connected server before instant failover (1-10)."
              details={NUMBER_DETAILS.reconnectFailedTestThreshold}
              htmlFor={slug("Failed test threshold")}
            >
              <NumberInput
                field="reconnectFailedTestThreshold"
                label="Failed test threshold"
                placeholder="1-10"
                value={numberValue("reconnectFailedTestThreshold")}
                onChange={setNumber("reconnectFailedTestThreshold")}
                min={1}
                max={10}
              />
            </SettingRow>
            <SettingRow
              title="Recovery threshold"
              description="Consecutive passing samples before leaving recovery (1-10)."
              details={NUMBER_DETAILS.reconnectRecoveryThreshold}
              htmlFor={slug("Recovery threshold")}
            >
              <NumberInput
                field="reconnectRecoveryThreshold"
                label="Recovery threshold"
                placeholder="1-10"
                value={numberValue("reconnectRecoveryThreshold")}
                onChange={setNumber("reconnectRecoveryThreshold")}
                min={1}
                max={10}
              />
            </SettingRow>
            <SettingRow
              title="Switch tolerance (ms)"
              description="Keep current server unless a better one is faster by more than this many ms (0-5000)."
              details={NUMBER_DETAILS.reconnectSwitchToleranceMs}
              htmlFor={slug("Switch tolerance (ms)")}
            >
              <NumberInput
                field="reconnectSwitchToleranceMs"
                label="Switch tolerance (ms)"
                placeholder="0-5000"
                value={numberValue("reconnectSwitchToleranceMs")}
                onChange={setNumber("reconnectSwitchToleranceMs")}
                min={0}
                max={5000}
              />
            </SettingRow>
            <SettingRow
              title="System proxy"
              description="Route applications through the local proxy when connected."
              details={BOOLEAN_DETAILS["System proxy enabled"]}
            >
              <SettingSwitch
                checked={form.systemProxyEnabled}
                label="System proxy enabled"
                onCheckedChange={toggle("systemProxyEnabled")}
              />
              <NumberInput
                field="localProxyPort"
                label="Local proxy port"
                ariaLabel="Local proxy port"
                placeholder="e.g. 1080"
                value={numberValue("localProxyPort")}
                onChange={setNumber("localProxyPort")}
              />
              <Button
                type="button"
                variant="secondary"
                disabled={clearingProxy}
                onClick={() => void clearSystemProxy()}
              >
                {clearingProxy ? "Clearing…" : "Clear system proxy"}
              </Button>
            </SettingRow>
            <SettingRow
              title="Ping URL"
              description="Endpoint used to measure real delay through a proxy."
              details={TEXT_DETAILS.pingUrl}
              htmlFor="ping-url"
            >
              <Input
                id="ping-url"
                className="min-w-0"
                placeholder="https://www.google.com/generate_204"
                value={form.pingUrl}
                onChange={(event) => setText("pingUrl")(event.target.value)}
              />
            </SettingRow>
            <SettingRow
              title="Proxy exclusions"
              description="Hosts and networks that bypass the system proxy."
              details={TEXT_DETAILS.proxyExclusions}
              htmlFor="proxy-exclusions"
            >
              <Input
                id="proxy-exclusions"
                className="min-w-0"
                value={form.proxyExclusions}
                onChange={(event) => setText("proxyExclusions")(event.target.value)}
                placeholder="localhost;127.0.0.1"
              />
            </SettingRow>
            <SettingRow
              title="Connection host"
              description="Interface the local proxy listens on. LAN access (0.0.0.0) needs a firewall to restrict trusted clients."
              details="Default 127.0.0.1 (loopback only). 0.0.0.0 exposes the proxy on the LAN; LAN clients must use per-profile generated credentials. Windows WinInet and GNOME cannot carry credentials, so restrict LAN access with a firewall. Changing while connected swaps the live core in place with rollback."
              htmlFor="connection-host"
            >
              <Select
                id="connection-host"
                value={form.connectionHost}
                onChange={(event) => setConnectionHost(event.target.value)}
              >
                <option value="127.0.0.1">127.0.0.1 (local only)</option>
                <option value="0.0.0.0">0.0.0.0 (LAN access)</option>
              </Select>
            </SettingRow>
            <SettingRow
              title="Remote DNS"
              description="Resolve DNS through DoH servers inside the tunnel instead of system DNS."
              details={BOOLEAN_DETAILS["Remote DNS enabled"]}
            >
              <SettingSwitch
                checked={form.remoteDnsEnabled}
                label="Remote DNS enabled"
                onCheckedChange={toggle("remoteDnsEnabled")}
              />
            </SettingRow>
            <SettingRow
              title="DoH servers"
              description="One https:// DoH URL per line or comma-separated. Used only when Remote DNS is enabled."
              details={TEXT_DETAILS.remoteDnsServers}
              htmlFor="remote-dns-servers"
            >
              <Textarea
                id="remote-dns-servers"
                className="min-w-0"
                rows={3}
                disabled={!form.remoteDnsEnabled}
                value={remoteDnsValue}
                onChange={(event) => setRemoteDnsDraft(event.target.value)}
                placeholder="https://doh.pub/dns-query"
              />
            </SettingRow>
          </SettingGroup>
        </div>
      </CardContent>
      <div className="flex justify-end">
        <Button
          className="mt-4 shrink-0"
          variant={isDirty ? "primary" : "secondary"}
          disabled={!isDirty}
          onClick={() => saveAll()}
        >
          Save settings
        </Button>
      </div>
    </Card>
  );
}

const NUMBER_UNITS: Record<NumberField, string> = {
  testIntervalMinutes: "min",
  testCurrentServerIntervalSeconds: "s",
  testTimeoutMs: "ms",
  probeCoreRetries: "retries",
  probeRetryDelayMs: "ms",
  xrayStartupTimeoutMs: "ms",
  serviceProbeBodyBytes: "bytes",
  testConcurrency: "cores",
  reconnectCooldownSeconds: "s",
  reconnectFailedTestThreshold: "tests",
  reconnectRecoveryThreshold: "tests",
  reconnectSwitchToleranceMs: "ms",
  localProxyPort: "port",
};

const NUMBER_DETAILS: Record<NumberField, ReactNode> = {
  testIntervalMinutes:
    "Default 15 min; 0 runs a mass probe on every 1-minute scheduler tick. Tests all active servers in parallel up to Test concurrency, re-sorts rows by delay, and never touches the live connection or system proxy.",
  testCurrentServerIntervalSeconds:
    "Default 30 s, clamped 1–86400 s. Active only when Current server testing is on while connected and proxy-up. Separate from the mass probe domain; never marks other rows untested.",
  testTimeoutMs:
    "Default 5000 ms. Each ping GET and each service URL check gets its own budget; a slow URL fails at ~this duration rather than stalling the cycle.",
  probeCoreRetries:
    "Default 2, clamped 0–10. Restart attempts when a temporary probe core fails at the infrastructure boundary (spawn error or inbound port timeout). Network-level results are never retried.",
  probeRetryDelayMs:
    "Default 200 ms, clamped 0–10000 ms. Delay between the startup retries counted by Probe core retries; cancellation stops further attempts.",
  xrayStartupTimeoutMs:
    "Default 2000 ms, clamped 100–60000 ms. Time for each temporary xray core to accept its loopback inbound before probing starts. Raise on loaded machines if probes report core errors.",
  serviceProbeBodyBytes:
    "Default 32768 bytes, clamped 0–1048576 bytes. Minimum body each service URL must deliver when Deep probe is on; short, stalled or truncated responses fail the profile. 0 means status-only. Per-URL overrides take precedence; no body is logged.",
  testConcurrency:
    "Default 10, clamped 1–20. Caps live temporary cores in a mass cycle; Current server testing adds at most one more. Higher values finish faster with more CPU/memory use.",
  reconnectCooldownSeconds:
    "Default 60 s. Minimum delay between ordinary latency-based switches; 0 allows one decision per 1-second reconnect tick. Instant failed-test failover, absent-server recovery and manual Connect ignore cooldown.",
  reconnectFailedTestThreshold:
    "Default 2, clamped 1–10. Consecutive failed terminal samples for the connected server required before instant failover or recovery attempt; any passing sample resets the streak.",
  reconnectRecoveryThreshold:
    "Default 2, clamped 1–10. Consecutive passing samples for the connected server required to leave Reconnecting (retry delay doubles from 1 s up to 60 s) and return to Connected.",
  reconnectSwitchToleranceMs:
    "Default 50 ms, clamped 0–5000 ms. Suppresses ordinary latency switches when the best passing candidate improves on the current passing server by at most this amount; failing-current and absent-server failover ignore it.",
  localProxyPort:
    "Default 10808. Desktop mixed inbound listens on Connection host at this port with per-profile generated credentials when needed. Changing it while connected swaps the live core in place with rollback on failure.",
};

const TEXT_DETAILS: Record<
  "pingUrl" | "proxyExclusions" | "serviceSuccessStatusCodes" | "remoteDnsServers",
  ReactNode
> = {
  pingUrl:
    "Default https://www.google.com/generate_204. Two status-only GETs ~100 ms apart measure delay; both must return 2xx. Final delay is the median of positive ping samples plus one aggregate latency per enabled reachable service profile. No body is read.",
  proxyExclusions:
    "Default empty. Windows uses WinInet bypass entries; Linux uses hostname/CIDR form in no_proxy (not WinInet wildcards). Keep localhost/loopback excluded so the relay never proxies itself.",
  serviceSuccessStatusCodes:
    "Default empty (any 2xx). Comma-separated explicit codes 100–599, e.g. 200,204,301,302. Invalid tokens, out-of-range values and duplicates are dropped; ranges like 2xx or 200-299 are invalid. Service profile checks only; the generate_204 ping still requires 2xx.",
  remoteDnsServers:
    "One URL per line; only https:// DoH endpoints are accepted, invalid lines are dropped. Injected into desktop connection configs only (dns + dns-out with direct Freedom rules for DoH hostnames); probes and Android configs have no dns key. Changing while connected swaps the live core in place with rollback.",
};

const BOOLEAN_DETAILS: Record<string, ReactNode> = {
  "Auto refetch enabled":
    "Default off. Each enabled subscription has its own Refetch interval (minutes); this switch turns periodic refetch on or off. Imported servers absent from a fresh feed are marked absent; exact duplicate links are deduplicated.",
  "Automatic testing":
    "Default off. Starts a mass probe every Test interval; a server is eligible for Auto reconnect only when it passes every enabled service profile. Rows show live Testing/not tested yet states and persist the latest result.",
  "Test current server":
    "Default off. Probes the connected server on its own 1-second scheduler while connected and proxy-up, feeding instant failover without waiting for a full mass cycle.",
  "Reconnect instantly on failed test":
    "Default off. Main gate for repeated automatic recovery (Reconnecting with retry delay doubling 1 s → 60 s) and immediate failover after Failed test threshold consecutive failures. Manual Disconnect cancels recovery.",
  "Deep probe enabled":
    "Default on. Service checks must deliver at least Default service body bytes within Test timeout; stalled streams or early EOF fail the profile. Set 0 bytes for status-only checks; per-URL overrides take precedence. No body or URL is logged.",
  "Auto reconnect enabled":
    "Default off. Switches only to passing servers from the current probe cycle, respecting Manual pin, cooldown and Switch tolerance. Never disconnects on its own; no passing candidate leaves the live proxy up.",
  "System proxy enabled":
    "Default on. Windows sets the per-user WinInet registry proxy; Linux sets http_proxy/https_proxy/all_proxy/no_proxy plus gsettings (GNOME) for child processes and new sessions. Previous state is restored on disconnect or crash. No admin or TUN driver.",
  "Remote DNS enabled":
    "Default off. Injects dns + dns-out and direct Freedom rules for DoH hostnames into desktop connection configs only. Changing while connected swaps the live core in place with rollback.",
};

function NumberInput({
  field,
  label,
  value,
  onChange,
  placeholder,
  hint,
  min = 0,
  max,
  disabled = false,
  ariaLabel,
}: {
  field: NumberField;
  label: string;
  value: number | string;
  onChange: (value: string) => void;
  placeholder?: string;
  hint?: string;
  min?: number;
  max?: number;
  disabled?: boolean;
  ariaLabel?: string;
}) {
  return (
    <UnitInput
      unit={NUMBER_UNITS[field]}
      placeholder={placeholder}
      hint={hint}
      value={value}
      min={min}
      max={max}
      disabled={disabled}
      aria-label={ariaLabel ?? label}
      onChange={(event) => onChange(event.target.value)}
    />
  );
}
