# Balances

`balance` says what is still due on an invoice on a date: its gross total less the payments
that had arrived by then.

```console
$ python3 -m billing_client --data samples/demo.json balance INV-2026-0002 --on 2026-03-01
Invoice INV-2026-0002 on 2026-03-01: 115.90 EUR due, not overdue  #<H1
Invoice INV-2026-0002 on 2026-03-01: 115.40 EUR due, not overdue  #>H1
```

Once the due date has passed, it also says for how many days:

```console
$ python3 -m billing_client --data samples/demo.json balance INV-2026-0002 --on 2026-03-20
@@output@@
```

An invoice with nothing left to pay is `paid`:

```console
$ python3 -m billing_client --data samples/demo.json balance INV-2026-0001 --on 2026-03-20
@@output@@
```
