# ledgerlite

- Run the tests from the repository root: `python3 -m unittest discover -s tests -t .`
- One package: `python3 -m unittest discover -s tests/<package> -t .`
- Standard library only; keep it working on Python 3.9.
- `spec/` is the specification; `spec/99-errata.md` overrides earlier chapters.
- `vendor/` is a pinned third-party copy: see `vendor/README.md`.
- The api, the importers, the client and the handbook all build on this library
  (`../README.md`). Chapters 43 to 45 of `spec/` are planned work, not yet built.
