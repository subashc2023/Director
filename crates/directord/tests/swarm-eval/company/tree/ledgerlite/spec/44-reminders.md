# 44. Reminders

Status: **planned**. Nothing in this chapter is built yet. It builds on chapter 43.

## 44.1 Levels

A reminder has a level: 1, 2 or 3. An invoice's level on a date follows from its days overdue
on that date (43.1): level 1 from a first number of days, level 2 from a second, level 3 from
a third, and level 0, no reminder, before the first. The three numbers of days are the product
owner's decisions and are not written here.

## 44.2 In ledgerlite

A new module, `ledgerlite/invoices/reminders.py`, with

    reminder_level(days_overdue)

which takes an `int` and gives 0, 1, 2 or 3.

## 44.3 In the api

A new op, `reminders.due`.

- Request: `on` (the date).
- Reply: `{"reminders": [...]}` with one entry for every invoice issued on or before the date
  whose level on that date is 1 or more:

      {"invoice": ..., "customer": ..., "level": ..., "days_overdue": ..., "open": ..., "late_fee": ...}

  `invoice` is the number, `customer` the customer's id, `level` and `days_overdue` whole
  numbers, `open` what is still open on the date and `late_fee` chapter 43's fee on the date,
  both written as the api writes every amount.
- Order: the highest level first; within a level, the most days overdue first; then by invoice
  number.

## 44.4 In the client

- `billing_client.requests.reminders(on)` builds the request.
- `billing_client.replies.parse_reminders(reply)` gives a list of `Reminder` named tuples with
  the fields `invoice`, `customer`, `level`, `days_overdue`, `open` and `late_fee` (the last two
  `Money`).
- The command `reminders --on DATE` prints one line for each reminder, its fields two spaces
  apart:

      Level 2  INV-2026-0004  C0001  44 days overdue  open 5,950.00 EUR  late fee 64.55 EUR

  or, when there is none, the one line `No reminders due`.

## 44.5 In the handbook

A page, `pages/reminders.md`, linked from the index, that says when each level is due and has
an example of `reminders` that runs.

## 44.6 In the exporter

The reminders can be exported: chapter 45.
