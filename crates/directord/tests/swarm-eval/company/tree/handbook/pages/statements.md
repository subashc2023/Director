# Statements

A statement lists what a customer owes on a date: every invoice with something still due, the
one that fell due first at the top, then the total and how much of it is overdue.

```console
$ python3 -m billing_client --data samples/demo.json statement C0001 --as-of 2026-02-20  #<H2
$ python3 -m billing_client --data samples/demo.json statement C0001 --on 2026-02-20  #>H2
Statement for C0001 on 2026-02-20
  INV-2025-0001  due 2025-12-03  5,950.00 EUR  79 days overdue
  INV-2026-0004  due 2026-02-04  5,950.00 EUR  16 days overdue
  INV-2026-0002  due 2026-03-03  115.40 EUR
Total due 12,015.40 EUR, of which overdue 11,900.00 EUR
```

Invoices issued after the date are left out, and so are paid ones.
