// The CPS writer's trace (stage 4 Task 6), from the web app's own writer against its own FakeCpsRadio (called by
// regen.mjs, written to traces/write-fakecps.json). For each case: the plan's runs, every request the web app sent
// (transport.js writeSector -> link.js cpsWriteParts, then verify, then finish -> cpsClose) with the fake's reply, and
// the sha256 of every touched 4 KB sector afterwards (the flash effect).
//
// The fake holds the same synthetic image as dm32-sim (xorshift32, seed 0x12345678, 0x20000 bytes at 0x700000), so the
// Rust writer can be run against the sim from the same start. crates/rf-tui/tests/write_sim.rs compares:
// - every X and C frame, byte for byte, for the cases whose runs are at most 255 bytes and hazard-free (the Rust
//   chunker then sends exactly the web app's frames);
// - the flash effect (each touched sector's sha256) for every case, including runs longer than 255 bytes, where the
//   Rust frames are 255-byte chunks and the web app's 1024.
// The verify reads differ by design (the web app reads each run, the Rust verify each whole sector), so only their
// position is compared: after the last X 3, before C 5.
//
// Deterministic: no clock, no randomness. Invented bytes only.
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const hex = (b) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
// bytes 0x10..0x3F: no byte starts a request the shim knows (R W X C D), and a step of one holds no hazard pair
const fill = (len, k) => Uint8Array.from({ length: len }, (_, i) => 0x10 + ((i + k) % 0x30));

export async function writeWriteTrace(load, outDir, commit, image) {
	const { FakeCpsRadio } = await load("codeplug/fakecps.js");
	const { CpsSerial } = await load("codeplug/transport.js");
	const BASE = 0x700000;
	const options = { board: "DM-32UV", base: BASE, end: 0xF00000, radioInfo: true };

	const cases = [
		{ name: "hotspot", desc: "the hotspot edit: 6 bytes at 0x37A1, one sector", frames_equal: true,
			runs: [[0x37A1, Uint8Array.from([0x75, 0x27, 0x43, 0x00, 0x75, 0x27])]] },
		{ name: "multi", desc: "four runs over three sectors, each at most 255 bytes", frames_equal: true,
			runs: [[0x37A1, fill(6, 1)], [0x3800, fill(40, 2)], [0x8010, fill(200, 3)], [0x9F00, fill(255, 4)]] },
		{ name: "long", desc: "runs over 255 bytes (600, a whole sector): frames differ, the flash effect is the same", frames_equal: false,
			runs: [[0x8000, fill(600, 5)], [0xA000, fill(4096, 6)]] },
	];

	const out = [];
	for (const c of cases) {
		const radio = new FakeCpsRadio({ ...options, image });
		const s = radio.stream();
		const exchanges = [];
		// the fake answers inside write(): what write() appended is the reply
		const rec = {
			get buf() { return s.buf; },
			set buf(v) { s.buf = v; },
			clear() { s.clear(); },
			take(n) { return s.take(n); },
			async write(d) {
				const before = s.buf.length;
				await s.write(d);
				exchanges.push({ tx: hex(d), rx: hex(s.buf.subarray(before)) });
			},
			async close() {},
		};
		const t = new CpsSerial(rec);
		t.base = BASE;
		const plan = [];
		for (const [a, d] of c.runs) {
			const sector = a - (a % 4096);
			if (plan.length && plan[plan.length - 1][0] === sector) plan[plan.length - 1][1].push([a, d]);
			else plan.push([sector, [[a, d]]]);
		}
		for (const [sector, runs] of plan) await t.writeSector(sector, runs);
		await t.verify(null, plan);
		await t.finish();
		const sectors = plan.map(([sector]) => [sector, createHash("sha256").update(radio.spi.subarray(BASE + sector, BASE + sector + 4096)).digest("hex")]);
		out.push({ name: c.name, desc: c.desc, frames_equal: c.frames_equal, runs: c.runs.map(([a, d]) => [a, hex(d)]), exchanges, sectors, commits: radio.commits, reloads: radio.reloads });
	}
	const trace = {
		webapp_commit: commit,
		fake: "FakeCpsRadio",
		writer: "CpsSerial.writeSector, verify, finish",
		options,
		image: { len: image.length, seed: 0x12345678, sha256: createHash("sha256").update(image).digest("hex") },
		cases: out,
	};
	mkdirSync(join(outDir, "traces"), { recursive: true });
	writeFileSync(join(outDir, "traces", "write-fakecps.json"), JSON.stringify(trace, null, 1) + "\n");
}
