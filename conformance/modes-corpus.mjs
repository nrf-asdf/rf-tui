// The modes conformance corpus (codeplug/modes-corpus.{bin,json} and codeplug/modes-edits.json), built with the web
// app's own model (called by regen.mjs): trunking systems with their entries and secrets, orphan entries, channels of
// every kind (some with fallbacks) and the kinds' radio-wide settings.
//
// The model is built through model.js / channelmodes.js (decode a blank image, add systems and channels, encode), so
// the bytes are what the web app writes. What the model API cannot make (a system of a type the editor does not know,
// a T3 system's own records at 0x0800 / 0x0900 + n, orphan entries, junk after a system name's terminator) is put
// into the settings area afterwards, and the image is then passed through encode(decode()) once more: the corpus is a
// fixed point of the web app's own round trip.
//
// Secrets are FAKE, with distinctive patterns. modes-corpus.json is the decoded model with no secret in it (the shared
// normalize() never emits one). The byte patches in modes-edits.json are raw image bytes: where an edit repacks the
// settings area they carry the fake keys' bytes, as corpus.bin does.
//
// Deterministic: no clock, no randomness. Every call sign, ID and name is invented.
import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadNormalize } from "./codeplug.mjs";

const hex = (u) => Array.from(u, (x) => x.toString(16).padStart(2, "0")).join("");

// Contiguous differing bytes of b against a, as [offset, hex]
function runs(a, b) {
	const out = [];
	for (let i = 0; i < b.length;) {
		if (a[i] !== b[i]) {
			let j = i;
			while (j < b.length && a[j] !== b[j]) j++;
			out.push([i, hex(b.subarray(i, j))]);
			i = j;
		} else i++;
	}
	return out;
}

// The fake secrets: T3 K for system 1 (with a PSN) and system 2 (none), and the raw secret of the unknown-type system
export const FAKE_KEY_1 = "A55AA55AA55AA55AA55AA55AA55AA55A";
export const FAKE_KEY_2 = "5AA55AA55AA55AA55AA55AA55AA55AA5";
export const FAKE_RAW_SECRET = Uint8Array.of(0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C);
export const FAKE_PSN = 0x123456;

export async function writeModesCorpus(load, outDir, commit) {
	const { CodeplugImage, CODEPLUG_SPAN } = await load("codeplug/image.js");
	const { decode, encode, newChannel, newContact } = await load("codeplug/model.js");
	const { setKind, newSystem, identityKey } = await load("codeplug/channelmodes.js");
	const { decodeArea, dedupe, putArea } = await load("codeplug/kv.js");
	const normalize = await loadNormalize(load);

	// ---- build the model ----
	const m = decode(CodeplugImage.blank());
	Object.assign(m.general, { radioName: "ZL0MDS", dmrId: 9990101 });
	const tg = newContact({ number: 1, name: "TG Trunk", id: 1001, type: "group", timeslot: 0 });
	m.contacts.push(tg);

	// systems first: setKind() links a trunked channel to the first system of its type
	const sys = (number, type, name, f) => {
		const s = Object.assign(newSystem(m, type, name), { number }, f);
		m.systems.push(s);
		return s;
	};
	const ent = (cls, f) => ({ cls, group: 0xFF, control: false, flags: 0, raw: null, ...f });
	const t3a = sys(1, 1, "T3 Alpha", { ownId: 1234567, sharing: 2 });
	Object.assign(t3a.fields, { model: 1, net: 5, colorCode: 3, sites: [1, 2], learnSystem: true, planBaseHz: 450000000, leaveDbm: -100 });
	t3a.entries.push(
		ent(0, { control: true, chan: 1, rxHz: 451000000, txHz: 456000000, cc: null }),
		ent(0, { control: true, chan: 2, rxHz: 451012500, txHz: 456012500, cc: 5 }),
		ent(0, { control: false, chan: 3, rxHz: 451025000, txHz: 0, cc: null }),
	);
	t3a.secret = { key: FAKE_KEY_1, psn: FAKE_PSN };
	t3a.needsKey = true;
	const t3b = sys(2, 1, "T3 Bravo", { ownId: 7654321 });
	t3b.fields.category = "b";
	t3b.entries.push(ent(0, { control: true, chan: 7, rxHz: 452000000, txHz: 457000000, cc: null }));
	t3b.secret = { key: FAKE_KEY_2, psn: 0 };
	const p25 = sys(3, 3, "P25 Metro", { ownId: 0 });
	Object.assign(p25.fields, { wacn: 0xBEE00, sysid: 0x123, ccNac: 0x293, skipEnc: true, holdS: 5, roamDbm: -90 });
	p25.entries.push(
		ent(1, { group: 1, rfss: 1, site: 2 }),
		ent(0, { group: 1, control: true, chan: 0, rxHz: 851012500, txHz: 806012500, iden: 1, chanNo: 100 }),
		ent(2, { group: 1, baseHz: 851006250, spacingHz: 6250, txOffsetHz: -45000000, bwHz: 12500, tdma: false, slots: 2 }),
		ent(2, { group: 2, baseHz: 762006250, spacingHz: 12500, txOffsetHz: 30000000, bwHz: 6250, tdma: true, slots: 2 }),
	);
	p25.tx = true;

	const ch = (number, f) => {
		const c = newChannel({ number, ...f });
		m.channels.push(c);
		return c;
	};
	const fbA = ch(1, { name: "FB Analog", rxHz: 146520000, txHz: 146520000 });
	const fbB = ch(2, { name: "FB Second", rxHz: 146540000, txHz: 146540000 });
	const kinded = (number, name, kind, rx, f = {}) => {
		const c = ch(number, { name, mode: "dmr", rxHz: rx, txHz: rx, contact: tg });
		setKind(m, c, kind, "dmr");
		Object.assign(c, f);
		return c;
	};
	kinded(3, "T3 Chan", 1, 440000000, { fallback: fbA });
	kinded(4, "T3 NoFB", 1, 440000000, { noFallback: true });
	const p25c = kinded(5, "P25 Conv", 2, 441000000);
	Object.assign(p25c.params, { rxNac: 0x293, txNac: 0x293, squelch: 3 });
	const p25t = kinded(6, "P25T Chan", 3, 441100000, { fallback: fbB });
	p25t.params.followAll = true;
	kinded(7, "NXDN Chan", 4, 441200000);
	kinded(8, "AM Air", 5, 125000000);
	kinded(9, "YSF Chan", 6, 441300000, { fallback: 99 });	// a fallback to a channel the image does not hold
	kinded(10, "M17 Chan", 7, 441400000);
	kinded(11, "NXDN Scr", 8, 441500000);
	kinded(12, "DSTAR Chan", 9, 441600000);
	p25.fallback = fbB;
	t3a.fallback = fbA;
	t3b.fallback = 77;	// a number the image does not hold

	m.modeSettings[4] = { unitId: 4321 };
	m.modeSettings[6] = { src: "ZL0MDS", down: "DOWN1", up: "UP1" };
	m.modeSettings[7] = { src: "ZL0MDS" };

	// ---- encode, then the records the model cannot make ----
	const b = encode(m).bytes;
	const area = decodeArea(b);
	if (area.state !== "valid") throw new Error("expected a valid settings area");
	const entries = dedupe(area.entries);
	const at = (key) => entries.find((e) => e.key === key);
	{ // system 1's name: the terminator, then bytes putName would not write (kept while the name is unchanged)
		const v = at(0x0100).value;
		v[12 + 8] = 0x00;
		v.set([0x11, 0x22, 0x33], 12 + 9);
	}
	// bytes a re-encode would change, which a record left as it was keeps: system 2's power save 9 (reads 0), the cc
	// byte of system 1's second channel with its high nibble set (reads 5), and a slot count under P25 system 3's FDMA
	// plan row (reads 2)
	at(0x0101).value[28 + 21] = 9;
	// and bytes no field covers, which a re-encode over the record keeps: system 2's header flag bit 6, an options
	// bit the editor does not know, and two bytes past its 39-byte block
	{
		const e = at(0x0101);
		e.value[1] |= 0x40;
		e.value[28 + 6] |= 0x80;
		e.value = Uint8Array.from([...e.value, 0xC0, 0xDE]);
	}
	const fam = entries.filter((e) => e.key >= 0x0200 && e.key < 0x0300);
	const entryOf = (sysByte, pred) => fam.find((e) => e.value[0] === sysByte && pred(e.value)).value;
	entryOf(0, (v) => v[4] === 2)[4 + 10] = 0x35;
	entryOf(2, (v) => v[1] === 2 && v[2] === 1)[4 + 17] = 3;
	const sysHdr = (type, name, flags = 0x02) => {
		const v = new Uint8Array(28);
		v[0] = type; v[1] = flags; v[2] = 1; v[3] = 3;
		v.fill(0xFF, 12);
		for (let i = 0; i < name.length; i++) v[12 + i] = name.charCodeAt(i);
		return v;
	};
	const unknownSys = Uint8Array.from([...sysHdr(0x42, "Unknown Sys"), 0xDE, 0xAD, 0x01, 0x02]);
	const extra = [
		{ key: 0x0104, value: unknownSys },	// system 5: a type the editor does not know
		{ key: 0x0304, value: FAKE_RAW_SECRET },	// ... and its secret, kept raw
		{ key: 0x0801, value: Uint8Array.of(0x01, 0x02) },	// system 2's own T3 records
		{ key: 0x0901, value: Uint8Array.of(0x03, 0x04, 0x05) },
		{ key: 0x0800, value: Uint8Array.of(0x0A) },	// system 1's
		{ key: 0x02F0, value: Uint8Array.of(4, 0, 0xFF, 0, 0xEE, 0xEE) },	// an entry of system 5
		{ key: 0x02F1, value: Uint8Array.of(9, 0, 0xFF, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0) },	// orphan: no system 10
		{ key: 0x02F2, value: Uint8Array.of(0x20, 0x01) },	// orphan: too short for an entry
	];
	if (!putArea(b, [...entries, ...extra])) throw new Error("putArea refused");

	// one pass of the web app's own round trip settles the entry family; the result must then be a fixed point
	const corpus = encode(decode(new CodeplugImage(b.slice()))).bytes;
	if (corpus.length !== CODEPLUG_SPAN) throw new Error("corpus length");
	const again = encode(decode(new CodeplugImage(corpus.slice()))).bytes;
	if (runs(corpus, again).length) throw new Error("modes corpus is not a fixed point of encode(decode())");

	const cm = decode(new CodeplugImage(corpus.slice()));
	const want = { systems: 4, orphans: 2 };
	if (cm.systems.length !== want.systems || cm.orphanEntries.length !== want.orphans) throw new Error("corpus shape");
	const json = {
		webapp_commit: commit,
		corpus_sha256: createHash("sha256").update(corpus).digest("hex"),
		codeplug: normalize(cm, corpus),
		// channelmodes.js identityKey of each system (null: a type the editor does not know)
		identity_keys: cm.systems.map((s) => ({ number: s.number, key: identityKey(s) })),
	};
	const text = JSON.stringify(json, null, 1);
	for (const k of [FAKE_KEY_1, FAKE_KEY_2, hex(FAKE_RAW_SECRET).toUpperCase()]) {
		if (text.toUpperCase().includes(k)) throw new Error("a secret reached modes-corpus.json");
	}

	// ---- edits ----
	const sysOf = (mm, n) => mm.systems.find((s) => s.number === n);
	const EDITS = [
		{ name: "unedited", op: { type: "none" }, apply: () => {} },
		{ name: "delete T3 system 2 (its secret, entries and own records go too)", op: { type: "delete_system", number: 2 },
			apply: (mm) => { mm.systems = mm.systems.filter((s) => s.number !== 2); } },
		{ name: "delete T3 system 2 and add a fresh T3 system 2 (no secret: its record goes)",
			op: { type: "replace_system", number: 2, name: "T3 Fresh" },
			apply: (mm) => {
				mm.systems = mm.systems.filter((s) => s.number !== 2);
				mm.systems.push(Object.assign(newSystem(mm, 1, "T3 Fresh"), { number: 2 }));
			} },
		{ name: "delete unknown-type system 5", op: { type: "delete_system", number: 5 },
			apply: (mm) => { mm.systems = mm.systems.filter((s) => s.number !== 5); } },
		{ name: "rename P25 system 3", op: { type: "rename_system", number: 3, name: "P25 Renamed" },
			apply: (mm) => { sysOf(mm, 3).name = "P25 Renamed"; } },
		{ name: "rename unknown-type system 5 (kept as found)", op: { type: "rename_system", number: 5, name: "Unk Renamed" },
			apply: (mm) => { sysOf(mm, 5).name = "Unk Renamed"; } },
		{ name: "edit T3 system 1's first control channel (channel 3 and 4's stand-in follows)",
			op: { type: "set_entry_rx_hz", number: 1, index: 0, hz: 451500000 },
			apply: (mm) => { sysOf(mm, 1).entries[0].rxHz = 451500000; } },
		{ name: "edit P25 system 3's plan entry", op: { type: "set_p25_plan_spacing", number: 3, index: 2, hz: 12500 },
			apply: (mm) => { sysOf(mm, 3).entries[2].spacingHz = 12500; } },
		{ name: "add a site to P25 system 3", op: { type: "add_p25_site", number: 3, group: 2, rfss: 1, site: 3 },
			apply: (mm) => { sysOf(mm, 3).entries.push({ cls: 1, group: 2, control: false, flags: 0, rfss: 1, site: 3, raw: null }); } },
		{ name: "change T3 system 1's colour code and sites (its name bytes are kept)",
			op: { type: "set_t3_color_code_and_site", number: 1, color_code: 7, site: 3 },
			apply: (mm) => { const f = sysOf(mm, 1).fields; f.colorCode = 7; f.sites.push(3); } },
		{ name: "change T3 system 2's NET (the bytes no field covers are kept)", op: { type: "set_t3_net", number: 2, net: 3 },
			apply: (mm) => { sysOf(mm, 2).fields.net = 3; } },
		{ name: "rename T3 system 1 (its name bytes are rewritten)", op: { type: "rename_system", number: 1, name: "T3 Renamed" },
			apply: (mm) => { sysOf(mm, 1).name = "T3 Renamed"; } },
		{ name: "T3 system 2 transmit off, own ID and sharing changed", op: { type: "set_system_header", number: 2, tx: false, own_id: 42, sharing: 0 },
			apply: (mm) => { Object.assign(sysOf(mm, 2), { tx: false, ownId: 42, sharing: 0 }); } },
		{ name: "T3 system 1's secret PSN changed (the key kept)", op: { type: "set_secret_psn", number: 1, psn: 0x654321 },
			apply: (mm) => { sysOf(mm, 1).secret.psn = 0x654321; } },
		{ name: "T3 system 2's secret cleared", op: { type: "clear_secret", number: 2 },
			apply: (mm) => { sysOf(mm, 2).secret = null; } },
		{ name: "add T3 system 10 (the orphan entry naming system 10 is then its, and dropped)",
			op: { type: "add_t3_system", number: 10, name: "T3 Ten" },
			apply: (mm) => { mm.systems.push(Object.assign(newSystem(mm, 1, "T3 Ten"), { number: 10 })); } },
		{ name: "renumber T3 system 2 to 4 (its entries' system byte, its secret and header follow; its own records at 2 go)",
			op: { type: "renumber_system", number: 2, to: 4 },
			apply: (mm) => { sysOf(mm, 2).number = 4; } },
		{ name: "orphan entries dropped", op: { type: "clear_orphans" },
			apply: (mm) => { mm.orphanEntries = []; } },
		{ name: "kind settings: NXDN unit cleared (record deleted), P25 unit set (record added), M17 source changed",
			op: { type: "set_kind_settings", nxdn_unit_id: 0, p25_unit_id: 777, m17_src: "ZL0NEW" },
			apply: (mm) => { mm.modeSettings[4].unitId = 0; mm.modeSettings[2].unitId = 777; mm.modeSettings[7].src = "ZL0NEW"; } },
	];
	const edits = EDITS.map((e) => {
		const mm = decode(new CodeplugImage(corpus.slice()));
		e.apply(mm);
		const out = encode(mm).bytes;
		return { name: e.name, op: e.op, expect_patch: runs(corpus, out) };
	});

	writeFileSync(join(outDir, "modes-corpus.bin"), corpus);
	writeFileSync(join(outDir, "modes-corpus.json"), text + "\n");
	writeFileSync(join(outDir, "modes-edits.json"), JSON.stringify({ webapp_commit: commit, edits }, null, 1) + "\n");
	return { corpus, json, edits };
}
