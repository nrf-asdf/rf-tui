// The upstream encode cases (codeplug-upstream/encode-cases.json; called by upstream/regen.mjs): upstream's own
// decode, an edit through its model API, its encode.
//
// Each case is a base image (see ops.mjs loadBases), a list of ops (the vocabulary in ops.mjs) applied to the decoded
// model, then encode(); `then`, when present, is further op lists, each applied to the same live model after the
// previous encode and followed by another (encode changes the model: numbers, stand-ins, zone slots, key slots). The
// outcome is `expect_patch`, the bytes the last encode changed against the base as [offset, hex] runs, or `throws`,
// the message of the error encode threw (an invalid traffic key, a full settings area). A case on a model with
// systems or channels of a kind also carries `read_back`: the systems and live tags of the written image decoded again,
// normalised as decode.json is.
//
// `redact` holds withoutSecrets (the editor's export without keys) of the corpus: the secrets it counted and the bytes
// it changed.
//
// Deterministic: no clock, no randomness. Every name, number and key is invented; keys are FAKE patterns.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { runs, loadOps, loadBases } from "./ops.mjs";
import { loadNormalize } from "./corpus.mjs";

export async function writeEncodeCases(load, outDir, commit) {
	const { decode, encode } = await load("codeplug/model.js");
	const { CodeplugImage } = await load("codeplug/image.js");
	const { withoutSecrets, countSecrets } = await load("codeplug/channelmodes.js");
	const apply = await loadOps(load);
	const normalize = await loadNormalize(load);
	const { imageOf, baseSpec } = await loadBases(load, outDir);

	const cases = [];
	// C(name, desc, base, ops, { then })
	const C = (name, desc, base, ops, o = {}) => cases.push({ name, desc, base, ops, ...o });
	const ch = (n, f = {}) => ["ch", { number: n, ...f }];
	const KEY = (pattern) => pattern.repeat(32 / (pattern.length / 2));	// FAKE 32-byte AES keys

	// ---- the bases unedited: upstream's round trip ----
	C("blank_unedited", "a blank image, unedited", "blank", []);
	C("corpus_unedited", "the upstream corpus, unedited: a fixed point", "corpus", []);
	C("fork_corpus_unedited", "the fork oracle's corpus read and written by upstream's editor", "fork-corpus", []);
	C("fork_modes_corpus_unedited", "the fork oracle's modes corpus (fork kinds, keyring at system 0xFF, privacy markers) read and written by upstream's editor", "fork-modes-corpus", []);
	C("newer_unedited", "a settings area of a newer version, unedited", "newer", []);

	// ---- the general settings and their settings-area keys ----
	C("general_fields", "callsign, DMR ID, hang times and boot lines (one UTF-8)", "blank",
		[["general", "radioName", "AB1CDE"], ["general", "dmrId", 7654321], ["general", "groupHang", 9], ["general", "privateHang", 3], ["general", "bootLine1", "HELLO"], ["general", "bootLine2", "你好世界"]]);
	C("general_dmrid_cleared", "the corpus's DMR ID cleared", "corpus", [["general", "dmrId", 0]]);
	C("area_keys_set", "every scalar key set on a blank image: a new settings area", "blank",
		[["area_key", "arsServer", 5], ["area_key", "ipGateway", 16776415], ["area_key", "callEndTone", true], ["area_key", "totWarnTone", false], ["area_key", "batteryTone", true], ["area_key", "txDenyTone", true]]);
	C("area_keys_cleared", "the corpus's scalar keys cleared (null: the key removed)", "corpus",
		[["area_key", "arsServer", null], ["area_key", "callEndTone", null], ["area_key", "batteryTone", false]]);
	C("area_key_out_of_range", "arsServer above the DMR ID maximum: not written (validate's error)", "blank", [["area_key", "arsServer", 16776416], ["area_key", "callEndTone", true]]);
	C("sig_records_set", "the signaling records set: 32 bytes each", "blank",
		[["sig", "sigBegin", { dmr: 4, fm: 3, hz: [440, 880, 0, 0, 0, 1000, 0, 0, 0, 3400], ms: [100, 200, 0, 0, 0, 10, 0, 0, 0, 900] }], ["sig", "sigIdle", { dmr: 2, fm: 0, hz: [10, 0, 0, 0, 0, 0, 0, 0, 0, 0], ms: [10, 0, 0, 0, 0, 0, 0, 0, 0, 0] }]]);
	C("sig_record_cleared", "the corpus's sigEnd cleared", "corpus", [["sig", "sigEnd", null]]);
	C("sig_record_invalid", "sigIdle with an on-air output (3): not written", "blank", [["sig", "sigIdle", { dmr: 3, fm: 0, hz: Array(10).fill(0), ms: Array(10).fill(0) }]]);
	C("newer_area_key", "a newer settings area: a key set is never written", "newer", [["area_key", "arsServer", 5], ch(1, { name: "ONE" })]);

	// ---- channel records ----
	C("ch_every_field", "one FM and one DMR channel with every record field set", "blank", [
		["contact", { number: 1, name: "TG1", id: 1, type: "group" }], ["rxlist", { number: 1, name: "L1", contacts: [1] }],
		["aprs", { number: 1, name: "AP1", comment: "c", path1: "WIDE1-1", path2: "", symTable: "/", symCode: ">", txHz: 144390000, lat: 0, lon: 0, baud300: false, useFixed: false, qsy: false, silent: false, ambiguity: 0 }],
		ch(1, { name: "FM ALL", rxHz: 145500000, txHz: 145100000, power: 9, tot: 180, rxTone: { ctcss: 885 }, txTone: { dcs: { code: 0o754, inverted: true } }, bw: 25, allSkip: true, zoneSkip: true, vox: true, squelch: 21, toneBurst: true, useLocation: true, lat: -41.2865, lon: 174.7762, aprs: 1 }),
		ch(2, { name: "DMR ALL", mode: "dmr", rxHz: 438100000, txHz: 431500000, power: 1, colorCode: 15, timeslot: 2, contact: 1, rxList: 1, dmrId: 9990001, noBeep: true, noEco: true, dmo: true, roam: true, aliasTs1: 3, aliasTs2: 2, sfr: true, sfrA: 255, sfrB: 0x8F, acceptBadCrc: true, rxOnly: true }),
	]);
	C("ch_power_levels", "power 0 to 10", "blank", Array.from({ length: 11 }, (_, i) => ch(i + 1, { name: `P${i}`, power: i })));
	C("ch_squelch", "squelch 0, 1, 21 and 22 / 30 (clamped to 21 on write)", "blank", [0, 1, 21, 22, 30].map((q, i) => ch(i + 1, { name: `SQ${q}`, squelch: q })));
	C("ch_sfr_b", "SFR B 0xFF with accept-bad-CRC off, 0x70 with it on, 0x40 with tone burst: bits 5-4 always written", "blank",
		[ch(1, { name: "SFRB1", sfrB: 0xFF }), ch(2, { name: "SFRB2", sfrB: 0x70, acceptBadCrc: true }), ch(3, { name: "SFRB3", sfrB: 0x40, toneBurst: true })]);
	C("ch_names", "names: UTF-8 (15 bytes), font glyphs, a two-byte character and an emoji (written ?), a UTF-8 name cut at 16 bytes without halving a character, Latin-1", "blank",
		[ch(1, { name: "中继台一号" }), ch(2, { name: "A…B→C⤒⤓" }), ch(3, { name: "Ωmega😀" }), ch(4, { name: "一二三四五六" }), ch(5, { name: "Café ÿ" }), ch(6, { name: "ABCDEFGHIJKLMNOPQ" })]);
	C("ch_bank_edges", "channels 128, 129, 1024", "blank", [ch(128, { name: "B0END" }), ch(129, { name: "B1START" }), ch(1024, { name: "LAST" })]);
	C("ch_listen_bands_unfollowed", "channels in the air and broadcast bands, may transmit in the model: written as given (decode then makes them receive only)", "blank",
		[ch(1, { name: "AIR", rxHz: 120000000, txHz: 121000000 }), ch(2, { name: "BCAST", rxHz: 100000000, txHz: 100000000 }), ch(3, { name: "TXAIR", rxHz: 146000000, txHz: 125000000 })]);
	C("ch_edit_corpus", "corpus edits: channel 5 renamed, channel 3's RX frequency, channel 7's time slot, channel 9's tones", "corpus",
		[["chset", 5, { name: "Renamed 5" }], ["chset", 3, { rxHz: 147075000 }], ["chset", 7, { timeslot: 2 }], ["chset", 9, { rxTone: { ctcss: 1000 }, txTone: { dcs: { code: 0o23, inverted: false } } }]]);
	C("aprs_tx_freq", "APRS configurations with a TX frequency, without one, and the old-layout one upgraded", "corpus",
		[["aprs", { number: 5, name: "AP5", comment: "", txHz: 145825000, path1: "", path2: "", symTable: "/", symCode: ">", lat: 0, lon: 0, baud300: false, useFixed: false, qsy: false, silent: false, ambiguity: 1 }]]);

	// ---- records removed, renumbered ----
	C("remove_contact_used", "contact 1 (channel 7's and 40's TX contact, a member of list 2) removed", "corpus", [["remove", "contacts", 1]]);
	C("remove_rxlist", "RX list 2 removed", "corpus", [["remove", "rxLists", 2]]);
	C("remove_aprs", "APRS 1 removed", "corpus", [["remove", "aprs", 1]]);
	C("remove_zone", "zone slot 1 removed: the others close up", "corpus", [["remove", "zones", 1]]);
	C("remove_fallback_target", "channel 1 (channel 40's fallback) removed", "corpus", [["remove", "channels", 1]]);
	C("remove_sys_fallback_target", "channel 2 (system 1's fallback) removed", "corpus", [["remove", "channels", 2]]);
	C("renumber_tagged", "channel 48 (AES) renumbered 60: its tag follows", "corpus", [["renumber", "channels", 48, 60]]);
	C("renumber_fallback_target", "channel 1 (channel 40's fallback) renumbered 30", "corpus", [["renumber", "channels", 1, 30]]);
	C("renumber_contact", "contact 1 renumbered 20", "corpus", [["renumber", "contacts", 1, 20]]);
	C("assign_blank_number", "channel 200 given no number, then assignNumbers", "corpus", [["chset", 200, { number: null }], ["assign", "channels"]]);

	// ---- channels of a kind ----
	C("rename_tagged", "channel 45 (NXDN) renamed: its tag's check follows", "corpus", [["chset", 45, { name: "NXDN Renamed" }]]);
	C("rename_stale_back", "channel 53 renamed to the name its stale tag checks: the tag comes back", "corpus", [["chset", 53, { name: "Stale Old" }]]);
	C("rename_unknown_kind", "channel 52 (a live tag of kind 6) renamed: the tag is kept, stale", "corpus", [["chset", 52, { name: "YSF Renamed" }]]);
	for (let k = 1; k <= 5; k++) C(`kind_each_${k}`, `channel 10 (plain FM) setKind ${k}`, "corpus", [["setk", 10, k]]);
	for (let k = 1; k <= 5; k++) C(`kind_each_${k}_blank`, `a plain FM channel on a blank image setKind ${k} (no system to link)`, "blank", [ch(1, { name: "PLAIN", rxHz: 145000000, txHz: 145600000 }), ["setk", 1, k]]);
	C("kind_rx_only", "channel 6 (plain FM, receive only) setKind 5: the tag does not transmit", "corpus", [["setk", 6, 5]]);
	C("kind_clear_aes", "channel 48 (AES, transmitting) setKind 0", "corpus", [["setk", 48, 0]]);
	C("kind_clear_t3_fm", "channel 40 (T3, the system's frequencies) setKind 0 to FM: receive only", "corpus", [["setk", 40, 0, "fm"]]);
	C("kind_switch", "channel 45 (NXDN) setKind 5 (AES): links the first AES system", "corpus", [["setk", 45, 5]]);
	C("kind_unknown_replaced", "channel 52 (a live tag of kind 6) setKind 4", "corpus", [["setk", 52, 4]]);
	C("params_nxdn", "NXDN params: channel 47 gets TX key 0, channel 46's key cleared, channel 45's RANs and rate", "corpus",
		[["params", 47, { tx_key_id: 0 }], ["params", 46, { tx_key_id: null }], ["params", 45, { rate9600: true, rx_ran: 0, tx_ran: 1, squelch: 0 }]]);
	C("params_aes", "AES params: channel 48 key 0, channel 50 key 255, channel 49 none", "corpus", [["params", 48, { id: 0 }], ["params", 50, { id: 255 }], ["params", 49, { id: null }]]);
	C("params_p25", "P25 params: channel 42 squelch 0, NACs 0xF7F / 0x001; P25T channel 43 follow-all off", "corpus",
		[["params", 42, { squelch: 0, rx_nac: 0xF7F, tx_nac: 1 }], ["params", 43, { follow_all: false }]]);
	C("params_p25_rx_any", "P25 channel 42 given RX NAC 0xF7E (any): the RX field 0x8F7E, the TX NAC 0x123 now differs from the any default 0x293 and is written", "corpus",
		[["params", 42, { rx_nac: 0xF7E }]]);
	C("params_p25_rx_any_tx_default", "P25 channel 42 given RX NAC 0xF7E and TX NAC 0x293 (the default under any): the TX field 0", "corpus",
		[["params", 42, { rx_nac: 0xF7E, tx_nac: 0x293 }]]);
	C("params_p25_tx_any", "a channel made P25 on a blank image with TX NAC 0xF7E: written 0x8F7E", "blank",
		[ch(1, { name: "P25", rxHz: 453000000, txHz: 453000000 }), ["setk", 1, 2], ["params", 1, { tx_nac: 0xF7E }]]);
	C("tag_flags", "channel 49's tag allowed to transmit, channel 48's not; channel 45's base made to stand alone", "corpus",
		[["tagtx", 49, true], ["tagtx", 48, false], ["baseown", 45, true]]);
	C("chsys_moves", "channel 48 to AES South, channel 46 to no system, channel 41 to a system number no system has", "corpus",
		[["chsys", 48, 8], ["chsys", 46, null], ["chsys", 41, 99]]);
	C("fallbacks_set", "channel 41's fallback to channel 5, channel 43's cleared, system 3's to a stale 88", "corpus",
		[["chfb", 41, { channel: 5 }], ["chfb", 43, null], ["sysfb", 3, { stale: 88 }]]);

	// ---- systems and their traffic keys ----
	C("sys_each_blank", "a system of every upstream type on a blank image, with entries and traffic keys", "blank", [
		["sys", { number: 1, type: 1, name: "T3", ownId: 100, fields: { net: 3, sites: [1] } }], ["entry", 1, { cls: 0, group: 255, control: true, chan: 1, rx_hz: 451000000, tx_hz: 456000000 }],
		["sys", { number: 2, type: 3, name: "P25", fields: { wacn: 0x12345, sysid: 1 } }], ["entry", 2, { cls: 1, group: 1, control: false, rfss: 1, site: 1 }], ["entry", 2, { cls: 0, group: 1, control: true, rx_hz: 460000000, tx_hz: 465000000 }],
		["sys", { number: 3, type: 4, name: "NXDN", ownId: 65519 }], ["traffic", 3, { id: 1, seed: 100 }],
		["sys", { number: 4, type: 5, name: "AES", fields: { network: 200 } }], ["traffic", 4, { id: 9, key: KEY("3CC3") }],
	]);
	C("ham_systems", "the ham T3 (site 7) and ham P25 setups on a blank image", "blank",
		[["ham", { number: 1, type: 1, name: "", rx_hz: 442012500, tx_hz: 447012500, site: 7 }], ["ham", { number: 2, type: 3, name: "My P25", rx_hz: 442037500, tx_hz: 0 }]]);
	C("traffic_add", "a key added to AES North (ID 5) and to NXDN Ops (ID 9): each takes the first free slot", "corpus",
		[["traffic", 7, { id: 5, key: KEY("C33C") }], ["traffic", 6, { id: 9, seed: 999 }]]);
	C("traffic_remove", "AES North's key 0 removed", "corpus", [["traffic_remove", 7, 0]]);
	C("traffic_remove_then_add", "AES North's key 0 removed and a new key added to AES South: it takes the slot set free", "corpus",
		[["traffic_remove", 7, 0], ["traffic", 8, { id: 1, key: KEY("A55A") }]]);
	C("traffic_flags", "AES North's key 255 flags cleared, NXDN Ops' key 0 flags 1", "corpus",
		[["traffic_remove", 7, 255], ["traffic", 7, { id: 255, key: KEY("C33C"), flags: 0 }], ["traffic_remove", 6, 0], ["traffic", 6, { id: 0, seed: 32767, flags: 1 }]]);
	C("traffic_bad_key", "an AES key of 16 bytes: encode throws", "corpus", [["traffic", 7, { id: 6, key: "3CC3".repeat(8) }]]);
	C("traffic_bad_id", "an AES key ID of 256: encode throws", "corpus", [["traffic", 7, { id: 256, key: KEY("3CC3") }]]);
	C("traffic_area_full", "100 AES keys (41 bytes each) on a blank image: the settings area overflows and encode throws", "blank",
		[["sys", { number: 1, type: 5, name: "AES" }], ["traffic_pad", 1, 100, { key: KEY("3CC3") }]]);
	C("traffic_area_fits", "96 AES keys fit", "blank", [["sys", { number: 1, type: 5, name: "AES" }], ["traffic_pad", 1, 96, { key: KEY("3CC3") }]]);
	C("remove_sys_aes", "system 7 (AES North) removed: channels 48 and 50 become plain receive-only DMR, its keys go", "corpus", [["remove", "systems", 7]]);
	C("remove_sys_nxdn", "system 6 (NXDN Ops, optional for NXDN) removed: channels 46 and 47 keep their kind with no system", "corpus", [["remove", "systems", 6]]);
	C("remove_sys_t3", "system 1 (T3 Alpha) removed: channel 40 becomes plain receive-only DMR, its secret goes", "corpus", [["remove", "systems", 1]]);
	C("renumber_sys_aes", "system 7 (AES North) renumbered 11: channels and keys follow", "corpus", [["renumber", "systems", 7, 11]]);
	C("renumber_sys_nxdn", "system 6 (NXDN Ops) renumbered 12 (free)", "corpus", [["renumber", "systems", 6, 12]]);
	C("sys_fields", "T3 Alpha's NET 6 and sites; P25 County's WACN to 0xBEE10 (no TX: the flag is written clear); AES South's network 0; NXDN Ops' own ID", "corpus",
		[["sysset_fields", 1, { net: 6, sites: [3] }], ["sysset_fields", 3, { wacn: 0xBEE10 }], ["sysset_fields", 8, { network: 0 }], ["sysset", 6, { ownId: 65519 }]]);
	C("sys_header", "AES North not transmitting, T3 Alpha's sharing 0 and name, NXDN Empty needs a key", "corpus",
		[["sysset", 7, { tx: false }], ["sysset", 1, { sharing: 0, name: "T3 Renamed" }], ["sysset", 10, { needsKey: true }]]);
	C("secret_edit", "T3 Alpha's secret changed (no PSN), then T3 ham's set", "corpus",
		[["secret", 1, { key: "5AA55AA55AA55AA55AA55AA55AA55AA5", psn: 0 }], ["secret", 2, { key: "C33CC33CC33CC33CC33CC33CC33CC33C", psn: 1 }]]);
	C("secret_removed", "T3 Alpha's secret removed", "corpus", [["secret", 1, null]]);
	C("entries_edit", "a control channel added to T3 ham, a site to P25 NoTx", "corpus",
		[["entry", 2, { cls: 0, group: 255, control: true, chan: 25, rx_hz: 442025000, tx_hz: 447025000, cc: 7 }], ["entry", 4, { cls: 1, group: 0, control: false, rfss: 3, site: 4 }]]);
	C("standin_follows_system", "T3 Alpha's first control channel moves: channel 40's record follows on encode", "corpus",
		[["sysentry", 1, 0, { rx_hz: 452000000, tx_hz: 457000000 }]]);
	C("settings_edit", "the P25 unit ID 0 (the record removed) and NXDN's 65519", "corpus", [["setting", 2, { unit_id: 0 }], ["setting", 4, { unit_id: 65519 }]]);
	C("settings_blank", "the P25 and NXDN unit IDs set on a blank image", "blank", [["setting", 2, { unit_id: 9999999 }], ["setting", 4, { unit_id: 1 }]]);
	C("newer_area_modes", "a newer settings area: a system and a channel of a kind are never written", "newer",
		[["sys", { number: 1, type: 5, name: "AES" }], ch(1, { name: "K" }), ["setk", 1, 5]]);
	C("encode_then_edit", "a key with no slot added and encoded (it takes a slot), then the channel numbered blank encoded and renamed", "corpus",
		[["traffic", 8, { id: 3, key: KEY("3CC3") }], ["chset", 200, { number: null }]], { then: [[["chset", 22, { name: "Twenty Two" }]]] });

	// ---- run them ----
	const out = [];
	for (const c of cases) {
		const img = imageOf(c.base);
		const inp = img.bytes.slice();
		const m = decode(img);
		const rec = { name: c.name, desc: c.desc, base: baseSpec(c.base), ops: c.ops, ...(c.then ? { then: c.then } : {}) };
		try {
			let o = null;
			for (const ops of [c.ops, ...(c.then ?? [])]) {
				apply(m, ops);
				o = encode(m).bytes;
			}
			rec.expect_patch = runs(inp, o);
			// the modes as the written image reads back: its systems and every live tag
			const back = decode(new CodeplugImage(o.slice()));
			if (back.systems.length || back.channels.some((x) => x.kind)) {
				const n = normalize(back, o);
				rec.read_back = { systems: n.systems, tags: n.channels.filter((x) => x.tag).map((x) => ({ number: x.number, ...x.tag })) };
			}
		} catch (e) {
			if (!(e instanceof Error) || /^op |^remove: |^renumber: /.test(e.message)) throw e;
			rec.throws = e.message;
		}
		out.push(rec);
	}
	const names = new Set();
	for (const c of out) { if (names.has(c.name)) throw new Error("duplicate case " + c.name); names.add(c.name); }

	const corpus = imageOf("corpus").bytes;
	const redacted = corpus.slice();
	const secrets = countSecrets(redacted);
	withoutSecrets(redacted);
	const redact = { base: "corpus", secrets, expect_patch: runs(corpus, redacted), secrets_after: countSecrets(redacted) };
	writeFileSync(join(outDir, "encode-cases.json"), JSON.stringify({ upstream_commit: commit, cases: out, redact }, null, 1) + "\n");
}
