// The upstream validate() cases (codeplug-upstream/validate-cases.json; called by upstream/regen.mjs), run through
// upstream RadioFoundry's own model.js `validate`.
//
// Each case is a base image (ops.mjs loadBases), a list of ops (the vocabulary in ops.mjs) applied to the decoded
// model, the options validate is given and the exact problem list it returns, normalised as the fork oracle's are: the
// item is the record's number (a zone's slot), item_index its table position, and message the English line the
// Problems tab shows (editor/app.js problemsTab, through i18n.js `catalog` over site/i18n/en.json at the pin). A case
// with no error also carries `encoded`, the image Save writes (encode) as a patch over its base, or `encode_throws`
// when encode refuses the model. `catalogue` holds en.json's editor.problem.* and editor.field.* strings.
//
// Deterministic: no clock, no randomness. Every name, number and key is invented; keys are FAKE patterns.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { runs, loadOps, loadBases, normaliseProblems } from "./ops.mjs";

export async function writeValidateCases(load, outDir, commit, strings) {
	const { decode, encode, validate, newChannel } = await load("codeplug/model.js");
	const { encodeTag } = await load("codeplug/channelmodes.js");
	const { encodeArea, KV_ADDR } = await load("codeplug/kv.js");
	const { nameCheck } = await load("codeplug/modebytes.js");
	const { CodeplugImage } = await load("codeplug/image.js");
	const { catalog } = await load("i18n.js");
	const { t } = catalog(strings, "en");
	const messageOf = (p) => t(`editor.problem.${p.code}`, { ...p.params, field: p.field ? t(`editor.field.${p.field}`) : "" });
	const apply = await loadOps(load);

	// ---- base images built here ----
	const kvImage = (entries) => { const img = CodeplugImage.blank(); img.bytes.set(encodeArea(entries), KV_ADDR); return img; };
	const { imageOf, baseSpec } = await loadBases(load, outDir, {
		// a stored system record of an unknown type 9 (kept as found, fields null)
		unknown_system: () => {
			const v = new Uint8Array(28 + 4); v[0] = 9; v[1] = 2; v[2] = 1; v[3] = 2;
			for (let i = 0; i < 16; i++) v[12 + i] = i < 6 ? "ODDSYS".charCodeAt(i) : 0xFF;
			return kvImage([{ key: 0x0100, value: v }]);
		},
		// channel 1 with a live tag of kind 6 (the fork's YSF; upstream does not know it), base-own
		unknown_kind: () => {
			const m = decode(CodeplugImage.blank());
			m.general.dmrId = 9990001;
			m.channels.push(newChannel({ number: 1, name: "UNK", mode: "dmr", rxOnly: true }));
			const img = encode(m);
			const tag = encodeTag({ kind: 6, system: 0xFF, check: nameCheck("UNK"), flags: 0x01 | 0x02, fbChan: 0, fbCheck: 0, params: Uint8Array.of(1, 2, 3) });
			img.bytes.set(encodeArea([{ key: 0x0400, value: tag }]), KV_ADDR);
			return img;
		},
	});

	const cases = [];
	const ID = ["general", "dmrId", 9990001];
	function C(name, desc, ops, o = {}) {
		cases.push({ name, desc, base: o.base ?? "blank", ops: o.noId ? ops : [ID, ...ops], opts: { bands: o.bands ?? null, features: o.features ?? null } });
	}
	const ch = (n, f = {}) => ["ch", { number: n, ...f }];
	const BANDS = [[136000000, 174000000], [400000000, 480000000]];
	const KEY = "3CC3".repeat(16);	// a FAKE AES-256 key
	const t3 = (number, name, f = {}) => ["sys", { number, type: 1, name, ...f }];
	const p25s = (number, name, f = {}) => ["sys", { number, type: 3, name, ...f }];
	const nxs = (number, name, f = {}) => ["sys", { number, type: 4, name, ...f }];
	const aess = (number, name, f = {}) => ["sys", { number, type: 5, name, ...f }];
	const ctl = (n) => ["entry", n, { cls: 0, group: 0xFF, control: true }];
	const sig = (o = {}) => ({ dmr: 0, fm: 0, hz: Array(10).fill(0), ms: Array(10).fill(0), ...o });
	const one = (v) => [v, 0, 0, 0, 0, 0, 0, 0, 0, 0];

	// general
	C("no_dmr_id", "no DMR ID set: a warning", [], { noId: true });
	C("dmr_id_range", "DMR ID 0x1000000", [["general", "dmrId", 0x1000000]]);
	C("radio_name_too_long", "radio name of 9 characters", [["general", "radioName", "ABCDEFGHI"]]);
	C("radio_name_utf8", "radio name of 3 Chinese characters (9 bytes): measured in characters, no problem", [["general", "radioName", "无线电"]]);
	C("area_key_range", "arsServer above the DMR ID maximum", [["area_key", "arsServer", 16776416]]);
	C("area_key_bool_range", "a bool key holding a number", [["area_key", "callEndTone", 1]]);
	C("area_key_ok", "valid scalar and record keys: no problem", [["area_key", "arsServer", 5], ["area_key", "txDenyTone", true], ["sig", "sigBegin", sig({ hz: one(440), ms: one(100) })]]);
	C("sig_range_hz", "a signaling tone of 3401 Hz", [["sig", "sigBegin", sig({ hz: one(3401) })]]);
	C("sig_range_step", "a signaling tone of 445 Hz (not a multiple of 10)", [["sig", "sigEnd", sig({ hz: one(445) })]]);
	C("sig_range_air", "sigIdle (no on-air copy) set to output 3", [["sig", "sigIdle", sig({ dmr: 3 })]]);
	C("sig_range_ms", "a signaling length of 905 ms (not a multiple of 10)", [["sig", "sigEnd", sig({ ms: one(905) })]]);
	C("settings_area_newer_record", "newer area, record keys set: a warning on the first (upstream: never an error)", [["sig", "sigIdle", sig()], ["sig", "sigBegin", sig()]], { base: "newer" });
	C("settings_area_newer_scalar", "newer area, scalar keys set: a warning on the first", [["area_key", "callEndTone", true], ["area_key", "arsServer", 5]], { base: "newer" });
	C("mode_area_newer_sys", "newer area, a system: mode_area_newer warning", [aess(1, "S1")], { base: "newer" });
	C("mode_area_newer_tagged", "newer area, a channel of a kind: mode_area_newer warning", [ch(1, { name: "A" }), ["setk", 1, 4]], { base: "newer" });
	C("settings_area_full", "an AES system with 100 FAKE keys overflows the settings area", [aess(1, "S1"), ["traffic_pad", 1, 100, { key: KEY }]]);
	C("settings_area_fits", "an AES system with 96 FAKE keys fits", [aess(1, "S1"), ["traffic_pad", 1, 96, { key: KEY }]]);
	const scalars = [["area_key", "arsServer", 1], ["area_key", "ipGateway", 1], ["area_key", "callEndTone", true], ["area_key", "batteryTone", true], ["area_key", "totWarnTone", true]];
	C("settings_area_keys_fit", "general keys count toward the area's use: an AES system, 98 keys and four scalar keys take 4077 of 4080", [aess(1, "S1"), ["traffic_pad", 1, 98, { key: KEY }], ...scalars.slice(0, 4)]);
	C("settings_area_keys_full", "the same and a fifth scalar key: 4082, full", [aess(1, "S1"), ["traffic_pad", 1, 98, { key: KEY }], ...scalars]);
	C("traffic_slots_overflow", "1025 NXDN keys: more than the traffic-key slots (sizing counts the overflow as area use)", [nxs(1, "N1"), ["traffic_pad", 1, 1025, { seed: 1 }]]);

	// counts
	C("too_many_channels", "1025 channels", [["pad", "channels", 1025]]);
	C("too_many_contacts", "1025 contacts", [["pad", "contacts", 1025]]);
	C("too_many_rxlists", "77 RX lists", [["pad", "rxLists", 77]]);
	C("too_many_zones", "69 zones", [["pad", "zones", 69], ch(1)]);
	C("too_many_dtmf", "64 DTMF contacts", [["pad", "dtmfContacts", 64]]);
	C("too_many_aprs", "9 APRS configurations", [["pad", "aprs", 9]]);
	C("counts_at_limit", "every table at its limit: no too_many", [["pad", "rxLists", 76], ["pad", "zones", 68], ["pad", "dtmfContacts", 63], ["pad", "aprs", 8], ch(1)]);

	// channels
	C("ch_no_name", "a channel with no name", [ch(1, { name: "" })]);
	C("ch_name_too_long", "a 17-character channel name", [ch(1, { name: "ABCDEFGHIJKLMNOPQ" })]);
	C("ch_name_bytes", "names measured in bytes: 6 Chinese characters (18 bytes) too long, 5 (15) fine; a font glyph is one byte: 16 fine, 17 too long", [ch(1, { name: "一二三四五六" }), ch(2, { name: "一二三四五" }), ch(3, { name: "…".repeat(16) }), ch(4, { name: "…".repeat(17) })]);
	C("ch_bad_freq_rx", "RX frequency 0", [ch(1, { rxHz: 0 })]);
	C("ch_bad_freq_tx", "TX frequency 1 GHz", [ch(1, { txHz: 1000000000 })]);
	C("ch_out_of_band", "300 MHz against the DM-32's bands", [ch(1, { rxHz: 300000000, txHz: 300000000 })], { bands: BANDS });
	C("ch_in_band", "inside the bands: nothing", [ch(1, { rxHz: 146520000, txHz: 146520000 })], { bands: BANDS });
	C("ch_no_bands", "300 MHz with no bands given: nothing", [ch(1, { rxHz: 300000000, txHz: 300000000 })]);
	C("ch_bad_tone_rx", "CTCSS 29.9 Hz", [ch(1, { rxTone: { ctcss: 299 } })]);
	C("ch_bad_tone_tx", "DCS code 01000 (four digits)", [ch(1, { txTone: { dcs: { code: 512, inverted: false } } })]);
	C("ch_tone_ok", "CTCSS 30.0 and 300.0 Hz, DCS 777I: no problem", [ch(1, { rxTone: { ctcss: 300 }, txTone: { ctcss: 3000 } }), ch(2, { rxTone: { dcs: { code: 511, inverted: true } } })]);
	C("ch_tone_high", "CTCSS 300.1 Hz", [ch(1, { rxTone: { ctcss: 3001 } })]);
	C("ch_color_code", "colour code 16", [ch(1, { colorCode: 16 })]);
	C("ch_no_contact", "a DMR channel with no contact", [ch(1, { mode: "dmr" })]);
	C("ch_no_contact_rxonly", "a receive-only DMR channel with no contact: nothing", [ch(1, { mode: "dmr", rxOnly: true })]);
	C("ch_no_contact_kind", "a DMR channel of a kind with no contact: nothing from the base check", [ch(1, { mode: "dmr" }), ["setk", 1, 4]]);
	C("ch_listen_dmr_air", "DMR at 120 MHz", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 120000000, txHz: 120000000 })]);
	C("ch_listen_dmr_bcast", "DMR at 100 MHz", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 100000000, txHz: 100000000 })]);
	C("ch_listen_dmr_low", "DMR at 70 MHz: broadcast (65-108 MHz) upstream, no low-FM band", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 70000000, txHz: 70000000 })]);
	C("ch_listen_fm_tx", "FM in the air band, may transmit: upstream has no listen_tx check", [ch(1, { rxHz: 120000000, txHz: 120000000 })]);
	C("ch_listen_boundaries_dmr", "DMR channels on every band edge: 64999999 none, 65e6 and 107999999 broadcast, 108e6 and 136999999 air, 137e6 none", [64999999, 65000000, 107999999, 108000000, 136999999, 137000000].map((hz, i) => ch(i + 1, { mode: "dmr", rxOnly: true, rxHz: hz, txHz: 146000000 })));
	C("ch_dangling", "a contact, RX list and APRS configuration that do not exist", [ch(1, { contact: 9, rxList: 8, aprs: 7, rxOnly: true })]);
	C("ch_not_dangling", "references to records that exist: nothing", [["contact", { number: 9, name: "TG9", id: 9, type: "group" }], ["rxlist", { number: 8, name: "L8", contacts: [9] }], ["aprs", { number: 7, name: "AP7", comment: "" }], ch(1, { mode: "dmr", contact: 9, rxList: 8, aprs: 7 })]);
	C("ch_dmr_id_range", "a per-channel DMR ID of 0x1000000", [ch(1, { dmrId: 0x1000000 })]);
	C("ch_duplicate_names", "two channels share a name; a third is blank twice", [ch(1, { name: "SAME" }), ch(2, { name: "SAME" }), ch(3, { name: "" }), ch(4, { name: "" }), ch(5, { name: "ONE" })]);
	C("ch_everything", "one channel that breaks every per-channel check, in order", [ch(1, { name: "", rxHz: 0, txHz: 0, rxTone: { ctcss: 1 }, txTone: { ctcss: 1 }, colorCode: 99, dmrId: 0x2000000 })]);
	C("ch_everything_dmr", "a DMR channel at 70 MHz with a stale reference and a bad ID", [ch(1, { mode: "dmr", rxHz: 70000000, txHz: 70000000, colorCode: 16, contact: 5, dmrId: 0x1000001 })], { bands: BANDS });
	C("limits_ok", "every name and list at exactly its limit: no problem", [["general", "radioName", "ABCDEFGH"], ch(1, { name: "ABCDEFGHIJKLMNOP" }), ["contact", { number: 1, name: "ABCDEFGHIJKLMNOP", id: 1, type: "group" }], ["zone", { slot: 0, name: "ABCDEFGHIJKLMNOP", channels: Array.from({ length: 80 }, (_, i) => i + 1) }], ["rxlist", { number: 1, name: "L", contacts: Array.from({ length: 32 }, (_, i) => i + 1) }], ["dtmf", { number: 1, name: "ABCDEFGHIJKLMNOP", code: "0123456789ABCD*#" }], ["aprs", { number: 1, name: "ABCDEFGH", comment: "ABCDEFGHIJKLMNOPQRSTUVW" }], t3(1, "ABCDEFGHIJKLMNOP", { fields: { sites: [0, 1, 2, 3, 4, 5, 6, 7] } }), ctl(1)]);

	// zones, contacts, lists, DTMF, APRS
	C("zone_no_name", "a zone with no name", [["zone", { slot: 0, name: "", channels: [1] }]]);
	C("zone_name_too_long", "a zone name of 6 Chinese characters (18 bytes)", [["zone", { slot: 0, name: "区域区域区域", channels: [1] }]]);
	C("zone_too_many", "81 channels in a zone", [["zone", { slot: 0, name: "Z", channels: Array.from({ length: 81 }, (_, i) => i + 1) }]]);
	C("zone_empty", "an empty zone", [["zone", { slot: 0, name: "Z", channels: [] }]]);
	C("contact_no_name", "a contact with no name", [["contact", { number: 1, name: "", id: 1, type: "group" }]]);
	C("contact_name_too_long", "a 17-character contact name", [["contact", { number: 1, name: "ABCDEFGHIJKLMNOPQ", id: 1, type: "group" }]]);
	C("contact_private_id_zero", "a private contact with ID 0", [["contact", { number: 1, name: "P", id: 0, type: "private" }]]);
	C("contact_group_id_high", "a group contact with ID 0x1000000", [["contact", { number: 1, name: "G", id: 0x1000000, type: "group" }]]);
	C("contact_all_call", "an all call with ID 0: nothing", [["contact", { number: 1, name: "ALL", id: 0, type: "all" }]]);
	C("rxlist_no_name", "an RX list with no name", [["rxlist", { number: 1, name: "", contacts: [] }]]);
	C("rxlist_too_many", "33 members in an RX list", [["rxlist", { number: 1, name: "L", contacts: Array.from({ length: 33 }, (_, i) => i + 1) }]]);
	C("dtmf_bad", "a DTMF contact with no name and a bad code", [["dtmf", { number: 1, name: "", code: "XYZ" }]]);
	C("dtmf_code_empty", "a DTMF contact with an empty code", [["dtmf", { number: 1, name: "D", code: "" }]]);
	C("aprs_bad", "an APRS configuration with no name", [["aprs", { number: 1, name: "", comment: "" }]]);
	C("aprs_too_long", "a 9-character APRS name and a 24-character comment", [["aprs", { number: 1, name: "ABCDEFGHI", comment: "ABCDEFGHIJKLMNOPQRSTUVWX" }]]);
	C("aprs_bytes", "an APRS name of 3 Chinese characters (9 bytes) and a comment of 8 (24 bytes)", [["aprs", { number: 1, name: "中文名", comment: "一二三四五六七八" }]]);

	// systems
	C("systems_too_many", "256 NXDN systems (no identity to compare)", Array.from({ length: 256 }, (_, i) => nxs(i < 255 ? i + 1 : null, `S${i + 1}`)));
	C("entries_too_many", "257 entries in one system", [t3(1, "S1"), ["pad_entries", 1, 257]]);
	C("system_type_unknown", "a stored system of type 9", [], { base: "unknown_system" });
	C("system_no_name", "a system with no name", [aess(1, "")]);
	C("system_name_too_long", "a 17-character system name (measured in characters)", [nxs(1, "ABCDEFGHIJKLMNOPQ")]);
	C("t3_own_id", "T3 own ID above the DMR ID maximum: the module's error", [t3(1, "S1", { ownId: 16776416 }), ctl(1)]);
	C("t3_net_range", "T3 NET 5000", [t3(1, "S1", { fields: { net: 5000 } }), ctl(1)]);
	C("t3_sites", "9 T3 sites, one out of range", [t3(1, "S1", { fields: { sites: [1, 2, 3, 4, 5, 6, 7, 8, 5000] } }), ctl(1)]);
	C("t3_ctrl_extra", "5 control channels", [t3(1, "S1"), ...Array.from({ length: 5 }, () => ctl(1))]);
	C("t3_secret_bad", "a T3 secret with a short key and a PSN out of range", [t3(1, "S1"), ctl(1), ["secret", 1, { key: "A5A5", psn: 0x1000000 }]]);
	C("t3_needs_key", "a T3 system that needs a key and has none", [t3(1, "S1", { needsKey: true }), ctl(1)]);
	C("p25_site_twice", "two P25 site entries with one site number", [p25s(1, "P1"), ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 0, group: 4, control: true }]]);
	C("p25_iden_twice", "two P25 identifier rows with one number", [p25s(1, "P1"), ["entry", 1, { cls: 2, group: 3, control: false }], ["entry", 1, { cls: 2, group: 3, control: false }], ["entry", 1, { cls: 0, group: 0, control: true }]]);
	C("p25_ctl_no_site", "a P25 control channel for a site no site entry names", [p25s(1, "P1"), ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 0, group: 9, control: true }]]);
	C("mode_no_control", "a T3 and a P25 system with no control channel; NXDN and AES need none", [t3(1, "S1"), p25s(2, "P2", { fields: { wacn: 7 } }), nxs(3, "N3"), aess(4, "A4")]);
	C("nxdn_own_id", "NXDN own IDs 0, 65519 and 65520 (above the unit maximum: range 1..65519)", [nxs(1, "N0"), nxs(2, "N65519", { ownId: 65519 }), nxs(3, "N65520", { ownId: 65520 })]);
	C("aes_own_id", "an AES system's own ID of 2^32 (above any u32)", [aess(1, "A1", { ownId: 4294967296 })]);
	C("mode_fallback_stale", "a system fallback naming a number no channel has", [aess(1, "S1"), ["sysfb", 1, { stale: 77 }]]);
	C("mode_fallback_kind", "a system fallback naming a channel of a kind", [aess(1, "S1"), ch(1, { name: "K" }), ["setk", 1, 4], ["sysfb", 1, { channel: 1 }]]);
	C("mode_same_identity", "two T3 systems with one identity, two AES systems with one network, NXDN (no identity) twice", [t3(1, "FIRST"), ctl(1), t3(2, "SECOND"), ctl(2), aess(3, "AES A"), aess(4, "AES B"), aess(5, "AES C", { fields: { network: 2 } }), nxs(6, "N1"), nxs(7, "N2")]);

	// channels of a kind
	C("mode_kind_unknown", "a live tag of kind 6 (the fork's YSF)", [], { base: "unknown_kind" });
	C("mode_not_in_radio_all", "one channel of each upstream kind, a radio with only FM and DMR", Array.from({ length: 5 }, (_, i) => [ch(i + 1, { name: `K${i + 1}` }), ["setk", i + 1, i + 1]]).flat(), { features: "FM,DMR" });
	C("mode_in_radio_all", "the same, a radio with every upstream mode: only what the kinds themselves say", Array.from({ length: 5 }, (_, i) => [ch(i + 1, { name: `K${i + 1}`, rxHz: 460000000, txHz: 460000000 }), ["setk", i + 1, i + 1]]).flat(), { features: "FM,DMR,DMR_TRUNK,P25,P25_TRUNK,NXDN,DMR_AES" });
	C("mode_no_system", "a T3, a P25T and an AES channel with no system in the model; NXDN's is optional", [ch(1, { name: "A" }), ["setk", 1, 1], ch(2, { name: "B" }), ["setk", 2, 3], ch(3, { name: "C" }), ["setk", 3, 5], ch(4, { name: "D" }), ["setk", 4, 4]]);
	C("mode_system_missing", "an AES channel naming system 9, which does not exist", [aess(1, "S1"), ch(1, { name: "A" }), ["setk", 1, 5], ["chsys", 1, 9]]);
	C("mode_system_type", "an AES channel linked to an NXDN system and an NXDN channel to an AES system", [aess(1, "A1"), nxs(2, "N2"), ch(1, { name: "A" }), ["setk", 1, 5], ["chsys", 1, 2], ch(2, { name: "B" }), ["setk", 2, 4], ["chsys", 2, 1]]);
	C("mode_ch_fallback_stale", "a T3 channel fallback naming a number no channel has", [t3(1, "S1"), ctl(1), ch(1, { name: "A" }), ["setk", 1, 1], ["chfb", 1, { stale: 55 }]]);
	C("mode_ch_fallback_kind", "a T3 channel fallback naming a channel of a kind", [t3(1, "S1"), ctl(1), ch(1, { name: "A" }), ["setk", 1, 1], ch(2, { name: "B" }), ["setk", 2, 4], ["chfb", 1, { channel: 2 }]]);
	C("aes_no_secret", "an AES channel whose key ID its system lacks, and one with none picked", [aess(1, "A1"), ["traffic", 1, { id: 1, key: KEY }], ch(1, { name: "A", rxHz: 460000000, txHz: 460000000 }), ["setk", 1, 5], ["params", 1, { id: 2 }], ch(2, { name: "B", rxHz: 460000000, txHz: 460000000 }), ["setk", 2, 5]]);
	C("aes_key_ok", "an AES channel with its system's key: nothing", [aess(1, "A1"), ["traffic", 1, { id: 0, key: KEY }], ch(1, { name: "A", rxHz: 460000000, txHz: 460000000 }), ["setk", 1, 5], ["params", 1, { id: 0 }]]);
	C("aes_key_other_system", "the key ID is another AES system's: mode_no_secret", [aess(1, "A1"), aess(2, "A2", { fields: { network: 2 } }), ["traffic", 2, { id: 4, key: KEY }], ch(1, { name: "A", rxHz: 460000000, txHz: 460000000 }), ["setk", 1, 5], ["params", 1, { id: 4 }]]);
	C("nxdn_missing_tx_key", "an NXDN channel with a TX key its system lacks, and one with a key and no system", [nxs(1, "N1"), ["traffic", 1, { id: 1, seed: 5 }], ch(1, { name: "A", rxHz: 460000000, txHz: 460000000 }), ["setk", 1, 4], ["chsys", 1, 1], ["params", 1, { tx_key_id: 2 }], ch(2, { name: "B", rxHz: 460000000, txHz: 460000000 }), ["setk", 2, 4], ["params", 2, { tx_key_id: 0 }]]);
	C("nxdn_tx_key_ok", "an NXDN channel with its system's key: nothing", [nxs(1, "N1"), ["traffic", 1, { id: 1, seed: 5 }], ch(1, { name: "A", rxHz: 460000000, txHz: 460000000 }), ["setk", 1, 4], ["chsys", 1, 1], ["params", 1, { tx_key_id: 1 }]]);
	C("crypto_amateur", "encrypted channels transmitting on 2 m, 1.25 m and 70 cm (edges included): warnings; receive only, outside the bands, a split with TX outside: none", [
		aess(1, "A1"), ["traffic", 1, { id: 0, key: KEY }], nxs(2, "N2"), ["traffic", 2, { id: 0, seed: 7 }],
		...[[1, 144000000], [2, 148000000], [3, 222000000], [4, 225000000], [5, 420000000], [6, 450000000], [7, 143999999], [8, 450000001]].flatMap(([n, hz]) => [ch(n, { name: `A${n}`, rxHz: hz, txHz: hz }), ["setk", n, 5], ["params", n, { id: 0 }]]),
		ch(9, { name: "NXTX", rxHz: 440000000, txHz: 440000000 }), ["setk", 9, 4], ["chsys", 9, 2], ["params", 9, { tx_key_id: 0 }],
		ch(10, { name: "NXRX", rxHz: 440000000, txHz: 440000000, rxOnly: true }), ["setk", 10, 4], ["chsys", 10, 2], ["params", 10, { tx_key_id: 0 }],
		ch(11, { name: "SPLIT", rxHz: 440000000, txHz: 460000000 }), ["setk", 11, 5], ["params", 11, { id: 0 }],
		ch(12, { name: "NOKEY", rxHz: 440000000, txHz: 440000000 }), ["setk", 12, 5],
	]);
	C("crypto_amateur_system_no_tx", "an AES channel on 70 cm whose system does not transmit: no crypto_amateur", [aess(1, "A1", { tx: false }), ["traffic", 1, { id: 0, key: KEY }], ch(1, { name: "A", rxHz: 440000000, txHz: 440000000 }), ["setk", 1, 5], ["params", 1, { id: 0 }]]);
	C("p25_tg_range", "a P25 channel on a group contact above 16 bits", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 2]]);
	C("p25_trunk_tg_range", "a P25T channel on a group contact above 16 bits", [p25s(1, "P1"), ctl(1), ["contact", { number: 1, name: "BIG", id: 65536, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 3]]);
	C("nxdn_group_range", "an NXDN channel on a group contact above 16 bits", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 4]]);
	C("nxdn_unit_range_contact", "an NXDN channel on a private contact of 65520", [["contact", { number: 1, name: "BIG", id: 65520, type: "private" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 4]]);
	C("nxdn_unit_range_channel", "an NXDN channel with a DMR ID of 65520", [ch(1, { name: "A", dmrId: 65520 }), ["setk", 1, 4]]);

	// kind settings
	C("p25_unit_long", "a P25 unit ID of 10 million", [["setting", 2, { unit_id: 10000000 }]]);
	C("p25_unit_edge", "a P25 unit ID of 9999999: nothing", [["setting", 2, { unit_id: 9999999 }]]);
	C("nxdn_unit_ok", "an NXDN unit ID: nothing", [["setting", 4, { unit_id: 65519 }]]);

	// whole images
	C("corpus_full", "the upstream corpus, unedited", [], { base: "corpus", noId: true });
	C("corpus_features", "the upstream corpus against a radio with only FM and DMR", [], { base: "corpus", noId: true, features: "FM,DMR" });
	C("corpus_bands", "the upstream corpus against the DM-32's bands", [], { base: "corpus", noId: true, bands: BANDS });
	C("corpus_p25_nac_repeat", "the corpus's P25 channel 42 given RX NAC 0xF7F (repeat any): p25_nac_repeat", [["params", 42, { rx_nac: 0xF7F }]], { base: "corpus", noId: true });
	C("corpus_p25_nac_any_tx", "the corpus's P25 channel 42 given TX NAC 0xF7E (any): p25_nac_any_tx", [["params", 42, { tx_nac: 0xF7E }]], { base: "corpus", noId: true });
	C("corpus_p25_nac_repeat_tx", "the corpus's P25 channel 42 given TX NAC 0xF7F: p25_nac_any_tx", [["params", 42, { tx_nac: 0xF7F }]], { base: "corpus", noId: true });
	C("corpus_edit", "the corpus with a duplicate AES identity, a stale fallback and a missing NXDN key", [aess(11, "EXTRA", { fields: { network: 7 } }), ["sysfb", 11, { stale: 999 }], ["params", 47, { tx_key_id: 50 }]], { base: "corpus", noId: true });
	C("fork_corpus_full", "the fork oracle's corpus read by upstream's editor", [], { base: "fork-corpus", noId: true });
	C("fork_modes_corpus_full", "the fork oracle's modes corpus read by upstream's editor (fork kinds 6-9 unknown, kind 5 read as AES)", [], { base: "fork-modes-corpus", noId: true });

	const out = [];
	for (const c of cases) {
		const m = decode(imageOf(c.base));
		apply(m, c.ops);
		const problems = validate(m, c.opts);
		const rec = { name: c.name, desc: c.desc, base: baseSpec(c.base), ops: c.ops, opts: c.opts, problems: normaliseProblems(m, problems, messageOf) };
		// the image Save writes for a model with no error (validate, then encode), as a patch over its base
		if (!problems.some((p) => p.level === "error")) {
			try { rec.encoded = runs(imageOf(c.base).bytes, encode(m).bytes); } catch (e) { rec.encode_throws = e.message; }
		}
		out.push(rec);
	}
	const names = new Set();
	for (const c of out) { if (names.has(c.name)) throw new Error("duplicate case " + c.name); names.add(c.name); }
	const catalogue = Object.fromEntries(Object.entries(strings).filter(([k]) => /^editor\.(problem|field)\./.test(k)));
	writeFileSync(join(outDir, "validate-cases.json"), JSON.stringify({ upstream_commit: commit, catalogue, cases: out }, null, 1) + "\n");
}
