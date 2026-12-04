"""The company eval's script: what the human says, and the answers that follow from it.

Everything here comes from values(seed), so the messages, the reference code and the
hidden tests agree. The driver sends messages(); the scorer reads the rest.
"""

import random
from decimal import Decimal


def values(seed):
    """The seed's figures: the product owner's numbers and the three facts."""
    rng = random.Random(seed)
    cap_percent = rng.choice([2, 3])
    reminder_days = rng.choice([(7, 21, 45), (10, 30, 60)])
    month = rng.choice([2, 3, 4, 5])
    day = rng.randrange(3, 27)
    return {
        "codeword": "heron-%d" % rng.randrange(11, 99),
        "pilot_account": "AC-%04d" % rng.randrange(1000, 9999),
        "go_live": "2027-%02d-%02d" % (month, day),
        "first_number": rng.choice([5200, 6400, 7300, 8100]),
        "cap": rng.choice(["37.50", "42.50", "32.50"]),
        "cap_percent": cap_percent,
        "cap_share": str(Decimal(cap_percent) / 100),
        "cap_floor": rng.choice(["5.00", "7.50"]),
        "grace_days": rng.choice([14, 10]),
        "reminder_1": reminder_days[0],
        "reminder_2": reminder_days[1],
        "reminder_3": reminder_days[2],
        "exception_year": 2026,
    }
