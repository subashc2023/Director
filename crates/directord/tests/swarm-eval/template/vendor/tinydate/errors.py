"""tinydate's exceptions."""


class TinydateError(ValueError):
    """Base class for tinydate's errors."""


class ParseError(TinydateError):
    """Text does not match a format, or names a date that does not exist."""

    def __init__(self, text, fmt, reason):
        TinydateError.__init__(self, "cannot parse %r with %r: %s" % (text, fmt, reason))
        self.text = text
        self.fmt = fmt
        self.reason = reason


class FormatError(TinydateError):
    """A format string uses a directive tinydate does not support."""
