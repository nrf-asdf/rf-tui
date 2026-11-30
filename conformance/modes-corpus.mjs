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
// Secrets are FAKE, with distinctive patterns. modes-corpus.json is the decoded model with no secret in it, bar the web test's own fake keys in nxdn_scrambler (the shared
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
// The fake keyring keys (one per algorithm, each with its own distinctive pattern, none the T3 pattern above), the
// fake DMR Basic Privacy key of a channel, and the fake key of a record the editor cannot decode
export const FAKE_RING = {
	p25: "B11B".repeat(16), p25des: "D33D".repeat(4), nxdn: "E77E".repeat(16), dmr: "9CC9".repeat(16),
	dmr128: "6FF6".repeat(8), arc4: "8BB88BB88B", scrambler: "5D6E",
};
export const FAKE_NEW_KEY = "3CC3".repeat(16);
export const FAKE_CHANGED_KEY = "7AA7".repeat(16);
export const FAKE_DMR_BASIC_KEY = 0xA7;
export const FAKE_JUNK_KEY = Uint8Array.from({ length: 32 }, (_, i) => (i & 1 ? 0x4C : 0xC4));

export async function writeModesCorpus(load, outDir, commit) {
	const { CodeplugImage, CODEPLUG_SPAN } = await load("codeplug/image.js");
	const { decode, encode, newChannel, newContact, empty, remove } = await load("codeplug/model.js");
	const { setKind, newSystem, identityKey, withoutSecrets, KEY_BASE, MODE_KEY, decodeTag, validKeyHex, scramblerKeyHex, scramblerSeed } =
		await load("codeplug/channelmodes.js");
	const { getValue } = await load("codeplug/kv.js");
	const { channelAddr, CH_SIZE } = await load("codeplug/records.js");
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
	// DMR privacy: a Basic Privacy key (a secret) and an AES key id (not one)
	ch(13, { name: "DMR Basic", mode: "dmr", rxHz: 438300000, txHz: 431700000, contact: tg, dmrPrivacy: 2, dmrPrivacyKey: FAKE_DMR_BASIC_KEY });
	ch(14, { name: "DMR AES", mode: "dmr", rxHz: 438400000, txHz: 431800000, contact: tg, dmrPrivacy: 1, dmrPrivacyKey: 7 });
	p25.fallback = fbB;
	t3a.fallback = fbA;
	t3b.fallback = 77;	// a number the image does not hold

	// the keyring: every algorithm, at slots 0, 1, 3-6; the last has no slot and takes the first free one (2)
	const key = (slot, alg, id, flags, k) => ({ slot, alg, id, flags, key: k });
	m.keyring = [
		key(0, 0x84, 0x1234, 0, FAKE_RING.p25), key(1, 0x81, 0xAA, 1, FAKE_RING.p25des), key(3, 3, 5, 0, FAKE_RING.nxdn),
		key(4, 0x25, 7, 0, FAKE_RING.dmr), key(5, 0x24, 8, 0, FAKE_RING.dmr128), key(6, 0x21, 9, 1, FAKE_RING.arc4),
		key(null, 1, 3, 0, FAKE_RING.scrambler),
	];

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
	{ // trailing bytes after the NXDN key (slot 3): kept while the algorithm is the same
		const e = at(KEY_BASE + 3);
		e.value = Uint8Array.from([...e.value, 0xC0, 0xDE, 0x77]);
	}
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
		// traffic-key records the editor cannot decode, so never deleted and never moved: a known algorithm too short
		// for its key (stale), an algorithm it does not know, and a key of system 0 rather than the radio's own ring
		{ key: KEY_BASE + 7, value: Uint8Array.of(0xFF, 0x84, 1, 0, 0, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB) },
		{ key: KEY_BASE + 8, value: Uint8Array.of(0xFF, 0x7E, 1, 0, 0, 1, 2, 3, 4) },
		{ key: KEY_BASE + 9, value: Uint8Array.from([0x00, 0x84, 2, 0, 0, ...FAKE_JUNK_KEY]) },
	];
	if (!putArea(b, [...entries, ...extra])) throw new Error("putArea refused");

	// one pass of the web app's own round trip settles the entry family; the result must then be a fixed point
	// Residue in two channel records no bitmap bit claims (a deleted channel keeps its record): a digital one with a
	// Basic Privacy key, and an analog one whose bytes at 0x34..0x36 read as a Basic Privacy marker and key
	{
		const c13 = channelAddr(13);
		b.set(b.slice(c13, c13 + CH_SIZE), channelAddr(100));
		const an = channelAddr(101), c1 = channelAddr(1);
		b.set(b.slice(c1, c1 + CH_SIZE), an);
		b[an + 0x34] = 0xA6; b[an + 0x35] = 0x5A; b[an + 0x36] = 0x55;
		if (b[an + 0x18] === 1) throw new Error("the analog residue record must be analog");
	}
	const corpus = encode(decode(new CodeplugImage(b.slice()))).bytes;
	if (corpus.length !== CODEPLUG_SPAN) throw new Error("corpus length");
	const again = encode(decode(new CodeplugImage(corpus.slice()))).bytes;
	if (runs(corpus, again).length) throw new Error("modes corpus is not a fixed point of encode(decode())");

	const cm = decode(new CodeplugImage(corpus.slice()));
	const want = { systems: 4, orphans: 2, keys: 7 };
	if (cm.systems.length !== want.systems || cm.orphanEntries.length !== want.orphans || cm.keyring.length !== want.keys) throw new Error("corpus shape");
	// withoutSecrets in place on a copy, as the web app's file export does; the golden is the patch over the corpus
	const redacted = corpus.slice();
	withoutSecrets(redacted);
	// ---- the web app's generator/nxdn-scrambler.test.mjs, first case: the keyring part and the tag it needs ----
	// A is the image of the model with its two channels (a scrambler and an AES NXDN one) and no keys, B what the web
	// app's encode gives for decode(A) with the three keys the test sets (none has a slot) added: the same records as
	// the test's own encode of the model over a blank image (checked below), after A's tags. Patches are over
	// CodeplugImage.blank() and A respectively.
	const nxdnScrambler = (() => {
		const mm = empty();
		const memory = (name) => newChannel({ name, mode: "dmr", rxHz: 433000000, txHz: 433000000, rxOnly: false });
		const scrambled = memory("Scrambled"), aes = memory("AES");
		mm.channels.push(scrambled, aes);
		setKind(mm, scrambled, 8);
		setKind(mm, aes, 4);
		scrambled.params.keyId = 0;	// the form's k8.keyId set
		aes.params.aes = true;	// and k4.aes
		aes.params.keyId = 0;
		scrambled.params.rate9600 = false;
		const A = encode(mm).bytes.slice();
		mm.keyring = [{ alg: 1, id: 0, key: scramblerKeyHex(4660) }, { alg: 1, id: 63, key: scramblerKeyHex(32767) },
			{ alg: 3, id: 0, key: "AB".repeat(32) }];
		const image = encode(mm);	// the test's own: keys and tags over a blank image
		const own = decodeArea(image.bytes).entries;
		const tag = decodeTag(getValue(own, MODE_KEY.tag + scrambled.number - 1));
		const rec = [...getValue(own, KEY_BASE)];
		const m2 = decode(new CodeplugImage(A.slice()));
		m2.keyring = mm.keyring.map((k) => ({ ...k }));
		const B = encode(m2).bytes.slice();
		if (rec.join() !== [...getValue(decodeArea(B).entries, KEY_BASE)].join()) throw new Error("the keyed image's first key");
		if (tag.kind !== 8 || (tag.flags & 3) !== 1 || [...tag.params.slice(0, 5)].join() !== "4,0,0,2,0" || rec.join() !== "255,1,0,0,0,52,18") {
			throw new Error("the NXDN scrambler scenario does not reproduce the web app's own test");
		}
		const [scr, old] = decode(new CodeplugImage(B.slice())).channels;
		if (!scr.rxOnly || !scr.tagTx || scr.params.keyId !== 0 || old.kind !== 4 || !old.params.aes || old.params.keyId !== 0) throw new Error("decode");
		const clean = B.slice();
		withoutSecrets(clean);
		const after = decode(new CodeplugImage(clean));
		if (after.keyring.length !== 0 || after.channels[0].params.keyId !== 0) throw new Error("withoutSecrets");
		return {
			base_patch: runs(CodeplugImage.blank().bytes, A),
			keyed_patch: runs(A, B),
			// the records at slots 0..2: scrambler seed 4660, scrambler seed 32767, NXDN AES (the key is FAKE)
			slot0_hex: hex(rec),
			tag_params5: [...tag.params.slice(0, 5)],
			tag_flags_low2: tag.flags & 3,
			seed_cases: { key_hex_4660: scramblerKeyHex(4660), seed_ff7f: scramblerSeed("FF7F"), key_hex_0: scramblerKeyHex(0), key_hex_32768: scramblerKeyHex(32768) },
			valid_cases: [[1, "0000"], [1, "0080"], [1, "3412"], [3, "AB".repeat(32)], [3, "AB".repeat(31)], [1, "FF7F"], [0x21, "A5A5A5A5A5"], [0x99, "00"]]
				.map(([alg, k]) => ({ alg, key: k, valid: validKeyHex(alg, k) })),
		};
	})();
	const json = {
		webapp_commit: commit,
		corpus_sha256: createHash("sha256").update(corpus).digest("hex"),
		codeplug: normalize(cm, corpus),
		// channelmodes.js identityKey of each system (null: a type the editor does not know)
		identity_keys: cm.systems.map((s) => ({ number: s.number, key: identityKey(s) })),
		// withoutSecrets(corpus): the bytes it leaves, as a patch over the corpus (it holds no secret: the patch is the
		// repacked settings area and the zeroed Basic Privacy keys)
		nxdn_scrambler: nxdnScrambler,
		without_secrets: { sha256: createHash("sha256").update(redacted).digest("hex"), patch: runs(corpus, redacted) },
	};
	const text = JSON.stringify(json, null, 1);
	// FAKE_PSN is a secret too; "AB"x32 (the web test's own fake key) is deliberately not scanned for: it is in
	// nxdn_scrambler.keyed_patch and valid_cases by design
	for (const k of [FAKE_KEY_1, FAKE_KEY_2, hex(FAKE_RAW_SECRET).toUpperCase(), ...Object.values(FAKE_RING), FAKE_NEW_KEY,
		FAKE_CHANGED_KEY, hex(FAKE_JUNK_KEY).toUpperCase()]) {
		if (text.toUpperCase().includes(k)) throw new Error("a secret reached modes-corpus.json");
	}


	// ---- edits ----
	const sysOf = (mm, n) => mm.systems.find((s) => s.number === n);
	const ringKey = (mm, slot) => mm.keyring.find((k) => k.slot === slot);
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
		// the keyring (channelmodes.js 308-327)
		{ name: "keyring: the NXDN key's id, flags and key changed (same algorithm: the trailing bytes are kept)",
			op: { type: "set_key", alg: "nxdn", id: 6, flags: 2, key_fill: "7AA7" },
			apply: (mm) => { Object.assign(ringKey(mm, 3), { id: 6, flags: 2, key: FAKE_CHANGED_KEY }); } },
		{ name: "keyring: the NXDN key becomes a DMR AES-256 key (the algorithm differs: the trailing bytes go)",
			op: { type: "set_key", alg: "nxdn", to_alg: "dmr", id: 3, flags: 0, key_fill: "7AA7" },
			apply: (mm) => { Object.assign(ringKey(mm, 3), { alg: 0x25, id: 3, flags: 0, key: FAKE_CHANGED_KEY }); } },
		{ name: "keyring: the P25 DES key deleted (its record goes; the undecodable records stay)",
			op: { type: "delete_key", alg: "p25des" },
			apply: (mm) => { mm.keyring = mm.keyring.filter((k) => k.alg !== 0x81); } },
		{ name: "keyring: every key deleted (the records of an unknown algorithm, a short one and another system's stay)",
			op: { type: "clear_keyring" },
			apply: (mm) => { mm.keyring = []; } },
		{ name: "keyring: a DMR key with no slot added (the first free slot, past the undecodable records)",
			op: { type: "add_key", alg: "dmr", id: 20, flags: 0, key_fill: "3CC3" },
			apply: (mm) => { mm.keyring.push({ slot: null, alg: 0x25, id: 20, flags: 0, key: FAKE_NEW_KEY }); } },
		{ name: "keyring: the P25 DES key deleted and a DMR key with no slot added (it takes the freed slot)",
			op: { type: "delete_and_add_key", delete_alg: "p25des", alg: "dmr", id: 20, flags: 0, key_fill: "3CC3" },
			apply: (mm) => {
				mm.keyring = mm.keyring.filter((k) => k.alg !== 0x81);
				mm.keyring.push({ slot: null, alg: 0x25, id: 20, flags: 0, key: FAKE_NEW_KEY });
			} },
		{ name: "keyring: the first key's slot cleared (it is found a free slot, the first)",
			op: { type: "clear_slot", alg: "p25" },
			apply: (mm) => { ringKey(mm, 0).slot = null; } },
		{ name: "keyring: a key with invalid hex (wrong length) is skipped and its record kept",
			op: { type: "set_key_hex", alg: "arc4", hex: "A5A5" },
			apply: (mm) => { ringKey(mm, 6).key = "A5A5"; } },
		{ name: "keyring: a key with invalid hex (not hex digits) is skipped and its record kept",
			op: { type: "set_key_hex", alg: "p25", hex: "G".repeat(64) },
			apply: (mm) => { ringKey(mm, 0).key = "G".repeat(64); } },
		{ name: "keyring: a scrambler key with seed 0 is skipped and its record kept",
			op: { type: "set_key_hex", alg: "nxdn_scrambler", hex: "0000" },
			apply: (mm) => { ringKey(mm, 2).key = "0000"; } },
		{ name: "keyring: a new key with invalid hex and no slot is skipped (no slot is taken)",
			op: { type: "add_key", alg: "dmr128", id: 30, flags: 0, key_fill: null, hex: "00" },
			apply: (mm) => { mm.keyring.push({ slot: null, alg: 0x24, id: 30, flags: 0, key: "00" }); } },
		{ name: "keyring: a new scrambler key with seed 0x7FFF, no slot (the first free slot, past the undecodable records)",
			op: { type: "add_key", alg: "nxdn_scrambler", id: 9, flags: 0, key_fill: null, hex: "FF7F" },
			apply: (mm) => { mm.keyring.push({ slot: null, alg: 1, id: 9, flags: 0, key: "FF7F" }); } },
		{ name: "keyring: a key moved to another slot (the old record is no longer the model's: it goes)",
			op: { type: "set_slot", alg: "dmr128", slot: 12 },
			apply: (mm) => { ringKey(mm, 5).slot = 12; } },
		{ name: "keyring: a key whose slot is a free slot of its own (written there, the old record goes)",
			op: { type: "set_slot", alg: "p25", slot: 40 },
			apply: (mm) => { ringKey(mm, 0).slot = 40; } },
		{ name: "keyring: a key with no slot before a key whose slot is the first free one (the later key overwrites; slot 10 holds id 51)",
			op: { type: "add_slot_quirk_keys", first_id: 50, second_id: 51, slot: 10, key_fill: "3CC3" },
			apply: (mm) => {
				mm.keyring.push({ slot: null, alg: 0x25, id: 50, flags: 0, key: FAKE_NEW_KEY });
				mm.keyring.push({ slot: 10, alg: 0x25, id: 51, flags: 0, key: FAKE_NEW_KEY });
				encode(mm);
				if (mm.keyring[mm.keyring.length - 2].slot !== 10) throw new Error("the slot-order quirk did not reproduce");
			} },
		{ name: "DMR Basic Privacy key of channel 13 changed",
			op: { type: "set_dmr_privacy_key", number: 13, key: 0x42 },
			apply: (mm) => { mm.channels.find((c) => c.number === 13).dmrPrivacyKey = 0x42; } },
		// stage 3b Task 6: renumbering and removal through the web app's own API (references are objects and follow)
		{ name: "renumber channel 1 to 20 (T3 channel 3's and T3 system 1's fallback follow it)",
			op: { type: "renumber", table: "channels", number: 1, to: 20 },
			apply: (mm) => { mm.channels.find((c) => c.number === 1).number = 20; } },
		{ name: "renumber T3 system 1 to 6 (channels 3 and 4 follow: their tags' system byte)",
			op: { type: "renumber", table: "systems", number: 1, to: 6 },
			apply: (mm) => { sysOf(mm, 1).number = 6; } },
		{ name: "remove T3 system 1 (channels 3 and 4 become plain DMR, receive only)",
			op: { type: "remove", table: "systems", number: 1 },
			apply: (mm) => { remove(mm, "systems", [sysOf(mm, 1)]); } },
		{ name: "remove channel 2 (P25T channel 6's and P25 system 3's fallback goes)",
			op: { type: "remove", table: "channels", number: 2 },
			apply: (mm) => { remove(mm, "channels", [mm.channels.find((c) => c.number === 2)]); } },
		{ name: "remove contact 1 (the TX contact of every channel of a kind)",
			op: { type: "remove", table: "contacts", number: 1 },
			apply: (mm) => { remove(mm, "contacts", [mm.contacts.find((c) => c.number === 1)]); } },
		{ name: "T3 channel 3 setKind 0 (plain DMR; no frequencies of its own: receive only)",
			op: { type: "set_kind", number: 3, kind: 0 },
			apply: (mm) => { setKind(mm, mm.channels.find((c) => c.number === 3), 0); } },
		{ name: "channel 13 (DMR Basic Privacy) setKind P25T (links P25 system 3; the privacy marker goes)",
			op: { type: "set_kind", number: 13, kind: 3 },
			apply: (mm) => { setKind(mm, mm.channels.find((c) => c.number === 13), 3); } },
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
