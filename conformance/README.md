# Conformance traces

`traces/fakecps-dm32.json` is a recording of every byte the web app's own `FakeCpsRadio`
(`static/js/codeplug/fakecps.js`) exchanged under Node, at the commit pinned in `UPSTREAM.lock`.

- `dm32-sim` must reproduce each `rx` for its `tx` (`crates/dm32-sim/tests/conformance.rs`).
- Our clients must send exactly the recorded requests (`crates/dm32-proto/tests/conformance_client.rs`).

`traces/write-fakecps.json` (from `write-trace.mjs`) records the web app's own CPS writer (`CpsSerial.writeSector`,
`verify`, `finish`) against the same fake, for three plans: every request with its reply, and the sha256 of each
touched sector afterwards. `crates/rf-tui/tests/write_sim.rs` runs the Rust writer against the sim from the same
image and requires the same `X` and `C` frames byte for byte where every run is at most 255 bytes and hazard-free,
and the same sectors (the flash effect) for every plan, including runs over 255 bytes, which the Rust chunker sends
in 255-byte frames where the web app sends 1024. The verify reads differ by design (per run in the web app, per whole
sector here); only their place, after the last `X 3` and before `C 5`, is compared.

Never edit the trace by hand. If the sim disagrees, fix the sim; a deliberate divergence belongs only in
`SimConfig::firmware_dm32()`.

    conformance/regen.sh           # rewrite the trace (needs Node and the web app checkout)
    conformance/regen.sh --check   # fail if the committed trace differs

`DM32_WEBAPP_DIR` points at the checkout (default `~/Projects/github.com/donttellmeimcute/dm32-web-cps-flasher`),
which must be at the commit in `UPSTREAM.lock`.

## Codeplug corpus

`codeplug/` is a fake codeplug (callsign ZL0TST, invented IDs) built with the web app's own `model.js` /
`channelmodes.js` by `codeplug.mjs`: `corpus.bin` (0x120000 bytes), `corpus.json` (`decode` normalised to the Rust
serde shape, plus the image's sha256), `edits.json` (scripted edits with the byte patch the web app's `encode`
gives) and `csv/` (`exportAll`, BOM and CRLF, for stage 3a's CSV tests). `crates/dm32-codeplug/tests/conformance.rs`
holds the crate to all of it. `codeplug/model-cases.json` (from `model-cases.mjs`) holds 68 model scenarios: an input
image as a patch against `CodeplugImage.blank()`, a named edit and the bytes `encode` changed; `tests/model.rs` and
`tests/model_edit.rs` replay them. The edits from `kind_set_plain` on go through the web app's own editing API only
(`setKind`, `remove`, setting `.number`, `assignNumbers`): kinds set and cleared, records removed, records renumbered
with every reference following, and the stale-tag rules; `tests/model_edit.rs` performs each through the crate's
`Codeplug` editing methods. `codeplug/modes-corpus.{bin,json}` and `modes-edits.json` (from `modes-corpus.mjs`) are a second fake codeplug built
through the same model API with trunking systems (two T3 with FAKE keys, one P25 with every entry class, one of a type
the editor does not know), orphan entries, channels of every kind and the kinds' settings; the JSON is the decoded
model with no secret in it (bar the web test's own fake keys, in `nxdn_scrambler.keyed_patch`), and each edit carries the web app's byte patch (raw bytes, so a patch over a repacked
settings area carries the fake keys as `modes-corpus.bin` does). `tests/systems.rs` holds the crate to it.
`codeplug/validate-cases.json` (from `validate-cases.mjs`) holds 151 `validate()` cases: a base image (blank, a patch over it, or
either corpus), a list of ops in a small vocabulary that the generator and `tests/validate.rs` both interpret, the options, and
the web app's exact problem list (item normalised to the record's number, with its table position, and the English line the
Problems tab shows). Cases with no error also carry the image Save writes. FAKE keys only.
The modes corpus also holds the keyring (a FAKE key of every algorithm, trailing bytes, records the editor cannot
decode), two channels with DMR privacy and two channel records no bitmap bit claims (a deleted channel's Basic key,
an analog record that merely looks like one), the web app's own NXDN-scrambler test, and `withoutSecrets(corpus)` as a
patch; its `keyring` serialises redacted (slot, algorithm, id, flags; never a key), and a DMR Basic Privacy key
serialises as 0 on both sides. `tests/keyring.rs` and `tests/leak.rs` hold the crate to it.
The corpus's `csv/` holds all six files of `exportAll` (contacts, RX group lists, DTMF contacts, APRS, channels with
every kind's parameter columns, zones), and `corpus.json` the DTMF contacts and APRS configurations the model now
carries. `codeplug/csv-values.json` (from `csv-import-cases.mjs`) holds JS `Number()` on the strings a CSV cell may
hold, and csv.js `parse()` and `detect()` on texts that exercise the reader and the header map; `tests/csv.rs` and
`tests/csv_import.rs` hold `csv::js_number`, `csv::parse` and `csv::detect` to it. `codeplug/csv-import-cases.json`
(same generator) holds 66 import cases: a base (blank, corpus or modes corpus), the files given to the web app's
`importTable` (one file, its table named or detected) or `importAll`, and what it did: the result (counts, problems
with row, column, code, params and `skipped`, unknown headers) or `not_a_table`, the sha256 of each file `exportAll` writes for the model as the import left it, its `validate()` of the
model after the import, the bytes its `encode` then wrote (a patch over the base), and the sha256 of each file `exportAll`
writes for the image read back (with the text for most cases). They cover every table; good, unknown and ambiguous
references, `#n`, blank and duplicate Numbers, a removed record whose number a kept one takes,
zone and RX-list members that name no record (a base built here through the web app's own `encode`: the corpus
with zone member #500 and list member #900) through add, drop, renumber and a full export round trip, later imports
into the same model (`then`), unknown headers,
`;` and tab delimiters, BOM and none, quoting, every kind's columns, low-band FM, the web app's own tests
(tests/ysf-deviation, tests/low-band-fm, tests/fm-squelch, generator/nxdn-scrambler case 2) and each corpus's own
export imported back. `tests/csv_import.rs` replays them on the crate's model.
`codeplug/keyid-cases.json` (from `keyid-cases.mjs`) holds 13 key-ID changes driven through the web app's own editor:
`editor/modesview.js` `keyringPart` rendered with a stand-in `h` (no DOM), an ID typed into a key's field and its
`change` listener fired. Each case starts from the modes corpus, sets some channels' DMR privacy or adds a (fake) key,
and records the error the field showed (`editor.err.range`, `editor.problem.key_duplicate`), the keyring's algorithm
and ID, and every channel's privacy kind and key afterwards (a Basic Privacy key, a secret, as null).
`tests/sealed.rs` holds `Codeplug::set_key_id` to it.
`regen.sh --check` covers the trace, the corpus, the model cases, the modes corpus, the validate cases, the key-ID cases and the CSV
values.

## Local decode (real radio)

`codeplug/decode-local.sh IMAGE OUTDIR` runs the web app's `decode` and `exportAll` on any local image (same pinned
checkout and `?v=` stripping as `regen.sh`, shared in `lib.sh`) and writes `decoded.json` and the six CSVs to an
empty `OUTDIR` outside the repo. `crates/dm32-codeplug/tests/real_codeplug.rs` then holds the Rust crate to them
when `DM32_CODEPLUG_FILE` and `DM32_CODEPLUG_JS_DIR` are set. Failures name paths and offsets, never values.

## Upstream RadioFoundry codeplug oracle

`codeplug-upstream/` holds goldens written by **upstream** RadioFoundry's own codeplug editor: `site/static/js` and
`site/i18n/en.json` at UPSTREAM.lock's `[radiofoundry_site]` commit, staged from the local clone with `git archive`
(never its working tree; `require_pinned_upstream_site` and `stage_upstream_site` in `lib.sh`; `DM32_UPSTREAM_DIR`,
default `~/Projects/github.com/RadioFoundry/RadioFoundry`, whose HEAD may be anywhere as long as it holds the pin).
`upstream/regen.mjs` writes them:

- `corpus.bin`, `decode.json`, `csv-export/` (`upstream/corpus.mjs`): a fake codeplug built through upstream's model
  API with every upstream kind (1 T3, 2 P25, 3 P25T, 4 NXDN, 5 DMR AES-256), every system type (1, 3, 4, 5 and an
  unknown 9), per-system traffic keys, the kinds' radio-wide records, the general settings' keys and signaling
  records, and every channel, contact, list, zone, DTMF and APRS field upstream's CSV and validation touch; plus what
  the API cannot make (an unknown key, a live tag of kind 6, a fork keyring record, an old APRS record, a stale tag). A
  fixed point of upstream's `encode(decode())`. `decode.json` never holds a secret (traffic keys as slot, ID, flags).
- `encode-cases.json` (`upstream/encode-cases.mjs`): a base, ops (the vocabulary in `upstream/ops.mjs`, the fork's
  validate ops plus upstream's own), the bytes `encode` wrote or the error it threw, and the modes the written image
  reads back; `redact` is `withoutSecrets` of the corpus.
- `validate-cases.json` (`upstream/validate-cases.mjs`): `validate()`'s exact problem list with the English line,
  and the image Save writes when there is no error.
- `csv-import-cases.json` (`upstream/csv-import-cases.mjs`): `detect`, `parse` and import cases, recorded as the
  fork's are.
- `kvmerge-cases.json` (`upstream/kvmerge-cases.mjs`): `areaForWrite(file, radio, base)` (no forced keys, no stock
  path).

Some bases are the fork oracle's committed `codeplug/corpus.bin`, `modes-corpus.bin` and `csv/`: a fork image or
export as upstream's editor reads it.

    conformance/upstream/regen.sh           # rewrite codeplug-upstream/
    conformance/upstream/regen.sh --check   # fail if it differs (exit 3: no node or no clone holding the pin)

`crates/dm32-codeplug/tests/upstream_oracle.rs` runs `regen.sh --check` (skipping with a message on exit 3) and checks
every golden names the pin and `decode.json` the committed corpus.

## DMR ID database (format C)

The oracle is the RadioFoundry firmware tree at UPSTREAM.lock's `[radiofoundry]` commit (`DM32_FIRMWARE_DIR`,
default `~/Projects/github.com/donttellmeimcute/DM32-nxdn-p25/build/current`; `require_pinned_firmware` in
`lib.sh` checks the commit and that the two Python tools are unmodified):

- `iddb-js.sh --clean|--digest` stages the tree's `site/static/js` **from the pinned commit** (`git archive`, never
  the working tree; `stage_firmware_js`) and runs `iddb-js.mjs` on it: the web editor's `iddb.js` `clean` of each
  text, or the digest of its own encoder's pages (`write(..., { format: "C", fresh: true })`).
- `iddb-oracle.py TREE [--digest]` (`python3 -I`, the tools imported by path) runs `tools/iddb_write.py`
  (`encode_c`) and `tools/iddb_read.py` on a JSON record list: the blocks (hex, by image address), `clean` of each
  text and the records read back; `--digest` gives sha256s for sets too large to commit.
- `iddb-synthetic.py SET` makes the record sets: `synthetic` (5,000 records, skewed names and towns for one- and
  two-byte dictionary codes, unicode, duplicate and out-of-range IDs, gaps of one to four LEB128 bytes), `unicode`,
  `edges`, `dictmax` (a dictionary that stops at 16,512 entries) and `crossing` (dictionary strings past database
  offset 0x40000). The last two are mirrored by rule in the test; only digests are committed. SYNTHETIC ONLY: never
  RadioID data, which names real people.

Texts are cleaned as `iddb.js` does (the controller's ruling: ø → o, ß → ss, ł → l); `encode_c` is then given those
cleaned texts (its own `clean` leaves them unchanged), so its bytes are the reference. For `crossing` the reference
is `iddb.js`'s encoder, because `encode_c` writes a section that runs past offset 0x40000 linearly into image
0x90000.. instead of area 2.

    conformance/iddb-regen.sh           # rewrite crates/dm32-codeplug/tests/fixtures/iddb/
    conformance/iddb-regen.sh --check   # fail if the committed vectors differ (exit 3: no pinned tree/python3/node)

`crates/dm32-codeplug/tests/iddb.rs` holds `dm32_codeplug::iddb` to the vectors; `oracle_live_matches_vectors` runs
`iddb-regen.sh --check` and skips with a message on exit 3. `radioid_csv_matches_oracle` runs only with
`DM32_RADIOID_CSV` set to a RadioID `user.csv` kept outside the repo: it pipes the whole list to both oracles
(`iddb.js`'s encoder on the raw texts, `encode_c` on the cleaned ones), compares digests and prints counts only.

## LZ4 and CRC-32 (fast codeplug protocol)

The oracles are the same pinned firmware tree's own LZ4 codecs (cps-fast.md 5), staged **from the pinned commit**
(`git archive`) on every run of `lz4-oracle.sh MODE` (hex lines on stdin, one answer line each; exit 3 when the tree,
`cc` or `python3` isn't there or isn't pinned):

- `c-enc`, `c-dec`: the radio's `core/cps/cps_lz4.c`, compiled with `cc` and the driver `lz4-oracle.c`. `c-enc` gives
  `cps_lz4_encode`'s stream; `c-dec` feeds a stream to `cps_lz4_dec_feed` whole and in pieces of 1, 7 and 61 bytes and
  reports, for each, the first piece refused and `cps_lz4_dec_done`, plus the block when it decoded.
- `py-enc`, `py-dec`: `stub/stubtool.py`'s `lz4_encode` and `lz4_block` (those `tools/cps_fast.py` uses), through
  `lz4-oracle.py TREE` (`python3 -I`, stubtool imported by path).

`crates/dm32-proto/tests/lz4.rs` holds `dm32_proto::lz4` to them on synthetic blocks: `lz4_encode_radio` equals
`cps_lz4_encode` byte for byte; `Lz4Stream` refuses the same piece and gives the same verdict and block as the radio's
decoder on every stream of a corpus of valid, truncated, extended and corrupted streams; each side's encoder output
decodes with the other's decoder. Those tests skip with a message on exit 3; nothing is committed from them.

## Flash map, image, manifest and codec slot (stage 6)

`flash-regen.sh` stages the pinned firmware tree's `tools/` and `stub/` **from the pinned commit** (`git archive`) and
runs `flash-oracle.py` (`python3 -I`) over them, writing `crates/dm32-flash/tests/fixtures/flash.oracle.json`:

- `board`: the DM-32 board record (`tools/rfoundry/rfoundry/registry.json` through `boards.py`), `stubtool.py`'s
  program flash layout and other HR_C7000 boards, `hrc7000_codec.py`'s slot constants and windows;
- `manifest`: one case per rule of `manifest.py` `verify(m, image, board_id="dm32")` (the web flasher's
  `manifest.js` `verify` is its port) with its verdict, and `dev_build`, `for_dev_build` of the base image;
- `board_check`: `stubtool.py` `image_board_check(image, "dm32")` for images with and without the DM-32's names;
- `slot`: a synthetic DM-32 codec slot from `hrc7000_codec.slot_bytes` (made-up code and tables, a synthetic codec
  map) and mutations of it, each with `parse_slot`'s verdict; `tighter` marks the slots `parse_slot` accepts and
  dm32-flash refuses (the board windows of `c7000.js` `parseSlot`, the radio's own `codec_slot.h` boot check).

SYNTHETIC ONLY: images are given by a rule both sides share (`synth_image`) with their sha256, never as bytes from
a build; no codec from any firmware file.

    conformance/flash-regen.sh           # rewrite the vectors
    conformance/flash-regen.sh --check   # fail if they differ (exit 3: no pinned tree or python3)

`crates/dm32-flash/tests/image.rs` holds `dm32_flash::{map, image, slot}` to them; `oracle_live_matches_vectors`
runs `flash-regen.sh --check` and skips with a message on exit 3. `real_build_checks_and_names_its_git` reads the
tree's own DM-32 build in place (`build/dm32/rfoundry_dm32.bin` and its `version` stamp), when there is one, and
checks it passes `check_image` and that `git_of_image` finds the commit the Makefile stamped; nothing from it is
committed.

## Flash bundle fixture

`flash-bundle.mjs` (run by `flash-bundle.sh`) builds a synthetic web-flasher backup with the firmware tree's own
`site/static/js/flasher/backup.js` `makeBundle` (and its `zip.js`, whose deflate is Node's `CompressionStream`; no
browser workaround is needed) under a pinned clock: `crates/dm32-flash/tests/fixtures/web-bundle.zip` (deflate,
`radio.chip: null`, patterned bytes, no real radio) and `web-bundle.json` (the SHA-256 of the zip and of each part).
`crates/dm32-flash/tests/bundle.rs` opens it. `conformance/flash-bundle.sh` rewrites it, `--check` fails if the
committed pair differs; it exits 3 when the firmware tree or Node is absent or not at the pinned commit.
The other direction: `flash-bundle.sh` also has `crates/dm32-flash/examples/make_bundle.rs` write a bundle with
`write_bundle` and feeds it to the tree's own `openBundle` (`flash-bundle.mjs --open`); `rust-bundle.zip` is the bundle,
`rust-bundle.json` what `openBundle` read from it, and `tests/bundle.rs` holds our reader to that. `--check` covers both
pairs.

## The C7000 RAM stub (stage 6)

`flash-stub.sh` stages `stub/stubtool.py` from the pinned `[radiofoundry]` commit (`git archive`, never the working
tree) and runs `flash-stub.py` (`python3 -I`) on it. The script reads the `STUB UNIV` block (`STUB_UNIV_B64`,
`STUB_UNIV_SHA256`) as text with `ast.literal_eval`, so stubtool.py is never executed. It decodes the block the way
`_unpack` does (base64, then zlib), refuses the image unless its SHA-256 is the one stubtool.py states, and writes
`crates/dm32-flash/stub/c7000-stub.bin` (7,784 bytes, `eae5b986…aaee9`). The image is MIT (the tree's `REUSE.toml`
annotates `stub/*.bin`); `crates/dm32-flash/NOTICE` names its source.

    conformance/flash-stub.sh           # extract the stub again
    conformance/flash-stub.sh --check   # fail if the committed bin differs (exit 3: no pinned tree or python3)

`crates/dm32-flash/tests/stub_frames.rs` holds the bin to the hash (`embedded_stub_hashes_to_stubtool_sha256`, always
run). `stub_matches_pinned_stubtool` runs `flash-stub.sh --check` and skips with a message on exit 3. The same file's
`golden_frames_match_stublinktest_c` carries the golden `DL_STUB` frames of the tree's `tests/host/stubLinkTest.c`
(lines 134-146), copied in as hex.
