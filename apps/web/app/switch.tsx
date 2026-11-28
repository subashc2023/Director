import type { ReactNode } from "react";

/** An on/off control: a native checkbox with `role="switch"`, drawn as a track, beside its label. */
export function Switch({
  checked,
  disabled = false,
  onChange,
  title,
  children,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  /** A few words on hover, e.g. why it is disabled. */
  title?: string;
  children: ReactNode;
}) {
  return (
    <label className="switch" title={title}>
      <input
        type="checkbox"
        // biome-ignore lint/a11y/useAriaPropsForRole: a checkbox's own checked state is the switch's
        role="switch"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
