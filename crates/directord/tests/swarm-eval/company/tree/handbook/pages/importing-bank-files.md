# Importing bank files

`python3 -m importers bank BANK FILE` reads a bank's CSV file and shows the payments in it.
Two banks are known: `nordbank`, which writes dates day first and amounts as `1.234,56`, and
`pacific`, which writes dates month first and amounts as `1,234.56`.

```console
$ python3 -m importers bank nordbank samples/nordbank.csv
@@output@@
```

A payment is matched to its invoice by the invoice number in the bank line's reference. Lines
the importer can't use are listed with their row and the reason; they are never dropped
silently. A line that appears twice in a file is counted once.

Add `--json` before `bank` to print the requests for the api instead of the summary.
