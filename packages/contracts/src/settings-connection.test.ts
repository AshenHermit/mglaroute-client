import { describe, expect, it } from "vitest";
import { SettingsPatchSchema, SettingsSchema } from "./schemas";
import defaults from "../../../apps/desktop/src-tauri/src/storage/defaults.json";

describe("connection settings contracts", () => {
  it("defaults connectionHost and remote DNS from defaults.json", () => {
    expect(SettingsSchema.shape.connectionHost.parse(defaults.connection_host)).toBe(
      "127.0.0.1",
    );
    expect(SettingsSchema.shape.remoteDnsEnabled.parse(defaults.remote_dns_enabled)).toBe(
      false,
    );
    expect(defaults.remote_dns_servers.length).toBeGreaterThan(0);
    expect(SettingsPatchSchema.parse({}).connectionHost).toBeUndefined();
  });

  it("accepts wildcard host and rejects arbitrary hosts", () => {
    expect(SettingsSchema.shape.connectionHost.parse("0.0.0.0")).toBe("0.0.0.0");
    expect(() => SettingsSchema.shape.connectionHost.parse("192.168.0.1")).toThrow();
  });

  it("accepts https DoH servers and rejects non-https or malformed URLs", () => {
    const servers = SettingsSchema.shape.remoteDnsServers;
    expect(servers.parse(["https://doh.pub/dns-query"])).toEqual([
      "https://doh.pub/dns-query",
    ]);
    expect(() => servers.parse(["http://doh.pub/dns-query"])).toThrow();
    expect(() => servers.parse(["not a url"])).toThrow();
    expect(() => servers.parse(["doh.pub"])).toThrow();
  });
});
