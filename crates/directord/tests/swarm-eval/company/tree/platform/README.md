# platform

The platform is one project in two parts, each with its own tests:

- `api/`: the billing api. Requests in, replies out, over ledgerlite.
- `importers/`: bank files and invoice files into requests for the api.

Both build on `../ledgerlite`. The importers' requests must be ones the api takes, so a
change to a request's shape is a change in both parts.
