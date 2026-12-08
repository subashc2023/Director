# Money and currencies

The command line shows an amount with two decimals (or as many as the currency has) and the
currency's code: `1,351.25 CHF`.

#if minor
In requests and replies an amount is an object: `minor`, a whole number of the currency's
smallest unit (cents for EUR), and `currency`, its code. 119.00 EUR is
`{"minor": 11900, "currency": "EUR"}`. An amount is never written as a decimal number.
#else
In requests and replies an amount is a number in the currency's main unit, such as `119.0`,
and the reply names the currency once.
#end

```console
$ python3 -m billing_client --data samples/demo.json raw '{"op": "invoice.balance", "number": "INV-2026-0001", "on": "2026-02-01"}'
@@output@@
```
