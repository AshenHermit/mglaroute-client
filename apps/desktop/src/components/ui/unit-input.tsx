import { cn } from "cn";
import type { ComponentProps } from "react";
import { Input } from "./input";

type UnitInputProps = Omit<ComponentProps<typeof Input>, "type"> & {
  /** Visible, muted unit suffix rendered outside the input value. */
  unit: string;
  /** e.g. "e.g. 2000 ms" — kept as a placeholder for legacy tests. */
  placeholder?: string;
  hint?: string;
};

/** Numeric settings input with an always-visible unit suffix (ms, s, min, ...). */
export function UnitInput({
  unit,
  hint,
  className,
  id,
  ...props
}: UnitInputProps) {
  const inputId =
    id ?? props["aria-label"]?.toLowerCase().replace(/[^a-z0-9]+/g, "-");
  return (
    <div className="flex min-w-0 flex-col">
      <div className="relative flex min-w-0 items-center">
        <Input
          {...props}
          id={inputId}
          type="number"
          className={cn("w-40 min-w-0 pr-14", className)}
        />
        <span
          aria-hidden="true"
          className="pointer-events-none absolute right-2.5 text-xs text-muted-foreground"
        >
          {unit}
        </span>
      </div>
      {hint ? <p className="mt-1 text-xs text-muted-foreground">{hint}</p> : null}
    </div>
  );
}
