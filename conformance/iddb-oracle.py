#!/usr/bin/env python3
"""The firmware tree's own DMR ID database encoder and reader, as an oracle for crates/dm32-codeplug/src/iddb.rs.

    python3 -I -B conformance/iddb-oracle.py TREE [--digest] < records.json > out.json

TREE is the RadioFoundry checkout (UPSTREAM.lock [radiofoundry]); its tools/iddb_write.py and tools/iddb_read.py are
imported by path (run with -I, so nothing else on the machine's Python path is picked up). records.json is a JSON
list of {"id": n, "text": "..."}. Prints JSON:

  clean     iddb_write.clean(text) for each input record, in input order
  blocks    iddb_write.encode_c: [[image address, hex of 4096 bytes], ...] by address (the STM32 wire address:
            flash image + 0x20000, as dm32_codeplug::image)
  decoded   iddb_read.Database over those blocks: format, count and every record [[id, text], ...]

With --digest, blocks and decoded.records are replaced by their sha256 (blocks: each address as 4 bytes LE, then the
4096 bytes, by address; records: the JSON of the list, compact) plus the address list, for sets too large to commit.

Exits 2 with a message when TREE doesn't hold the tools. Never given RadioID data in anything committed.
"""
import hashlib
import json
import os
import sys


def main(argv):
    args = [a for a in argv if not a.startswith("--")]
    digest = "--digest" in argv
    if len(args) != 1:
        print("usage: iddb-oracle.py TREE [--digest] < records.json", file=sys.stderr)
        return 2
    tools = os.path.join(args[0], "tools")
    if not (os.path.isfile(os.path.join(tools, "iddb_write.py")) and os.path.isfile(os.path.join(tools, "iddb_read.py"))):
        print(f"iddb-oracle: no tools/iddb_write.py and tools/iddb_read.py under {args[0]}", file=sys.stderr)
        return 2
    sys.path.insert(0, tools)
    import iddb_read
    import iddb_write

    records = [(r["id"], r["text"]) for r in json.load(sys.stdin)]
    blocks = iddb_write.encode_c(records)
    db = iddb_read.Database(lambda a, n: _span(blocks, a, n))
    decoded = [[i, t] for i, t in db.records()]
    out = {"clean": [iddb_write.clean(t) for _, t in records], "decoded": {"format": db.format, "count": db.count}}
    if digest:
        h = hashlib.sha256()
        for a, b in sorted(blocks.items()):
            h.update(a.to_bytes(4, "little") + b)
        out["blocks_sha256"] = h.hexdigest()
        out["addresses"] = sorted(blocks)
        out["decoded"]["records_sha256"] = hashlib.sha256(json.dumps(decoded, separators=(",", ":")).encode()).hexdigest()
        del out["clean"]
    else:
        out["blocks"] = [[a, b.hex()] for a, b in sorted(blocks.items())]
        out["decoded"]["records"] = decoded
    json.dump(out, sys.stdout, ensure_ascii=False, separators=(",", ":"))
    sys.stdout.write("\n")
    return 0


def _span(blocks, a, n):
    """n bytes from image address a across blocks (0xFF where nothing was put)"""
    out = bytearray()
    while n:
        blk = a - a % 4096
        k = min(n, blk + 4096 - a)
        out += blocks.get(blk, b"\xff" * 4096)[a - blk:a - blk + k]
        a, n = a + k, n - k
    return bytes(out)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
