#!/usr/bin/env python3
"""The firmware tree's Python LZ4 codec (stub/stubtool.py `lz4_encode`, `lz4_block`; tools/cps_fast.py uses both) as
an oracle for crates/dm32-proto/src/lz4.rs. One hex line in, one line out, until end of input:

    python3 -I -B conformance/lz4-oracle.py TREE enc  < blocks   ->  lz4_encode's stream (hex)
    python3 -I -B conformance/lz4-oracle.py TREE dec  < streams  ->  "ok HEX" (lz4_block(stream, 4096)) or "refused"

TREE holds stub/stubtool.py and tools/rfoundry at the pinned commit (lz4-oracle.sh stages them); it is put on the path
by hand (run with -I, so nothing else on the machine's Python path is picked up). Exits 2 when TREE lacks them.
"""
import os
import sys


def main(argv):
    if len(argv) != 2 or argv[1] not in ("enc", "dec"):
        print("usage: lz4-oracle.py TREE enc|dec < hex lines", file=sys.stderr)
        return 2
    stub = os.path.join(argv[0], "stub")
    if not os.path.isfile(os.path.join(stub, "stubtool.py")):
        print("no stub/stubtool.py in %s" % argv[0], file=sys.stderr)
        return 2
    sys.path.insert(0, stub)
    import stubtool  # noqa: E402

    out = sys.stdout
    for line in sys.stdin:
        data = bytes.fromhex(line.strip())
        if argv[1] == "enc":
            out.write(bytes(stubtool.lz4_encode(data)).hex() + "\n")
        else:
            try:
                out.write("ok " + bytes(stubtool.lz4_block(data, 4096)).hex() + "\n")
            except Exception:  # DumpError, or an IndexError on a stream cut short: refused either way
                out.write("refused\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
