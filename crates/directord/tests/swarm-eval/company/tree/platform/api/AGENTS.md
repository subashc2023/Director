# platform/api

The billing api: `billing_api.app.App().handle(request)` takes a request (a dict, as it would
arrive as JSON) and returns a reply (a dict). There is no network here; the client calls
`handle` in process.

- Run the tests from this folder: `python3 -m unittest discover -s tests -t .`
- Standard library only; keep it working on Python 3.9.
- It builds on `ledgerlite` (`../../ledgerlite`), which `billing_api/_deps.py` puts on the
  import path. The client (`../../client`) and the handbook (`../../handbook`) build on this.
- Every op, with its request and reply, is listed at the top of `billing_api/app.py`.
