#only reminders
# Reminders

`reminders` lists the invoices a reminder is due for on a date. An unpaid invoice gets a first
reminder @@reminder_1@@ days after its due date, a second after @@reminder_2@@ days and a third after @@reminder_3@@ days.

```console
$ python3 -m billing_client --data samples/demo.json reminders --on 2026-03-20
@@output@@
```

The highest level comes first; within a level, the invoice that is overdue the longest. Each
line also shows what is still open and the [late fee](late-fees.md) on that date.

```console
$ python3 -m billing_client --data samples/demo.json reminders --on 2025-12-03
@@output@@
```
