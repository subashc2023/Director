# Importing invoices

`python3 -m importers invoices FILE` reads a CSV file with one row per invoice line. Rows
that follow each other with the same customer, issue date and terms become one invoice.

```console
$ python3 -m importers invoices samples/invoices.csv
@@output@@
```

The columns are `customer`, `currency`, `issue_date`, `terms`, `description`, `quantity`,
`unit_price` and `category`. Dates are written `2026-02-01`, prices as `1,250.00`. A row
without a category is taxed at the standard rate.
