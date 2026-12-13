// The upstream CSV cases (codeplug-upstream/csv-import-cases.json; called by upstream/regen.mjs), run through
// upstream RadioFoundry's own csv.js (Mode FM and DMR only; no kind columns).
//
// `detect` and `parse`: csv.js detect() and parse() on texts that exercise the header map and the RFC 4180 reader.
// `cases`: each is a base image (ops.mjs loadBases), the CSV files given to importTable (one file, its table named or
// detected) or importAll (several), and what came back, as the fork oracle records it: the result (added, updated,
// removed, problems with row, column, code, params and `skipped`, unknown headers) or `error` (not_a_table); `then`,
// later imports into the same live model; the sha256 of each file exportAll writes for the model as the import left
// it; validate() of that model (normalised as validate-cases.json is, without messages); the bytes encode then wrote
// (a patch over the base; null when encode throws) and the sha256 of each file exportAll writes for the image read
// back (the full text too where `full`).
//
// Deterministic: no clock, no randomness. Every name and number is invented.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { runs, loadBases, normaliseProblems } from "./ops.mjs";
import { join } from "node:path";

const sha = (s) => createHash("sha256").update(s).digest("hex");

const PARSE_TEXTS = [
	"a,b,c\r\n1,2,3\r\n", "﻿a;b\n1;2", "a\tb\n1\t2\n", "\"x,y\";z\n1;2", "a,b\n\n\n1,2\n\n", "a\n\"\"\n", "a,b\n,\n",
	"a,\"b\"\"c\",\"d\ne\"\r\n", "a\"b,c\n", "\"ab\"cd\"e\",f\n", "a,b\r1,2\r", "a,b", "\"unterminated,x\n1,2", "  ,  \n x , y \n",
	"", "\n\n", ";a,b\n", "名前,频率\n一,二\n",
];

const DETECT_TEXTS = [
	"Number,Name,ID,Call Type,Timeslot", "Name,Channels", "Name", "Name,Code", "Name,Contacts", "Name,RX Frequency",
	"Name,Type,TG", "Contact Name;DMR ID", "Zone,Channel Members", "Foo,Bar", "", "Name,SSID,Path 1", "Channel,RX Freq,Type",
	"Name,RX Frequency (MHz),RX RAN,YSF DT,M17 CAN", "Name,Mode,RX Frequency,NXDN Scrambler Key ID",
];

export async function writeCsvCases(load, outDir, commit) {
	const { parse, detect, importTable, importAll, exportAll, exportTable } = await load("codeplug/csv.js");
	const { decode, encode, validate, newChannel } = await load("codeplug/model.js");
	const { imageOf, baseSpec } = await loadBases(load, outDir);

	const exported = (base) => Object.fromEntries(exportAll(decode(imageOf(base))).map((f) => [f.name, f.data]));
	const CORPUS = exported("corpus");
	// the fork oracle's committed CSV export (fork Mode words and kind columns), as upstream's editor reads it
	const forkCsv = (name) => readFileSync(new URL(`../codeplug/csv/${name}`, import.meta.url), "utf8");
	const FORK = Object.fromEntries(["contacts.csv", "rx-group-lists.csv", "dtmf-contacts.csv", "aprs.csv", "channels.csv", "zones.csv"].map((n) => [n, forkCsv(n)]));
	const strip = (t) => t.replace(/^﻿/, "");
	// a file of the export with each line passed through f (header first); null drops a line
	const edit = (text, f) => strip(text).split("\r\n").filter((l) => l !== "").map(f).filter((l) => l != null).join("\r\n") + "\r\n";
	const csvRow = (cells) => cells.map((v) => (/[",\r\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v)).join(",");
	// some cells of the corpus channels export set, by channel number and header name
	const chanCells = (text, changes) => {
		const rows = parse(text);
		const head = rows[0];
		for (const [n, cells] of Object.entries(changes)) {
			const row = rows.find((r) => r[0] === n);
			for (const [h, v] of Object.entries(cells)) row[head.indexOf(h)] = v;
		}
		return rows.map(csvRow).join("\r\n") + "\r\n";
	};
	const CH = CORPUS["channels.csv"];

	const cases = [];
	// C(name, desc, base, files, { table, all, full, then }): files [[name, text]]
	const C = (name, desc, base, files, o = {}) => cases.push({ name, desc, base, files, ...o });

	// ---- round trips ----
	C("rt_corpus", "the corpus's own export, all six files, back into the corpus: no change", "corpus", Object.entries(CORPUS), { all: true });
	C("rt_corpus_reversed_and_junk", "the corpus export in reverse order, with a file of no table: imported in ORDER, the junk skipped", "corpus",
		[["notes.csv", "Foo,Bar\n1,2\n"], ...Object.entries(CORPUS).reverse()], { all: true });
	C("rt_corpus_into_blank", "the corpus export into a blank codeplug (channels of a kind become plain)", "blank", Object.entries(CORPUS), { all: true, full: true });
	C("fork_export_into_blank", "the fork oracle's six-file export into a blank codeplug: fork Mode words are bad values, kind columns unknown headers", "blank", Object.entries(FORK), { all: true, full: true });
	C("fork_export_into_corpus", "the fork oracle's channels export into the upstream corpus", "corpus", [["channels.csv", FORK["channels.csv"]]], { table: "channels", full: true });

	// ---- contacts ----
	C("contacts_edit", "contacts renamed, re-typed and re-slotted, one added, TG91 World dropped (channels and lists lose it)", "corpus",
		[["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n2,TG9 Renamed,9,Group,2\n3,Test Private,9990202,private,\n4,All Call,16777215,ALL,\n5,TG530 NZ,530,Group,\n6,TG100 NXDN,100,Private,1\n7,Unit 4000,4000,Private,\n9,通话组,4660,Group,\n,New One,1234,group,1\n"]], { full: true });
	C("contacts_bad_values", "bad and quirky values: IDs abc / 0 / 16777216 / 0x10 / 1e1, a bad call type, time slot 3, Number 2000 and 0x2", "corpus",
		[["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n1,TG91 World,abc,Group,\n2,TG9 Local,0,Group,1\n3,Test Private,16777216,Private,\n0x2,TG530 NZ,0x10,Group,2\n2000,TG100 NXDN,1e1,Broadcast,3\n4,All Call,16777215,All,\n,Fresh Bad,12345678,Group,\n,Fresh Type,77,Bogus,\n"]]);
	C("contacts_names", "names measured in characters on import: 16 Chinese characters accepted (48 bytes: validate's too_long), 17 Latin refused", "corpus",
		[["contacts.csv", "Number,Name,ID\n1,一二三四五六七八九十一二三四五六,91\n2,ABCDEFGHIJKLMNOPQ,9\n,…→⤒⤓,5\n"]], { full: true });
	C("contacts_blank_number", "TG9 Local (2) matched by name with a blank Number, TG91 World given 2: references follow", "corpus",
		[["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n,TG9 Local,9,Group,1\n2,TG91 World,91,Group,\n3,Test Private,9990202,Private,\n4,All Call,16777215,All,\n5,TG530 NZ,530,Group,2\n6,TG100 NXDN,100,Group,\n7,Unit 4000,4000,Private,\n9,通话组,4660,Group,\n"]], { full: true });
	C("contacts_duplicate_numbers", "TG91 World and TG9 Local both given 8 (no record holds it): the first keeps 8, the second gets the lowest free", "corpus",
		[["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n8,TG91 World,91,Group,\n8,TG9 Local,9,Group,1\n3,Test Private,9990202,Private,\n"]], { full: true });
	C("contacts_semicolon_aliases", "a semicolon file with alias headers", "corpus",
		[["Kontakte.csv", "﻿No;Contact Name;DMR ID;Type;TS\r\n1;TG91 World;91;Group;\r\n2;TG9 Local;9;Group;2\r\n8;Semi New;777;Private;0\r\n"]]);
	C("contacts_quotes", "quoted fields with commas, doubled quotes and a line break, blank and whitespace rows", "corpus",
		[["contacts.csv", "Number,Name,ID\r\n1,\"TG91, World\",91\r\n2,\"TG9 \"\"Local\"\"\",9\r\n\r\n   ,  ,  \r\n3,Test\"Private,9990202\r\n,\"Two\nLines\",42\r\n"]]);
	C("contacts_unknown_headers", "unknown headers, a header in parentheses only, a blank header and Name twice", "corpus",
		[["contacts.csv", "Number,Name,ID,Foo,(ignored),,Name,Bar (x)\n1,TG91 World,91,a,b,c,Second,d\n"]]);

	// ---- rx lists ----
	C("rxlists_refs", "members by name, #n, a case-insensitive name, an unknown name and a dangling #n; empty parts skipped", "corpus",
		[["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net,TG9 Local||#5| tg100 nxdn |Nobody|#99\n2,World,#1|通话组\n,New List,test private|ALL CALL\n"]]);
	C("rxlists_too_many", "a list of 33 members: the 33rd is dropped with too_many", "corpus",
		[["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net," + Array.from({ length: 33 }, (_, i) => "#" + ((i % 7) + 1)).join("|") + "\n"]]);
	C("rxlists_removed", "lists World and NXDN Groups dropped: channels lose them", "corpus",
		[["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net,TG9 Local\n"]], { full: true });

	// ---- DTMF ----
	C("dtmf_add", "DTMF contacts: a lower-case code made upper, a blank Number, a bad code, a 17-digit code, a new row with no code", "corpus",
		[["dtmf-contacts.csv", "Number,Name,Code\n1,Home,123#\n,Office2,abcd*0\n5,Bad,12E\n6,Long,12345678901234567\n,NoCode,\n3,Third,9\n"]], { full: true });
	C("dtmf_too_many", "64 DTMF contacts: too_many, and the 64th gets no number", "corpus",
		[["dtmf-contacts.csv", "Name,Code\n" + Array.from({ length: 64 }, (_, i) => `D${i + 1},${i % 10}`).join("\n") + "\n"]]);

	// ---- APRS ----
	C("aprs_edit", "APRS One edited in every column (a TX frequency, the one upstream's firmware reads); APRS Old touched and so upgraded", "corpus",
		[["aprs.csv", strip(CORPUS["aprs.csv"]).replace("1,APRS One,7,WIDE1-1,,/,>,fake,144.390,No,No,,,No,No,0", "1,APRS Uno,9,wide2-2,RELAY,\\,k,new comment,145.825,Yes,Yes,\"-41,2865\",174.7762,Yes,Yes,3").replace("4,APRS Old,7,WIDE1-1,,/,>,fake,144.390,Yes,No,,,No,No,2", "4,APRS Old,7,WIDE1-1,,/,>,fake,,Yes,No,,,No,No,1")]], { full: true });
	C("aprs_bad", "bad APRS values: paths, symbols, SSID 16, latitude 91, ambiguity 5, a long name and comment, a bad TX frequency", "corpus",
		[["aprs.csv", "Number,Name,SSID,Path 1,Path 2,Symbol Table,Symbol,Comment,Latitude,Longitude,Ambiguity,TX Frequency (MHz)\n1,APRS One,16,WIDE1-16,TOOLONGCALL,ab,é,ok,91,1,5,x\n3,APRS Nof,0,-1,A-,/,>,123456789012345678901234,0,-181,0,1000\n,TooLongName,0,,,,,,,,,\n"]]);
	C("aprs_removed", "APRS One dropped: channel 1 loses it; APRS Two renumbered 5", "corpus",
		[["aprs.csv", "Number,Name\n5,APRS Two\n3,APRS Nof\n4,APRS Old\n"]], { full: true });

	// ---- channels ----
	C("channels_plain_values", "plain-channel values: comma frequencies, Hz, power words and numbers, a 20 s timeout, bandwidth, tones, flags, location, squelch 21", "corpus",
		[["channels.csv", chanCells(CH, {
			1: { "RX Frequency (MHz)": "146,52", "TX Frequency (MHz)": "146520000", Power: "High", "Timeout (s)": "20", "Bandwidth (kHz)": "25 kHz", "RX Tone": "88,5", "TX Tone": "D23" },
			2: { Power: "mid", "Timeout (s)": "3825", "Bandwidth (kHz)": "12,5", "RX Tone": "023i", "TX Tone": "none", Squelch: "21", "Color Code": "", Timeslot: "2" },
			3: { Power: "7", "RX Tone": "-", "TX Tone": "67", "Talker Alias TS1": "3", Latitude: "-45.1234", Longitude: "170,5", "Use Location": "y", SFR: "on", "SFR A": "255", "SFR B": "64" },
			4: { "All Skip": "TRUE", "Zone Skip": "x", VOX: "1", "Tone Burst": "Yes", "No Beep": "off", "No Eco": "", DMO: "n", Roaming: "false", "DMR ID": "123", "Accept Invalid CRC": "yes" },
		})]], { full: true });
	C("channels_bad_values", "bad channel values on existing rows (kept) and new rows (skipped when the value is required): squelch 22, Mode NXDN, 1 GHz", "corpus",
		[["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX Frequency (MHz),Power,Timeout (s),Bandwidth (kHz),RX Tone,TX Tone,Squelch,Color Code,Timeslot,DMR ID,All Skip,Latitude,SFR A\n"
			+ "1,Simplex 1,FM,1000.5,abc,11,3826,20,D8N,29.9,22,16,3,0x1000000,maybe,90.5,256\n"
			+ ",Fresh Bad RX,FM,abc,146.5,,,,,,,,,,,,\n"
			+ ",Fresh Bad TX,FM,146.5,abc,Max,15,25,100.0,D777I,0,0,2,16777215,yes,-90,0\n"
			+ ",Fresh NXDN,NXDN,146.5,146.5,,,,,,,,,,,,\n"
			+ "2,CTCSS Rpt,AES,147.000,147.600,Default,0,12.5,88.5,88.5,0,1,1,,No,,0\n"
			+ ",Zero Hz,FM,0,0,,,,,,,,,,,,\n"
			+ ",Giga,FM,1000000000,999999990,,,,,,,,,,,,\n"]]);
	C("channels_mode_words", "Mode words: FM, DMR, fm, dmr, a blank (FM) and Analog (bad)", "corpus",
		[["channels.csv", "Number,Name,Mode,RX Frequency (MHz)\n1,Simplex 1,DMR,146.520\n7,DMR TS1,FM,438.100\n2,CTCSS Rpt,dmr,147.000\n3,DCS Normal,fm,147.025\n8,DMR TS2,,438.200\n4,DCS Inverted,Analog,147.050\n"]], { full: true });
	C("channels_kinds", "channels of a kind given a Mode, a frequency and RX Only through the file: the record changes, the tag stays", "corpus",
		[["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX Frequency (MHz),RX Only\n40,T3 Alpha Ch,FM,146.000,146.000,No\n45,NXDN Plain,FM,441.000,441.000,No\n48,AES North 255,DMR,431.100,431.100,No\n51,NXDN Own Base,DMR,441.300,441.300,Yes\n52,Fork YSF,FM,440.100,440.100,No\n"]], { full: true });
	C("channels_kinds_renamed", "channels of a kind renamed through the file: their tags follow", "corpus",
		[["channels.csv", "Number,Name,RX Frequency (MHz)\n45,NXDN Renamed,441.000\n48,AES Renamed,431.100\n53,Stale Old,441.400\n"]], { full: true });
	C("channels_refs", "TX Contact, RX Group List and APRS by name, #n, a loose name, an unknown name, 0 / none / -", "corpus",
		[["channels.csv", "Number,Name,RX Frequency (MHz),TX Contact,RX Group List,APRS\n1,Simplex 1,146.520,tg91 world,#2,#2\n7,DMR TS1,438.100,Nobody,none,APRS Nof\n8,DMR TS2,438.200,#3,local net,-\n17,DMR Dangling,439.000,通话组,0,#6\n"]], { full: true });
	C("channels_listen_bands", "listen-band channels through the file: new and existing rows in the air and broadcast bands, a TX in the air band", "corpus",
		[["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX Frequency (MHz),RX Only\n1,Simplex 1,FM,120.000,146.520,No\n7,DMR TS1,DMR,100.000,431.500,No\n2,CTCSS Rpt,FM,147.000,130.000,No\n,New Air,FM,118.000,,\n,New Bcast,FM,65,,No\n,Edge 137,FM,137,137,No\n"]], { full: true });
	C("channels_names", "channel names: 16 Chinese characters accepted by the import (48 bytes), font glyphs, a two-byte character", "corpus",
		[["channels.csv", "Number,Name,RX Frequency (MHz)\n1,一二三四五六七八九十一二三四五六,146.520\n2,…→⤒⤓,147.000\n,Ωmega,145.000\n"]], { full: true });
	C("channels_blank_number", "Bank One (200) matched by name with a blank Number: it takes the lowest free number, its zone membership follows", "corpus",
		[["channels.csv", edit(CH, (l) => (l.startsWith("200,Bank One,") ? l.replace(/^200,/, ",") : l))]], { full: true });
	C("channels_remove_takes_number", "DCS Normal (3) dropped; Simplex 1, CTCSS Rpt and DCS Inverted given no Number: they take 1, 2 and 3", "corpus",
		[["channels.csv", edit(CH, (l) => (l.startsWith("3,DCS Normal,") ? null : /^[124],(Simplex 1|CTCSS Rpt|DCS Inverted),/.test(l) ? l.replace(/^\d+,/, ",") : l))]], { full: true });
	C("channels_removed_fallbacks", "Simplex 1 and CTCSS Rpt dropped: channel 40's and system 1's fallbacks to them go", "corpus",
		[["channels.csv", edit(CH, (l) => (/^[12],(Simplex 1|CTCSS Rpt),/.test(l) ? null : l))]], { full: true });
	C("channels_renumber", "every channel renumbered +100 through the file: tags, fallbacks, zones and systems follow", "corpus",
		[["channels.csv", edit(CH, (l) => (/^\d+,/.test(l) ? l.replace(/^(\d+),/, (_, n) => `${Number(n) + 100},`) : l))]], { full: true });
	C("channels_named_without_required", "a channels file with no RX Frequency, its table named: imported all the same (only detect needs the required columns); the rows it lacks are removed", "corpus",
		[["channels.csv", "Number,Name,Mode\n1,Simplex 1,FM\n"]], { table: "channels" });
	C("no_table", "headers no table knows: not_a_table", "corpus", [["x.csv", "Foo,Bar\n1,2\n"]]);
	C("name_only_is_aprs", "a file of names only is detected as APRS (its only required column), and replaces the configurations", "corpus",
		[["names.csv", "Name\nAlpha\nBeta\n"]]);
	C("type_alias_detect", "\"Type\" names both the contacts' Call Type and the channels' Mode; detect picks by score", "corpus",
		[["c.csv", "Name,Type,TG\nTG91 World,Private,91\n"], ["d.csv", "Name,RX,Type\nSimplex 1,146.52,DMR\n"]], { all: true });

	// ---- zones ----
	C("zones_refs", "zones by name and #n, unknown and loose names, a new zone of only bad members (empty), the Chinese-named zone kept", "corpus",
		[["zones.csv", "Name,Channels\nLocal FM,simplex 1|#2|Nowhere|#999\n全部,#200|Bank One|wide 25K|中继台一号\nBad Only,Nope|#0\n"]], { full: true });
	C("zones_too_many_members", "a zone of 81 members: too_many, 80 kept", "corpus",
		[["zones.csv", "Name,Channels\nBig," + Array.from({ length: 81 }, () => "#1").join("|") + "\n"]]);
	C("zones_too_many_zones", "69 zones: too_many for the table", "corpus",
		[["zones.csv", "Name,Channels\n" + Array.from({ length: 69 }, (_, i) => `Z${i + 1},#1`).join("\n") + "\n"]]);
	C("zones_after_channels", "channels renamed to share a name in the same importAll: a zone naming it is ambiguous", "corpus",
		[["zones.csv", "Name,Channels\nLocal FM,Twin|#2\n"], ["channels.csv", edit(CH, (l) => (l.startsWith("1,Simplex 1,") ? l.replace("Simplex 1", "Twin") : l.startsWith("3,DCS Normal,") ? l.replace("DCS Normal", "Twin") : l))]], { all: true });

	// ---- later imports into the same model ----
	{
		const row1 = strip(CH).split("\r\n").find((l) => l.startsWith("1,Simplex 1,"));
		const ch500 = strip(CH) + row1.replace(/^1,Simplex 1,/, "500,New500,") + "\r\n";
		C("add_then_drop", "channel 500 added, then dropped by a second import", "corpus",
			[["channels.csv", ch500]], { table: "channels", full: true, then: [{ files: [["channels.csv", CH]], table: "channels" }] });
	}
	{
		// the export of a squelch-21 channel imported back (upstream's FM squelch range is 0-21)
		const m = decode(imageOf("blank"));
		m.channels.push(newChannel({ number: 1, name: "Local FM", rxHz: 146520000, txHz: 146520000, squelch: 21 }));
		C("squelch_round", "a squelch of 21 exported and imported into a blank codeplug", "blank", [["channels.csv", exportTable(m, "channels")]], { table: "channels", full: true });
	}

	// ---- run them ----
	const out = [];
	for (const c of cases) {
		const m = decode(imageOf(c.base));
		const rec = { name: c.name, desc: c.desc, base: baseSpec(c.base), files: c.files.map(([name, text]) => ({ name, text })), all: !!c.all, table: c.table ?? null };
		const run = (files, all, table) => (all ? importAll(m, files.map(([name, text]) => ({ name, text }))) : importTable(m, files[0][1], table ?? undefined));
		try {
			rec.result = run(c.files, c.all, c.table);
			if (c.then) rec.then = c.then.map((t) => ({ files: t.files.map(([name, text]) => ({ name, text })), all: !!t.all, table: t.table ?? null, result: run(t.files, t.all, t.table) }));
		} catch (e) {
			if (e.code !== "not_a_table") throw e;
			rec.error = e.code;
			out.push(rec);
			continue;
		}
		rec.model_export_sha256 = Object.fromEntries(exportAll(m).map((f) => [f.name, sha(f.data)]));
		rec.validate = normaliseProblems(m, validate(m, { bands: null, features: null }));
		let img = null;
		try { img = encode(m); } catch { /* the web editor writes nothing */ }
		rec.expect_patch = img ? runs(imageOf(c.base).bytes, img.bytes) : null;
		if (img) {
			const files = exportAll(decode(img));
			rec.export_sha256 = Object.fromEntries(files.map((f) => [f.name, sha(f.data)]));
			if (c.full) rec.export = Object.fromEntries(files.map((f) => [f.name, f.data]));
		}
		out.push(rec);
	}
	const names = new Set();
	for (const c of out) { if (names.has(c.name)) throw new Error("duplicate case " + c.name); names.add(c.name); }
	const doc = {
		upstream_commit: commit,
		detect: DETECT_TEXTS.map((text) => ({ text, table: detect(text) })),
		parse: PARSE_TEXTS.map((text) => ({ text, rows: parse(text) })),
		cases: out,
	};
	writeFileSync(join(outDir, "csv-import-cases.json"), JSON.stringify(doc, null, 1) + "\n");
}
