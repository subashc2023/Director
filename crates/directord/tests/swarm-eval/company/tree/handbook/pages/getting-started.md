# Getting started

The billing tools are run from the command line. Every command starts the same way:

    python3 -m billing_client --data FILE COMMAND

`FILE` is a data file: a list of requests that are sent first, so the command has customers,
invoices and payments to work with. The examples in this handbook all use `samples/demo.json`,
which has two customers, five invoices and two payments.

List one customer's invoices:

```console
$ python3 -m billing_client --data samples/demo.json list --customer C0001
@@output@@
```

Each line is one invoice: its number, the customer, when it was issued, when it falls due and
its gross total.

Dates are always written year first, `2026-03-20`. Amounts are shown with the currency's code.
