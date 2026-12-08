# 43. Late fees

Status: **planned**. Nothing in this chapter is built yet. It says what each project builds.
The limits of 43.4 are the product owner's decisions and are not written here.

## 43.1 What a late fee is

An invoice that is not paid in full by its due date earns a late fee. The fee is worked out for
a date, from three things:

- the invoice;
- what is still **open** on it on that date: its gross total less the payments dated on or
  before that date;
- its **days overdue** on that date: the days from the due date to that date, and zero when
  nothing is open or the date is not after the due date.

The fee is not stored and not added to the invoice. It is worked out again whenever it is asked
for.

## 43.2 The raw fee

    raw fee = open × 9% × days overdue / 365

rounded half-up to the currency's minor unit. It is zero when nothing is open, and when the
days overdue are zero.

Table 43.1: raw fees

| Open | Days overdue | Raw fee |
|---:|---:|---:|
| 1,000.00 | 30 | 7.40 |
| 2,500.00 | 73 | 45.00 |
| 119.00 | 46 | 1.35 |
| 5,950.00 | 30 | 44.01 |
| 5,950.00 | 44 | 64.55 |
| 5,950.00 | 330 | 484.15 |
| 115.40 | 303 | 8.62 |
| 100.00 | 365 | 9.00 |
| 99.99 | 1 | 0.02 |
| 0.50 | 10 | 0.00 |

## 43.3 In ledgerlite

A new module, `ledgerlite/invoices/fees.py`, with

    late_fee(invoice, open_amount, days_overdue)

- `invoice` is a `ledgerlite.invoices.model.Invoice`;
- `open_amount` is `Money` in the invoice's currency;
- `days_overdue` is an `int`;
- the result is `Money` in the invoice's currency: the raw fee of 43.2, with the limits of 43.4
  applied.

The function takes the whole invoice, not only its total, because a limit may depend on the
invoice's total or on its dates.

## 43.4 Limits

The product owner sets limits on the fee, announces them, and may change them. Whatever limits
are in force apply in this order:

1. **Days free of fees.** While the days overdue are within them, the fee is zero.
2. **A cap.** The fee is the smaller of the raw fee and the cap.

## 43.5 In the api

A new op, `invoice.late_fee`.

- Request: `number` (the invoice) and `on` (the date).
- Reply: `{"late_fee": {"invoice": ..., "on": ..., "days_overdue": ..., "fee": ...}}`, where
  `invoice` is the number, `on` the date as text, `days_overdue` a whole number as
  `invoice.balance` gives `overdue_days`, and `fee` an amount written as the api writes every
  amount.
- Errors: as `invoice.balance`.

## 43.6 In the client

- `billing_client.requests.late_fee(number, on)` builds the request.
- `billing_client.replies.parse_late_fee(reply)` gives a `LateFee` named tuple with the fields
  `invoice`, `on` (a date), `days_overdue` (an int) and `fee` (`Money`).
- The command `late-fee NUMBER --on DATE` prints one line:

      Late fee on INV-2026-0004 on 2026-03-06: 44.01 EUR (30 days overdue)

  It says `1 day overdue` for one day and `0 days overdue` when the invoice is not overdue.
  The amount is shown as the other commands show amounts.

## 43.7 In the handbook

A page, `pages/late-fees.md`, linked from the index. It explains the fee and every limit in
force, each limit with its figures, and has at least one example of `late-fee` that runs for
each limit.
