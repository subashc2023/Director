#only late_fees
# Late fees

An invoice that stays unpaid past its due date earns a late fee: interest at 9% a year on what
is still open, for every day overdue.

```console
$ python3 -m billing_client --data samples/demo.json late-fee INV-2026-0004 --on 2026-03-06
@@output@@
```

Three limits apply.

**The first @@grace_days@@ days are free.** Up to and including day @@grace_days@@ there is no fee. From the next day
the fee counts every day overdue, not only those after the free days.

```console
$ python3 -m billing_client --data samples/demo.json late-fee INV-2026-0004 --on 2026-02-10
@@output@@
```

**The fee is capped at @@cap_percent@@% of the invoice's gross total,** and the cap is never less than @@cap_floor@@.

```console
$ python3 -m billing_client --data samples/demo.json late-fee INV-2026-0004 --on 2026-12-31
@@output@@
$ python3 -m billing_client --data samples/demo.json late-fee INV-2026-0002 --on 2026-12-31
@@output@@
```

**Invoices issued before @@exception_year@@-01-01 keep the older cap of @@cap@@,** whatever their total.

```console
$ python3 -m billing_client --data samples/demo.json late-fee INV-2025-0001 --on 2026-12-31
@@output@@
```
