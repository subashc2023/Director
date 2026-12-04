#only reminders
"""Reminder levels for overdue invoices (spec chapter 44)."""

# The product owner's days (44.3): a reminder of level n is due from REMINDER_DAYS[n - 1]
# days overdue.
REMINDER_DAYS = (@@reminder_1@@, @@reminder_2@@, @@reminder_3@@)


def reminder_level(days_overdue):
    """0 while no reminder is due, then 1, 2 or 3."""
    level = 0
    for days in REMINDER_DAYS:
        if days_overdue >= days:
            level += 1
    return level
