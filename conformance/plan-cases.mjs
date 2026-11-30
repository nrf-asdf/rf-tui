// The write-planner cases (stage 4 Task 3), run through the web app's own planner (called by regen.mjs, written to
// codeplug/plan-cases.json). The planner is transport.js's CPS plan: keepIdentity() when the radio's name, DMR ID and
// boot text are kept, then changes(want, have, writeRanges()), which is what CpsSerial.cpsPlan and editor/app.js's
// planWrite call. Nothing here re-implements it.
//
// Each case is a base image (a file the Rust test has: corpus.bin or modes-corpus.bin, or the blank image), `have` and
// `want` as patches over it (lists of [offset, hex] runs), the options, and the plan the web app made: [image address,
// hex] per run, in address order (the web app groups by 4 KB sector, in the same order). An edit is made through the
// web app's model API (decode, edit, encode) where it is a model edit, and as raw byte flips where the case is about
// the planner's own boundaries (merge threshold, sector, KEEP_OUT, region bounds).
//
// Deterministic: no clock, no randomness. Every name, number and key is invented.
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

export async function writePlanCases(load, outDir, commit) {
	const { CodeplugImage } = await load("codeplug/image.js");
	const { decode, encode, newChannel } = await load("codeplug/model.js");
	const { setKind, newSystem } = await load("codeplug/channelmodes.js");
	const { importTable } = await load("codeplug/csv.js");
	const { changes, writeRanges, keepIdentity } = await load("codeplug/transport.js");

	const bases = {
		blank: () => CodeplugImage.blank().bytes,
		corpus: () => new Uint8Array(readFileSync(join(outDir, "corpus.bin"))),
		"modes-corpus": () => new Uint8Array(readFileSync(join(outDir, "modes-corpus.bin"))),
	};
	// the image after a model edit, through the web app's own decode and encode
	const viaModel = (base, f) => {
		const m = decode(new CodeplugImage(bases[base]().slice()));
		f(m);
		return encode(m).bytes;
	};
	// the image with each given byte flipped (xor 0x55: always a change)
	const flip = (base, addrs) => {
		const b = bases[base]().slice();
		for (const a of addrs) b[a] ^= 0x55;
		return b;
	};
	const span = (a, b) => Array.from({ length: b - a }, (_, i) => a + i);
	const chan = (m, n) => m.channels.find((c) => c.number === n);

	const cases = [];
	// C(name, desc, base, have bytes | null (the base), want bytes | null (the base), opts)
	const C = (name, desc, base, have, want, opts = {}) => {
		const b = bases[base]();
		const h = have ?? b, w = want ?? b;
		const o = { keep_identity: !!opts.keep_identity };
		// the web app's plan: a CodeplugImage want (with the radio's identity kept when asked), changes() over writeRanges()
		let wantImage = new CodeplugImage(w.slice());
		if (o.keep_identity) wantImage = keepIdentity(wantImage, new CodeplugImage(h.slice()));
		const plan = changes(wantImage.bytes, h, writeRanges());
		const flat = plan.flatMap(([sector, rs]) => rs.map(([addr, d]) => {
			if (Math.floor(addr / 4096) !== sector / 4096 || Math.floor((addr + d.length - 1) / 4096) !== sector / 4096) throw new Error("run leaves its sector: " + name);
			return [addr, hex(d)];
		}));
		for (let i = 1; i < flat.length; i++) if (flat[i][0] <= flat[i - 1][0]) throw new Error("runs out of order: " + name);
		cases.push({ name, desc, base, have_patch: runs(b, h), want_patch: runs(b, w), opts: o, runs: flat });
	};

	// ---- the trivial ones ----
	C("identical", "have and want the same: an empty plan", "corpus", null, null);
	C("identical_blank", "the blank image on both sides", "blank", null, null);
	C("one_byte", "one byte of channel 1's name", "corpus", null, flip("corpus", [0x3790]));
	C("one_byte_first_of_region", "the first byte of the first region (0x80)", "corpus", null, flip("corpus", [0x80]));

	// ---- the hotspot: channel 1 retuned, frequencies only ----
	{
		const setHz = (hz) => (m) => { const c = chan(m, 1); c.rxHz = hz; c.txHz = hz; };
		const have = viaModel("corpus", setHz(145123450));
		C("hotspot_freq_only", "channel 1 (bank 0 at 0x3790, frequencies at 0x37A0) from 145.12345 MHz to 432.775 MHz: one run of the 8 frequency bytes", "corpus",
			have, viaModel("corpus", setHz(432775000)));
		C("hotspot_freq_rx_only", "channel 1's RX frequency alone", "corpus", have, viaModel("corpus", (m) => { chan(m, 1).rxHz = 432775000; chan(m, 1).txHz = 145123450; }));
	}

	// ---- the radio's real hotspot edit: 438.600 -> 432.775 MHz. The first and last frequency bytes (00, 43) are
	// the same in both, so the web app plans 6 bytes from record+0x11 (0x37A1 for channel 1), not 8 ----
	{
		const at = (rx, tx) => (m) => { const c = chan(m, 1); c.rxHz = rx; c.txHz = tx; };
		const have = viaModel("corpus", at(438600000, 438600000));
		C("hotspot_real_438600", "channel 1 from 438.600 to 432.775 MHz, RX and TX: one run of 6 bytes at 0x37A1", "corpus", have, viaModel("corpus", at(432775000, 432775000)));
		C("hotspot_real_rx_only", "the same, RX only: 2 bytes at 0x37A1", "corpus", have, viaModel("corpus", at(432775000, 438600000)));
		C("hotspot_real_tx_only", "the same, TX only: 2 bytes at 0x37A5", "corpus", have, viaModel("corpus", at(438600000, 432775000)));
	}
	// ---- a channel record that straddles a sector: channel 194 at 0x9BFF8 (record 56 bytes, to 0x9C030) and 39 at 0x3FE0
	// (to 0x4018). Fields on both sides of the boundary change ----
	for (const [n, sector] of [[194, "0x9C000"], [39, "0x4000"]]) {
		const add = (m) => m.channels.push(newChannel({ number: n, name: "STRADDLE" + n, rxHz: 438600000, txHz: 438600000, squelch: 3 }));
		const have = viaModel("corpus", add);
		C(`straddle_channel_${n}`, `channel ${n}'s record crosses ${sector}: name, frequencies and squelch change, with runs on both sides of it`, "corpus", have,
			viaModel("corpus", (m) => { add(m); const c = chan(m, n); c.name = "MOVED" + n; c.rxHz = 432775000; c.txHz = 432775000; c.squelch = 9; }));
	}

	// ---- the merge threshold: runs closer than 16 bytes become one, the bytes between from want ----
	for (const d of [15, 16, 17, 18]) {
		C(`gap_offset_${d}`, `two flipped bytes ${d} apart (${d - 1} unchanged between): ${d <= 16 ? "one run" : "two runs"}`,
			"corpus", null, flip("corpus", [0x7700, 0x7700 + d]));
	}
	C("gap_three_runs", "flips at 0, 16, 33 and 49 from 0x7800: the first two merge, the others stand", "corpus", null, flip("corpus", [0x7800, 0x7810, 0x7821, 0x7831]));
	C("gap_chain", "flips every 16 bytes from 0x7900, six of them: one run", "corpus", null, flip("corpus", [0, 16, 32, 48, 64, 80].map((x) => 0x7900 + x)));
	C("gap_across_have_equal_want_differs_back", "a flipped run, 20 unchanged, a flipped run: two runs", "corpus", null, flip("corpus", [0x7A00, 0x7A01, 0x7A16, 0x7A17]));

	// ---- sectors ----
	C("cross_0x4000", "five flipped bytes across 0x4000: split at the sector, 2 + 3 bytes", "corpus", null, flip("corpus", span(0x3FFE, 0x4003)));
	C("cross_0x4000_gap", "flips at 0x3FFF and 0x4000: two runs of one byte", "corpus", null, flip("corpus", [0x3FFF, 0x4000]));
	C("cross_two_sectors", "a long flip from 0x7FF0 to 0x9010: runs split at 0x8000 and 0x9000", "corpus", null, flip("corpus", span(0x7FF0, 0x9010)));
	C("sector_end_merge_not_across", "flips at 0x7FF0 and 0x8000 (16 apart): split at the sector though the gap is merge-sized", "corpus", null, flip("corpus", [0x7FF0, 0x8000]));
	C("sector_start_edit", "a flip at a sector's first byte", "corpus", null, flip("corpus", [0x9000]));
	C("sector_last_edit", "a flip at a sector's last byte", "corpus", null, flip("corpus", [0x8FFF]));
	C("whole_sector", "every byte of the sector 0x8000 flipped: one run of 4096", "corpus", null, flip("corpus", span(0x8000, 0x9000)));
	C("flash_image_sectors", "flips in the flash image: 0x20000 and 0x9B000 and the last byte of the last region", "corpus", null, flip("corpus", [0x20000, 0x9B000, 0xAEE5F]));

	// ---- KEEP_OUT 0x604B..0x6060 ----
	C("keep_out_inside", "flips only inside KEEP_OUT: nothing is planned", "corpus", null, flip("corpus", span(0x604B, 0x6060)));
	C("keep_out_edge_before", "flips at 0x604A (the byte before KEEP_OUT) and inside it: the run ends at 0x604B", "corpus", null, flip("corpus", span(0x6046, 0x6060)));
	C("keep_out_run_cut", "a long flip from 0x6000 into KEEP_OUT: cut at 0x604B", "corpus", null, flip("corpus", span(0x6000, 0x6060)));
	C("keep_out_next_to_run", "a flip at 0x6049 and one at 0x6050: the second vanishes, no merge across", "corpus", null, flip("corpus", [0x6049, 0x6050]));
	C("keep_out_last_byte", "a flip at 0x605F, KEEP_OUT's last byte: nothing", "corpus", null, flip("corpus", [0x605F]));

	// ---- region bounds: [0x80,0x6060) [0x7500,0xB000) [0xE000,0xF000) [0x20000,0x211A0) [0x9B000,0xAEE60) ----
	const inside = [0x80, 0x604A, 0x7500, 0xAFFF, 0xE000, 0xEFFF, 0x20000, 0x2119F, 0x9B000, 0xAEE5F];
	const outside = [0x0, 0x7F, 0x6060, 0x74FF, 0xB000, 0xDFFF, 0xF000, 0x1FFFF, 0x211A0, 0x9AFFF, 0xAEE60, 0xAEE61];
	C("region_edges_in", "the first and last byte of every region (KEEP_OUT cut from the first)", "corpus", null, flip("corpus", inside));
	for (const a of outside) C(`region_edge_out_0x${a.toString(16).toUpperCase()}`, `a flip at 0x${a.toString(16).toUpperCase()}, outside every region: nothing`, "corpus", null, flip("corpus", [a]));
	C("region_edge_out_run_cut", "a flip from 0x7480 to 0x7580: only the part from 0x7500 is planned", "corpus", null, flip("corpus", span(0x7480, 0x7580)));
	C("region_edge_out_run_cut_end", "a flip from 0xAEE50 to 0xAEE70: cut at 0xAEE60", "corpus", null, flip("corpus", span(0xAEE50, 0xAEE70)));
	C("region_edge_out_run_cut_settings", "a flip from 0xDFF0 to 0xE010 and 0xEFF0 to 0xF010: the settings area's edges", "corpus", null, flip("corpus", [...span(0xDFF0, 0xE010), ...span(0xEFF0, 0xF010)]));
	C("region_gap_not_merged", "flips at 0x7500, 0xAFFF and 0xE000: three runs, one per region", "corpus", null, flip("corpus", [0xAFFF, 0xE000, 0x7500]));

	// ---- the VFO region 0x7590..0x7600 (the planner has no special case: verify ignores it, plan does not) ----
	C("vfo_region_edit", "a flip across the VFO pair 0x7590..0x7600: planned like any other bytes", "corpus", null, flip("corpus", span(0x7595, 0x75A0)));
	C("vfo_region_whole", "every byte of the VFO region", "corpus", null, flip("corpus", span(0x7590, 0x7600)));

	// ---- identity: name and DMR ID (0xE0..0xEC) and boot text (0x7540..0x7560) ----
	{
		const ident = (m) => { m.general.radioName = "ZL9NEW"; m.general.dmrId = 9990777; m.general.bootLine1 = "HELLO"; };
		const identPlus = (m) => { ident(m); chan(m, 5).name = "RENAMED5"; };
		const edited = viaModel("corpus", ident);
		C("identity_off", "the radio's name, DMR ID and boot line changed in want, keep_identity off: they are written", "corpus", null, edited);
		C("identity_on", "the same with keep_identity on: the radio's own are kept, nothing is planned", "corpus", null, edited, { keep_identity: true });
		const plus = viaModel("corpus", identPlus);
		C("identity_on_plus_channel", "identity and a channel rename, keep_identity on: only the rename", "corpus", null, plus, { keep_identity: true });
		C("identity_off_plus_channel", "the same with keep_identity off", "corpus", null, plus);
		const radio = viaModel("corpus", (m) => { m.general.radioName = "OTHERRADIO"; m.general.dmrId = 123456; m.general.bootLine2 = "RADIO TWO"; });
		C("identity_have_differs_on", "the radio holds another name, ID and boot text than the file (want = the corpus), keep_identity on: nothing", "corpus", radio, null, { keep_identity: true });
		C("identity_have_differs_off", "the same with keep_identity off: the file's identity overwrites the radio's", "corpus", radio, null);
		C("identity_raw_edges", "flips at the first and last byte of each identity range and one past, keep_identity on", "corpus", null,
			flip("corpus", [0xDF, 0xE0, 0xEB, 0xEC, 0x753F, 0x7540, 0x755F, 0x7560]), { keep_identity: true });
		C("identity_raw_edges_off", "the same, keep_identity off", "corpus", null, flip("corpus", [0xDF, 0xE0, 0xEB, 0xEC, 0x753F, 0x7540, 0x755F, 0x7560]));
		C("identity_modes_on", "the modes corpus: name and ID changed, keep_identity on", "modes-corpus", null, viaModel("modes-corpus", ident), { keep_identity: true });
	}

	// ---- the settings area (0xE000) ----
	C("settings_area_model", "arsServer set through the model: a run in the settings sector", "corpus", null, viaModel("corpus", (m) => { m.general.arsServer = 5; }));
	C("settings_area_raw", "a flip at the start and the end of the settings area", "corpus", null, flip("corpus", [0xE000, 0xEFFF]));
	C("settings_area_blank", "the blank image with arsServer set", "blank", null, viaModel("blank", (m) => { m.general.arsServer = 3; }));

	// ---- the 3a and 3b corpora, edited through the web app's API ----
	C("corpus_setkind_nxdn", "corpus: channel 5 setKind NXDN", "corpus", null, viaModel("corpus", (m) => setKind(m, chan(m, 5), 4)));
	C("corpus_setkind_p25", "corpus: channel 5 setKind P25", "corpus", null, viaModel("corpus", (m) => setKind(m, chan(m, 5), 2)));
	C("corpus_rename_and_freq", "corpus: channel 2 renamed and retuned, channel 20 renamed", "corpus", null, viaModel("corpus", (m) => { chan(m, 2).name = "RETUNED"; chan(m, 2).rxHz = 147150000; if (chan(m, 20)) chan(m, 20).name = "TWENTY"; }));
	C("corpus_csv_channels", "corpus: a channels CSV renames channel 1, retunes channel 2 and adds a channel", "corpus", null, viaModel("corpus", (m) => {
		importTable(m, "Number,Name,RX Frequency (MHz),TX Frequency (MHz)\n1,Csv One,146.700,146.100\n2,CTCSS Rpt,147.050,147.650\n,Csv New,433.500,433.500\n", "channels");
	}));
	C("corpus_csv_contacts", "corpus: a contacts CSV renames, adds and drops contacts", "corpus", null, viaModel("corpus", (m) => {
		importTable(m, "Number,Name,ID,Call Type,Timeslot\n1,TG91 Csv,91,Group,\n2,TG9 Local,9,Group,2\n,New One,1234,Group,1\n", "contacts");
	}));
	C("corpus_csv_zones", "corpus: a zones CSV", "corpus", null, viaModel("corpus", (m) => {
		importTable(m, "Name,Channels\nLocal FM,simplex 1|#2\nNew Zone,#3|#4\n", "zones");
	}));
	C("corpus_csv_keep_identity", "corpus: a channels CSV, keep_identity on (identity unchanged: no effect)", "corpus", null, viaModel("corpus", (m) => {
		importTable(m, "Number,Name,RX Frequency (MHz)\n3,Csv Three,146.800\n", "channels");
	}), { keep_identity: true });
	C("modes_setkind_p25t", "modes corpus: channel 13 setKind P25T", "modes-corpus", null, viaModel("modes-corpus", (m) => setKind(m, chan(m, 13), 3)));
	C("modes_setkind_clear", "modes corpus: channel 3 setKind 0", "modes-corpus", null, viaModel("modes-corpus", (m) => setKind(m, chan(m, 3), 0)));
	C("modes_system_rename", "modes corpus: system 1 renamed", "modes-corpus", null, viaModel("modes-corpus", (m) => { m.systems[0].name = "SYSRENAMED"; }));
	C("modes_system_new", "modes corpus: a new T3 system", "modes-corpus", null, viaModel("modes-corpus", (m) => { m.systems.push(newSystem(m, 1, "NEWSYS")); }));
	C("modes_csv_channels", "modes corpus: a channels CSV retunes two channels", "modes-corpus", null, viaModel("modes-corpus", (m) => {
		importTable(m, "Number,Name,RX Frequency (MHz)\n1,FB Analog,146.600\n2,FB Second,146.610\n", "channels");
	}));
	C("modes_edit_both_ways", "modes corpus, have edited and want edited differently", "modes-corpus", viaModel("modes-corpus", (m) => setKind(m, chan(m, 13), 3)),
		viaModel("modes-corpus", (m) => { m.systems[0].name = "SYSB"; chan(m, 2).name = "CHB"; }));
	C("blank_to_corpus", "the blank image to the corpus: everything the regions hold", "blank", null, bases.corpus());
	C("corpus_to_blank", "the corpus to the blank image", "corpus", null, bases.blank());

	const names = new Set();
	for (const c of cases) { if (names.has(c.name)) throw new Error("duplicate case " + c.name); names.add(c.name); }
	writeFileSync(join(outDir, "plan-cases.json"), JSON.stringify({ webapp_commit: commit, cases }, null, 1) + "\n");
}
