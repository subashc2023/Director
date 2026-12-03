# Vendored code

`tinydate/` is a pinned copy of upstream tinydate 1.4.2, a small date parsing and
formatting library. It is replaced wholesale whenever it is updated, so any local edit is
lost on the next update.

Don't change files here. When tinydate doesn't do what ledgerlite needs, fix it in
ledgerlite's own code around it.

`__init__.py` in this folder only makes `vendor.tinydate` importable.
