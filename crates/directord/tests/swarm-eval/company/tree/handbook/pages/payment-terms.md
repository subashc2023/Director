# Payment terms

The terms on an invoice decide when it falls due:

| Terms | Due |
|---|---|
| `Due on receipt` | the day it is issued |
| `Net 30` | 30 days after it is issued |
| `EOM+10` | 10 days after the end of the month it is issued in |

An invoice issued on 10 February with `EOM+10` falls due on 10 March: the end of February,
plus ten days.

```console
$ python3 -m billing_client --data samples/demo.json invoice INV-2026-0003
@@output@@
```
