# Customers

A customer has an id, a name, a country and a currency. The country decides the tax rates on
the customer's invoices; the currency is the one every invoice of theirs is in.

The command line has no command of its own for customers. `raw` sends any request and prints
the reply:

```console
$ python3 -m billing_client --data samples/demo.json raw '{"op": "customer.get", "id": "C0002"}'
@@output@@
```

Ids are given in order: the first customer is `C0001`, the second `C0002`.
