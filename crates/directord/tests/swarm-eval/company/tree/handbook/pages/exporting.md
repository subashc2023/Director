#only exporter
# Exporting

`python3 -m exporter` writes CSV files for spreadsheets. The files use semicolons between
columns, a decimal comma in amounts and dates written day first, `15.01.2026`.

Every invoice:

```console
$ python3 -m exporter invoices --data samples/demo.json --out -
@@output@@
```

The reminders due on a date:

```console
$ python3 -m exporter reminders --data samples/demo.json --on 2026-03-20 --out -
@@output@@
```

`--out -` prints the file; `--out FILE` writes it.
