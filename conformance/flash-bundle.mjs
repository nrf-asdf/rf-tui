// A synthetic web-flasher bundle built by the firmware tree's own backup.js (`makeBundle`, staged by flash-bundle.sh) and
// zip.js (Node's CompressionStream gives the deflate the browser would). Run: node flash-bundle.mjs JSDIR OUT.zip
// SYNTHETIC ONLY: patterned bytes, no chip UID (`radio.chip: null`, as c7000ui.js saveBundle writes), a fixed clock.
// crates/dm32-flash/tests/bundle.rs opens the result and checks it against the SHA-256s printed in flash-bundle.json.
import { writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";

const [jsDir, out] = process.argv.slice(2);

// backup.js stamps `created` and the zip's DOS times with `new Date()`: pin the clock so a rerun gives the same bytes.
const RealDate = Date;
const FIXED = RealDate.UTC(2026, 11, 2, 10, 30, 0);
globalThis.Date = class extends RealDate {
	constructor(...a) {
		super(...(a.length ? a : [FIXED]));
	}
	static now() {
		return FIXED;
	}
};

const { makeBundle, openBundle } = await import(pathToFileURL(`${jsDir}/flasher/backup.js`).href);

// Compressible, position-dependent bytes (never a real image).
const pattern = (n, seed) => Uint8Array.from({ length: n }, (_, i) => ((i >> 4) * 7 + seed) & 0xff);
const progmem = pattern(0x8000, 3);
const cal = pattern(0x1000, 0x5a);
const start = pattern(0x2000, 0x11);

const parts = [
	{ file: "program-memory.bin", what: "c7000-progmem", addr: 0x0300c000, data: progmem, complete: true },
	{ file: "original-channels.bin", what: "c7000-data-start", addr: 0, data: start, complete: true },
	{ file: "calibration.bin", what: "c7000-calibration", addr: 0x2000, data: cal, complete: true },
];
const meta = {
	radio: { board: "dm32uv", name: "Baofeng DM-32UV", model: "DM32UV", chip: null, jedec: "0xEF4018" },
	firmware_now: { kind: "rfoundry", git: "synthetic0", codec: "049", features: [] },
	contents: parts.map((p) => p.what).join("+"),
	notes: ["Synthetic test bundle: patterned bytes, no radio was read."],
};
const bytes = await makeBundle(meta, parts, { git: "web-synthetic", url: "https://flasher.invalid" });
// the tree's own reader must accept what its writer made
const back = await openBundle(bytes);
if (back.parts.size !== parts.length) throw new Error("openBundle disagrees with makeBundle");
writeFileSync(out, bytes);
const sha = (b) => createHash("sha256").update(b).digest("hex");
process.stdout.write(
	JSON.stringify({ zip_sha256: sha(bytes), parts: Object.fromEntries(parts.map((p) => [p.file, sha(p.data)])) }, null, 1) + "\n",
);
