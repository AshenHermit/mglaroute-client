import { useState } from "react";
import { Button } from "../../components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "../../components/ui/card";
import { CommandInvocationError, invoke } from "../../lib/invoke";
import { useAppStore } from "../../stores/app.store";
import { useUpdateCheck } from "./use-update-check";

/**
 * Latest-release card. Checking stays in `useUpdateCheck`; this panel only
 * presents the store result and drives the two user actions. Native error
 * text never reaches the UI — invoke() normalises it to safe codes.
 */
export function UpdatePanel() {
  const update = useAppStore((store) => store.update);
  const updateInstalling = useAppStore((store) => store.updateInstalling);
  const updateProgress = useAppStore((store) => store.updateProgress);
  const clientVersion = useAppStore((store) => store.clientVersion);
  const setUpdateInstalling = useAppStore((store) => store.setUpdateInstalling);
  const setNotice = useAppStore((store) => store.setNotice);
  const checkNow = useUpdateCheck();
  const [checking, setChecking] = useState(false);
  const busy = updateInstalling;

  const manualCheck = async () => {
    setChecking(true);
    try {
      const info = await checkNow();
      if (info === null && useAppStore.getState().update === null) {
        setNotice("No update found or check failed");
      }
    } finally {
      setChecking(false);
    }
  };

  if (!update) {
    return (
      <Card data-testid="update-panel" className="max-h-full grid grid-rows-[auto_1fr]">
        <CardHeader>
          <CardTitle>Updates</CardTitle>
        </CardHeader>
        <CardContent className="overflow-y-auto max-h-full">
          <p className="text-sm text-muted-foreground">Current version {clientVersion ?? "-"}</p>
          <p className="text-sm text-muted-foreground">No update found or check failed</p>
          <Button className="mt-3" disabled={checking || busy} onClick={() => void manualCheck()}>
            {checking ? "Checking…" : "Check for updates"}
          </Button>
        </CardContent>
      </Card>
    );
  }

  const perform = async (
    action: () => Promise<unknown>,
    failureNotice = "Update failed",
  ) => {
    // Set synchronously on click: a second click in the same tick sees busy.
    setUpdateInstalling(true);
    try {
      await action();
    } catch (error) {
      if (error instanceof CommandInvocationError) {
        setNotice(failureNotice, "error");
      }
    } finally {
      setUpdateInstalling(false);
    }
  };

  // Install keeps the live connection up until the installer replaces the
  // process; a failure leaves the VPN untouched.
  const install = () => void perform(() => invoke("update_install"));
  const openReleasePage = () =>
    void perform(() => invoke("update_open_releases", { url: update.releaseUrl }));

  return (
    <Card data-testid="update-panel">
      <CardHeader>
        <CardTitle>Updates</CardTitle>
      </CardHeader>
      <CardContent>
        <Button className="mb-3" disabled={checking || busy} onClick={() => void manualCheck()}>
          {checking ? "Checking…" : "Check for updates"}
        </Button>
        <p className="text-sm text-muted-foreground">Current version {clientVersion ?? "-"}</p>
        <p className="text-sm font-medium">Version {update.version}</p>
        {update.notes && <p className="mt-1 text-sm text-muted-foreground">{update.notes}</p>}
        {updateProgress && (
          <p className="mt-1 text-xs text-muted-foreground" aria-live="polite">
            {updateProgress.phase}
            {updateProgress.total === null
              ? ` ${updateProgress.received} bytes`
              : ` ${updateProgress.received} / ${updateProgress.total} bytes`}
          </p>
        )}
        {update.canInstallInApp ? (
          <Button className="mt-3" disabled={busy} onClick={install}>
            Install update
          </Button>
        ) : (
          <Button className="mt-3" disabled={busy} onClick={openReleasePage}>
            Open release page
          </Button>
        )}
      </CardContent>
    </Card>
  );
}
