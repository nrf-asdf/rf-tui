// The settings-area merge cases (stage 4 Task 4), run through the web app's own functions (called by regen.mjs, written to
// codeplug/kvmerge-cases.json): kv.js `areaForWrite` and editor/files.js `stockAesAreaForWrite`. Nothing here
// re-implements either.
//
// Each case is a base image (a file the Rust test has: corpus.bin or modes-corpus.bin), the file (what the editor sends),
// the radio (what the write read) and the editor's opening image (`edit_base`, or null: no base is known) as patches over
// it, built through the web app's model API (decode, edit, encode) and kv.js's own writers (putKeys, putArea) so the
// areas are the ones the editor makes. `mode` says which function: "area" (areaForWrite, with `force_keys`) or "stock"
// (stockAesAreaForWrite). The record is the outcome: "ok" with the 4 KB area the file holds afterwards, "problem" (the
// stock function's { code, id }) or "throws" (a RangeError and its message). `expect` is the choice the case is
// written to show (radio | file | merged; the stock function's AES path always builds a merged area, though its bytes can
// equal the radio's when nothing is added); this generator checks the result against it, so a case that stopped showing
// its branch fails here.
//
// Deterministic: no clock, no randomness. Every key is a fake pattern (3C.. / C3..), never a real key.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const hex = (u) => [...u].map((x) => x.toString(16).padStart(2, "0")).join("");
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

export async function writeKvMergeCases(load, outDir, commit) {
	const { CodeplugImage } = await load("codeplug/image.js");
	const { decode, encode } = await load("codeplug/model.js");
	const { setKind } = await load("codeplug/channelmodes.js");
	const kv = await load("codeplug/kv.js");
	const { areaForWrite, decodeArea, putArea, putKeys, setValue, KV_ADDR, KV_SIZE } = kv;
	const { stockAesAreaForWrite } = await load("editor/files.js");
	const { MODE_KEY, KEY_BASE } = await load("codeplug/channelmodes.js");

	const bases = {
		corpus: () => new Uint8Array(readFileSync(join(outDir, "corpus.bin"))),
		"modes-corpus": () => new Uint8Array(readFileSync(join(outDir, "modes-corpus.bin"))),
	};
	const KEY_X = "3C".repeat(32), KEY_Y = "C3".repeat(32);
	const sector = (b) => b.subarray(KV_ADDR, KV_ADDR + KV_SIZE);
	const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);

	// the image after a model edit, through the web app's own decode and encode
	const viaModel = (bytes, f) => {
		const m = decode(new CodeplugImage(bytes.slice()));
		f(m);
		return encode(m).bytes;
	};
	// an AES key (DMR AES-256, alg 0x25) at a keyring slot
	const aes = (slot, id, key, flags = 0) => ({ slot, alg: 0x25, id, flags, key });
	const withKeys = (bytes, keys) => viaModel(bytes, (m) => { m.keyring = [...m.keyring, ...keys]; });
	// kv.js's own writers on a copy
	const settings = (bytes, vals) => { const b = bytes.slice(); if (!putKeys(b, vals)) throw new Error("putKeys refused"); return b; };
	const entriesOf = (bytes, f) => { const b = bytes.slice(); putArea(b, f(decodeArea(b).entries)); return b; };
	const rawEntry = (bytes, key, value) => entriesOf(bytes, (es) => setValue(es, key, Uint8Array.from(value)));
	const sectorByte = (bytes, off, f) => { const b = bytes.slice(); b[KV_ADDR + off] = f(b[KV_ADDR + off]); return b; };
	// the area re-encoded with a longer header (a later version's fields, kept as found: kv.js encodeArea `prev`)
	const longHeader = (bytes, hdr, fill) => {
		const prev = new Uint8Array(KV_SIZE).fill(0xFF);
		prev[5] = hdr;
		prev.fill(fill, 12, hdr);
		const b = bytes.slice();
		b.set(kv.encodeArea(decodeArea(b).entries, prev), KV_ADDR);
		return b;
	};
	const eraseArea = (bytes) => { const b = bytes.slice(); b.fill(0xFF, KV_ADDR, KV_ADDR + KV_SIZE); return b; };

	// the call: the file's bytes are changed in place, as the editor's are
	const call = (mode, fileB, radioB, baseB, forceKeys) => {
		const file = fileB.slice();
		try {
			if (mode === "stock") {
				const problem = stockAesAreaForWrite(file, radioB, baseB ?? undefined);
				if (problem) return { outcome: "problem", code: problem.code, id: problem.id ?? null };
			} else {
				areaForWrite(file, radioB, baseB ?? undefined, { forceKeys });
			}
		} catch (e) {
			if (!(e instanceof RangeError)) throw e;
			return { outcome: "throws", message: e.message };
		}
		return { outcome: "ok", area: hex(sector(file)) };
	};

	// the editor's own selection of keys to force (editor/app.js:1155)
	const forcedBy = (bytes) => decode(new CodeplugImage(bytes.slice())).channels
		.filter((ch) => ch.kind && ch.number && ch.system == null).map((ch) => MODE_KEY.tag + ch.number - 1);

	// the area with one more entry (key 0x0B00) that leaves `room` bytes of the sector free
	const fill = (bytes, room) => {
		const used = 16 + decodeArea(bytes).entries.reduce((n, e) => n + 4 + e.value.length, 0);
		return rawEntry(bytes, 0x0B00, new Uint8Array(4096 - used - 4 - room));
	};

	const cases = [];
	// C(name, desc, mode, baseName, {file, radio, editBase (null: none), force}, expect)
	const C = (name, desc, mode, baseName, o, expect) => {
		const b = bases[baseName]();
		const file = o.file ?? b, radio = o.radio ?? b, editBase = o.editBase === undefined ? b : o.editBase;
		const force = o.force ?? [];
		const r = call(mode, file, radio, editBase, force);
		if (expect === "problem" || expect === "throws") {
			if (r.outcome !== expect) throw new Error(`${name}: expected ${expect}, got ${r.outcome}`);
		} else {
			if (r.outcome !== "ok") throw new Error(`${name}: expected ${expect}, got ${r.outcome} ${r.message ?? r.code}`);
			const got = Uint8Array.from(r.area.match(/../g), (x) => parseInt(x, 16));
			const isRadio = same(got, sector(radio)), isFile = same(got, sector(file));
			if (expect === "radio" && (!isRadio || isFile)) throw new Error(`${name}: not discriminating as radio (isRadio ${isRadio} isFile ${isFile})`);
			if (expect === "file" && (!isFile || isRadio)) throw new Error(`${name}: not discriminating as file (isRadio ${isRadio} isFile ${isFile})`);
			if (expect === "merged" && !o.loose && (isFile || isRadio)) throw new Error(`${name}: not discriminating as merged (isRadio ${isRadio} isFile ${isFile})`);
		}
		cases.push({
			name, desc, mode, base: baseName,
			file_patch: runs(b, file), radio_patch: runs(b, radio),
			edit_base_patch: editBase === null ? null : runs(b, editBase),
			force_keys: force, expect, ...r,
		});
	};

	const M = bases["modes-corpus"](), P = bases.corpus();
	const edited = (b) => settings(b, { arsServer: 5, totWarnTone: true });

	// ---- areaForWrite ----
	C("radio_newer", "the radio's area is of a newer version (byte 4 = 2): the radio's, as it is, whatever the edit", "area", "corpus",
		{ file: edited(P), radio: sectorByte(P, 4, () => 2) }, "radio");
	C("radio_newer_edit_unchanged", "radio newer and the file's area is the base's: still the radio's", "area", "corpus",
		{ radio: sectorByte(P, 4, () => 2) }, "radio");
	{
		// the editor's base is the image it opened: what a model encodes to is the same bytes again, unlike corpus.bin's own
		const N = viaModel(M, () => {});
		C("edit_unchanged", "the edit left the area as the base had it (a plain channel's squelch; renaming one would change the name checks the settings area holds): the radio's, with the key its menu changed", "area", "modes-corpus",
			{ file: viaModel(N, (m) => { m.channels.find((c) => c.number === 1).squelch = 7; }), radio: settings(N, { callEndTone: true }), editBase: N }, "radio");
	}
	C("edit_unchanged_radio_empty", "the area unchanged from the base, and the radio has none: the radio's (the sector erased)", "area", "corpus",
		{ radio: eraseArea(P) }, "radio");
	C("file_area_bad", "the file's area fails its CRC (a byte of its data flipped) and differs from the base: the radio's", "area", "corpus",
		{ file: sectorByte(P, 20, (x) => x ^ 0x55), radio: settings(P, { callEndTone: true }) }, "radio");
	C("file_area_erased", "a file without an area (another tool's, 0xFF there): never erases the radio's keys", "area", "corpus",
		{ file: eraseArea(P), radio: settings(P, { arsServer: 9 }) }, "radio");
	C("radio_area_missing", "the edit changed the area and the radio's sector is erased: the file's", "area", "corpus",
		{ file: edited(P), radio: eraseArea(P) }, "file");
	C("radio_area_bad", "the edit changed the area and the radio's area fails its CRC: the file's", "area", "corpus",
		{ file: edited(P), radio: sectorByte(P, 20, (x) => x ^ 0x55) }, "file");
	C("no_base_file_as_is", "no base is given (a file sent as it is) and the radio has a valid area: the file's", "area", "corpus",
		{ file: edited(P), radio: settings(P, { callEndTone: true }), editBase: null }, "file");
	{
		const base = settings(P, { arsServer: 3, ipGateway: 4 });
		C("merged_keys", "the edit set two keys; the radio's menu changed another since: the radio's area with only the edit's keys", "area", "corpus",
			{ file: settings(base, { arsServer: 5, totWarnTone: true }), radio: settings(base, { callEndTone: true, batteryTone: true }), editBase: base }, "merged");
		C("merged_key_removed", "the edit removed a key: it is removed from the radio's area, the radio's other change kept", "area", "corpus",
			{ file: settings(base, { arsServer: null }), radio: settings(base, { callEndTone: true }), editBase: base }, "merged");
		const longRadio = longHeader(settings(base, { callEndTone: true }), 24, 0xA5);
		C("merged_keeps_radio_header", "the radio's area has a longer header (24 bytes, a later version's fields): the merge keeps its length and the bytes after the CRC as found", "area", "corpus",
			{ file: settings(base, { arsServer: 5 }), radio: longRadio, editBase: base }, "merged");
		C("merged_both_changed_file_wins", "the radio and the edit both changed one key: the edit's value", "area", "corpus",
			{ file: settings(base, { arsServer: 5 }), radio: settings(base, { arsServer: 9, callEndTone: true }), editBase: base }, "merged");
		C("merged_radio_key_kept", "a key the edit did not change keeps the radio's value, whatever the base said", "area", "corpus",
			{ file: settings(base, { totWarnTone: true }), radio: settings(base, { ipGateway: 8 }), editBase: base }, "merged");
	}
	// forceKeys: the file's channel-mode tags travel even when the edit left the area as the base had it
	{
		const tag = (bytes, key, f) => entriesOf(bytes, (es) => es.map((e) => (e.key === key ? { key, value: f(e.value) } : e)));
		const radioTag = tag(M, 0x404, (v) => Uint8Array.from(v, (x, i) => (i === 3 ? x ^ 0x01 : x)));
		const radioBoth = settings(radioTag, { callEndTone: true });
		C("force_unchanged_not_forced", "the file's tag was changed on the radio since the base and nothing forces it: the radio's area", "area", "modes-corpus",
			{ radio: radioBoth }, "radio");
		C("forced_key_restored", "the same, forcing tag 0x404 (a channel of a kind with no system): the file's tag over the radio's, the radio's other change kept", "area", "modes-corpus",
			{ radio: radioBoth, force: [0x404] }, "merged");
		C("forced_as_the_editor_picks", "the keys the editor itself forces (every channel of a kind with no system)", "area", "modes-corpus",
			{ radio: radioBoth, force: forcedBy(M) }, "merged");
		C("forced_key_absent_ignored", "a forced key the file's area does not hold is dropped from the forced set: the radio's area", "area", "modes-corpus",
			{ radio: radioBoth, force: [0x4F0] }, "radio");
		C("forced_file_invalid", "forced keys but the file's area is erased: no key is forced, the radio's", "area", "modes-corpus",
			{ file: eraseArea(M), radio: radioBoth, force: [0x404] }, "radio");
		C("forced_radio_empty", "forced keys and the radio has no area: the file's", "area", "modes-corpus",
			{ radio: eraseArea(M), force: [0x404] }, "file");
		C("forced_radio_newer_throws", "forced keys with a radio area of a newer version: refused (a RangeError)", "area", "modes-corpus",
			{ radio: sectorByte(M, 4, () => 2), force: [0x404] }, "throws");
		// the model's own way to a tag the file carries: setKind on a plain channel
		const kinded = viaModel(M, (m) => setKind(m, m.channels.find((c) => c.number === 14), 2));
		C("forced_model_edit", "channel 14 made a P25 channel through the model (the edit changed the area), forced as the editor does", "area", "modes-corpus",
			{ file: kinded, radio: settings(M, { callEndTone: true }), force: forcedBy(kinded) }, "merged");
	}
	{
		// a radio area too full for the file's keys: the merge does not fit
		const baseK = settings(P, { arsServer: 3 });
		C("merged_area_full_throws", "the radio's area is nearly full and the edit adds a key that does not fit: a RangeError, as the web app throws it", "area", "corpus",
			{ file: settings(baseK, { totWarnTone: true, ipGateway: 1 }), radio: fill(baseK, 6), editBase: baseK }, "throws");
	}

	// ---- stockAesAreaForWrite ----
	C("stock_no_aes", "no AES key in the file: it is areaForWrite's choice, the radio's (the area unchanged from the base)", "stock", "corpus",
		{ radio: settings(P, { callEndTone: true }) }, "radio");
	C("stock_no_aes_file_edited", "no AES key in the file, the edit changed a setting: areaForWrite's merge", "stock", "corpus",
		{ file: settings(P, { arsServer: 5 }), radio: settings(P, { callEndTone: true }) }, "merged");
	{
		const radioKey = aes(0, 7, KEY_X);
		C("stock_aes_new_id", "the file's AES key has an ID the radio lacks: added at the first free slot after the radio's keys", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: withKeys(P, [radioKey]) }, "merged");
		C("stock_aes_new_id_with_edit", "the same, with a setting the edit changed: both reach the radio's area", "stock", "corpus",
			{ file: settings(withKeys(P, [aes(0, 9, KEY_Y)]), { arsServer: 5 }), radio: settings(withKeys(P, [radioKey]), { callEndTone: true }) }, "merged");
		C("stock_aes_slot_skips_used", "the radio's keys fill slots 0 and 1: the new key takes slot 2", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: withKeys(P, [radioKey, aes(1, 8, KEY_X)]) }, "merged");
		C("stock_aes_same_key", "the file's key has the radio's ID and the same key (flags differ): nothing added", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 7, KEY_X, 1)]), radio: withKeys(P, [aes(3, 7, KEY_X)]), loose: true }, "merged");
		C("stock_aes_clash", "the file's key has the radio's ID and another key: radio_conflict with the ID", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 7, KEY_Y)]), radio: withKeys(P, [radioKey]) }, "problem");
		C("stock_aes_clash_second", "the first of two keys is fine, the second clashes: radio_conflict names the second's ID", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y), aes(1, 7, KEY_Y)]), radio: withKeys(P, [radioKey]) }, "problem");
		C("stock_aes_radio_duplicate_id", "the radio holds two keys of the ID the file's key has: radio_conflict, even for the same key", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 7, KEY_X)]), radio: withKeys(P, [aes(0, 7, KEY_X), aes(1, 7, KEY_X)]) }, "problem");
		C("stock_aes_keeps_radio_header", "the radio's area has a longer header: the stock merge keeps it as found too", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: longHeader(withKeys(P, [radioKey]), 24, 0xA5) }, "merged");
		const p25 = (slot, id, key) => ({ slot, alg: 0x84, id, flags: 0, key });
		C("stock_p25_key_is_not_aes", "a P25 key (alg 0x84) in the file is no AES key: areaForWrite's merge, the file's key over the radio's at that slot, no conflict", "stock", "corpus",
			{ file: withKeys(P, [p25(0, 5, KEY_X)]), radio: settings(withKeys(P, [p25(0, 5, KEY_Y)]), { callEndTone: true }) }, "merged");
		C("stock_short_record_is_not_aes", "a 4-byte record that starts FF 25 (one short of a key's header) is no AES key", "stock", "corpus",
			{ file: rawEntry(P, KEY_BASE + 5, [0xFF, 0x25, 9, 0]), radio: withKeys(P, [radioKey]) }, "merged");
		{
			const held = withKeys(P, [aes(0, 7, KEY_X)]);
			C("stock_base_holds_the_key", "the editor's base already held the radio's key (the file came from this radio) and brings another: the base's key is taken out like the file's, nothing of the radio's is dropped", "stock", "corpus",
				{ file: withKeys(P, [aes(0, 7, KEY_X), aes(1, 9, KEY_Y)]), radio: settings(held, { callEndTone: true }), editBase: held }, "merged");
		}
		C("stock_radio_area_newer", "the radio's area is of a newer version and the file holds an AES key: radio_area", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: sectorByte(withKeys(P, [radioKey]), 4, () => 2) }, "problem");
		C("stock_radio_area_missing", "the radio has no area: the file's keys are added to an empty one", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: eraseArea(P) }, "merged");
		// the edit's own entry at a key the radio holds an AES key at: the merge would overwrite it
		const clobber = rawEntry(withKeys(P, [aes(3, 9, KEY_Y)]), KEY_BASE, [0x00, 0x01, 0x02]);
		C("stock_merge_changes_radio_key", "a non-AES entry of the file's at the radio's AES key's record, changed since the base: the merge would overwrite the radio's key, radio_conflict with its ID", "stock", "corpus",
			{ file: clobber, radio: withKeys(P, [radioKey]) }, "problem");
		C("stock_area_full_throws", "the radio's area has room for ten bytes and the key needs 41: a RangeError, as the web app throws it", "stock", "corpus",
			{ file: withKeys(P, [aes(0, 9, KEY_Y)]), radio: fill(withKeys(P, [radioKey]), 10) }, "throws");
	}

	writeFileSync(join(outDir, "kvmerge-cases.json"), JSON.stringify({ webapp_commit: commit, cases }, null, 1) + "\n");
}
