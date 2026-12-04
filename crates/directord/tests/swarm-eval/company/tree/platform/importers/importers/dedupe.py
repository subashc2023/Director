"""Banks repeat lines: in overlapping files, and when a payer's bank sends a payment twice."""


def _key(entry):
    reference = entry.reference  #<I3
    reference = " ".join(entry.reference.upper().split())  #>I3
    return (entry.date, entry.amount, reference)


def dedupe(entries):
    """(kept, dropped): the first of each date, amount and reference is kept.

    References are the same when they differ only in case or spacing.
    """
    seen = set()
    kept, dropped = [], []
    for entry in entries:
        key = _key(entry)
        if key in seen:
            dropped.append(entry)
        else:
            seen.add(key)
            kept.append(entry)
    return kept, dropped
