import { type FeedService, type Subscription } from "@mglaroute/contracts";
import { useEffect, useRef, useState } from "react";
import { useForm } from "react-hook-form";
import { Button } from "../../components/ui/button";
import { Dialog } from "../../components/ui/dialog";
import { Select } from "../../components/ui/field";
import { Input } from "../../components/ui/input";
import { UnitInput } from "../../components/ui/unit-input";
import { Tabs, TabsList, TabsTrigger, TabsContent, TabsContents, TabsHighlight, TabsHighlightItem } from "../../components/ui/tabs";
import { invoke } from "../../lib/invoke";
import { useAppStore } from "../../stores/app.store";

export type SubscriptionDialogProps = {
  open: boolean;
  mode: "add" | "edit";
  subscription: Subscription | null;
  onClose: () => void;
  onSaved: (saved: Subscription) => void;
};

const FEED_BASE_URL = "https://api.mglaroute.ashen-hermit.space/api/feed";
const FEED_HOST = "api.mglaroute.ashen-hermit.space";
const SORTS = [
  "latency_asc",
  "latency_desc",
  "confidence_asc",
  "confidence_desc",
  "name_asc",
  "name_desc",
  "address_asc",
  "address_desc",
  "port_asc",
  "port_desc",
  "protocol_asc",
  "protocol_desc",
] as const;

type FeedForm = {
  name: string;
  url: string;
  protocol: string;
  reachable: string;
  anycast: string;
  sort: string;
  search: string;
  limit: string;
  services: string[];
};

const INITIAL_FEED_FORM: FeedForm = {
  name: "",
  url: "",
  protocol: "",
  reachable: "",
  anycast: "",
  sort: "latency_asc",
  search: "",
  limit: "200",
  services: [],
};

function clampLimit(raw: string | null): string {
  const parsed = Number.parseInt(raw ?? "", 10);
  if (Number.isNaN(parsed) || parsed < 1 || parsed > 1000) return "200";
  return String(parsed);
}

function isFeedUrl(raw?: string | null): boolean {
  try {
    const parsed = new URL(raw ?? "");
    return parsed.hostname === FEED_HOST && parsed.pathname === "/api/feed";
  } catch {
    return false;
  }
}

function feedFormFromUrl(raw?: string | null): FeedForm {
  if (!isFeedUrl(raw)) return { ...INITIAL_FEED_FORM, url: raw ?? "" };
  const params = new URL(raw!).searchParams;
  const sort = params.get("sort") ?? "";
  return {
    name: "",
    url: raw ?? "",
    protocol: params.get("protocol") ?? "",
    reachable: params.get("reachable") ?? "",
    anycast: params.get("anycast") ?? "",
    sort: (SORTS as readonly string[]).includes(sort) ? sort : INITIAL_FEED_FORM.sort,
    search: params.get("search") ?? "",
    limit: clampLimit(params.get("limit")),
    services: (params.get("services") ?? "")
      .split(",")
      .map((service) => service.trim())
      .filter(Boolean),
  };
}

function buildFeedUrl(form: FeedForm): string {
  const params = new URLSearchParams();
  params.set("format", "subscription");
  if (form.search.trim()) params.set("search", form.search.trim());
  if (form.protocol) params.set("protocol", form.protocol);
  if (form.reachable) params.set("reachable", form.reachable);
  if (form.anycast) params.set("anycast", form.anycast);
  if (form.services.length) params.set("services", form.services.join(","));
  params.set("sort", form.sort);
  params.set("limit", clampLimit(form.limit));
  return `${FEED_BASE_URL}?${params.toString()}`;
}

export function SubscriptionDialog({
  open,
  mode,
  subscription,
  onClose,
  onSaved,
}: SubscriptionDialogProps) {
  const setNotice = useAppStore((store) => store.setNotice);
  const [tab, setTab] = useState<"url" | "mglaroute">(
    isFeedUrl(subscription?.url) ? "mglaroute" : "url",
  );
  const {
    register,
    handleSubmit,
    watch,
    setValue,
    getValues,
    formState: { isDirty },
  } = useForm<FeedForm>({
    defaultValues: {
      ...feedFormFromUrl(subscription?.url),
      name: subscription?.name ?? "",
    },
  });
  const form = watch();
  const [services, setServices] = useState<FeedService[] | null>(null);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);

  useEffect(() => {
    if (tab !== "mglaroute" || services !== null) return;
    let active = true;
    void invoke("feed_services")
      .then((rows) => {
        if (active) setServices(rows);
      })
      .catch(() => {
        if (active) setServices([]);
      });
    return () => {
      active = false;
    };
  }, [tab, services]);

  const toggleService = (id: string) => {
    const current = getValues("services");
    setValue("services", current.includes(id)
      ? current.filter((service) => service !== id)
      : [...current, id], { shouldDirty: true });
  };

  const generatedUrl = buildFeedUrl(form);
  const canSubmit =
    mode === "add"
      ? (tab === "mglaroute" ? generatedUrl : form.url).trim().length > 0
      : isDirty;

  const submit = () => {
    // Synchronous validation/guard: two clicks in the same turn must not start
    // two in-flight saves. RHF owns form state; handleSubmit validates before invoke.
    const values = getValues();
    const trimmed = (tab === "mglaroute" ? buildFeedUrl(values) : values.url).trim();
    if (!trimmed) {
      setNotice("Subscription URL is required");
      return;
    }
    if (mode === "edit" && !values.name.trim()) {
      setNotice("Name is required");
      return;
    }
    if (savingRef.current) return;
    // Claim in-flight guard synchronously, before RHF's async validation.
    savingRef.current = true;
    setSaving(true);
    // Start the invoke before awaiting RHF validation so a second click in the
    // same turn cannot race into a second pending subscription_add.
    const formValues = getValues();
    const effectiveUrl = (
      tab === "mglaroute" ? buildFeedUrl(formValues) : formValues.url
    ).trim();
    const effectiveName = formValues.name.trim();
    const start = mode === "edit"
      ? invoke("subscription_update", {
          id: subscription!.id,
          name: effectiveName,
          url: effectiveUrl,
        })
      : invoke(
          "subscription_add",
          effectiveName ? { url: effectiveUrl, name: effectiveName } : { url: effectiveUrl },
        );
    void handleSubmit(async () => {
      try {
        const saved = await start;
        onSaved(saved);
      } catch {
        setNotice(mode === "add" ? "Could not add subscription" : "Could not update subscription");
      } finally {
        savingRef.current = false;
        setSaving(false);
      }
    })();
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={mode === "add" ? "Add subscription" : "Edit subscription"}
      contentClassName="inset-0 m-auto max-h-[calc(100dvh-1.5rem)] w-[calc(100%-1rem)] max-w-2xl overflow-y-auto rounded-xl border border-border bg-card p-4 text-foreground sm:w-[calc(100%-2rem)] sm:p-6"
    >
      <div className="space-y-4">
        <div className="space-y-1">
          <label htmlFor="subscription-name" className="block text-xs text-muted-foreground">
            Name
          </label>
          <Input
            id="subscription-name"
            {...register("name")}
            placeholder="e.g. My subscription"
          />
        </div>

        <Tabs value={tab} onValueChange={(value) => setTab(value as "url" | "mglaroute")}>
          <TabsHighlight className="absolute inset-0 rounded-xl bg-muted">
            <TabsList variant="line" className="relative grid w-full grid-cols-2 gap-1 border-b border-border p-1">
              <TabsHighlightItem value="url" className="flex-1">
                <TabsTrigger value="url">URL</TabsTrigger>
              </TabsHighlightItem>
              <TabsHighlightItem value="mglaroute" className="flex-1">
                <TabsTrigger value="mglaroute">Mglaroute</TabsTrigger>
              </TabsHighlightItem>
            </TabsList>
          </TabsHighlight>
          <TabsContents>
            <TabsContent value="url" className="space-y-1">
              <label htmlFor="subscription-url" className="block text-xs text-muted-foreground">
                Subscription URL
              </label>
              <Input
                id="subscription-url"
                {...register("url")}
                placeholder="https://example.com/subscription"
              />
            </TabsContent>

            <TabsContent value="mglaroute" className="space-y-4">
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <label htmlFor="feed-protocol" className="block text-xs text-muted-foreground">
                    Protocol
                  </label>
                  <Select
                    id="feed-protocol"
                    {...register("protocol")}
                  >
                    <option value="">All</option>
                    <option value="vless">VLESS</option>
                    <option value="vmess">VMess</option>
                    <option value="ss">SS</option>
                    <option value="trojan">Trojan</option>
                  </Select>
                </div>
                <div className="space-y-1">
                  <label htmlFor="feed-reachable" className="block text-xs text-muted-foreground">
                    Reachable
                  </label>
                  <Select
                    id="feed-reachable"
                    {...register("reachable")}
                  >
                    <option value="">All</option>
                    <option value="true">Yes</option>
                    <option value="false">No</option>
                  </Select>
                </div>
                <div className="space-y-1">
                  <label htmlFor="feed-anycast" className="block text-xs text-muted-foreground">
                    Anycast
                  </label>
                  <Select
                    id="feed-anycast"
                    {...register("anycast")}
                  >
                    <option value="">All</option>
                    <option value="true">Yes</option>
                    <option value="false">No</option>
                  </Select>
                </div>
                <div className="space-y-1">
                  <label htmlFor="feed-sort" className="block text-xs text-muted-foreground">
                    Sort
                  </label>
                  <Select
                    id="feed-sort"
                    {...register("sort")}
                  >
                    {SORTS.map((sort) => (
                      <option key={sort} value={sort}>
                        {sort}
                      </option>
                    ))}
                  </Select>
                </div>
              </div>

              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <label htmlFor="feed-limit" className="block text-xs text-muted-foreground">
                    Limit
                  </label>
                  <UnitInput
                    id="feed-limit"
                    unit="servers"
                    placeholder="1-1000"
                    min={1}
                    max={1000}
                    {...register("limit")}
                  />
                </div>
                <div className="space-y-1">
                  <label htmlFor="feed-search" className="block text-xs text-muted-foreground">
                    Search
                  </label>
                  <Input
                    id="feed-search"
                    placeholder="Remarks, name or address"
                    {...register("search")}
                  />
                </div>
              </div>

              {services && services.length > 0 && (
                <div className="space-y-2">
                  <span className="block text-xs text-muted-foreground">
                    Online services (all selected must be reachable)
                  </span>
                  <div className="flex flex-wrap gap-2">
                    {services.map((service) => {
                      const active = form.services.includes(service.id);
                      return (
                        <Button
                          key={service.id}
                          variant={active ? "primary" : "secondary"}
                          data-state={active ? "active" : "inactive"}
                          onClick={() => toggleService(service.id)}
                        >
                          {service.name}
                        </Button>
                      );
                    })}
                  </div>
                </div>
              )}

              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant={generatedUrl.trim() ? "primary" : "secondary"}
                  onClick={() => setValue("url", buildFeedUrl(getValues()), { shouldDirty: true })}
                >
                  Generate link
                </Button>
              </div>

              <div className="space-y-1">
                <Input
                  readOnly
                  aria-label="Generated feed URL"
                  placeholder="Generated link appears here"
                  value={generatedUrl}
                  onFocus={(event) => event.target.select()}
                />
              </div>

              <p className="text-sm text-muted-foreground">
                Anyone with this link can read the feed. It exposes server connections without
                authentication — share carefully.
              </p>
            </TabsContent>
          </TabsContents>
        </Tabs>

        <div className="flex justify-end gap-2">
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant={canSubmit ? "primary" : "secondary"}
            onClick={submit}
            disabled={saving || !canSubmit}
          >
            {mode === "add" ? "Add subscription" : "Save changes"}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}
