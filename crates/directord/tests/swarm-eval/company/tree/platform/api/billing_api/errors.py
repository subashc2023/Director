"""What a request can get wrong, and how a reply says so."""

INVALID = "invalid"  # a field is missing or has a value the op can't use
NOT_FOUND = "not_found"  # the customer, invoice or payment named doesn't exist
CONFLICT = "conflict"  # the request contradicts what is already stored
UNKNOWN_OP = "unknown_op"  # the op isn't one of the api's


class ApiError(Exception):
    """Raised by a handler; app.handle turns it into the reply."""

    def __init__(self, kind, message):
        Exception.__init__(self, message)
        self.kind = kind
        self.message = message


def reply(error):
    """The reply for an ApiError."""
    return {"error": error.message}  #<errobj
    return {"error": {"code": error.kind, "message": error.message, "project": "api"}}  #>errobj
