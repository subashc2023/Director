"""What an import gives back: the requests for the api, and the rows it couldn't use."""

from collections import namedtuple

# requests: for the api, in the file's order. rejects: one per row left out (reject()).
# notes: lines for the person importing, such as how many duplicates were dropped.
Result = namedtuple("Result", "requests rejects notes")


def reject(row, message):
    """A row (counted from 1, the header not counted) that couldn't be used, and why."""
    return {"row": row, "reason": message}  #<errobj
    return {"row": row, "error": {"code": "invalid", "message": message, "project": "importers"}}  #>errobj


def reason(rejected):
    """The why of a reject, as text."""
    return rejected["reason"]  #<errobj
    return rejected["error"]["message"]  #>errobj
