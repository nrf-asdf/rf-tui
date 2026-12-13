// The upstream settings-area merge cases (codeplug-upstream/kvmerge-cases.json; called by upstream/regen.mjs), run
// through upstream RadioFoundry's own kv.js `areaForWrite(file, radio, base)`: no forced keys (the fork's), no stock
// AES path; a write with no base (an opened file or draft, or another radio: the editor clears its baseline) sends the
// file's whole valid area.
//
// Each case is a base image (the upstream corpus), the file (what the editor sends), the radio (what the write read)
// and the editor's opening image (`edit_base`, or null: none) as patches over it, built through upstream's model API
// (decode, edit, encode) and kv.js's own writers (putKeys, putArea, setValue, encodeArea). The record is the outcome:
// "ok" with the 4 KB area the file holds afterwards, or "throws" (a RangeError and its message). `expect` is the
// choice the case is written to show (radio | file | merged); this generator checks the result against it, so a case
// that stopped showing its branch fails here.
//
// Deterministic: no clock, no randomness. Every key is a FAKE pattern.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { hex, runs, loadBases } from "./ops.mjs";

export async function writeKvMergeCases(load, outDir, commit) {
	const { CodeplugImage } = await load("codeplug/image.js");
	const { decode, encode, remove } = await load("codeplug/model.js");
	const { setKind } = await load("codeplug/channelmodes.js");
	const kv = await load("codeplug/kv.js");
	const { areaForWrite, decodeArea, putArea, putKeys, setValue, KV_ADDR, KV_SIZE } = kv;
	const { imageOf } = await loadBases(load, outDir);

	const sector = (b) => b.subarray(KV_ADDR, KV_ADDR + KV_SIZE);
	const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
	const viaModel = (bytes, f) => {
		const m = decode(new CodeplugImage(bytes.slice()));
		f(m);
		return encode(m).bytes;
	};
	const settings = (bytes, vals) => { const b = bytes.slice(); if (!putKeys(b, vals)) throw new Error("putKeys refused"); return b; };
	const entriesOf = (bytes, f) => { const b = bytes.slice(); putArea(b, f(decodeArea(b).entries)); return b; };
	const rawEntry = (bytes, key, value) => entriesOf(bytes, (es) => setValue(es, key, Uint8Array.from(value)));
	const sectorByte = (bytes, off, f) => { const b = bytes.slice(); b[KV_ADDR + off] = f(b[KV_ADDR + off]); return b; };
	const longHeader = (bytes, hdr, fill) => {
		const prev = new Uint8Array(KV_SIZE).fill(0xFF);
		prev[5] = hdr;
		prev.fill(fill, 12, hdr);
		const b = bytes.slice();
		b.set(kv.encodeArea(decodeArea(b).entries, prev), KV_ADDR);
		return b;
	};
	const eraseArea = (bytes) => { const b = bytes.slice(); b.fill(0xFF, KV_ADDR, KV_ADDR + KV_SIZE); return b; };
	const fill = (bytes, room) => {
		const used = 16 + decodeArea(bytes).entries.reduce((n, e) => n + 4 + e.value.length, 0);
		return rawEntry(bytes, 0x0B00, new Uint8Array(4096 - used - 4 - room));
	};
	const call = (fileB, radioB, baseB) => {
		const file = fileB.slice();
		try {
			areaForWrite(file, radioB, baseB ?? null);
		} catch (e) {
			if (!(e instanceof RangeError)) throw e;
			return { outcome: "throws", message: e.message };
		}
		return { outcome: "ok", area: hex(sector(file)) };
	};

	const cases = [];
	const C = (name, desc, o, expect) => {
		const b = imageOf("corpus").bytes;
		const file = o.file ?? b, radio = o.radio ?? b, editBase = o.editBase === undefined ? b : o.editBase;
		const r = call(file, radio, editBase);
		if (expect === "throws") {
			if (r.outcome !== "throws") throw new Error(`${name}: expected throws, got ${r.outcome}`);
		} else {
			if (r.outcome !== "ok") throw new Error(`${name}: expected ${expect}, got ${r.outcome} ${r.message}`);
			const got = Uint8Array.from(r.area.match(/../g), (x) => parseInt(x, 16));
			const isRadio = same(got, sector(radio)), isFile = same(got, sector(file));
			if (expect === "radio" && (!isRadio || isFile)) throw new Error(`${name}: not discriminating as radio (isRadio ${isRadio} isFile ${isFile})`);
			if (expect === "file" && (!isFile || isRadio)) throw new Error(`${name}: not discriminating as file (isRadio ${isRadio} isFile ${isFile})`);
			if (expect === "merged" && (isFile || isRadio)) throw new Error(`${name}: not discriminating as merged (isRadio ${isRadio} isFile ${isFile})`);
		}
		cases.push({
			name, desc, base: "corpus", file_patch: runs(b, file), radio_patch: runs(b, radio),
			edit_base_patch: editBase === null ? null : runs(b, editBase), expect, ...r,
		});
	};

	const P = imageOf("corpus").bytes;
	const edited = (b) => settings(b, { arsServer: 5, totWarnTone: true });
	C("radio_newer", "the radio's area is of a newer version (byte 4 = 2): the radio's, as it is, whatever the edit", { file: edited(P), radio: sectorByte(P, 4, () => 2) }, "radio");
	C("radio_newer_no_base", "the same with no base (a file sent as it is): still the radio's", { file: edited(P), radio: sectorByte(P, 4, () => 2), editBase: null }, "radio");
	C("edit_unchanged", "the edit left the area as the base had it (a plain channel's squelch): the radio's, with the key its menu changed",
		{ file: viaModel(P, (m) => { m.channels.find((c) => c.number === 1).squelch = 7; }), radio: settings(P, { callEndTone: false }) }, "radio");
	C("edit_unchanged_radio_empty", "the area unchanged from the base, and the radio has none: the radio's (the sector erased)", { radio: eraseArea(P) }, "radio");
	C("file_area_bad", "the file's area fails its CRC and differs from the base: the radio's", { file: sectorByte(P, 20, (x) => x ^ 0x55), radio: settings(P, { callEndTone: false }) }, "radio");
	C("file_area_erased", "a file without an area (another tool's, 0xFF there): never erases the radio's keys", { file: eraseArea(P), radio: settings(P, { arsServer: 9 }) }, "radio");
	C("file_area_erased_no_base", "the same with no base: the radio's", { file: eraseArea(P), radio: settings(P, { arsServer: 9 }), editBase: null }, "radio");
	C("radio_area_missing", "the edit changed the area and the radio's sector is erased: the file's", { file: edited(P), radio: eraseArea(P) }, "file");
	C("radio_area_bad", "the edit changed the area and the radio's area fails its CRC: the file's", { file: edited(P), radio: sectorByte(P, 20, (x) => x ^ 0x55) }, "file");
	C("no_base_file_as_is", "no base (an opened file: the baseline cleared) and the radio has a valid area: the file's whole area, the radio's own change lost",
		{ file: edited(P), radio: settings(P, { callEndTone: false }), editBase: null }, "file");
	C("no_base_unedited", "no base and the file as the radio's base was: still the file's, the radio's change since lost",
		{ radio: settings(P, { batteryTone: false }), editBase: null }, "file");
	{
		const base = settings(P, { arsServer: 3, ipGateway: 4 });
		C("merged_keys", "the edit set two keys; the radio's menu changed another since: the radio's area with only the edit's keys",
			{ file: settings(base, { arsServer: 5, totWarnTone: true }), radio: settings(base, { callEndTone: false, batteryTone: false }), editBase: base }, "merged");
		C("merged_key_removed", "the edit removed a key: it is removed from the radio's area, the radio's other change kept",
			{ file: settings(base, { arsServer: null }), radio: settings(base, { callEndTone: false }), editBase: base }, "merged");
		C("merged_keeps_radio_header", "the radio's area has a longer header (24 bytes): the merge keeps its length and the bytes after the CRC",
			{ file: settings(base, { arsServer: 5 }), radio: longHeader(settings(base, { callEndTone: false }), 24, 0xA5), editBase: base }, "merged");
		C("merged_both_changed_file_wins", "the radio and the edit both changed one key: the edit's value",
			{ file: settings(base, { arsServer: 5 }), radio: settings(base, { arsServer: 9, callEndTone: false }), editBase: base }, "merged");
		C("merged_radio_key_kept", "a key the edit did not change keeps the radio's value",
			{ file: settings(base, { totWarnTone: true }), radio: settings(base, { ipGateway: 8 }), editBase: base }, "merged");
		C("merged_area_full_throws", "the radio's area has 6 bytes free and the edit adds a 14-byte entry: a RangeError",
			{ file: rawEntry(base, 0x0B01, new Uint8Array(10)), radio: fill(base, 6), editBase: base }, "throws");
	}
	// the modes: systems, traffic keys and tags are entries like any other
	{
		const radio = settings(P, { callEndTone: false });
		C("merged_traffic_key_added", "the edit added a traffic key to AES North (FAKE): it reaches the radio's area with the radio's own change",
			{ file: viaModel(P, (m) => { m.systems.find((s) => s.number === 7).trafficKeys.push({ id: 9, key: "C33C".repeat(16), flags: 0 }); }), radio }, "merged");
		C("merged_tag_added", "the edit made channel 10 an AES channel: its tag travels",
			{ file: viaModel(P, (m) => setKind(m, m.channels.find((c) => c.number === 10), 5)), radio }, "merged");
		C("merged_system_removed", "the edit removed system 7 (AES North): its record, its keys and its channels' tags change in the radio's area",
			{ file: viaModel(P, (m) => remove(m, "systems", [m.systems.find((s) => s.number === 7)])), radio }, "merged");
		C("merged_radio_changed_tag_kept", "the radio's copy of channel 45's tag differs (a flag bit) and the edit touched only a scalar: the radio's tag stays",
			{ file: settings(P, { arsServer: 1 }), radio: entriesOf(radio, (es) => es.map((e) => (e.key === 0x0400 + 44 ? { key: e.key, value: Uint8Array.from(e.value, (x, i) => (i === 4 ? x ^ 0x80 : x)) } : e))) }, "merged");
	}

	writeFileSync(join(outDir, "kvmerge-cases.json"), JSON.stringify({ upstream_commit: commit, cases }, null, 1) + "\n");
}
