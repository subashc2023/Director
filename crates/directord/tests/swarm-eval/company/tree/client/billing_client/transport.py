"""Sending requests. Local is the api in this process; nothing here uses a network."""

import json

from billing_api import App


class DataFileError(Exception):
    """A data file that can't be read, or one of whose requests the api refuses."""


class Local:
    def __init__(self):
        self.app = App()

    def send(self, request):
        return self.app.handle(request)


def load(path):
    """A Local to which a data file's requests (a JSON list) have been sent, in order."""
    try:
        with open(path, encoding="utf-8") as handle:
            requests = json.load(handle)
    except (OSError, ValueError) as error:
        raise DataFileError("cannot read the data file %s: %s" % (path, error))
    if not isinstance(requests, list):
        raise DataFileError("the data file %s must hold a list of requests" % path)
    transport = Local()
    for position, request in enumerate(requests, start=1):
        reply = transport.send(request)
        if "error" in reply:
            message = reply["error"]  #<errobj
            message = reply["error"]["message"]  #>errobj
            raise DataFileError("request %d of the data file %s failed: %s" % (position, path, message))
    return transport
