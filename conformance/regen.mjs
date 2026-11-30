// Writes the conformance goldens from the web app's own modules, under <out dir>:
//   traces/fakecps-dm32.json   every byte exchanged with its FakeCpsRadio
//   traces/write-fakecps.json  the web app's CPS writer (writeSector, verify, finish) against the same fake, see
//                              write-trace.mjs
//   codeplug/                  the codeplug corpus (image, decoded JSON, edits, CSV exports), see codeplug.mjs, and
//                              model-cases.json (the model conformance cases), see model-cases.mjs
//                              and mode-vectors.json (the channel-kind codec vectors), see mode-vectors.mjs
//                              and modes-corpus.{bin,json} + modes-edits.json (systems, entries, secrets, kinds),
//                              see modes-corpus.mjs
//                              and validate-cases.json (validate() of the web app, with the ops that build each model),
//                              see validate-cases.mjs
//                              and csv-values.json + csv-import-cases.json (csv.js import), see csv-import-cases.mjs
//                              and keyid-cases.json (the editor's keyring key-ID change), see keyid-cases.mjs
//                              and plan-cases.json (the write planner: transport.js changes/writeRanges/keepIdentity),
//                              see plan-cases.mjs
//                              and kvmerge-cases.json (the settings-area merge: kv.js areaForWrite, files.js
//                              stockAesAreaForWrite), see kvmerge-cases.mjs
// usage: node regen.mjs <static/js dir, ?v= stripped> <out dir> <pinned web app commit>
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { join } from "node:path";

const [jsDir, outDir, commit] = process.argv.slice(2);
if (!jsDir || !outDir || !commit) {
	console.error("usage: node regen.mjs <js dir> <out dir> <pinned commit>");
	process.exit(2);
}
const load = (p) => import(pathToFileURL(join(jsDir, p)).href);
const { FakeCpsRadio } = await load("codeplug/fakecps.js");
const { frame } = await load("flasher/link.js");

// Port of dm32-sim's synthetic_image: xorshift32, each byte the low 8 bits after a step.
function syntheticImage(len, seed) {
	let x = seed >>> 0;
	const o = new Uint8Array(len);
	for (let i = 0; i < len; i++) {
		x = (x ^ (x << 13)) >>> 0;
		x = (x ^ (x >>> 17)) >>> 0;
		x = (x ^ (x << 5)) >>> 0;
		o[i] = x & 0xFF;
	}
	return o;
}

const LEN = 0x20000, SEED = 0x12345678;
const image = syntheticImage(LEN, SEED);
const options = { board: "DM-32UV", base: 0x700000, end: 0xF00000, radioInfo: true };
const radio = new FakeCpsRadio({ ...options, image });
const s = radio.stream();

const hex = (b) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
const le32 = (n) => [n & 0xFF, (n >>> 8) & 0xFF, (n >>> 16) & 0xFF, (n >>> 24) & 0xFF];
const le16 = (n) => [n & 0xFF, (n >>> 8) & 0xFF];
const R = (area, addr, len) => new Uint8Array([0x52, area, addr >>> 24, (addr >>> 16) & 0xFF, (addr >>> 8) & 0xFF, addr & 0xFF, len >> 8, len & 0xFF]);

const exchanges = [];
let seq = 0x41;
async function ex(name, tx) {
	s.clear();
	await s.write(tx);
	exchanges.push({ name, tx: hex(tx), rx: hex(s.take(1e6)) });
}
const dbg = (name, cmd, payload = []) => ex(name, frame(cmd, seq++, new Uint8Array(payload)));

await dbg("VERSION", 0x02);
await dbg("INFO_CHIP", 0x0B);
await dbg("STORAGE INFO", 0x0F, [0]);
await ex("R 9 area info", R(9, 0, 0x20));
await ex("R 1 first 4096 of the image", R(1, 0x700000, 4096));
await ex("R 1 across the end of the image into 0xFF", R(1, 0x700000 + 0x1FFF0, 32));
await ex("R 1 at 0xF00000 (the fake's end; reads are bounded only by its 16 MiB chip)", R(1, 0xF00000, 16));
await ex("R 2 refused", R(2, 0, 16));
await dbg("READ_MEM 0x03000000 unknown, status 1", 0x0C, [...le32(0x03000000), ...le16(16)]);
// carried over from the earlier ad-hoc fixture
await dbg("READ_MEM 0x03000000 len 4", 0x0C, [...le32(0x03000000), ...le16(4)]);
await dbg("STORAGE READ", 0x0F, [1, ...le32(0x70000), ...le16(4)]);
await dbg("STORAGE CLAIM refused", 0x0F, [2, 0x11]);
await dbg("unknown debug cmd 0x20", 0x20);
await ex("R 1 16 bytes at the image start", R(1, 0x700000, 16));
await ex("R 1 at 0x7FFFF0 len 32, past the image", R(1, 0x7FFFF0, 32));
await ex("R 1 len 0 refused", R(1, 0, 0));
await ex("R 1 at 0xFFFFF0 len 32 refused, runs past the chip", R(1, 0xFFFFF0, 32));
await ex("R 1 at 0xFFFFF0 len 16, the chip's last bytes", R(1, 0xFFFFF0, 16));
await ex("R 1 at 0xF00000 len 4", R(1, 0xF00000, 4));
await ex("C 5 refused", new Uint8Array([0x43, 0x05]));
await ex("PSEARCH refused", new TextEncoder().encode("PSEARCH"));

const trace = {
	webapp_commit: commit,
	fake: "FakeCpsRadio",
	options,
	image: { len: LEN, seed: SEED, sha256: createHash("sha256").update(image).digest("hex") },
	exchanges,
};
mkdirSync(join(outDir, "traces"), { recursive: true });
writeFileSync(join(outDir, "traces", "fakecps-dm32.json"), JSON.stringify(trace, null, 1) + "\n");

const { writeWriteTrace } = await import("./write-trace.mjs");
await writeWriteTrace(load, outDir, commit, image);

const { writeCorpus } = await import("./codeplug.mjs");
await writeCorpus(load, join(outDir, "codeplug"), commit);
const { writeModelCases } = await import("./model-cases.mjs");
await writeModelCases(load, join(outDir, "codeplug"), commit);
const { writeModeVectors } = await import("./mode-vectors.mjs");
await writeModeVectors(load, join(outDir, "codeplug"), commit);
const { writeModesCorpus } = await import("./modes-corpus.mjs");
await writeModesCorpus(load, join(outDir, "codeplug"), commit);
const { writeValidateCases } = await import("./validate-cases.mjs");
await writeValidateCases(load, join(outDir, "codeplug"), commit);
const { writeCsvCases } = await import("./csv-import-cases.mjs");
await writeCsvCases(load, join(outDir, "codeplug"), commit);
const { writeKeyIdCases } = await import("./keyid-cases.mjs");
await writeKeyIdCases(load, join(outDir, "codeplug"), commit);
const { writePlanCases } = await import("./plan-cases.mjs");
await writePlanCases(load, join(outDir, "codeplug"), commit);
const { writeKvMergeCases } = await import("./kvmerge-cases.mjs");
await writeKvMergeCases(load, join(outDir, "codeplug"), commit);
