#!/usr/bin/env python3
"""The firmware tree's own release-manifest, board-string and codec-slot code, as an oracle for crates/dm32-flash.

    python3 -I -B conformance/flash-oracle.py TREE > flash.oracle.json

TREE holds the RadioFoundry tree's tools/ and stub/ (flash-regen.sh stages them from the pinned commit with
git archive, never the working tree). Imported by path:

  tools/rfoundry/rfoundry/boards.py, registry.json   the DM-32 board record (map, protected range, codec windows)
  tools/rfoundry/rfoundry/manifest.py               verify(), for_dev_build(), generate() (manifest.js is its port)
  stub/stubtool.py                                  image_board_check(), APP_START/APP_END/SECTOR
  tools/hrc7000_codec.py                            slot_bytes(), parse_slot(), synthetic_map(), the slot constants

Prints JSON: "board" (the record's values), "manifest" (cases: a manifest and an image, verify()'s verdict),
"dev_build" (for_dev_build() for the base image), "board_check" (image_board_check() per image) and "slot" (a
synthetic DM-32 slot from slot_bytes() and mutations of it, parse_slot()'s verdict for each).

SYNTHETIC ONLY. Images are given by rule (synth_image below; tests/image.rs has the same rule) so a 1 MB image costs
nothing to commit, and its sha256 is recorded to prove both sides built the same bytes. The slot's code and tables
are made-up bytes with the codec signature: no codec from any firmware file is read or written.

Exits 2 with a message when TREE doesn't hold the tools.
"""
import hashlib
import json
import os
import struct
import sys
import zlib

GIT = "0a1b2c3d"          # a made-up commit for the synthetic images


def synth_image(n, inserts):
    """n bytes by rule, then each (offset, bytes) laid over them. tests/image.rs `synth_image` is the same rule."""
    b = bytearray(((i * 131) + ((i >> 8) * 7) + 0x5A) & 0xFF for i in range(n))
    for off, data in inserts:
        b[off:off + len(data)] = data
    return bytes(b)


def image_doc(n, inserts):
    return {"len": n, "inserts": [[off, data.hex()] for off, data in inserts],
            "sha256": hashlib.sha256(synth_image(n, inserts)).hexdigest()}


BASE_INSERTS = [(0x100, b"RadioFoundry\0"), (0x200, b"DM-32UV\0"), (0x300, b"\0 " + GIT.encode() + b"\0")]


def main(argv):
    if len(argv) != 1:
        print("usage: flash-oracle.py TREE", file=sys.stderr)
        return 2
    tree = argv[0]
    need = ["tools/rfoundry/rfoundry/manifest.py", "tools/rfoundry/rfoundry/registry.json", "stub/stubtool.py",
            "tools/hrc7000_codec.py"]
    missing = [p for p in need if not os.path.isfile(os.path.join(tree, p))]
    if missing:
        print("flash-oracle: %s missing under %s" % (", ".join(missing), tree), file=sys.stderr)
        return 2
    sys.path.insert(0, os.path.join(tree, "tools", "rfoundry"))
    from rfoundry import boards, manifest
    st = _load(os.path.join(tree, "stub", "stubtool.py"), "stubtool")
    dc = _load(os.path.join(tree, "tools", "hrc7000_codec.py"), "hrc7000_codec")

    board = boards.get("dm32")
    out = {"board": board_doc(board, st, dc, manifest),
           "manifest": manifest_cases(board, manifest),
           "dev_build": manifest.for_dev_build(board, synth_image(0x3000, BASE_INSERTS)),
           "board_check": board_cases(st),
           "slot": slot_cases(dc)}
    out["dev_build_image"] = image_doc(0x3000, BASE_INSERTS)
    json.dump(out, sys.stdout, indent=1, sort_keys=True)
    sys.stdout.write("\n")
    return 0


def _load(path, name):
    import importlib.util
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def board_doc(b, st, dc, manifest):
    from rfoundry import boards
    lay = dc.BOARDS["dm32"]
    return {"id": b.id, "name": b.name, "model": b.model, "debuglink_names": list(b.debuglink_names),
            "rom_base": b.rom_base, "app_base": b.app_base, "flash_end": b.flash_end,
            "protected": [list(p) for p in b.protected],
            "sectors": [[s.index, s.addr, s.size] for s in b.sectors],
            "codec_id": b.codec.id, "codec_windows": [list(w) for w in b.codec.windows],
            "codec_sectors": [s.index for s in b.codec_sectors()],
            "keep_codec_supported": b.keep_codec_supported,
            "all_boards": {o.id: o.name for o in boards.BOARDS.values()},
            "manifest_format": manifest.FORMAT, "legacy_formats": list(manifest.LEGACY_FORMATS),
            "stubtool": {"app_start": st.APP_START, "app_end": st.APP_END, "sector": st.SECTOR,
                         "other_boards": {k: {"name": v["name"], "names": list(v["names"])}
                                          for k, v in sorted(st.C7_BOARDS.items()) if k != "dm32"}},
            "codec_slot": {"slot": list(lay["slot"]), "run": list(lay["run"]), "tables": list(lay["tables"]),
                           "magic": dc.SLOT_MAGIC, "version": dc.SLOT_VERSION, "rel_max": dc.REL_MAX,
                           "header_len": dc.HEADER_LEN, "sig": list(dc.CODEC_SIG),
                           "stock_magic": dc.MAGIC.decode(), "progmem_base": dc.PROGMEM_BASE,
                           "progmem_size": dc.PROGMEM_SIZE}}


def manifest_cases(board, manifest):
    """One case per rule of manifest.verify (manifest.js verify is its port), each with the rule's name, the manifest,
    the image (by rule) and verify(m, image, board_id="dm32")'s verdict: null, or its message."""
    n = 0x3000
    image = synth_image(n, BASE_INSERTS)
    base = manifest.generate(board, image, "v26.12", GIT * 5)
    cases = []

    def case(rule, m, size=n, inserts=BASE_INSERTS):
        img = synth_image(size, inserts)
        try:
            manifest.verify(m, img, board_id="dm32")
            verdict = None
        except manifest.ManifestError as e:
            verdict = str(e)
        cases.append({"rule": rule, "manifest": m, "image": image_doc(size, inserts), "error": verdict})

    def edit(fn, src=None):
        m = json.loads(json.dumps(src or base))
        fn(m)
        return m

    def resize(m, size):
        img = synth_image(size, BASE_INSERTS)
        m["image"]["size"] = size
        m["image"]["sha256"] = hashlib.sha256(img).hexdigest()
        m["ranges"] = [{"addr": "0x%08X" % board.app_base, "size": size}]

    case("ok", base)
    case("ok", edit(lambda m: m.update(format="odr-release/1")))
    case("ok", edit(lambda m: m["ranges"][0].update(addr=board.app_base)))
    case("ok", edit(lambda m: m.update(codec={})))
    case("ok", edit(lambda m: m["image"].update(size=str(n))))
    case("format", edit(lambda m: m.update(format="rfoundry-release/2")))
    case("board_unknown", edit(lambda m: m.update(board="nope")))
    case("board_other", edit(lambda m: m.update(board="md380")))
    case("size", edit(lambda m: m["image"].update(size=n + 1)))
    case("sha256", edit(lambda m: m["image"].update(sha256="0" * 64)))
    case("ranges_sum", edit(lambda m: m["ranges"][0].update(size=n - 1)))
    case("ranges_sum", edit(lambda m: m.update(ranges=[])))
    case("range_count", edit(lambda m: m.update(ranges=[{"addr": "0x%08X" % board.app_base, "size": n - 0x1000},
                                                        {"addr": "0x%08X" % (board.app_base + n), "size": 0x1000}])))
    case("app_base", edit(lambda m: m["ranges"][0].update(addr="0x%08X" % (board.app_base + 0x1000))))
    case("app_base", edit(lambda m: m["ranges"][0].update(addr="0x%08X" % (board.app_base - 0x1000))))
    big = board.flash_end - board.app_base + 0x1000
    case("outside", edit(lambda m: resize(m, big)), size=big)
    reach = 0xDC001
    case("codec", edit(lambda m: resize(m, reach)), size=reach)
    case("ok", edit(lambda m: (resize(m, reach), m["codec"].update(included=True))), size=reach)
    case("codec_profile", edit(lambda m: m["codec"].update(profile="dm32-046")))
    return cases


def board_cases(st):
    """stubtool.image_board_check(image, "dm32") for images with the RadioFoundry mark: null, or its message."""
    out = []
    mark = (0x100, b"RadioFoundry\0")
    for label, extra in (("DM-32UV", [(0x200, b"DM-32UV\0")]), ("DM-32", [(0x200, b"DM-32\0")]),
                         ("dm32", [(0x200, b"dm32\0")]), ("none", []),
                         ("no_nul", [(0x200, b"DM-32UVX")]),
                         ("dm1801pro", [(0x200, b"DM-1801 Pro\0")]),
                         ("two_others", [(0x200, b"RT10\0"), (0x280, b"DB25-D\0")]),
                         ("both", [(0x200, b"DM-32UV\0"), (0x280, b"RT10\0")])):
        inserts = [mark] + extra
        out.append({"label": label, "image": image_doc(0x1000, inserts),
                    "error": st.image_board_check(synth_image(0x1000, inserts), "dm32")})
    return out


def slot_cases(dc):
    """A synthetic DM-32 codec slot (slot_bytes over made-up code and tables at the 049 profile's run and table
    addresses, a synthetic codec map with two self references), padded with 0xFF to the slot's 96 KB as a read of the
    radio gives it, and mutations of it. For each, parse_slot()'s verdict. `tighter` marks a slot parse_slot accepts and
    dm32-flash refuses: "window" (c7000.js parseSlot's board-window check, which the Python lacks) or "firmware"
    (platform/hrc7000/codec_slot.h codec_slot_check, the radio's own boot check)."""
    real = next(p for p in dc.PROFILES.values() if p["board"] == "dm32" and p["tag"] == 49)
    clen, tlen = 0x400, 0x100
    run, tab_ram = real["code"][2], real["tables"][2]
    # the 049 entry points, but fec_init (+0x1BF8) brought inside the short synthetic code
    prof = dict(real, code=(real["code"][0], clen, run), tables=(real["tables"][0], tlen, tab_ram),
                entries=dict(real["entries"], fec_init=0x3F8))
    code = bytearray((i * 37 + 11) & 0xFF for i in range(clen))
    struct.pack_into("<2I", code, 0, *dc.CODEC_SIG)
    refs = [(0x40, run + 0x100), (0x84, run)]
    for off, v in refs:
        struct.pack_into("<I", code, off, v)
    code = bytes(code)
    tables = bytes((i * 53 + 7) & 0xFF for i in range(tlen))
    slot = dc.slot_bytes(prof, code, tables, dc.synthetic_map(prof, code, refs))
    room = dc.BOARDS["dm32"]["slot"][1] - dc.BOARDS["dm32"]["slot"][0]
    full = slot + b"\xff" * (room - len(slot))

    def w(s, i):
        return struct.unpack_from("<I", s, 4 * i)[0]

    def setw(s, i, v):
        s = bytearray(s)
        struct.pack_into("<I", s, 4 * i, v & 0xFFFFFFFF)
        return bytes(s)

    def fix_crc(s):
        code_off, code_len, tab_off, tab_len, rel_off, rel_n = w(s, 2), w(s, 3), w(s, 5), w(s, 6), w(s, 17), w(s, 18)
        c = zlib.crc32(s[tab_off:tab_off + tab_len], zlib.crc32(s[code_off:code_off + code_len]))
        c = zlib.crc32(s[rel_off:rel_off + 4 * rel_n], c)
        return setw(s, 16, c)

    def poke(s, off, v):
        s = bytearray(s)
        struct.pack_into("<I", s, off, v & 0xFFFFFFFF)
        return bytes(s)

    code_off, rel_off = w(full, 2), w(full, 17)
    run_lo, run_hi = dc.BOARDS["dm32"]["run"]
    tab_hi = dc.BOARDS["dm32"]["tables"][1]
    cases = [
        ("valid", full, None),
        ("valid_unpadded", slot, None),
        ("short", full[:127], None),
        ("magic", setw(full, 0, w(full, 0) ^ 1), None),
        ("version1", setw(full, 1, 1), None),
        ("version3", setw(full, 1, 3), None),
        ("code_off_in_header", setw(full, 2, 64), None),
        ("code_len_zero", setw(full, 3, 0), None),
        ("code_past_end", setw(full, 3, room - code_off + 4), None),
        ("tables_past_end", setw(setw(full, 5, room - 4), 6, 8), None),
        ("rel_count", setw(full, 18, dc.REL_MAX + 1), None),
        ("rel_misaligned", setw(full, 17, rel_off + 2), None),
        ("rel_past_end", setw(setw(full, 17, room - 4), 18, 2), None),
        ("crc", setw(full, 16, w(full, 16) ^ 1), None),
        ("code_byte", poke(full, code_off + 0x200, 0x12345678), None),
        ("sig0", fix_crc(poke(full, code_off, dc.CODEC_SIG[0] ^ 1)), None),
        ("sig1", fix_crc(poke(full, code_off + 4, dc.CODEC_SIG[1] ^ 1)), None),
        ("window_code", fix_crc(setw(full, 3, run_hi - run_lo + 4)), "window"),
        ("window_tables", setw(full, 7, tab_hi - 0x80), "window"),
        ("entry_odd", setw(full, 8, 1), "firmware"),
        ("entry_outside", setw(full, 14, clen), "firmware"),
        ("alignment", setw(full, 4, run + 1), "firmware"),
        ("rel_target", fix_crc(poke(full, code_off + 0x40, 0)), "firmware"),
        ("rel_signature", fix_crc(poke(full, rel_off, 4)), "firmware"),
    ]
    out = []
    for label, s, tighter in cases:
        r = dc.parse_slot(s)
        if r is not None:
            r = dict(r, relocations=list(r["relocations"]))
        out.append({"label": label, "hex": s.rstrip(b"\xff").hex() if len(s) == room else s.hex(),
                    "pad_to": room if len(s) == room else len(s), "tighter": tighter, "parse_slot": r})
    return out


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
