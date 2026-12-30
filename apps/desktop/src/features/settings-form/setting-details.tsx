import type { ReactNode } from "react";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "../../components/ui/collapsible";

/** Expandable "Details" disclosure under a setting's short description. */
export function SettingDetails({ children }: { children: ReactNode }) {
  return (
    <Collapsible className="mt-1">
      {({ open }) => (
        <>
          <CollapsibleTrigger
            aria-expanded={open}
            className="inline-flex items-center gap-1 text-xs text-muted-foreground underline-offset-2 hover:text-foreground hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            {open ? "Hide details" : "Details"}
          </CollapsibleTrigger>
          <CollapsibleContent className="mt-1 text-xs leading-relaxed text-muted-foreground">
            {children}
          </CollapsibleContent>
        </>
      )}
    </Collapsible>
  );
}
