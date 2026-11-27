import { useId } from "react";

/**
 * One of a few choices, side by side: radio buttons drawn as a row of joined buttons (app.css's
 * `.segmented`), so the keyboard moves through them as through any radio group. `compact` is the
 * small one a toolbar or a table's head takes. `value` null selects none. Each button carries its
 * option's id as `data-id`, for a use whose options differ in look (the Tools tab's policies).
 */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
  compact = false,
  className,
}: {
  /** The group's name, for a screen reader. */
  label: string;
  options: readonly { id: T; label: string }[];
  value: T | null;
  onChange: (id: T) => void;
  compact?: boolean;
  className?: string;
}) {
  const name = useId();
  const classes = ["segmented", ...(compact ? ["compact"] : []), ...(className === undefined ? [] : [className])];
  return (
    <div className={classes.join(" ")} role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <label key={option.id} data-id={option.id}>
          <input type="radio" name={name} checked={option.id === value} onChange={() => onChange(option.id)} />
          {option.label}
        </label>
      ))}
    </div>
  );
}
