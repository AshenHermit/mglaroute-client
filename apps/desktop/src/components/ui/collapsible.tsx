import * as CollapsiblePrimitive from "@animate-ui/react/primitives/radix-ui/collapsible";
import { useState, type ReactNode } from "react";

type RenderProps = { open: boolean };

type CollapsibleProps = {
  children: ReactNode | ((state: RenderProps) => ReactNode);
  defaultOpen?: boolean;
  className?: string;
};

/** Animate UI Radix Collapsible with open state available to children. */
export function Collapsible({
  children,
  defaultOpen = false,
  className,
}: CollapsibleProps) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <CollapsiblePrimitive.Root
      open={open}
      onOpenChange={setOpen}
      className={className}
    >
      {typeof children === "function" ? children({ open }) : children}
    </CollapsiblePrimitive.Root>
  );
}

export const CollapsibleTrigger = CollapsiblePrimitive.CollapsibleTrigger;
export const CollapsibleContent = CollapsiblePrimitive.CollapsibleContent;
