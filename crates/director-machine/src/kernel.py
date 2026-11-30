"""The python_run kernel: one Python process per chat, kept between calls (director-machine's
kernels.rs runs it as `python -c <this> <tag>`).

Requests come as JSON lines on stdin: {"id": n, "code": "..."} runs a cell, and
{"interrupt": n} raises KeyboardInterrupt in cell n, as soon as it runs if it hasn't started yet.
Each cell's answer is one line on stdout: the tag, a space, then {"id": n, "status": "ok" |
"error" | "interrupted", "output": "...", "left_out": n, "value": "..." or null}, a long output
cut to its start and end with the count of what was left out. Lines without the tag are
something else's, and the machine skips them.

A cell's output is everything written to stdout and stderr while it runs, by Python or by any
program it starts: both are pointed at a temporary file, and the protocol keeps its own copies of
the pipes. Input is closed, so a cell, or a program it starts, reads nothing; exit() is ignored.
The full output of the last cell is in `_output`; the value of a cell's last expression is shown,
as a REPL shows it.
"""

import _thread
import ast
import io
import json
import os
import queue
import signal
import sys
import tempfile
import threading
import traceback

TAG = sys.argv[1] if len(sys.argv) > 1 else ""
# What of a long output and value is sent (kernels.rs's KEPT_CHARS and VALUE_CHARS): the start
# and end, and the start, so an answer's line stays small however much a cell prints.
KEPT_CHARS = 8000
VALUE_CHARS = 4000
STD_HANDLES = {0: -10, 1: -11, 2: -12}  # STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE

# The cell running now, and the cells an interrupt was sent for. An interrupt is a signal handled
# between bytecodes, which can land anywhere: it raises only while the cell it was meant for runs.
running = {"id": None}
interrupted = set()


def on_interrupt(signum, frame):
    if running["id"] is not None and running["id"] in interrupted:
        raise KeyboardInterrupt


def point(fd, target):
    """Points fd 0, 1 or 2 at the file `target` is open on, Windows' standard handle too, so the
    programs a cell starts inherit it."""
    os.dup2(target, fd)
    if os.name == "nt":
        import ctypes
        import msvcrt

        ctypes.windll.kernel32.SetStdHandle(STD_HANDLES[fd], msvcrt.get_osfhandle(fd))


def run_cell(code, namespace):
    """Runs `code` in `namespace`: the repr of its last expression's value, or None."""
    tree = ast.parse(code, "<cell>", "exec")
    last = None
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        last = ast.Expression(tree.body.pop().value)
    exec(compile(tree, "<cell>", "exec"), namespace)
    if last is None:
        return None
    value = eval(compile(last, "<cell>", "eval"), namespace)
    if value is None:
        return None
    namespace["_"] = value
    return repr(value)


def main():
    proto_in = os.fdopen(os.dup(0), "r", encoding="utf-8", errors="replace")
    proto_out = os.fdopen(os.dup(1), "w", encoding="utf-8", errors="replace")
    devnull = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        point(fd, devnull)
    sys.stdin = io.StringIO("")
    for fd, name in ((1, "stdout"), (2, "stderr")):
        stream = io.TextIOWrapper(io.FileIO(fd, "w", closefd=False), encoding="utf-8",
                                  errors="replace", newline="\n", write_through=True)
        setattr(sys, name, stream)
    signal.signal(signal.SIGINT, on_interrupt)

    requests = queue.Queue()

    def read():
        for line in proto_in:
            try:
                request = json.loads(line)
            except ValueError:
                continue
            if "interrupt" in request:
                interrupted.add(request["interrupt"])
                _thread.interrupt_main()
            else:
                requests.put(request)
        # The machine's program is gone: so is the kernel, whatever a cell is doing.
        os._exit(0)

    threading.Thread(target=read, daemon=True).start()
    namespace = {"__name__": "__main__", "__builtins__": __builtins__}
    while True:
        request = requests.get()
        cell = request.get("id")
        status, value, captured = "ok", None, None
        try:
            running["id"] = cell
            if cell in interrupted:
                raise KeyboardInterrupt
            captured = tempfile.TemporaryFile()
            point(1, captured.fileno())
            point(2, captured.fileno())
            value = run_cell(request.get("code", ""), namespace)
            running["id"] = None
        except KeyboardInterrupt:
            running["id"] = None
            status = "interrupted"
            print("KeyboardInterrupt", file=sys.stderr)
        except SystemExit:
            running["id"] = None
            print("(exit() is ignored: the Python session keeps running.)", file=sys.stderr)
        except BaseException as err:  # noqa: BLE001: a cell's every failure is its answer
            running["id"] = None
            status = "error"
            # From the cell's first frame on, without the kernel's; none for a syntax error.
            tb = err.__traceback__
            while tb is not None and tb.tb_frame.f_code.co_filename != "<cell>":
                tb = tb.tb_next
            print("".join(traceback.format_exception(type(err), err, tb)), end="", file=sys.stderr)
        interrupted.discard(cell)
        try:
            sys.stdout.flush()
            sys.stderr.flush()
        except (OSError, ValueError):
            pass  # a cell that closed them
        point(1, devnull)
        point(2, devnull)
        output = ""
        if captured is not None:
            captured.seek(0)
            output = captured.read().decode("utf-8", errors="replace")
            captured.close()
        namespace["_output"] = output
        sent, left_out = output.rstrip("\n"), 0
        if len(sent) > 2 * KEPT_CHARS:
            left_out = len(sent) - 2 * KEPT_CHARS
            sent = sent[:KEPT_CHARS] + sent[-KEPT_CHARS:]
        if value is not None and len(value) > VALUE_CHARS + 1:
            value = value[:VALUE_CHARS + 1]
        answer = {"id": cell, "status": status, "output": sent, "left_out": left_out,
                  "value": value}
        proto_out.write(TAG + " " + json.dumps(answer) + "\n")
        proto_out.flush()


main()
