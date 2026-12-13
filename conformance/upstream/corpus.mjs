// The upstream codeplug corpus (codeplug-upstream/corpus.bin, decode.json, csv-export/), built with upstream
// RadioFoundry's own editor (site/static/js/codeplug at the pinned commit; called by upstream/regen.mjs).
//
// The model is built through model.js / channelmodes.js (decode a blank image; add records, systems, traffic keys and
// channels of every kind with the editor's own functions; encode), so the bytes are what upstream's editor writes:
//   - every channel field upstream's record codec, CSV and validation touch: tones (CTCSS, DCS normal and inverted),
//     power levels, timeout, bandwidth, squelch 0-21, colour code, time slot, references, per-channel DMR ID, every
//     flag, location, SFR A/B, tone burst, accept-bad-CRC, a channel in bank 1, Latin-1, font-glyph and UTF-8 names,
//     the air and broadcast listen bands;
//   - every upstream kind: 1 T3, 2 P25, 3 P25T, 4 NXDN (no system, a type-4 system with and without a TX key), 5 DMR
//     AES-256 (a key picked, none picked, receive only), with channel and system fallbacks, a base that stands alone;
//   - every upstream system type: 1 T3 (with a secret and the ham setup), 3 P25T (sites, control channels, a band plan,
//     a no-TX WACN, the ham setup), 4 NXDN and 5 DMR AES with their per-system traffic keys (two AES systems share a
//     key ID); the P25 and NXDN radio-wide records; the general settings' keys and signaling records;
//   - contacts of each call type, RX group lists, DTMF contacts, APRS configurations (with the TX frequency upstream's
//     firmware reads) and zones.
// What the model API cannot make is put into the image afterwards (an unknown settings key, a live tag of a kind
// upstream does not know (6, the fork's YSF), a system of an unknown type with a raw secret, a fork keyring record
// (system byte 0xFF), an APRS record in the old layout, a stale tag), and the corpus must then be a fixed point of
// upstream's own encode(decode()).
//
// decode.json is the decoded model normalised (snake_case, references as numbers), never a secret: traffic keys
// serialise as slot, ID and flags; a system secret only as present or not. Secrets in corpus.bin are FAKE patterns.
// Deterministic: no clock, no randomness. Every call sign, ID and name is invented.
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runs } from "./ops.mjs";

// The FAKE secrets: a T3 key with a PSN, NXDN scrambler seeds, three AES-256 keys, the unknown-type system's raw
// secret and the fork keyring record's key, each a distinctive pattern
export const FAKE = {
	t3Key: "A55AA55AA55AA55AA55AA55AA55AA55A", t3Psn: 0x123456,
	aesNorth0: "3CC3".repeat(16), aesNorth255: "C33C".repeat(16), aesSouth0: "5AA5".repeat(16),
	rawSecret: Uint8Array.of(0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C),
	forkKey: Uint8Array.from({ length: 32 }, (_, i) => (i & 1 ? 0x4C : 0xC4)),
};

const KIND_NAMES = { 1: "t3", 2: "p25", 3: "p25_t", 4: "nxdn", 5: "aes" };
const TYPE_NAMES = { 1: "t3", 3: "p25", 4: "nxdn", 5: "aes" };
const CLASS_NAMES = { 1: { 0: "t3_channel" }, 3: { 0: "p25_control", 1: "p25_site", 2: "p25_plan" } };
const KIND_SETTINGS = { 2: "p25", 4: "nxdn" };

function tone(t) {
	if (!t) return "none";
	const m = /^D(\d{3})([NI])$/.exec(t);
	if (m) return { dcs: { code: parseInt(m[1], 8), inverted: m[2] === "I" } };
	return { ctcss: Math.round(parseFloat(t) * 10) };
}

// The normalize() decode.json and the other generators use: upstream's decoded model as JSON, snake_case
export async function loadNormalize(load) {
	const { refNumber } = await load("codeplug/model.js");
	const { CONTACTS, CONTACT_SIZE } = await load("codeplug/records.js");
	const { typeRow, kindRow } = await load("codeplug/modes.js");
	const { KEYS, RECORD_KEYS } = await load("codeplug/kv.js");
	const snake = (k) => k.replace(/[A-Z]/g, (c) => "_" + c.toLowerCase());
	const snakeKeys = (o) => Object.fromEntries(Object.entries(o).map(([k, v]) => [snake(k), v]));
	const ENTRY_KEYS = new Set(["cls", "group", "control", "flags", "chan", "rxHz", "txHz", "raw"]);
	// a reference to a channel: null, the channel (resolved, its check matched) or a number as read
	const chanRef = (x) => (x == null ? null : typeof x === "number" ? { number: x } : { channel: x.number });
	// a channel's system: null, the system or a number as read
	const sysRef = (x) => (x == null ? null : typeof x === "number" ? { number: x } : { system: x.number });
	const entry = (s) => (e) => {
		const known = typeRow(s.type)?.module.classes.some((c) => c.cls === e.cls);
		const rest = Object.fromEntries(Object.entries(e).filter(([k]) => !ENTRY_KEYS.has(k)));
		return {
			cls: e.cls, group: e.group, control: e.control, flags: e.flags,
			freq: e.cls === 0 ? { chan: e.chan, rx_hz: e.rxHz, tx_hz: e.txHz } : null,
			fields: known ? { entry: CLASS_NAMES[s.type][e.cls], ...snakeKeys(rest) } : null,
		};
	};
	// a system: never its secret nor a traffic key's bytes (or seed), nor its raw bytes
	const system = (s) => ({
		number: s.number, type_id: s.type, flags: s.flagsRaw, tx: s.tx, needs_key: s.needsKey, sharing: s.sharing,
		own_id: s.ownId, name: s.name, fallback: chanRef(s.fallback), has_secret: s.secret != null,
		fields: s.fields == null ? null : { system: TYPE_NAMES[s.type], ...snakeKeys(s.fields) },
		entries: s.entries.map(entry(s)),
		traffic_keys: (s.trafficKeys ?? []).map((k) => ({ slot: k.slot ?? null, id: k.id, flags: k.flags ?? 0 })),
	});
	return function normalize(mm, bytes) {
		const num = (x) => refNumber(x);
		const channel = (c) => ({
			number: c.number, name: c.name, rx_hz: c.rxHz, tx_hz: c.txHz, dmr: c.mode === "dmr", power: c.power, tot_15s: c.tot / 15,
			rx_tone: tone(c.rxTone), tx_tone: tone(c.txTone), color_code: c.colorCode, ts2: c.timeslot === 2,
			rx_list: num(c.rxList), tx_contact: num(c.contact), aprs: num(c.aprs), squelch: c.squelch,
			flags: {
				no_beep: c.noBeep, no_eco: c.noEco, use_location: c.useLocation, dmo: c.dmo, sfr: c.sfr, roam: c.roam,
				vox: c.vox, zone_skip: c.zoneSkip, all_skip: c.allSkip, rx_only: c.rxOnly, wide_25k: c.bw === 25,
				tone_burst: c.toneBurst, accept_bad_crc: c.acceptBadCrc, talker_alias_ts1: c.aliasTs1,
				talker_alias_ts2: c.aliasTs2, sfr_a: c.sfrA, sfr_b: c.sfrB,
			},
			lat: c.lat, lon: c.lon, dmr_id_override: c.dmrId || null,
			// a name only for a live tag of a kind upstream knows; tag carries the live tag of any kind
			kind: c.kind ? KIND_NAMES[c.kind] ?? null : null,
			tag: c.kind ? {
				kind: c.kind, system: sysRef(c.system), tx: c.tagTx, base_own: c.baseOwn, fallback: chanRef(c.fallback),
				no_fallback: kindRow(c.kind)?.module.flags?.noFallback != null ? !!c.noFallback : null,
				params: c.params == null ? null : snakeKeys(c.params),
			} : null,
		});
		const g = mm.general;
		const sig = (r) => (r == null ? null : { dmr: r.dmr, fm: r.fm, hz: r.hz, ms: r.ms });
		return {
			general: {
				callsign: g.radioName, dmr_id: g.dmrId || null, group_hang: g.groupHang, private_hang: g.privateHang,
				boot_line1: g.bootLine1, boot_line2: g.bootLine2,
				...Object.fromEntries(KEYS.map((row) => [snake(row.name), g[row.name] ?? null])),
				...Object.fromEntries(RECORD_KEYS.map((row) => [snake(row.name), sig(g[row.name])])),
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
			kind_settings: Object.fromEntries(Object.entries(KIND_SETTINGS).map(([id, name]) => [name, mm.modeSettings[id] == null ? null : snakeKeys(mm.modeSettings[id])])),
		};
	};
}

export async function writeCorpus(load, outDir, commit) {
	const { CodeplugImage, CODEPLUG_SPAN } = await load("codeplug/image.js");
	const { decode, encode, newChannel, newContact, followListen } = await load("codeplug/model.js");
	const { setKind, newSystem, newHamSystem, encodeTag, MODE_KEY } = await load("codeplug/channelmodes.js");
	const { exportAll } = await load("codeplug/csv.js");
	const { putName } = await load("codeplug/fields.js");
	const { channelAddr, APRS_BASE, APRS_SIZE } = await load("codeplug/records.js");
	const { decodeArea, dedupe, putArea } = await load("codeplug/kv.js");
	const { nameCheck } = await load("codeplug/modebytes.js");
	const normalize = await loadNormalize(load);

	// ---- build the model ----
	const m = decode(CodeplugImage.blank());
	const sig = (dmr, fm, hz, ms) => ({ dmr, fm, hz: [...hz, ...Array(10 - hz.length).fill(0)], ms: [...ms, ...Array(10 - ms.length).fill(0)] });
	Object.assign(m.general, {
		radioName: "N0CALL", dmrId: 9990201, groupHang: 4, privateHang: 7,
		bootLine1: "UPSTREAM TEST", bootLine2: "FAKE 上游",
		arsServer: 9990299, ipGateway: 9990298, callEndTone: true, totWarnTone: false, batteryTone: true, txDenyTone: false,
		sigBegin: sig(3, 4, [1000, 1500, 2000, 2500, 3000, 3400], [100, 50, 30, 20, 10, 900]),
		sigEnd: sig(2, 1, [880], [200]),
		sigIdle: sig(0, 2, [440, 0, 660], [50, 0, 70]),
	});

	const contact = (number, name, id, type, timeslot) => {
		const c = newContact({ number, name, id, type, timeslot });
		m.contacts.push(c);
		return c;
	};
	const tg91 = contact(1, "TG91 World", 91, "group", 0);
	const tg9 = contact(2, "TG9 Local", 9, "group", 1);
	const priv = contact(3, "Test Private", 9990202, "private", 0);
	contact(4, "All Call", 16777215, "all", 0);
	const tg530 = contact(5, "TG530 NZ", 530, "group", 2);
	const tg100 = contact(6, "TG100 NXDN", 100, "group", 0);
	const unit = contact(7, "Unit 4000", 4000, "private", 0);
	contact(9, "通话组", 4660, "group", 0);	// a UTF-8 name; slot 8 stays empty

	const list = (number, name, contacts) => {
		const l = { number, name, contacts };
		m.rxLists.push(l);
		return l;
	};
	const local = list(1, "Local Net", [tg9, tg530]);
	const world = list(2, "World", [tg91, tg530, tg9]);
	list(4, "NXDN Groups", [tg100, unit]);

	m.dtmfContacts.push({ number: 1, name: "Home", code: "123#" }, { number: 2, name: "Office", code: "ABCD*0" }, { number: 5, name: "Long Code", code: "0123456789ABCD*#" });

	const aprs = (number, name, f = {}) => {
		const a = {
			number, name, ssid: 7, lat: 0, lon: 0, path1: "WIDE1-1", path2: "", symTable: "/", symCode: ">", comment: "fake",
			txHz: 144390000, baud300: false, useFixed: false, qsy: false, silent: false, ambiguity: 0, ...f,
		};
		m.aprs.push(a);
		return a;
	};
	const aprs1 = aprs(1, "APRS One");
	aprs(2, "APRS Two", { ssid: 15, path1: "WIDE2-2", path2: "RELAY", symTable: "\\", symCode: "k", comment: "every field set",
		txHz: 144800000, baud300: true, useFixed: true, lat: -41.2865, lon: 174.7762, qsy: true, silent: true, ambiguity: 4 });
	aprs(3, "APRS Nof", { txHz: 0 });	// no TX frequency: the firmware's own
	const aprs4 = aprs(4, "APRS Old");	// rewritten below in the old (0x4152) layout

	const ch = (number, f) => {
		const c = newChannel({ number, ...f });
		m.channels.push(c);
		return c;
	};
	const fm = (n, name, rx, tx, f = {}) => ch(n, { name, rxHz: rx, txHz: tx, ...f });
	// plain channels: every record field
	fm(1, "Simplex 1", 146520000, 146520000, { aprs: aprs1 });
	fm(2, "CTCSS Rpt", 147000000, 147600000, { rxTone: "88.5", txTone: "88.5", power: 6 });
	fm(3, "DCS Normal", 147025000, 147625000, { rxTone: "D023N", txTone: "D754N", power: 1 });
	fm(4, "DCS Inverted", 147050000, 147650000, { rxTone: "D023I", txTone: "D023I", power: 3 });
	fm(5, "Wide 25k", 146550000, 146550000, { bw: 25, power: 9, squelch: 21 });
	fm(6, "RX Only", 162550000, 162550000, { rxOnly: true, bw: 25, power: 10 });
	ch(7, { name: "DMR TS1", mode: "dmr", rxHz: 438100000, txHz: 431500000, timeslot: 1, colorCode: 1, contact: tg91, rxList: world, power: 5 });
	ch(8, { name: "DMR TS2", mode: "dmr", rxHz: 438200000, txHz: 431600000, timeslot: 2, colorCode: 15, contact: priv, rxList: local,
		dmrId: 9990203, dmo: true, noBeep: true, noEco: true, roam: true, aliasTs1: 3, aliasTs2: 1, sfr: true, sfrA: 0x5A, sfrB: 0x8F, acceptBadCrc: true });
	fm(9, "Café 1", 145600000, 145600000, { toneBurst: true, tot: 3825 });
	fm(10, "SIXTEENCHARNAME!", 145700000, 145700000, { squelch: 1 });
	fm(11, "Pos Skip", 145800000, 145800000, { lat: 12.3456, lon: -65.4321, useLocation: true, allSkip: true, zoneSkip: true, vox: true, squelch: 5, tot: 60 });
	fm(12, "中继台一号", 145825000, 145225000, { rxTone: "100.0" });	// UTF-8: 15 bytes
	fm(13, "A…B→C⤒⤓", 145850000, 145850000);	// font.h's glyph bytes 0x80, 0x82, 0x84, 0x85
	// the listen bands, brought to what the editor saves (followListen: receive only, TX on RX in the band)
	followListen(fm(14, "Air 120", 120000000, 118000000));
	followListen(fm(15, "Bcast 100", 100000000, 100000000));
	followListen(fm(16, "Tx In Air", 146000000, 125000000));	// a TX frequency in a listen band: receive only
	ch(17, { name: "DMR Dangling", mode: "dmr", rxHz: 439000000, txHz: 434000000, contact: 8, rxList: 3, aprs: 6 });	// numbers no record has
	fm(200, "Bank One", 145500000, 145500000);	// bank 1 (numbers 129..256)
	for (let i = 0; i < 4; i++) fm(18 + i, `Fill ${18 + i}`, 144000000 + i * 25000, 144000000 + i * 25000);
	fm(29, "APRS Old Magic", 144820000, 144820000, { aprs: aprs4 });

	// systems: through newSystem / newHamSystem, the fields and traffic keys as the editor's forms set them
	const sys = (number, s, f = {}) => {
		Object.assign(s, { number }, f);
		m.systems.push(s);
		return s;
	};
	const ent = (cls, f) => ({ cls, group: 0xFF, control: false, flags: 0, raw: null, ...f });
	const t3a = sys(1, newSystem(m, 1, "T3 Alpha"), { ownId: 1234567, sharing: 2, needsKey: true, secret: { key: FAKE.t3Key, psn: FAKE.t3Psn } });
	Object.assign(t3a.fields, {
		model: 1, net: 5, category: "b", colorCode: 3, sites: [1, 2], followAll: true, learnSystem: true, allCalls: true, emergencyAny: true,
		registerTalkgroups: true, acceptAls: true, acceptKill: true, noRoaming: true, acceptStun: true, ipGateway: true, privateCalls: false,
		fallbackHold: 30, planBaseHz: 450000000, planFirstLcn: 1, planSep: 3, planTxLow: true, planNoLearn: true, planSplitHz: 5000000,
		leaveDbm: -100, powerSave: 3,
	});
	t3a.entries.push(
		ent(0, { control: true, chan: 1, rxHz: 451000000, txHz: 456000000, cc: null }),
		ent(0, { control: true, chan: 2, rxHz: 451012500, txHz: 456012500, cc: 5 }),
		ent(0, { control: false, chan: 9, rxHz: 451100000, txHz: 456100000, cc: 15 }),
	);
	sys(2, newHamSystem(m, 1, { name: "", rxHz: 442012500, txHz: 447012500, site: 5 }));
	const p25 = sys(3, newSystem(m, 3, "P25 County"), { tx: true, ownId: 7654321 });
	Object.assign(p25.fields, { wacn: 0x12345, sysid: 0x123, ccNac: 0x293, skipEnc: true, planOnly: true, noReg: true, holdS: 5, roamDbm: -90 });
	p25.entries.push(
		ent(1, { group: 4, rfss: 1, site: 2 }),
		ent(1, { group: 5, rfss: null, site: null }),
		ent(0, { group: 4, control: true, chan: 0, rxHz: 460000000, txHz: 465000000, iden: 1, chanNo: 100 }),
		ent(0, { group: 5, control: true, chan: 0, rxHz: 460100000, txHz: 0, iden: 0, chanNo: 0 }),
		ent(2, { group: 1, baseHz: 851006250, spacingHz: 6250, txOffsetHz: -45000000, bwHz: 12500, tdma: false, slots: 2 }),
		ent(2, { group: 2, baseHz: 762006250, spacingHz: 12500, txOffsetHz: 30000000, bwHz: 6250, tdma: true, slots: 2 }),
	);
	const noTx = sys(4, newSystem(m, 3, "P25 NoTx"), { tx: true });	// WACN 0xBEE05: the editor writes TX clear
	Object.assign(noTx.fields, { wacn: 0xBEE05, sysid: 0x00B });
	noTx.entries.push(ent(0, { group: 0, control: true, chan: 0, rxHz: 461000000, txHz: 466000000, iden: 0, chanNo: 0 }));
	sys(5, newHamSystem(m, 3, { name: "Club P25", rxHz: 442037500, txHz: 0 }));
	const nx = sys(6, newSystem(m, 4, "NXDN Ops"), { ownId: 4321 });
	nx.trafficKeys = [{ id: 0, seed: 32767 }, { id: 63, seed: 1, flags: 1 }, { id: 7, seed: 1234 }];
	const north = sys(7, newSystem(m, 5, "AES North"), { sharing: 0 });
	north.fields.network = 7;
	north.trafficKeys = [{ id: 0, key: FAKE.aesNorth0 }, { id: 255, key: FAKE.aesNorth255, flags: 1 }];
	const south = sys(8, newSystem(m, 5, "AES South"));
	south.fields.network = 9;
	south.trafficKeys = [{ id: 0, key: FAKE.aesSouth0 }];	// key ID 0 again: traffic keys are the system's own
	sys(10, newSystem(m, 4, "NXDN Empty"));	// no keys; slot 9 stays free

	// channels of each kind, the kind set through setKind so the tag bytes are real
	const kinded = (n, name, kind, rx, f = {}, edit = () => {}) => {
		const c = ch(n, { name, mode: "dmr", rxHz: rx, txHz: rx, ...f });
		setKind(m, c, kind, "dmr");
		edit(c);
		return c;
	};
	const sysN = (n) => m.systems.find((s) => s.number === n);
	const fb1 = m.channels.find((c) => c.number === 1);
	kinded(40, "T3 Alpha Ch", 1, 0, { contact: tg91, rxList: world, acceptBadCrc: true }, (c) => { c.fallback = fb1; });
	kinded(41, "T3 Ham Ch", 1, 0, { contact: tg9 }, (c) => { c.system = sysN(2); c.noFallback = true; });
	kinded(42, "P25 Conv", 2, 453000000, { contact: tg530, txHz: 458000000 }, (c) => { Object.assign(c.params, { squelch: 1, rxNac: 0x123, txNac: 0xF7E }); });
	kinded(43, "P25T County", 3, 0, { contact: tg530, rxList: local }, (c) => { c.params.followAll = true; c.tagTx = true; c.fallback = 99; });
	kinded(44, "P25T NoTx", 3, 0, { contact: tg530 }, (c) => { c.system = sysN(4); c.tagTx = true; });
	kinded(45, "NXDN Plain", 4, 441000000, { contact: tg100 }, (c) => { Object.assign(c.params, { rate9600: false, squelch: 1, rxRan: 5, txRan: 7 }); });
	kinded(46, "NXDN Keyed", 4, 441100000, { contact: unit, dmrId: 4001 }, (c) => { c.system = sysN(6); c.params.txKeyId = 63; c.params.rxRan = 0; c.params.txRan = 1; });
	kinded(47, "NXDN Sys NoKey", 4, 441200000, { contact: tg100 }, (c) => { c.system = sysN(6); c.params.rxRan = 63; c.params.txRan = 63; });
	kinded(48, "AES North 255", 5, 431100000, { contact: tg91, rxList: world, colorCode: 2, timeslot: 2, dmo: true, noBeep: true, aliasTs1: 2 }, (c) => { c.system = sysN(7); c.params.id = 255; });
	kinded(49, "AES South RX", 5, 431200000, { contact: tg9, rxOnly: true }, (c) => { c.system = sysN(8); c.params.id = 0; });
	kinded(50, "AES No Key", 5, 431300000, { contact: tg9 }, (c) => { c.system = sysN(7); });
	// a base that stands alone: an FM record the radio uses as it is where it lacks NXDN
	kinded(51, "NXDN Own Base", 4, 441300000, { rxTone: "67.0", power: 9 }, (c) => { Object.assign(c, { baseOwn: true, tagTx: false, mode: "fm", rxOnly: false }); });
	// P25 "any" NACs on the wire, all through encodeConv: channel 42's TX NAC field holds 0x8F7E (any; decodes as the
	// RX NAC), channel 54's RX NAC 0x8F7E (any: TX defaults to 0x293, its field 0), channel 55's RX NAC 0x8F7F (repeat
	// any; decodes as 0x293) with TX 0x123 (field 0x8123)
	kinded(54, "P25 RX Any", 2, 453100000, { contact: tg530 }, (c) => { Object.assign(c.params, { rxNac: 0xF7E, txNac: 0x293 }); });
	kinded(55, "P25 Repeat Any", 2, 453200000, { contact: tg530 }, (c) => { Object.assign(c.params, { rxNac: 0xF7F, txNac: 0x123 }); });
	m.modeSettings[2] = { unitId: 1234567 };
	m.modeSettings[4] = { unitId: 4321 };
	// a system fallback to a plain channel, and one to a channel of a kind
	t3a.fallback = m.channels.find((c) => c.number === 2);
	p25.fallback = m.channels.find((c) => c.number === 45);
	// a channel to carry the unknown kind's tag, and one to carry a stale tag
	ch(52, { name: "Fork YSF", mode: "dmr", rxHz: 440100000, txHz: 440100000, rxOnly: true });
	kinded(53, "Stale Old", 4, 441400000);

	const chans = (...ns) => ns.map((n) => m.channels.find((c) => c.number === n));
	m.zones.push({ name: "Local FM", channels: chans(1, 2, 3, 4, 5, 6), slot: 0 });
	m.zones.push({ name: "Digital", channels: chans(7, 8, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50), slot: 1 });
	m.zones.push({ name: "全部", channels: chans(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 200, 51, 52, 53), slot: 2 });
	m.zones.push({ name: "Dangling", channels: [...chans(1), 77], slot: 3 });

	// ---- encode, then what the model API cannot make ----
	const b = encode(m).bytes;
	const area = decodeArea(b);
	if (area.state !== "valid") throw new Error("expected a valid settings area");
	const u32 = (v) => [v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255];
	const unkSys = new Uint8Array(28 + 4); unkSys.set([9, 2, 1, 2, ...u32(42)]);
	for (let i = 0; i < 16; i++) unkSys[12 + i] = i < 6 ? "ODDSYS".charCodeAt(i) : 0xFF;
	unkSys.set([1, 2, 3, 4], 28);
	const ysfTag = encodeTag({ kind: 6, system: 0xFF, check: nameCheck("Fork YSF"), flags: 0x01, fbChan: 0, fbCheck: 0, params: Uint8Array.of(1, 0, 0, 0, 0x4E, 0x30, 0x43, 0x41, 0x4C, 0x4C, 0x20, 0x20, 0x20) });
	const used = new Set(area.entries.map((e) => e.key));
	let forkSlot = MODE_KEY.traffic; while (used.has(forkSlot)) forkSlot++;
	const entries = [
		...dedupe(area.entries),
		{ key: 0x7777, value: Uint8Array.of(1, 2, 3) },
		{ key: MODE_KEY.tag + 52 - 1, value: ysfTag },
		{ key: MODE_KEY.system + 8, value: unkSys },	// system 9, of type 9
		{ key: MODE_KEY.secret + 8, value: FAKE.rawSecret },
		{ key: forkSlot, value: Uint8Array.from([0xFF, 0x25, 3, 0, 0, ...FAKE.forkKey]) },	// the fork's keyring
	];
	if (!putArea(b, entries)) throw new Error("putArea refused");
	{ // APRS slot 4 in the old layout: magic 0x4152, ambiguity in bits 4..6 of the flags byte
		const r = b.subarray(APRS_BASE + 3 * APRS_SIZE, APRS_BASE + 4 * APRS_SIZE);
		r[0x3D] = (2 << 4) | 0x01; r[0x3E] = 0x52; r[0x3F] = 0x41;
	}
	putName(b, channelAddr(53), 16, "Stale New");	// the tag still checks "Stale Old"

	const corpus = b;
	if (corpus.length !== CODEPLUG_SPAN) throw new Error("corpus length");
	const again = encode(decode(new CodeplugImage(corpus.slice()))).bytes;
	const drift = runs(corpus, again);
	if (drift.length) throw new Error("the upstream corpus is not a fixed point of encode(decode()): " + JSON.stringify(drift.slice(0, 5)));

	{ // the P25 NAC fields as written (tag block bytes 1-2 RX, 3-4 TX, little endian)
		const area = dedupe(decodeArea(corpus).entries);
		const block = (n) => { const v = area.find((e) => e.key === MODE_KEY.tag + n - 1).value; return v.subarray(v[4] & 4 ? 9 : 5); };
		const nac = (n, o) => block(n)[o] | (block(n)[o + 1] << 8);
		for (const [n, rx, tx] of [[42, 0x8123, 0x8F7E], [54, 0x8F7E, 0], [55, 0x8F7F, 0x8123]])
			if (nac(n, 1) !== rx || nac(n, 3) !== tx) throw new Error(`channel ${n}: NAC fields ${nac(n, 1).toString(16)}/${nac(n, 3).toString(16)}`);
	}

	// ---- decode.json, csv-export ----
	const cm = decode(new CodeplugImage(corpus.slice()));
	const kinds = new Set(cm.channels.map((c) => c.kind));
	const types = new Set(cm.systems.map((s) => s.type));
	for (const k of [1, 2, 3, 4, 5, 6]) if (!kinds.has(k)) throw new Error(`the corpus lacks a live channel of kind ${k}`);
	for (const t of [1, 3, 4, 5, 9]) if (!types.has(t)) throw new Error(`the corpus lacks a system of type ${t}`);
	const json = {
		upstream_commit: commit,
		corpus_sha256: createHash("sha256").update(corpus).digest("hex"),
		codeplug: normalize(cm, corpus),
	};
	mkdirSync(join(outDir, "csv-export"), { recursive: true });
	writeFileSync(join(outDir, "corpus.bin"), corpus);
	writeFileSync(join(outDir, "decode.json"), JSON.stringify(json, null, 1) + "\n");
	for (const f of exportAll(cm)) writeFileSync(join(outDir, "csv-export", f.name), f.data);
	return corpus;
}
