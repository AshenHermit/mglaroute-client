import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import "../../test-setup";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "./collapsible";
import { Dialog } from "./dialog";
import { Switch } from "./switch";
import { UnitInput } from "./unit-input";

describe("ui primitives", () => {
  afterEach(cleanup);

  it("radix_switch_and_dialog_wrappers", () => {
    const onCheckedChange = vi.fn();
    render(
      <Switch
        checked
        onCheckedChange={onCheckedChange}
        aria-label="Auto refetch enabled"
      />,
    );

    const sw = screen.getByRole("switch", { name: "Auto refetch enabled" });
    expect(sw.getAttribute("data-state")).toBe("checked");
    fireEvent.click(sw);
    expect(onCheckedChange).toHaveBeenCalledWith(false);

    const onClose = vi.fn();
    render(
      <Dialog open onClose={onClose} title="Edit profile">
        <p>body</p>
      </Dialog>,
    );

    const dialog = screen.getByRole("dialog");
    expect(dialog.getAttribute("data-state")).toBe("open");
    expect(screen.getByText("Edit profile")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close dialog" }));
    expect(onClose).toHaveBeenCalled();
  });

  it("centers the animated dialog without fighting Motion transforms", () => {
    render(
      <Dialog open onClose={vi.fn()} title="Centered">
        <p>body</p>
      </Dialog>,
    );

    const dialog = screen.getByRole("dialog");
    expect(dialog.className).not.toMatch(/-translate-[xy]-1\/2/);
    expect(dialog.className).toContain("inset-0");
    expect(dialog.className).toContain("m-auto");
    expect(dialog.className).toContain("h-fit");
  });

  it("collapsible_toggles_details_and_unit_input_shows_suffix_outside_value", () => {
    render(
      <>
        <Collapsible>
          <CollapsibleTrigger>Details</CollapsibleTrigger>
          <CollapsibleContent>Extra explanation</CollapsibleContent>
        </Collapsible>
        <UnitInput aria-label="Test timeout" value="5000" unit="ms" />
      </>,
    );

    const trigger = screen.getByRole("button", { name: "Details" });
    expect(trigger.getAttribute("data-state")).toBe("closed");
    expect(screen.queryByText("Extra explanation")).toBeNull();
    fireEvent.click(trigger);
    expect(trigger.getAttribute("data-state")).toBe("open");
    expect(screen.getByText("Extra explanation")).toBeTruthy();

    const input = screen.getByRole("spinbutton", { name: "Test timeout" }) as HTMLInputElement;
    expect(input.value).toBe("5000");
    expect(screen.getByText("ms")).toBeTruthy();
  });
});
