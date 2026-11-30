// The codeplug conformance corpus, built with the web app's own model (called by regen.mjs).
//
// A realistic, entirely fake codeplug is built with model.js / channelmodes.js, encoded to corpus.bin, decoded back
// to corpus.json (normalised to the Rust serde shape), edited, and exported to CSV. Deterministic: no clock, no
// randomness. Every callsign, ID and name below is invented.
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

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

const KIND_NAMES = { 1: "t3", 2: "p25", 3: "p25_t", 4: "nxdn", 5: "am", 6: "ysf", 7: "m17", 8: "nxdn_s", 9: "dstar" };
const PRIV_NAMES = { 1: "aes", 2: "basic", 3: "enhanced", 4: "off", 5: "aes128" };
// The Rust KeyAlg serde names, by algorithm byte (channelmodes.js KEY_ALGS tokens)
const KEY_TOKENS = { 0x84: "p25", 0x81: "p25des", 3: "nxdn", 0x25: "dmr", 0x24: "dmr128", 0x21: "arc4", 1: "nxdn_scrambler" };

function tone(t) {
	if (!t) return "none";
	const m = /^D(\d{3})([NI])$/.exec(t);
	if (m) return { dcs: { code: parseInt(m[1], 8), inverted: m[2] === "I" } };
	return { ctcss: Math.round(parseFloat(t) * 10) };
}

// kind is the Rust model rule: a name only for a live, known kind; a live tag of an unknown kind is null (as in
// model.rs decode), the kind byte stays in the tag.
// The `normalize` writeCorpus uses, built from the web app's own modules; decode-local.mjs applies the same one.
export async function loadNormalize(load) {
	const { refNumber } = await load("codeplug/model.js");
	const { CONTACTS, CONTACT_SIZE } = await load("codeplug/records.js");
	const { typeRow } = await load("codeplug/modes.js");
	const snake = (k) => k.replace(/[A-Z]/g, (c) => "_" + c.toLowerCase());
	const snakeKeys = (o) => Object.fromEntries(Object.entries(o).map(([k, v]) => [snake(k), v]));
	// The Rust SysFields / EntryFields serde tags, by system type and entry class
	const TYPE_NAMES = { 1: "t3", 3: "p25" };
	const CLASS_NAMES = { 1: { 0: "t3_channel" }, 3: { 0: "p25_control", 1: "p25_site", 2: "p25_plan" } };
	const ENTRY_KEYS = new Set(["cls", "group", "control", "flags", "chan", "rxHz", "txHz", "raw"]);
	// A reference to a channel: null, the channel (resolved, its check matched) or a number as read
	const fallback = (x) => (x == null ? null : typeof x === "number" ? { number: x } : { channel: x.number });
	const entry = (s) => (e) => {
		const known = typeRow(s.type)?.module.classes.some((c) => c.cls === e.cls);
		const rest = Object.fromEntries(Object.entries(e).filter(([k]) => !ENTRY_KEYS.has(k)));
		return {
			cls: e.cls, group: e.group, control: e.control, flags: e.flags,
			freq: e.cls === 0 ? { chan: e.chan, rx_hz: e.rxHz, tx_hz: e.txHz } : null,
			fields: known ? { entry: CLASS_NAMES[s.type][e.cls], ...snakeKeys(rest) } : null,
		};
	};
	// A system: never its secret (8; the Rust model keeps it out of serde) nor its raw bytes
	const system = (s) => ({
		number: s.number, type_id: s.type, flags: s.flagsRaw, sharing: s.sharing, own_id: s.ownId, name: s.name,
		fallback: fallback(s.fallback),
		fields: s.fields == null ? null : { system: TYPE_NAMES[s.type], ...snakeKeys(s.fields) },
		entries: s.entries.map(entry(s)),
	});
	// The model as the Rust crate's serde output spells it. kv, base, the raw tag and every secret are not part of it.
	return function normalize(mm, bytes) {
		const num = (x) => refNumber(x);
		const channel = (c) => {
			const dmr = c.mode === "dmr";
			const pr = dmr ? c.dmrPrivacy ?? (c.dmrAesKid ? 1 : 0) : 0;
			return {
				number: c.number, name: c.name, rx_hz: c.rxHz, tx_hz: c.txHz, dmr, power: c.power, tot_15s: c.tot / 15,
				rx_tone: tone(c.rxTone), tx_tone: tone(c.txTone), color_code: c.colorCode, ts2: c.timeslot === 2,
				rx_list: num(c.rxList), tx_contact: num(c.contact), aprs: num(c.aprs), squelch: c.squelch,
				flags: {
					no_beep: c.noBeep, no_eco: c.noEco, use_location: c.useLocation, dmo: c.dmo, sfr: c.sfr, roam: c.roam,
					vox: c.vox, zone_skip: c.zoneSkip, all_skip: c.allSkip, rx_only: c.rxOnly, wide_25k: c.bw === 25,
					tone_burst: c.toneBurst, accept_bad_crc: c.acceptBadCrc, talker_alias_ts1: c.aliasTs1,
					talker_alias_ts2: c.aliasTs2, sfr_a: c.sfrA, sfr_b: c.sfrB,
				},
				lat: c.lat, lon: c.lon, dmr_id_override: c.dmrId || null,
				// a Basic Privacy key is a secret: the Rust model never serialises it (key 0), and neither does this
				privacy: pr ? { kind: PRIV_NAMES[pr], key: pr === 2 ? 0 : c.dmrPrivacyKey ?? c.dmrAesKid ?? 0 } : null,
				kind: c.kind ? KIND_NAMES[c.kind] ?? null : null,
			};
		};
		const g = mm.general;
		return {
			general: {
				callsign: g.radioName, dmr_id: g.dmrId || null, group_hang: g.groupHang, private_hang: g.privateHang,
				boot_line1: g.bootLine1, boot_line2: g.bootLine2,
			},
			channels: mm.channels.map(channel),
			zones: mm.zones.map((z) => ({ slot: z.slot, name: z.name, channels: z.channels.map(num) })),
			contacts: mm.contacts.map((c) => {
				const o = CONTACTS + (c.number - 1) * CONTACT_SIZE;
				return {
					number: c.number, name: c.name, id: c.id, call: c.type, ts: c.timeslot || null,
					raw_ring: [bytes[o + 0x15], bytes[o + 0x16]],
				};
			}),
			rx_lists: mm.rxLists.map((l) => ({ number: l.number, name: l.name, members: l.contacts.map(num) })),
			dtmf_contacts: mm.dtmfContacts.map((d) => ({ number: d.number, name: d.name, code: d.code })),
			aprs: mm.aprs.map((a) => ({
				number: a.number, name: a.name, ssid: a.ssid, lat: a.lat, lon: a.lon, path1: a.path1, path2: a.path2,
				sym_table: a.symTable, sym_code: a.symCode, comment: a.comment, tx_hz: a.txHz, baud300: a.baud300,
				use_fixed: a.useFixed, qsy: a.qsy, silent: a.silent, ambiguity: a.ambiguity,
			})),
			systems: mm.systems.map(system),
			orphan_entries: mm.orphanEntries.map((v) => [...v]),
			// the keyring REDACTED: slot, algorithm, id and flags; never the key (the Rust Key serialises no bytes)
			keyring: { keys: (mm.keyring ?? []).map((k) => ({ slot: k.slot ?? null, alg: KEY_TOKENS[k.alg], id: k.id, flags: k.flags ?? 0 })) },
			kind_settings: {
				p25: snakeKeys(mm.modeSettings[2]), nxdn: snakeKeys(mm.modeSettings[4]),
				ysf: snakeKeys(mm.modeSettings[6]), m17: snakeKeys(mm.modeSettings[7]),
			},
		};
	};
}

export async function writeCorpus(load, outDir, commit) {
	const { CodeplugImage, CODEPLUG_SPAN } = await load("codeplug/image.js");
	const { decode, encode, newChannel, newContact, remove, refNumber } = await load("codeplug/model.js");
	const { setKind } = await load("codeplug/channelmodes.js");
	const { exportAll } = await load("codeplug/csv.js");
	const { putName } = await load("codeplug/fields.js");
	const { channelAddr, CONTACTS, CONTACT_SIZE } = await load("codeplug/records.js");
	const normalize = await loadNormalize(load);
	const { decodeArea, dedupe, putArea } = await load("codeplug/kv.js");
	const { encodeTag } = await load("codeplug/channelmodes.js");
	const { nameCheck } = await load("codeplug/modebytes.js");
	const { APRS_BASE, APRS_SIZE } = await load("codeplug/records.js");

	// ---- build the model ----
	const m = decode(CodeplugImage.blank());
	Object.assign(m.general, {
		radioName: "ZL0TST", dmrId: 9990001, groupHang: 5, privateHang: 6,
		bootLine1: "ZL0TST TEST", bootLine2: "FAKE CODEPLUG",
	});

	const contact = (number, name, id, type, timeslot) => {
		const c = newContact({ number, name, id, type, timeslot });
		m.contacts.push(c);
		return c;
	};
	const tg91 = contact(1, "TG91 World", 91, "group", 0);
	const tg9 = contact(2, "TG9 Local", 9, "group", 1);	// timeslot override
	const priv = contact(3, "Test Private", 9990002, "private", 0);
	const all = contact(4, "All Call", 0, "all", 0);
	const tg2 = contact(5, "TG530 NZ", 530, "group", 2);	// timeslot override
	const tg3 = contact(6, "TG5300", 5300, "group", 0);

	const list = (number, name, contacts) => {
		const l = { number, name, contacts };
		m.rxLists.push(l);
		return l;
	};
	const rx1 = list(1, "Local Net", [tg9, tg2, tg3]);
	const rx2 = list(2, "World", [tg91, tg2]);

	// APRS configurations
	const aprs = (number, name) => {
		const a = {
			number, name, ssid: 7, lat: 0, lon: 0, path1: "WIDE1-1", path2: "", symTable: "/", symCode: ">", comment: "fake",
			txHz: 144390000, baud300: false, useFixed: false, qsy: false, silent: false, ambiguity: 0,
		};
		m.aprs.push(a);
		return a;
	};
	const aprs1 = aprs(1, "APRS One");
	const aprs3 = aprs(3, "APRS Three");	// slot 2 stays empty
	const aprs4 = aprs(4, "APRS Old");	// rewritten below in the old (0x4152) layout

	const ch = (number, f) => {
		const c = newChannel({ number, ...f });
		m.channels.push(c);
		return c;
	};
	const fm = (n, name, rx, tx, f = {}) => ch(n, { name, rxHz: rx, txHz: tx, ...f });
	// 12 channels of the brief
	fm(1, "Simplex 1", 146520000, 146520000, { aprs: aprs1 });
	fm(2, "CTCSS Rpt", 147000000, 147600000, { rxTone: "88.5", txTone: "88.5", power: 2 });
	fm(3, "DCS Normal", 147025000, 147625000, { rxTone: "D023N", txTone: "D023N" });
	fm(4, "DCS Inverted", 147050000, 147650000, { rxTone: "D023I", txTone: "D023I" });
	fm(5, "Wide 25k", 146550000, 146550000, { bw: 25 });
	fm(6, "RX Only", 162550000, 162550000, { rxOnly: true, bw: 25 });
	ch(7, { name: "DMR TS1", mode: "dmr", rxHz: 438100000, txHz: 431500000, timeslot: 1, colorCode: 1, contact: tg91, rxList: rx2, dmrId: 0 });
	ch(8, { name: "DMR TS2", mode: "dmr", rxHz: 438200000, txHz: 431600000, timeslot: 2, colorCode: 3, contact: priv, rxList: rx1, dmrId: 9990003 });
	fm(200, "Bank One", 145500000, 145500000);	// bank 1 (numbers 129..256)
	fm(9, "Café 1", 145600000, 145600000);	// Latin-1
	fm(10, "SIXTEENCHARNAME!", 145700000, 145700000);	// 16 characters
	fm(11, "Pos Skip", 145800000, 145800000, { lat: 12.3456, lon: 65.4321, allSkip: true, zoneSkip: true, vox: true, squelch: 5, tot: 60 });
	// filler to give the 20-channel zone something to hold
	for (let i = 0; i < 5; i++) fm(12 + i, `Fill ${12 + i}`, 144000000 + i * 25000, 144000000 + i * 25000);
	// APRS references: slot 3, a dangling empty slot 2 (a number only, "#2" in the CSV) and an old-magic slot 4
	fm(27, "APRS Slot 3", 144800000, 144800000, { aprs: aprs3 });
	fm(28, "APRS Empty 2", 144810000, 144810000, { aprs: 2 });
	fm(29, "APRS Old Magic", 144820000, 144820000, { aprs: aprs4 });
	// 3 tagged channels, the kind set through channelmodes.js so the tag bytes are real
	const tagged = (n, name, kind, rx) => {
		const c = ch(n, { name, mode: "dmr", rxHz: rx, txHz: rx, rxOnly: true });
		setKind(m, c, kind, "dmr");
		return c;
	};
	tagged(20, "NXDN Live", 4, 440000000);
	tagged(21, "YSF Old", 6, 440100000);	// renamed in the image below: a stale tag
	tagged(22, "AM Live", 5, 125000000);
	// kinds whose RX Only and TX columns come from the tag's TX flag: one transmitting, one not
	const tx = (n, name, kind, rx) => {
		const c = ch(n, { name, mode: "dmr", rxHz: rx, txHz: rx });
		setKind(m, c, kind, "dmr");
		return c;
	};
	tagged(23, "NXDN Scr RX", 8, 440200000);
	tx(24, "NXDN Scr TX", 8, 440300000);
	tx(25, "YSF Tx", 6, 440400000);
	tagged(26, "YSF Rx", 6, 440500000);

	const chans = (...ns) => ns.map((n) => m.channels.find((c) => c.number === n));
	m.zones.push({ name: "Local FM", channels: chans(1, 2, 3, 4, 5, 6), slot: 0 });
	m.zones.push({ name: "Digital", channels: chans(7, 8, 20, 21, 22), slot: 1 });
	m.zones.push({
		name: "Everything", slot: 2,
		channels: chans(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 200, 20, 21, 22),
	});

	// a live tag of a kind the model does not know (12): the Rust model has kind null and keeps the tag
	const unk = ch(30, { name: "Unknown Kind 12", mode: "dmr", rxHz: 440600000, txHz: 440600000, rxOnly: true });

	// ---- encode, add the unknown settings key, make the YSF tag stale ----
	const img0 = encode(m);
	const b = img0.bytes;
	const area = decodeArea(b);
	if (area.state !== "valid") throw new Error("expected a valid settings area after tagging");
	const unkTag = encodeTag({ kind: 12, system: 0xFF, check: nameCheck("Unknown Kind 12"), flags: 0x01, fbChan: 0, fbCheck: 0, params: Uint8Array.of(1, 2) });
	const entries = [...dedupe(area.entries), { key: 0x7777, value: Uint8Array.of(1, 2, 3) }, { key: 0x0400 + unk.number - 1, value: unkTag }];
	if (!putArea(b, entries)) throw new Error("putArea refused");
	{ // APRS slot 4 in the old layout: magic 0x4152, ambiguity in bits 4..6 of the flags byte
		const r = b.subarray(APRS_BASE + 3 * APRS_SIZE, APRS_BASE + 4 * APRS_SIZE);
		r[0x3D] = (2 << 4) | 0x01; r[0x3E] = 0x52; r[0x3F] = 0x41;
	}
	putName(b, channelAddr(21), 16, "YSF New");	// the tag still checks "YSF Old"

	// the corpus must be a fixed point of the web app's own round trip
	const corpus = b;
	if (corpus.length !== CODEPLUG_SPAN) throw new Error("corpus length");
	const again = encode(decode(new CodeplugImage(corpus.slice()))).bytes;
	if (runs(corpus, again).length) throw new Error("corpus is not a fixed point of encode(decode())");

	// ---- corpus.json ----
	const cm = decode(new CodeplugImage(corpus.slice()));
	const json = {
		webapp_commit: commit,
		corpus_sha256: createHash("sha256").update(corpus).digest("hex"),
		codeplug: normalize(cm, corpus),
	};

	// ---- edits ----
	const chanOf = (mm, n) => mm.channels.find((c) => c.number === n);
	const EDITS = [
		{ name: "rename channel 5", op: { type: "rename_channel", number: 5, name: "Renamed 5" },
			apply: (mm) => { chanOf(mm, 5).name = "Renamed 5"; } },
		{ name: "change channel 3 rx frequency", op: { type: "set_rx_hz", number: 3, hz: 147075000 },
			apply: (mm) => { chanOf(mm, 3).rxHz = 147075000; } },
		{ name: "toggle channel 7 time slot", op: { type: "toggle_ts", number: 7 },
			apply: (mm) => { const c = chanOf(mm, 7); c.timeslot = c.timeslot === 1 ? 2 : 1; } },
		{ name: "delete contact 2", op: { type: "delete_contact", number: 2 },
			apply: (mm) => remove(mm, "contacts", [mm.contacts.find((c) => c.number === 2)]) },
		{ name: "delete contact 1 (TX contact of channel 7, member of RX list 2)", op: { type: "delete_contact", number: 1 },
			apply: (mm) => remove(mm, "contacts", [mm.contacts.find((c) => c.number === 1)]) },
		{ name: "add channel 300", op: { type: "add_channel", number: 300, name: "New 300", rx_hz: 146580000, tx_hz: 146580000 },
			apply: (mm) => { mm.channels.push(newChannel({ number: 300, name: "New 300", rxHz: 146580000, txHz: 146580000 })); } },
		{ name: "rename tagged channel 20", op: { type: "rename_channel", number: 20, name: "NXDN Renamed" },
			apply: (mm) => { chanOf(mm, 20).name = "NXDN Renamed"; } },
		{ name: "rename stale-tagged channel 21", op: { type: "rename_channel", number: 21, name: "YSF Old" },
			apply: (mm) => { chanOf(mm, 21).name = "YSF Old"; } },
	];
	const edits = EDITS.map((e) => {
		const mm = decode(new CodeplugImage(corpus.slice()));
		e.apply(mm);
		const out = encode(mm).bytes;
		return { name: e.name, op: e.op, expect_patch: runs(corpus, out) };
	});

	// ---- CSV ----
	const csv = exportAll(cm);

	mkdirSync(join(outDir, "csv"), { recursive: true });
	writeFileSync(join(outDir, "corpus.bin"), corpus);
	writeFileSync(join(outDir, "corpus.json"), JSON.stringify(json, null, 1) + "\n");
	writeFileSync(join(outDir, "edits.json"), JSON.stringify(edits, null, 1) + "\n");
	for (const f of csv) writeFileSync(join(outDir, "csv", f.name), f.data);

	return { corpus, json, edits };
}
