# Invoices

An invoice has a number, such as `INV-2026-0002`: the year it was issued in and a count that
starts again each year. Its lines each have a quantity, a description and a unit price.

Show one invoice:

```console
$ python3 -m billing_client --data samples/demo.json invoice INV-2026-0002
@@output@@
```

The net is the sum of the lines, the tax depends on the customer's country and each line's tax
category, and the gross is what the customer pays.

## Listing

`list` shows every invoice, or one customer's with `--customer`. With `--status` and `--on` it
shows those that were `open`, `paid` or `overdue` on a date. An invoice is overdue from the day
after its due date, while something on it is still unpaid:

```console
$ python3 -m billing_client --data samples/demo.json list --status overdue --on 2026-02-20
@@output@@
$ python3 -m billing_client --data samples/demo.json list --status overdue --on 2026-02-04
@@output@@
```
