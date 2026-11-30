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
	const { p25Kind, p25TrunkKind, p25System } = await load("codeplug/mode_p25.js");
	const { t3Kind, t3System, netMax, siteMax } = await load("codeplug/mode_t3.js");
	const { KINDS, SYSTEM_TYPES } = await load("codeplug/modes.js");
	// the registry rows the Rust KindCodec must agree with
	const registry = Object.fromEntries(
		[["am", am], ["m17", m17], ["dstar", dstar], ["ysf", ysf], ["nxdn", nxdnKind], ["nxdn_s", nxdnScramblerKind], ["p25", p25Kind], ["p25t", p25TrunkKind], ["t3", t3Kind]].map(([name, m]) => {
			const row = KINDS.find((k) => k.module === m);
			return [name, {
				id: row.id, own_freqs: m.ownFreqs, default_tx: m.defaultTx, rx_key_only: !!m.rxKeyOnly,
				// the record fields the kind owns (JS names verbatim) and its no-fallback tag flag bit (0 = none)
				record_fields: m.recordFields, no_fallback: m.flags?.noFallback ?? 0,
				// kind 2's JS newParams omits des (absent = false); the Rust variant always has it
				new_params: mapKeys({ ...(name === "p25" ? { des: false } : {}), ...m.newParams() }, snake),
				new_params_encoded_hex: hex(m.encode(m.newParams())),
			}];
		}),
	);

	// the system type row the Rust SystemType must agree with, and its entry classes
	const sysRow = SYSTEM_TYPES.find((t) => t.module === p25System);
	const system_registry = {
		p25: {
			id: sysRow.id, id_len: p25System.idLen, default_tx: p25System.defaultTx,
			new_fields: mapKeys(p25System.newFields(), snake),
			new_fields_encoded_hex: hex(p25System.encode(p25System.newFields())),
			secret: p25System.secret != null, owned_keys: p25System.ownedKeys(1),
			classes: p25System.classes.map((c) => ({ cls: c.cls, name: c.name, group: !!c.group, control: !!c.control })),
		},
	};
	const t3Row = SYSTEM_TYPES.find((t) => t.module === t3System);
	system_registry.t3 = {
		id: t3Row.id, id_len: t3System.idLen, default_tx: t3System.defaultTx,
		new_fields: mapKeys(t3System.newFields(), snake),
		new_fields_encoded_hex: hex(t3System.encode(t3System.newFields())),
		secret: t3System.secret != null, owned_keys: t3System.ownedKeys(1),
		classes: t3System.classes.map((c) => ({ cls: c.cls, name: c.name, group: !!c.group, control: !!c.control })),
	};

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


	// --- P25 conventional (kind 2): the NAC rules, DES/AES bits. des is only present in the JS decode when set; the vectors always carry it ---
	const withDes = (d) => {
		// the coercion below is only faithful if the JS never emits des: false
		if (!(d.des === undefined || d.des === true)) throw new Error(`mode_p25.js decode gave des=${d.des}`);
		return { ...d, des: !!d.des };
	};
	const p25dec = (b) => withDes(p25Kind.decode(b));
	const nacs = [0x293, 0, 1, 0x7FF, 0xF7E, 0xF7F, 0xFFF, 0x1293];
	const p25P = [];
	for (const rx of nacs) for (const tx of nacs) p25P.push({ squelch: 0, rx_nac: rx, tx_nac: tx, aes: false, key_id: 0, des: false });
	for (const sq of [0, 1, 2, 255]) p25P.push({ squelch: sq, rx_nac: 0x293, tx_nac: 0x293, aes: false, key_id: 0, des: false });
	for (const [aes, des] of [[true, false], [false, true], [true, true]]) for (const k of [0, 1, 0x1234, 0xFFFF]) p25P.push({ squelch: 1, rx_nac: 0x123, tx_nac: 0x456, aes, key_id: k, des });
	p25P.push({ squelch: 0, rx_nac: 0x293, tx_nac: 0x293, aes: false, key_id: 0x55, des: false });
	const conv = (sq, rx, tx, flags, key) => Uint8Array.from([sq, rx & 255, rx >> 8, tx & 255, tx >> 8, flags, key & 255, key >> 8]);
	const convBlocks = [];
	for (const f of [0x8293, 0x9293, 0x8000, 0xFFFF, 0xA000, 0xC000, 0x8F7E, 0x8F7F, 0x0293, 0x8001, 0x8FFF, 0xE293])
		convBlocks.push(conv(0, f, 0x8456, 0, 0), conv(1, 0x8123, f, 0, 0));
	for (const fl of [0, 1, 2, 3, 4, 5, 6, 7, 0xFC, 0xFF]) convBlocks.push(conv(0x81, 0x8123, 0x8456, fl, 0xBEEF));
	convBlocks.push(conv(2, 0x8F7E, 0, 0, 0), conv(3, 0x8F7F, 0, 1, 7), Uint8Array.from([0x01, 0x23, 0x81, 0x56, 0x84, 0x03]));
	mod("p25", p25Kind, (p, prev) => p25Kind.encode(p, prev), p25dec, blocks([8, 9, 12], convBlocks), p25P, [0, 8]);

	// --- P25 trunked kind (3): block is 3 bytes when keyed, 1 otherwise ---
	const ptP = [];
	for (const follow of [false, true]) for (const [aes, des] of [[false, false], [true, false], [false, true], [true, true]]) for (const k of [0, 0x1234, 0xFFFF])
		ptP.push({ follow_all: follow, aes, des, key_id: k });
	const ptBlocks = [];
	for (const fl of [0, 1, 2, 3, 4, 5, 6, 7, 0xF8, 0xFF, 0x12]) ptBlocks.push(Uint8Array.from([fl]), Uint8Array.from([fl, 0x34, 0x12]), Uint8Array.from([fl, 0x34, 0x12, 0x99]), Uint8Array.from([fl, 0x34]));
	mod("p25t", p25TrunkKind, (p, prev) => p25TrunkKind.encode(p, prev), (b) => p25TrunkKind.decode(b), blocks([3, 4, 5], ptBlocks), ptP, [0, 1, 3]);

	// the stale-key clear: a prev whose first byte has the key bit (2) set, long enough to hold the key
	for (const p of ptP) for (const prev of [[0x02, 0x34, 0x12], [0x06, 0xAA, 0xBB, 0xCC], [0x03, 0x34], [0x04, 0x34, 0x12], [0x02], [0xFF, 0xFF, 0xFF, 0xFF, 0xFF]]) {
		const u = Uint8Array.from(prev);
		vectors.push({ kind: "p25t", op: "encode", input_hex: null, prev_hex: hex(u), decoded: p, encoded_hex: hex(p25TrunkKind.encode(mapKeys(p, camel), u)) });
	}

	// --- P25 radio-wide unit record (key 0x0A02) ---
	const p25S = p25Kind.settings;
	mod("p25_settings", p25S, (s, prev) => p25S.encode(s, prev), (b) => p25S.decode(b),
		blocks([30], [Uint8Array.from([0xFE, 0xFF, 0xFF, 0x00]), Uint8Array.from([0xFF, 0xFF, 0xFF, 0x00]), Uint8Array.from([0x01, 0, 0, 0]), Uint8Array.from([0xFE, 0xFF, 0xFF, 0x00, 0x77]), Uint8Array.from([0xFF, 0xFF, 0xFF, 0xFF])]),
		[0, 1, 9999999, 10000000, 0xFFFFFE, 0xFFFFFF, 0x12345678].map((unit_id) => ({ unit_id })), [0, 4]);

	// --- P25 trunked system (type 3): WACN/SYSID wildcards, CC NAC, flags, s8 roam ---
	const tsP = [];
	for (const wacn of [null, 0, 0xBEE00, 0xFFFFF, 0x123456]) for (const sysid of [null, 0, 0x123, 0xFFF, 0x1234]) tsP.push({ wacn, sysid, cc_nac: null, skip_enc: false, plan_only: false, no_reg: false, hold_s: 0, roam_dbm: 0 });
	for (const cc of [null, 0, 0x293, 0xF7E, 0xFFF, 0x1234]) tsP.push({ wacn: 1, sysid: 2, cc_nac: cc, skip_enc: true, plan_only: false, no_reg: false, hold_s: 5, roam_dbm: -90 });
	for (let m = 0; m < 8; m++) tsP.push({ wacn: 0xABCDE, sysid: 0x456, cc_nac: 0x293, skip_enc: !!(m & 1), plan_only: !!(m & 2), no_reg: !!(m & 4), hold_s: 255, roam_dbm: 127 });
	for (const r of [-128, -1, 0, 1, 127]) tsP.push({ wacn: 1, sysid: 1, cc_nac: null, skip_enc: false, plan_only: false, no_reg: false, hold_s: 0, roam_dbm: r });
	const tsB = [];
	const ts = (w, s, n, fl, h, r) => Uint8Array.from([w & 255, (w >> 8) & 255, w >> 16, s & 255, s >> 8, n & 255, n >> 8, fl, h, r]);
	for (const w of [0xFFFFFF, 0xFFFFF, 0x0FFFFF, 0xF00000, 0xABCDEF, 0]) tsB.push(ts(w, 0x0123, 0x8456, 0x05, 3, 0xA6));
	for (const s of [0xFFFF, 0x0FFF, 0xF000, 0x1234, 0]) tsB.push(ts(0x12345, s, 0x8456, 0x02, 0, 0x7F));
	for (const n of [0x8F7E, 0x8F7F, 0x8000, 0x0293, 0x9293, 0xFFFF, 0xA7E0, 0]) tsB.push(ts(0x12345, 0x123, n, 0xF8, 255, 0x80));
	for (const fl of [0, 1, 2, 4, 7, 8, 0xFF]) tsB.push(ts(0x1, 0x2, 0x8001, fl, 1, 1));
	mod("p25_system", p25System, (p, prev) => p25System.encode(p, prev), (b) => p25System.decode(b), blocks([9, 10, 11], tsB), tsP, [0, 10]);

	// --- P25 system entries: class 1 site, 0 control, 2 plan ---
	const cls = (c) => p25System.classes.find((x) => x.cls === c);
	const siteP = [];
	for (const rfss of [null, 0, 1, 254, 255]) for (const site of [null, 0, 7, 254, 255]) siteP.push({ rfss, site });
	mod("p25_site", cls(1), (e, body) => cls(1).encode(e, body), (b) => cls(1).decode(b),
		blocks([2, 3], [Uint8Array.from([0xFF, 0xFF]), Uint8Array.from([0xFF, 0x01]), Uint8Array.from([0x01, 0xFF]), Uint8Array.from([0xFE, 0xFE, 0x55]), Uint8Array.from([0xFF])]), siteP, [0, 2, 5]);
	const ctlP = [];
	for (const iden of [0, 1, 7, 15, 16, 255]) for (const chan_no of [0, 1, 0x123, 0xFFF, 0x1000, 0xFFFF]) ctlP.push({ iden, chan_no });
	mod("p25_control", cls(0), (e, body) => cls(0).encode(e, body), (b) => cls(0).decode(b),
		blocks([9, 10, 11, 12], [Uint8Array.from([0xFF, 0xFF]), Uint8Array.from([0x00, 0xF0]), Uint8Array.from([0xFF, 0x0F]), Uint8Array.from([0x34, 0x12, 1, 2, 3, 4, 5, 6, 7, 8, 9])]), ctlP, [0, 5, 10, 12]);
	const planP = [];
	for (const off of [0, 5000000, -5000000, 2147483647, -2147483648, -1]) planP.push({ base_hz: 851012500, spacing_hz: 12500, tx_offset_hz: off, bw_hz: 12500, tdma: false, slots: 2 });
	for (const slots of [0, 1, 2, 4, 8, 255]) planP.push({ base_hz: 762006250, spacing_hz: 6250, tx_offset_hz: -30000000, bw_hz: 6250, tdma: true, slots });
	for (const slots of [0, 4, 255]) planP.push({ base_hz: 1, spacing_hz: 2, tx_offset_hz: 3, bw_hz: 4, tdma: false, slots });
	planP.push({ base_hz: 4294967295, spacing_hz: 4294967295, tx_offset_hz: 0, bw_hz: 4294967295, tdma: true, slots: 3 });
	const plan = (b16, b17, off) => {
		const v = new Uint8Array(20);
		new DataView(v.buffer).setUint32(0, 851012500, true);
		new DataView(v.buffer).setUint32(4, 12500, true);
		new DataView(v.buffer).setInt32(8, off, true);
		new DataView(v.buffer).setUint32(12, 12500, true);
		v[16] = b16; v[17] = b17; v[18] = 0x5A; v[19] = 0xA5;
		return v;
	};
	const planBlocks = [];
	for (const b16 of [0, 1, 2, 3, 0xFF]) for (const b17 of [0, 1, 2, 4, 255]) planBlocks.push(plan(b16, b17, -5000000));
	for (const off of [0x7FFFFFFF, -0x80000000, -1, 0]) planBlocks.push(plan(1, 2, off));
	planBlocks.push(plan(1, 2, 5).subarray(0, 17), plan(1, 2, 5).subarray(0, 16), plan(1, 2, 5).subarray(0, 18));
	mod("p25_plan", cls(2), (e, body) => cls(2).encode(e, body), (b) => cls(2).decode(b), blocks([17, 18, 19, 20], planBlocks), planP, [0, 10, 18, 20]);

	// --- Tier III kind (1): no parameter block, encode is `prev ?? []` ---
	mod("t3", t3Kind, (p, prev) => t3Kind.encode(p, prev), (b) => t3Kind.decode(b), blocks([], []), [{}], [0, 5]);

	// --- Tier III system (type 1): the 39-byte block. Every key below is invented (fake) ---
	const t3Base = { ...mapKeys(t3System.newFields(), snake) };
	const t3Bool = ["all_calls", "emergency_any", "follow_all", "learn_system", "private_calls", "register_talkgroups", "accept_als", "accept_kill", "no_roaming", "accept_stun", "ip_gateway"];
	const t3P = [];
	const t3 = (o) => t3P.push({ ...t3Base, ...o });
	t3({});
	for (const model of [0, 1, 2, 3, 4, 5, 255]) for (const net of [0, 1, 511, 512, 65535]) t3({ model, net });
	for (const category of ["a", "b"]) for (const color_code of [0, 1, 15, 16, 31, 255]) t3({ category, color_code });
	for (const k of t3Bool) t3({ [k]: true }), t3({ [k]: false });
	t3(Object.fromEntries(t3Bool.map((k) => [k, true])));
	t3(Object.fromEntries(t3Bool.map((k) => [k, false])));
	for (const fallback_hold of [0, 1, 255]) t3({ fallback_hold });
	for (const plan_base_hz of [0, 1, 851012500, 4294967295]) for (const plan_split_hz of [0, 45000000, 4294967295]) t3({ plan_base_hz, plan_split_hz });
	for (const plan_first_lcn of [0, 1, 4094, 65535]) t3({ plan_first_lcn });
	for (const plan_sep of [0, 1, 2, 3, 4, 7, 8, 9, 15, 255]) t3({ plan_sep });
	for (const plan_tx_low of [false, true]) for (const plan_no_learn of [false, true]) t3({ plan_tx_low, plan_no_learn });
	for (const leave_dbm of [-128, -127, -1, 0, 1, 127]) t3({ leave_dbm });
	for (const power_save of [0, 1, 6, 7, 8, 9, 15, 255]) t3({ power_save });
	for (const n of [0, 1, 2, 7, 8, 9, 12]) t3({ sites: Array.from({ length: n }, (_, i) => 0x100 + 0x11 * i) });
	t3({ sites: [0, 65535, 1, 4095, 4096] });
	t3({ model: 3, net: 3, category: "b", color_code: 7, private_calls: false, accept_als: true, plan_base_hz: 450000000, plan_first_lcn: 1, plan_sep: 5, plan_tx_low: true, leave_dbm: -100, power_save: 3, sites: [1, 2, 3], fallback_hold: 30 });
	const t3b = (len, f) => Uint8Array.from({ length: len }, (_, i) => f(i));
	const t3Blocks = [];
	for (const cat of [0, 1, 2, 3, 0xFF]) t3Blocks.push(t3b(39, (i) => (i === 3 ? cat : 0x11 + i)));
	for (const n of [0, 1, 7, 8, 9, 16, 255]) t3Blocks.push(t3b(39, (i) => (i === 22 ? n : 0x40 + i)));
	for (const n of [3, 8]) t3Blocks.push(t3b(30, (i) => (i === 22 ? n : 0x40 + i)), t3b(24, (i) => (i === 22 ? n : 0x40 + i)));
	for (const ps of [0, 7, 8, 255]) t3Blocks.push(t3b(39, (i) => (i === 21 ? ps : 0)));
	for (const [lo, hi] of [[0x00, 0x00], [0xFF, 0xFF], [0xFD, 0x0F], [0x02, 0x00], [0x01, 0x80], [0x00, 0x10], [0x00, 0x08], [0x7E, 0x17]]) t3Blocks.push(t3b(39, (i) => (i === 5 ? lo : i === 6 ? hi : 0)));
	for (const b0 of [0, 1, 2, 3, 4, 0xFC, 0xFF]) for (const b15 of [0, 1, 2, 3, 4, 0xFC, 0xFF]) t3Blocks.push(t3b(39, (i) => (i === 0 ? b0 : i === 15 ? b15 : 0)));
	for (const b of [0, 1, 7, 8, 9, 0xFF, 0x80]) t3Blocks.push(t3b(39, (i) => (i === 14 || i === 4 ? b : i === 20 ? b ^ 0x80 : 0)));
	mod("t3_system", t3System, (p, prev) => t3System.encode(p, prev), (b) => t3System.decode(b), blocks([22, 23, 24, 38, 39, 40, 41, 50], t3Blocks), t3P, [0, 22, 38, 39, 46]);

	// netMax / siteMax and the identity text, per model
	for (const model of [0, 1, 2, 3, 4, 5, 255]) {
		const f = { ...t3System.newFields(), model, net: 3 };
		vectors.push({ kind: "t3_identity", op: "identity", input_hex: null, prev_hex: null, decoded: { model, net_max: netMax(model), site_max: siteMax(model), text_a: t3System.identity({ ...f, category: "a" }), text_b: t3System.identity({ ...f, category: "b" }) }, encoded_hex: null });
	}

	// --- Tier III entry class 0: the control channel's colour code ---
	const t3c0 = t3System.classes.find((c) => c.cls === 0);
	const t3cP = [null, 0, 1, 5, 15, 16, 17, 31, 254, 255].map((cc) => ({ cc }));
	mod("t3_channel", t3c0, (e, body) => t3c0.encode(e, body), (b) => t3c0.decode(b),
		blocks([10, 11, 12], [t3b(11, (i) => (i === 10 ? 0xFF : i)), t3b(11, (i) => (i === 10 ? 0xF3 : i)), t3b(11, (i) => (i === 10 ? 0x10 : i)), t3b(10, () => 0xFF), t3b(12, () => 0xFF)]), t3cP, [0, 5, 11, 14]);

	// --- Tier III secret (key 0x0300 + n): fake keys only (K = A5 5A pattern, PSN 0x123456) ---
	const fakeK = (seed) => Uint8Array.from({ length: 16 }, (_, i) => (i % 2 === 0 ? 0xA5 : 0x5A) ^ seed);
	const sec = t3System.secret;
	const secOut = (op, o) => vectors.push({ kind: "t3_secret", op, input_hex: null, prev_hex: null, decoded: null, encoded_hex: null, ...o });
	const withPsn = (k, psn, tail = []) => Uint8Array.from([...k, (psn >> 16) & 255, (psn >> 8) & 255, psn & 255, ...tail]);
	const secIn = [];
	for (let n = 0; n <= 24; n++) secIn.push(Uint8Array.from({ length: n }, (_, i) => (i % 2 === 0 ? 0xA5 : 0x5A)));
	secIn.push(withPsn(fakeK(0), 0x123456), withPsn(fakeK(0), 0), withPsn(fakeK(0), 0xFFFFFF), withPsn(fakeK(0), 1), withPsn(fakeK(0), 0x123456, [0xEE, 0xEE]), fakeK(0), withPsn(fakeK(0), 0x123456).subarray(0, 18));
	for (const b of secIn) {
		const d = sec.decode(b);
		secOut("decode", { input_hex: hex(b), decoded: d });
	}
	const keyTexts = [hex(fakeK(0)), hex(fakeK(0)).toLowerCase(), [...hex(fakeK(0))].map((c, i) => (i && i % 2 === 0 ? ":" + c : c)).join(""), hex(fakeK(1)).match(/../g).join("-"), hex(fakeK(2)).match(/../g).join(" ")];
	for (const key of keyTexts) for (const psn of [0, 1, 0x123456, 0xFFFFFF]) for (const prev of [...prevs(0), ...prevs(16), ...prevs(19)]) {
		secOut("encode", { prev_hex: hex(prev), decoded: { key, psn }, encoded_hex: hex(sec.encode({ key, psn }, prev)) });
	}
	const validCases = [
		...keyTexts.map((key) => ({ key, psn: 0 })),
		{ key: hex(fakeK(0)).slice(2), psn: 0 }, { key: hex(fakeK(0)) + "00", psn: 0 }, { key: "", psn: 0 }, { key: "zz".repeat(16), psn: 0 },
		{ key: hex(fakeK(0)), psn: 0xFFFFFF }, { key: hex(fakeK(0)), psn: 0x1000000 }, { key: hex(fakeK(0)), psn: -1 }, { key: hex(fakeK(0)), psn: 1.5 },
		{ key: hex(fakeK(0)).slice(0, 30) + " ", psn: 5 }, { key: " " + hex(fakeK(0)) + "\n", psn: 5 },
	];
	for (const c of validCases) secOut("valid", { decoded: c, valid: sec.valid(c) });

	const doc = { webapp_commit: commit, seed: SEED, registry, system_registry, count: vectors.length };
	mkdirSync(outDir, { recursive: true });
	const head = JSON.stringify(doc).slice(0, -1);
	const body = vectors.map((v) => JSON.stringify(v)).join(",\n");
	writeFileSync(join(outDir, "mode-vectors.json"), `${head},"vectors":[\n${body}\n]}\n`);
	return vectors.length;
}
