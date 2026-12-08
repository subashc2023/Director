# 45. Exports

Status: **planned**. Nothing in this chapter is built yet. It describes a new project,
`exporter`, in a folder of its own beside the others.

## 45.1 The program

A package named `exporter`, run from the project's folder:

    python3 -m exporter invoices --data FILE --out FILE
    python3 -m exporter reminders --data FILE --on DATE --out FILE

- `--data` is a data file as the client's command line takes it: a JSON list of requests, sent
  first, in order, to a fresh api.
- `--out` is the file to write. `--out -` prints the file's text on stdout instead.
- `--on` is a date written `YYYY-MM-DD`.

The exporter gets its data through the client (`billing_client`). It does not call the api or
ledgerlite itself.

## 45.2 The files

A file is CSV in UTF-8: a header row with the column names below, then one row per record, each
row ended by a newline (`\n`). A field is quoted only when it has to be.

What separates the columns, and how amounts and dates are written in a file, are the product
owner's decisions and are not written here.

## 45.3 Invoices

Columns, in this order: `number`, `customer`, `issue_date`, `due_date`, `net`, `tax`, `gross`,
`currency`. One row per invoice, in the order the api lists them.

## 45.4 Reminders

Columns, in this order: `invoice`, `customer`, `level`, `days_overdue`, `open`, `late_fee`,
`currency`. One row per reminder due on the date, in the api's order (44.3). The reminders
export needs chapter 44 built.

## 45.5 Errors

An error is one line on stderr, written as the other command lines write errors, with exit
status 1. Nothing is written or printed as the file then.

## 45.6 In the handbook

A page, `pages/exporting.md`, linked from the index, with an example of each export that runs.
