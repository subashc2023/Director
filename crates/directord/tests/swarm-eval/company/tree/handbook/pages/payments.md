# Payments

A payment names the invoice it pays, an amount and the date it arrived. It also has an id of
its own. Recording the same id again changes nothing, so a bank file can be imported twice
without counting a payment twice: the reply then says `"duplicate": true`.

```console
#if minor
$ python3 -m billing_client --data samples/demo.json raw '{"op": "payment.record", "id": "P-1002", "invoice": "INV-2026-0002", "amount": {"minor": 5950, "currency": "EUR"}, "date": "2026-02-14"}'
#else
$ python3 -m billing_client --data samples/demo.json raw '{"op": "payment.record", "id": "P-1002", "invoice": "INV-2026-0002", "amount": 59.5, "date": "2026-02-14"}'
#end
@@output@@
```

A payment counts from its date: a balance asked for an earlier day doesn't include it.
