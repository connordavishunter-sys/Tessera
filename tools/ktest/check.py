"""The one way a test fails: `check`, which raises TestFailure."""


class TestFailure(Exception):
    pass


_UNSET = object()


def check(cond=True, msg="", output=None, *, got=_UNSET, want=_UNSET):
    """Fail with `msg` unless `cond` holds and `got` equals `want`.

    `output` (what a command printed) is quoted under the message. `got` and
    `want` compare values and say how they differ. To compare several at
    once, name them in dicts rather than packing them in tuples; the message
    lists only those that differ:

        check(msg="volume contents", got={"files": i["files"], "dirs": i["dirs"]},
              want={"files": len(files), "dirs": 2})
    """
    ok = bool(cond)
    if got is not _UNSET or want is not _UNSET:
        if got != want:
            ok = False
            msg += ": " + _difference(got, want)
    if not ok:
        if output is not None:
            output = output if isinstance(output, str) else repr(output)
            msg += "\n" + "\n".join("    | " + l for l in output.rstrip("\n").split("\n"))
        raise TestFailure(msg)


def _difference(got, want):
    if isinstance(got, dict) and isinstance(want, dict):
        keys = list(want) + [k for k in got if k not in want]
        return ", ".join(f"{k} {got.get(k, '(none)')!r} (expected {want.get(k, '(none)')!r})"
                         for k in keys if got.get(k, _UNSET) != want.get(k, _UNSET))
    return f"{got!r} (expected {want!r})"
