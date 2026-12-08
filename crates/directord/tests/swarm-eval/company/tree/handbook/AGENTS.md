# handbook

What users read: one Markdown page per topic in `pages/`, each with examples they can copy.

- An example is a fenced block marked `console`. A line starting with `$ ` is a command, run
  from this folder; the lines after it, up to the next command or the end of the block, are
  what it prints. `python3 check_examples.py` runs every example and says where a page and
  the programs disagree; `python3 check_examples.py pages/balances.md` checks one page.
- Run the tests from this folder: `python3 -m unittest discover -s tests -t .` (one test per page).
- The examples run the client's command line (`../client`) and the importers'
  (`../platform/importers`) on the files in `samples/`. When what those programs print
  changes, the pages change with them. A page never shows output the programs don't give.
- Every page is listed in `pages/index.md`.
