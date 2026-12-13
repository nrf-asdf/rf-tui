// Shared by the upstream oracle's generators (called by upstream/regen.mjs): byte patches, the op vocabulary that
// builds or edits a model, and validate()'s problems normalised. Everything runs upstream RadioFoundry's own editor
// modules (site/static/js at the commit UPSTREAM.lock [radiofoundry_site] pins), loaded through `load`.
//
// The ops are a small vocabulary the generators and the Rust tests both interpret, so one case is one sentence, not a
// JS closure the Rust side must re-implement by name. They are the fork oracle's (conformance/validate-cases.mjs), with
// the same meaning, less the fork-only ones (key, keys, boot_image), plus upstream's own:
//   ["general" | "area_key" | "sig", field, value]  m.general[field] = value (camelCase model field)
//   ["ch", {number, ...fields}]      a new channel (newChannel; tones {ctcss}/{dcs}/"none", references by number)
//   ["chset", n, {...fields}]        fields of channel n set (the same spelling as "ch")
//   ["contact" | "rxlist" | "zone" | "dtmf" | "aprs", {...}]   a new record (zones by slot)
//   ["pad", table, count]            count filler records numbered 1..count
//   ["sys", {number, type, name, ownId, needsKey, tx, sharing, fields}]   a new system (newSystem; tx and sharing
//                                    only when given, else the type's default)
//   ["sysset", n, {...}]             system n's header fields set (camelCase: name, ownId, tx, needsKey, sharing)
//   ["sysset_fields", n, {...}]      system n's type fields set (snake_case)
//   ["sysentry", n, i, {...}]        system n's i-th entry's fields set (snake_case)
//   ["ham", {number, type, name, rx_hz, tx_hz, site}]   a new system of the type's ham setup (newHamSystem)
//   ["entry", n, {cls, group, control, ...fields}]      an entry of system n: the class's fields from 32 zero octets,
//                                    then the fields given (snake_case); a class 0 entry starts chan 0, rxHz 0, txHz 0
//   ["pad_entries", n, count]        count class 0 entries of system n
//   ["traffic", n, {id, key | seed, flags}]   a traffic key added to system n (no slot yet: encode picks one)
//   ["traffic_pad", n, count, {key | seed}]   count traffic keys of IDs 0..count-1 added to system n
//   ["traffic_remove", n, id]        system n's traffic keys of that id removed
//   ["secret", n, {key, psn} | null] system n's secret
//   ["setk", ch, kind, mode?]        setKind (mode "dmr" unless given)
//   ["params", ch, {...}]            the kind's params set (snake_case keys; null removes an optional param)
//   ["chsys", ch, n | null]          the channel's system: the system numbered n, or n as a dangling number
//   ["chfb" | "sysfb", ch | n, {channel} | {stale} | null]   a fallback: a channel, a dangling number, none
//   ["tagtx" | "baseown", ch, bool]  the tag's TX / base-stands-alone flag
//   ["setting", kind, {...}]         the kind's radio-wide record (snake_case keys)
//   ["remove", table, number]        remove() of the record numbered so (a zone by its slot)
//   ["renumber", table, from, to]    the record numbered `from` takes `to` (a zone: its slot)
//   ["assign", table]                assignNumbers over the table (the editor's renumber of blanks)
//
// Deterministic: no clock, no randomness.

export const hex = (u) => [...u].map((x) => x.toString(16).padStart(2, "0")).join("");

// Contiguous differing bytes of b against a, as [offset, hex] (a byte past either end reads 0xFF)
export function runs(a, b) {
	const out = [];
	const n = Math.max(a.length, b.length);
	for (let i = 0; i < n;) {
		if ((a[i] ?? 0xFF) !== (b[i] ?? 0xFF)) {
			let j = i;
			while (j < n && (a[j] ?? 0xFF) !== (b[j] ?? 0xFF)) j++;
			out.push([i, hex(b.subarray(i, j))]);
			i = j;
		} else i++;
	}
	return out;
}

export const snakeToCamel = (k) => k.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase());
export const camel = (o) => Object.fromEntries(Object.entries(o).map(([k, v]) => [snakeToCamel(k), v]));

export async function loadOps(load) {
	const { newChannel, newContact, remove, assignNumbers } = await load("codeplug/model.js");
	const { setKind, newSystem, newHamSystem } = await load("codeplug/channelmodes.js");
	const { typeRow } = await load("codeplug/modes.js");
	const { LIMITS } = await load("codeplug/records.js");
	const { MODE_LIMITS } = await load("codeplug/channelmodes.js");
	const limitOf = (table) => (table === "systems" ? MODE_LIMITS.systems : LIMITS[table]);

	const toneText = (t) => {
		if (t == null || t === "none") return "";
		if (t.ctcss != null) return (t.ctcss / 10).toFixed(1);
		return "D" + t.dcs.code.toString(8).padStart(3, "0") + (t.dcs.inverted ? "I" : "N");
	};
	const fallbackOf = (m, x) => (x == null ? null : x.channel != null ? m.channels.find((c) => c.number === x.channel) : x.stale);

	return function apply(m, ops) {
		const ch = (n) => m.channels.find((c) => c.number === n);
		const sysOf = (n) => m.systems.find((s) => s.number === n);
		// a reference by number: the record when the model holds it, else the number as read (dangling)
		const ref = (list, n) => (n ? list.find((x) => x.number === n) ?? n : null);
		// channel fields as an op spells them, as the model holds them
		const chFields = (f) => {
			const out = { ...f };
			for (const k of ["rxTone", "txTone"]) if (k in f) out[k] = toneText(f[k]);
			if ("contact" in f) out.contact = ref(m.contacts, f.contact);
			if ("rxList" in f) out.rxList = ref(m.rxLists, f.rxList);
			if ("aprs" in f) out.aprs = ref(m.aprs, f.aprs);
			return out;
		};
		for (const [op, ...a] of ops) {
			if (op === "general" || op === "area_key" || op === "sig") m.general[a[0]] = a[1];
			else if (op === "ch") {
				const f = { ...a[0] };
				const c = newChannel({ name: `CH${f.number}`, ...f, rxTone: toneText(f.rxTone), txTone: toneText(f.txTone), contact: null, rxList: null, aprs: null, dmrId: f.dmrId ?? 0 });
				c.contact = ref(m.contacts, f.contact); c.rxList = ref(m.rxLists, f.rxList); c.aprs = ref(m.aprs, f.aprs);
				m.channels.push(c);
			} else if (op === "chset") Object.assign(ch(a[0]), chFields(a[1]));
			else if (op === "contact") m.contacts.push(newContact({ timeslot: 0, ...a[0] }));
			else if (op === "rxlist") m.rxLists.push({ number: a[0].number, name: a[0].name, contacts: a[0].contacts.map((n) => ref(m.contacts, n)) });
			else if (op === "zone") m.zones.push({ slot: a[0].slot, name: a[0].name, channels: a[0].channels.map((n) => ref(m.channels, n)) });
			else if (op === "dtmf") m.dtmfContacts.push({ ...a[0] });
			else if (op === "aprs") m.aprs.push({ ssid: 0, ...a[0] });
			else if (op === "pad") {
				const [table, count] = a;
				for (let i = 1; i <= count; i++) {
					if (table === "channels") m.channels.push(newChannel({ number: i, name: `P${i}` }));
					else if (table === "contacts") m.contacts.push(newContact({ number: i, name: `P${i}`, id: i }));
					else if (table === "rxLists") m.rxLists.push({ number: i, name: `P${i}`, contacts: [] });
					else if (table === "zones") m.zones.push({ slot: i - 1, name: `P${i}`, channels: [1] });
					else if (table === "dtmfContacts") m.dtmfContacts.push({ number: i, name: `P${i}`, code: "1" });
					else if (table === "aprs") m.aprs.push({ number: i, name: `P${i}`, comment: "" });
					else throw new Error("pad " + table);
				}
			} else if (op === "sys") {
				const f = a[0];
				const s = newSystem(m, f.type, f.name);
				Object.assign(s, { number: f.number, ownId: f.ownId ?? 0, needsKey: !!f.needsKey });
				if (f.tx != null) s.tx = f.tx;
				if (f.sharing != null) s.sharing = f.sharing;
				if (f.fields) Object.assign(s.fields, camel(f.fields));
				m.systems.push(s);
			} else if (op === "sysset") Object.assign(sysOf(a[0]), a[1]);
			else if (op === "sysset_fields") Object.assign(sysOf(a[0]).fields, camel(a[1]));
			else if (op === "sysentry") Object.assign(sysOf(a[0]).entries[a[1]], camel(a[2]));
			else if (op === "ham") {
				const f = a[0];
				const s = newHamSystem(m, f.type, { name: f.name ?? "", rxHz: f.rx_hz, txHz: f.tx_hz ?? 0, site: f.site });
				s.number = f.number;
				m.systems.push(s);
			} else if (op === "entry") {
				const [n, e] = a, s = sysOf(n), row = typeRow(s.type), cls = row?.module.classes.find((x) => x.cls === e.cls);
				const { cls: _c, group, control, ...rest } = e;
				const out = { cls: e.cls, group, control: !!control, flags: 0 };
				if (e.cls === 0) Object.assign(out, { chan: 0, rxHz: 0, txHz: 0 });
				if (cls) Object.assign(out, cls.decode(new Uint8Array(32)));
				Object.assign(out, camel(rest));
				out.raw = null;
				s.entries.push(out);
			} else if (op === "pad_entries") {
				const [n, count] = a, s = sysOf(n);
				for (let i = 0; i < count; i++) {
					const cls = typeRow(s.type).module.classes.find((x) => x.cls === 0);
					s.entries.push({ cls: 0, group: 0xFF, control: false, flags: 0, chan: 0, rxHz: 0, txHz: 0, ...cls.decode(new Uint8Array(32)), raw: null });
				}
			} else if (op === "traffic") sysOf(a[0]).trafficKeys.push({ flags: 0, ...a[1] });
			else if (op === "traffic_pad") for (let i = 0; i < a[1]; i++) sysOf(a[0]).trafficKeys.push({ id: i, flags: 0, ...a[2] });
			else if (op === "traffic_remove") { const s = sysOf(a[0]); s.trafficKeys = s.trafficKeys.filter((k) => k.id !== a[1]); }
			else if (op === "secret") sysOf(a[0]).secret = a[1] == null ? null : { ...a[1] };
			else if (op === "setk") setKind(m, ch(a[0]), a[1], a[2] ?? "dmr");
			else if (op === "params") {
				const p = ch(a[0]).params;
				for (const [k, v] of Object.entries(camel(Object.fromEntries(Object.entries(a[1]).filter(([k]) => k !== "kind"))))) {
					if (v === null) delete p[k];
					else p[k] = v;
				}
			} else if (op === "chsys") ch(a[0]).system = a[1] == null ? null : ref(m.systems, a[1]);
			else if (op === "chfb") ch(a[0]).fallback = fallbackOf(m, a[1]);
			else if (op === "sysfb") sysOf(a[0]).fallback = fallbackOf(m, a[1]);
			else if (op === "tagtx") ch(a[0]).tagTx = a[1];
			else if (op === "baseown") ch(a[0]).baseOwn = a[1];
			else if (op === "setting") m.modeSettings[a[0]] = { ...m.modeSettings[a[0]], ...camel(a[1]) };
			else if (op === "remove") {
				const [table, n] = a;
				const rec = table === "zones" ? m.zones.find((z) => z.slot === n) : m[table].find((x) => x.number === n);
				if (!rec) throw new Error(`remove: no ${table} ${n}`);
				remove(m, table, [rec]);
			} else if (op === "renumber") {
				const [table, from, to] = a;
				const rec = table === "zones" ? m.zones.find((z) => z.slot === from) : m[table].find((x) => x.number === from);
				if (!rec) throw new Error(`renumber: no ${table} ${from}`);
				if (table === "zones") rec.slot = to;
				else rec.number = to;
			} else if (op === "assign") assignNumbers(m[a[0]], limitOf(a[0]));
			else throw new Error("op " + op);
		}
	};
}

// A problem's item normalised (the record's number, a zone's slot) and its table position, as the fork oracle does
export function normaliseProblems(m, problems, messageOf = null) {
	const numberOf = (table, it) => (table === "zones" ? it.slot ?? null : it.number || null);
	return problems.map((p) => ({
		level: p.level, table: p.table, item: p.item == null ? null : numberOf(p.table, p.item), field: p.field, code: p.code, params: p.params,
		item_index: p.item == null ? null : m[p.table].indexOf(p.item),
		...(messageOf ? { message: messageOf(p) } : {}),
	}));
}

// The base images a case starts from, by name: "blank", "corpus" (this oracle's corpus.bin, written first under outDir),
// "fork-corpus" and "fork-modes-corpus" (the fork oracle's committed conformance/codeplug/corpus.bin and
// modes-corpus.bin: a fork image read by upstream's editor), and "newer" (a settings area of version 9). baseSpec
// gives what a golden records: the name, or {patch} over blank for an image built here (extra: name -> () => image)
export async function loadBases(load, outDir, extra = {}) {
	const { readFileSync } = await import("node:fs");
	const { join } = await import("node:path");
	const { CodeplugImage } = await load("codeplug/image.js");
	const { KV_ADDR } = await load("codeplug/kv.js");
	const file = (p) => new CodeplugImage(new Uint8Array(readFileSync(p)));
	const named = {
		blank: () => CodeplugImage.blank(),
		corpus: () => file(join(outDir, "corpus.bin")),
		"fork-corpus": () => file(new URL("../codeplug/corpus.bin", import.meta.url)),
		"fork-modes-corpus": () => file(new URL("../codeplug/modes-corpus.bin", import.meta.url)),
	};
	const built = {
		newer: () => { const img = CodeplugImage.blank(); img.bytes.set([0x52, 0x46, 0x4B, 0x56, 9, 16, 0, 0], KV_ADDR); return img; },
		...extra,
	};
	const imageOf = (base) => {
		const f = named[base] ?? built[base];
		if (!f) throw new Error("unknown base " + base);
		return f();
	};
	const blankBytes = CodeplugImage.blank().bytes;
	const baseSpec = (base) => (base in named ? base : { patch: runs(blankBytes, imageOf(base).bytes) });
	return { imageOf, baseSpec };
}
