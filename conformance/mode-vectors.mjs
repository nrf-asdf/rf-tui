// The channel-kind codec goldens (codeplug/mode-vectors.json): AM, M17, D-STAR, YSF, NXDN and the NXDN scrambler
// parameter blocks, and the radio-wide kind settings (keys 0x0A00 + id: NXDN 4, YSF 6, M17 7), run through the web
// app's own mode modules. Called by regen.mjs. Deterministic: the "random" blocks come from a seeded xorshift32
// (SEED, committed in the output too). Every call sign and number is invented.
//
// One vector per line, {op, kind, input_hex, prev_hex, decoded, encoded_hex}:
//   decode    input_hex -> decoded
//   reencode  decoded (decode of input_hex) encoded over prev_hex = input_hex -> encoded_hex
//   encode    decoded (hand-picked) encoded over prev_hex (null, short, or dirty with trailing bytes) -> encoded_hex
// encoded_hex is null where the module returns null (a settings record that deletes). Field names are the JS's,
// camelCase to snake_case (rxRan -> rx_ran, unitId -> unit_id); the Rust Params enum uses the same names.
import { writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";

export const SEED = 0x2F6E2B1D;

const hex = (u) => (u == null ? null : [...u].map((x) => x.toString(16).padStart(2, "0")).join(""));
const snake = (k) => k.replace(/[A-Z]/g, (c) => "_" + c.toLowerCase());
const camel = (k) => k.replace(/_([a-z])/g, (_, c) => c.toUpperCase());
const mapKeys = (o, f) => Object.fromEntries(Object.entries(o).map(([k, v]) => [f(k), v]));

function xorshift(seed) {
	let x = seed >>> 0;
	return () => {
		x = (x ^ (x << 13)) >>> 0;
		x = (x ^ (x >>> 17)) >>> 0;
		x = (x ^ (x << 5)) >>> 0;
		return x & 0xFF;
	};
}

const ascii = (s) => Uint8Array.from(s, (c) => c.charCodeAt(0));

// The byte patterns every kind is decoded over: lengths 0..=16 (plus `extra` lengths) of zeros, 0xFF, 0x80, counting,
// 0x55, 0xAA and three seeded random blocks, then the kind's own hand-made blocks.
function blocks(extraLens, handmade) {
	const next = xorshift(SEED);
	const out = [];
	const lens = [...Array(17).keys(), ...extraLens];
	for (const n of lens) {
		const fill = (f) => Uint8Array.from({ length: n }, (_, i) => f(i));
		out.push(fill(() => 0x00), fill(() => 0xFF), fill(() => 0x80), fill((i) => i + 1), fill(() => 0x55), fill(() => 0xAA));
		for (let r = 0; r < 3; r++) out.push(fill(() => next()));
	}
	return [...out, ...handmade];
}

// prev values an encode runs over: none, empty, short, exactly the block, longer with dirty trailing bytes
const prevs = (len) => [
	null,
	new Uint8Array(0),
	Uint8Array.from({ length: Math.max(0, len - 1) }, (_, i) => 0xC0 | i),
	Uint8Array.from({ length: len }, (_, i) => 0xA5 ^ i),
	Uint8Array.from({ length: len + 7 }, (_, i) => (i < len ? 0x3C ^ i : 0xD0 + i)),
];

export async function writeModeVectors(load, outDir, commit) {
	const am = (await load("codeplug/mode_am.js")).amKind;
	const m17 = (await load("codeplug/mode_m17.js")).m17Kind;
	const dstar = (await load("codeplug/mode_dstar.js")).dstarKind;
	const ysf = (await load("codeplug/mode_ysf.js")).ysfKind;
	const { nxdnKind, nxdnScramblerKind } = await load("codeplug/mode_nxdn.js");
	const { KINDS } = await load("codeplug/modes.js");
	// the registry rows the Rust KindCodec must agree with
	const registry = Object.fromEntries(
		[["am", am], ["m17", m17], ["dstar", dstar], ["ysf", ysf], ["nxdn", nxdnKind], ["nxdn_s", nxdnScramblerKind]].map(([name, m]) => {
			const row = KINDS.find((k) => k.module === m);
			return [name, {
				id: row.id, own_freqs: m.ownFreqs, default_tx: m.defaultTx,
				new_params: mapKeys(m.newParams(), snake),
				new_params_encoded_hex: hex(m.encode(m.newParams())),
			}];
		}),
	);

	const vectors = [];
	const mod = (name, m, encodeOf, decodeOf, blockSet, handParams, handPrevLens) => {
		const push = (v) => vectors.push({ kind: name, ...v });
		for (const b of blockSet) {
			const dec = decodeOf(b);
			push({ op: "decode", input_hex: hex(b), prev_hex: null, decoded: mapKeys(dec, snake), encoded_hex: null });
			push({ op: "reencode", input_hex: hex(b), prev_hex: hex(b), decoded: mapKeys(dec, snake), encoded_hex: hex(encodeOf(dec, b)) });
		}
		for (const p of handParams) {
			const jp = mapKeys(p, camel);
			const set = new Set();
			for (const len of handPrevLens) for (const prev of prevs(len)) {
				const key = hex(prev) ?? "null";
				if (set.has(key)) continue;
				set.add(key);
				push({ op: "encode", input_hex: null, prev_hex: hex(prev), decoded: p, encoded_hex: hex(encodeOf(jp, prev)) });
			}
		}
	};

	// --- AM: no parameter block ---
	mod("am", am, (p, prev) => am.encode(p, prev), (b) => am.decode(b), blocks([], []), [{}], [0, 5]);

	// --- M17 ---
	const m17dest = ["", "ALL", "w1aw", "W1AW-1234567890", "ab cd", "éx", "    ", "A/B.C-D", "lower case"];
	const m17p = [];
	for (const can of [0, 5, 15, 16, 255]) m17p.push({ can, dest: "ALL" });
	for (const dest of m17dest) m17p.push({ can: 3, dest });
	mod("m17", m17, (p, prev) => m17.encode(p, prev), (b) => m17.decode(b),
		blocks([24], [ascii("\x07W1AW-1   "), ascii("\x0fALL      \x00"), ascii("\x00        "), Uint8Array.from([0x23, 0x80, 0x41, 0x7F, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20])]),
		m17p, [0, 10]);

	// --- D-STAR ---
	const calls = (ur, rpt1, rpt2) => ascii(ur.padEnd(8) + rpt1.padEnd(8) + rpt2.padEnd(8));
	const dstarP = [];
	const urs = ["", "CQCQCQ", "U", "e", "I", "  cqcqcq  ", "ABCDEFGHIJ", "W1AW/P", "ÿx", "a\tb", "ßx"];
	const rpts = [["", ""], ["DB0ABC B", "DB0ABC G"], ["DB0ABC  B", "DB0ABC   G"], ["db0abc b", "w1aw g"], ["W1AW G", "W1AW   G"], ["W1AWXYZ G", "W1AWXY  G"], ["W1AW", ""], ["", "W1AW   G"], [" W1AW B ", "ABCDEF  Z"]];
	for (const ur of urs) dstarP.push({ ur, rpt1: "", rpt2: "" });
	// an empty URCALL with a route set still writes, over no prev (the empty-block rule needs every call empty)
	dstarP.push({ ur: "", rpt1: "W1AW   G", rpt2: "DB0ABC B" }, { ur: "", rpt1: "", rpt2: "X" }, { ur: "", rpt1: "X", rpt2: "" });
	for (const [rpt1, rpt2] of rpts) dstarP.push({ ur: "CQCQCQ", rpt1, rpt2 });
	mod("dstar", dstar, (p, prev) => dstar.encode(p, prev), (b) => dstar.decode(b),
		blocks([23, 24, 25, 32], [calls("CQCQCQ", "DB0ABC B", "DB0ABC G"), calls("", "", ""), calls("U", "x", "y"), Uint8Array.from([...calls("A", "B", "C")].map((x, i) => (i % 5 === 0 ? 0xE9 : x))), Uint8Array.from([0xA0, 0x41, 0x85, 0x20, 0x09, 0x0D, 0xA0, 0xA0])]),
		dstarP, [0, 24]);

	// --- YSF ---
	const ysfP = [];
	for (const dt of [0, 1, 2, 3, 7]) ysfP.push({ dt, narrow: dt % 2 === 0, rx_dgid: 0, tx_dgid: 0, dest: "ALL" });
	for (const rx of [0, 5, 127, 128, 200, 255]) for (const tx of [0, 5, 127, 128, 255]) ysfP.push({ dt: 2, narrow: false, rx_dgid: rx, tx_dgid: tx, dest: "" });
	for (const dest of ["ALL", "all", "W1AW", "ABCDEFGHIJKL", "é", "  X"]) ysfP.push({ dt: 1, narrow: true, rx_dgid: 9, tx_dgid: 9, dest });
	mod("ysf", ysf, (p, prev) => ysf.encode(p, prev), (b) => ysf.decode(b),
		blocks([13, 14, 24], [Uint8Array.from([0x05, 0x7F, 0x80, ...ascii("W1AW      ")]), Uint8Array.from([0x07, 0x80, 0xFF, ...ascii("ALL       ")]), Uint8Array.from([0xF9, 0x09, 0x89, 0x41, 0x7F, 0x80, 0x00])]),
		ysfP, [0, 13]);

	// --- NXDN, NXDN scrambler ---
	const nxP = [];
	for (const rate9600 of [true, false]) for (const squelch of [0, 1, 2, 255]) nxP.push({ rate9600, squelch, rx_ran: 0, tx_ran: 1, aes: false, key_id: 0 });
	for (const rx of [0, 1, 63, 64, 200]) for (const tx of [0, 1, 7, 63, 64, 255]) nxP.push({ rate9600: true, squelch: 0, rx_ran: rx, tx_ran: tx, aes: false, key_id: 0 });
	for (const k of [0, 1, 63, 64, 255]) nxP.push({ rate9600: false, squelch: 1, rx_ran: 5, tx_ran: 5, aes: true, key_id: k });
	nxP.push({ rate9600: true, squelch: 0, rx_ran: 2, tx_ran: 3, aes: false, key_id: 9 });
	const nxBlocks = (extra) => blocks(extra, [
		Uint8Array.from([0x00, 0x07, 0x00]), Uint8Array.from([0x04, 0x3F, 0xBF, 0x01, 0x7F]), Uint8Array.from([0x01, 0x05, 0x85, 0x00, 0xFF]),
		Uint8Array.from([0x05, 0x40, 0xC1, 0x01, 0x05]), Uint8Array.from([0x02, 0x01, 0x80, 0x02, 0x3F, 0x00]), Uint8Array.from([0x02, 0x01, 0x80, 0x02, 0x3F, 0x01]),
		Uint8Array.from([0x00, 0x00, 0x00, 0x02, 0x40, 0x00]), Uint8Array.from([0x00, 0x00, 0x00, 0x02, 0x00, 0x03, 0xFF]), Uint8Array.from([0x00, 0x00, 0x00, 0x02]),
	]);
	mod("nxdn", nxdnKind, (p, prev) => nxdnKind.encode(p, prev), (b) => nxdnKind.decode(b), nxBlocks([5, 6, 8]), nxP, [0, 5]);
	const nsP = [];
	for (const p of nxP) {
		const { aes, key_id, ...rest } = p;
		nsP.push({ ...rest, key_id: aes || key_id === 0 ? key_id : null });
	}
	nsP.push({ rate9600: true, squelch: 0, rx_ran: 0, tx_ran: 1, key_id: null });
	nsP.push({ rate9600: true, squelch: 0, rx_ran: 0, tx_ran: 1, key_id: 63 });
	nsP.push({ rate9600: true, squelch: 0, rx_ran: 0, tx_ran: 1, key_id: 64 });
	nsP.push({ rate9600: true, squelch: 0, rx_ran: 0, tx_ran: 1, key_id: 255 });
	mod("nxdn_s", nxdnScramblerKind, (p, prev) => nxdnScramblerKind.encode(p, prev), (b) => nxdnScramblerKind.decode(b), nxBlocks([5, 6, 8]), nsP, [0, 6]);

	// --- radio-wide kind settings ---
	const nxS = nxdnKind.settings, m17S = m17.settings, ysfS = ysf.settings;
	mod("nxdn_settings", nxS, (s, prev) => nxS.encode(s, prev), (b) => nxS.decode(b),
		blocks([30], [Uint8Array.from([0xEF, 0xFF]), Uint8Array.from([0xF0, 0xFF]), Uint8Array.from([0x01, 0x00]), Uint8Array.from([0x00, 0x00, 0x9A])]),
		[0, 1, 2, 4660, 65519, 65520, 65535].map((unit_id) => ({ unit_id })), [0, 2]);
	const m17Srcs = ["", "W1AW", "w1aw-7", "ABCDEFGHIJKL", "A B", "é"];
	mod("m17_settings", m17S, (s, prev) => m17S.encode(s, prev), (b) => m17S.decode(b),
		blocks([9, 10, 24], [ascii("W1AW-7   "), ascii("        ")]), m17Srcs.map((src) => ({ src })), [0, 9]);
	const ysfS3 = [["", "", ""], ["W1AW", "", ""], ["", "DOWN1", ""], ["", "", "UP"], ["w1aw", "Down", "up"], ["ABCDEFGHIJKL", "X", "é"]];
	mod("ysf_settings", ysfS, (s, prev) => ysfS.encode(s, prev), (b) => ysfS.decode(b),
		blocks([29, 30, 31, 40], [Uint8Array.from([...ascii("W1AW      "), ...ascii("DOWN      "), ...ascii("UP        ")]), Uint8Array.from({ length: 30 }, (_, i) => (i % 7 === 0 ? 0x01 : 0x41 + (i % 20)))]),
		ysfS3.map(([src, down, up]) => ({ src, down, up })), [0, 30]);

	const doc = { webapp_commit: commit, seed: SEED, registry, count: vectors.length };
	mkdirSync(outDir, { recursive: true });
	const head = JSON.stringify(doc).slice(0, -1);
	const body = vectors.map((v) => JSON.stringify(v)).join(",\n");
	writeFileSync(join(outDir, "mode-vectors.json"), `${head},"vectors":[\n${body}\n]}\n`);
	return vectors.length;
}
