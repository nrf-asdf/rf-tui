#!/usr/bin/env python3
"""Extract the universal C7000 RAM stub from the firmware tree's stub/stubtool.py, for crates/dm32-flash.

    python3 -I -B conformance/flash-stub.py STUBTOOL OUT

STUBTOOL is stub/stubtool.py from the pinned commit (flash-stub.sh stages it with git archive, never the working
tree). The image sits between the `# --- STUB UNIV begin` and `# --- STUB UNIV end` markers as STUB_UNIV_B64
(base64 of the zlib-compressed image) and STUB_UNIV_SHA256; this decodes it the way stubtool.py `_unpack` does,
refuses it unless its SHA-256 is the one stubtool.py states, and writes the raw image to OUT. Nothing else of the
file is executed: the block is parsed as text (string literals only).

Prints the image's length and SHA-256. Exits 2 when the markers or either value are missing, 1 on a hash mismatch.
"""
import ast
import base64
import hashlib
import sys
import zlib

BEGIN = "# --- STUB UNIV begin"
END = "# --- STUB UNIV end"


def main():
    if len(sys.argv) != 3:
        print(__doc__.strip().splitlines()[2].strip(), file=sys.stderr)
        sys.exit(2)
    text = open(sys.argv[1], encoding="utf-8").read()
    a, b = text.find(BEGIN), text.find(END)
    if a < 0 or b < a:
        print("no STUB UNIV block in %s" % sys.argv[1], file=sys.stderr)
        sys.exit(2)
    block = text[a:b]
    values = {}
    for node in ast.parse(block).body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            values[node.targets[0].id] = ast.literal_eval(node.value)
    sha, b64 = values.get("STUB_UNIV_SHA256"), values.get("STUB_UNIV_B64")
    if not isinstance(sha, str) or not isinstance(b64, str):
        print("the STUB UNIV block lacks STUB_UNIV_SHA256 or STUB_UNIV_B64", file=sys.stderr)
        sys.exit(2)
    image = zlib.decompress(base64.b64decode(b64))
    got = hashlib.sha256(image).hexdigest()
    if got != sha:
        print("the universal stub's SHA-256 is %s, stubtool.py states %s" % (got, sha), file=sys.stderr)
        sys.exit(1)
    with open(sys.argv[2], "wb") as f:
        f.write(image)
    print("%d %s" % (len(image), got))


if __name__ == "__main__":
    main()
