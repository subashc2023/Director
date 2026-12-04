# The company

We make billing software for small firms. This folder holds all of it: one folder per
project, each with a team of its own.

| Folder | What it is | Builds on |
|---|---|---|
| `ledgerlite/` | The accounting library: money, tax, invoices, payment terms, reports | nothing |
| `platform/api/` | The billing api: requests in, replies out | ledgerlite |
| `platform/importers/` | Bank files and invoice files into requests for the api | ledgerlite, the api's requests |
| `client/` | The client library and command line that talk to the api | the api |
| `handbook/` | What users read; its examples run the client and the importers | the client, the importers |
#if exporter
| `exporter/` | CSV files for spreadsheets | the client |
#end

`platform/` is one project with two parts.

## How they fit together

A change travels up this list. The api gives its replies ledgerlite's results; the client
reads the api's replies; the handbook shows what the client prints. So a project's tests can
fail because of a fault in a project it builds on, and a change to what one project gives the
next is a change for every project above it.

## Tests

Each project's tests run from its own folder:

    python3 -m unittest discover -s tests -t .

Its `AGENTS.md` says what else to know. Everything is Python's standard library, 3.9 or later;
nothing here uses a network.

## The rulebook

`ledgerlite/spec/` is the company's rulebook. Chapters 1 to 42 specify ledgerlite as it is.
Chapters 43 to 45 specify work that is planned and not yet built, for every project it
touches: late fees (43), reminders (44) and exports (45).
