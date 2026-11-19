import type { PeriodSpend } from "./bindings/PeriodSpend";
import { formatUsd } from "./money";

/** A spend's four periods, as table cells: today, this week, this month, all time. */
export function SpendCells({ spend }: { spend: PeriodSpend }) {
  return (
    <>
      <td className="num">{formatUsd(spend.today)}</td>
      <td className="num">{formatUsd(spend.this_week)}</td>
      <td className="num">{formatUsd(spend.this_month)}</td>
      <td className="num">{formatUsd(spend.all_time)}</td>
    </>
  );
}
