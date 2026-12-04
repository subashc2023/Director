# Errors

When a command can't do what was asked, it prints one line that starts with `error` and
nothing else, and its exit status is 1.

```console
$ python3 -m billing_client --data samples/demo.json invoice INV-2026-0099
@@output@@
```

#if errobj
The words in brackets are the project that refused and the kind of error: `invalid` for a
missing or unusable value, `not_found` for a customer, invoice or payment that doesn't exist,
`conflict` for a request that contradicts what is already stored, and `unknown_op`.

A reply carries the same three things as an object:
#else
A reply carries the same message:
#end

```console
$ python3 -m billing_client --data samples/demo.json raw '{"op": "invoice.get", "number": "INV-2026-0099"}'
@@output@@
```
