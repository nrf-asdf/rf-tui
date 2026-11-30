// The validate() conformance cases (stage 3b Task 7), run through the web app's own model.js `validate` (called by
// regen.mjs, written to codeplug/validate-cases.json).
//
// Each case is a base image (blank, a patch over blank, or one of the two corpora), a list of OPS applied to the
// decoded model, the options `validate` is given and the exact problem list the web app returns. The ops are a small
// vocabulary both sides interpret (this file for JS, crates/dm32-codeplug/tests/validate.rs for Rust), so one case is
// one sentence, not a JS closure the Rust side must re-implement by name. The Rust test applies the same ops to its
// own model and requires the same list, order included.
//
// What a problem's `item` is: JS puts the record OBJECT there (the Problems tab reads `item.number` and `item.name`).
// It is normalised here the way 3a/3b's normalize() normalises a reference (refNumber): the record's `number`
// (a zone has none: its `slot`), null when unset or when the problem has no item. `item_index` is the record's
// position in its table (`m[table].indexOf(item)`), which tells apart records that share, or lack, a number.
//
// Deterministic: no clock, no randomness. Every name, number and key below is invented; the keys are FAKE.
import { readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const hex = (u) => [...u].map((x) => x.toString(16).padStart(2, "0")).join("");
const snakeToCamel = (k) => k.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase());

export async function writeValidateCases(load, outDir, commit) {
  const { CodeplugImage } = await load("codeplug/image.js");
  const { decode, encode, validate, newChannel, newContact } = await load("codeplug/model.js");
  const { setKind, newSystem, encodeTag, KEY_ALGS } = await load("codeplug/channelmodes.js");
  const { typeRow } = await load("codeplug/modes.js");
  const { encodeArea, KV_ADDR } = await load("codeplug/kv.js");
  const { nameCheck } = await load("codeplug/modebytes.js");
  const { crc32 } = await load("flasher/bytes.js");
  const blank = () => CodeplugImage.blank();
  const B = blank().bytes;
  function runs(a, b) {
    const out = [];
    for (let i = 0; i < b.length;) {
      if (a[i] !== b[i]) {
        let j = i; while (j < b.length && a[j] !== b[j]) j++;
        out.push([i, hex(b.subarray(i, j))]); i = j;
      } else i++;
    }
    return out;
  }
  // The English strings the Problems tab shows (editor.problem.*, editor.field.*), as the page embeds them, through
  // the web app's own catalog (i18n.js `t`), and the line it builds for a problem (app.js problemsTab)
  const webapp = process.env.DM32_WEBAPP_DIR ?? join(homedir(), "Projects/github.com/donttellmeimcute/dm32-web-cps-flasher");
  const page = readFileSync(join(webapp, "en/codeplug/index.html"), "utf8");
  const strings = JSON.parse(page.match(/<script[^>]*id="i18n"[^>]*>([\s\S]*?)<\/script>/)[1]);
  const { catalog } = await load("i18n.js");
  const { t } = catalog(strings, "en");
  const messageOf = (p) => t(`editor.problem.${p.code}`, { ...p.params, field: p.field ? t(`editor.field.${p.field}`) : "" });
  const algByToken = (t) => KEY_ALGS.find((a) => a.token === t).alg;

  // ---- base images ----
  const kvImage = (entries) => { const img = blank(); img.bytes.set(encodeArea(entries), KV_ADDR); return img; };
  const newerImage = () => { const img = blank(); img.bytes.set([0x52, 0x46, 0x4B, 0x56, 9, 16, 0, 0], KV_ADDR); return img; };
  // a stored system record of an unknown type 9 (the editor keeps it as found, fields null)
  function unknownSystemImage() {
    const v = new Uint8Array(28 + 4); v[0] = 9; v[1] = 2; v[2] = 1; v[3] = 2;
    for (let i = 0; i < 16; i++) v[12 + i] = i < 6 ? "ODDSYS".charCodeAt(i) : 0xFF;
    return kvImage([{ key: 0x0100, value: v }]);
  }
  // channel 1 with a live tag of unknown kind 0x42 (base-own)
  function unknownKindImage() {
    const m = decode(blank());
    m.general.dmrId = 9990001;
    m.channels.push(newChannel({ number: 1, name: "UNK", mode: "dmr", rxOnly: true }));
    const img = encode(m);
    const tag = encodeTag({ kind: 0x42, system: 0xFF, check: nameCheck("UNK"), flags: 0x01 | 0x02, fbChan: 0, fbCheck: 0, params: Uint8Array.of(1, 2, 3) });
    img.bytes.set(encodeArea([{ key: 0x0400, value: tag }]), KV_ADDR);
    return img;
  }
  // short stored general keys (a 2-byte arsServer, a 17-byte sigBegin) and 97 FAKE keys: 4004 octets of the 4080
  function kvShortImage() {
    const keys = Array.from({ length: 97 }, (_, i) => ({ key: 0x1900 + i, value: Uint8Array.from([0xFF, 0x25, (i + 1) & 255, 0, 0, ...Array(32).fill(0xA5)]) }));
    return kvImage([{ key: 0x0001, value: Uint8Array.of(5, 0) }, { key: 0x0007, value: new Uint8Array(17) }, ...keys]);
  }
  const imageOf = (base) => {
    if (base === "kv_short") return kvShortImage();
    if (base === "blank") return blank();
    if (base === "newer") return newerImage();
    if (base === "unknown_system") return unknownSystemImage();
    if (base === "unknown_kind") return unknownKindImage();
    if (base === "corpus") return new CodeplugImage(readFileSync(join(outDir, "corpus.bin")));
    if (base === "modes-corpus") return new CodeplugImage(readFileSync(join(outDir, "modes-corpus.bin")));
    throw new Error("unknown base " + base);
  };
  // what the golden records for a base: its name (corpora and blank are files/known) or a patch over blank
  const baseSpec = (base) => (["blank", "corpus", "modes-corpus"].includes(base) ? base : { patch: runs(B, imageOf(base).bytes) });

  // ---- the op interpreter (JS side) ----
  const toneText = (t) => {
    if (t == null || t === "none") return "";
    if (t.ctcss != null) return (t.ctcss / 10).toFixed(1);
    return "D" + t.dcs.code.toString(8).padStart(3, "0") + (t.dcs.inverted ? "I" : "N");
  };
  const camel = (o) => Object.fromEntries(Object.entries(o).map(([k, v]) => [snakeToCamel(k), v]));
  function apply(m, ops) {
    const ch = (n) => m.channels.find((c) => c.number === n);
    const ct = (n) => m.contacts.find((c) => c.number === n);
    const sysOf = (n) => m.systems.find((s) => s.number === n);
    // a reference by number: the record when the model holds it, else the number as read (dangling)
    const ref = (list, n) => (n ? list.find((x) => x.number === n) ?? n : null);
    for (const [op, ...a] of ops) {
      if (op === "general") m.general[a[0]] = a[1];
      else if (op === "ch") {
        const f = { ...a[0] };
        const c = newChannel({ name: `CH${f.number}`, ...f, rxTone: toneText(f.rxTone), txTone: toneText(f.txTone), contact: null, rxList: null, aprs: null, dmrId: f.dmrId ?? 0 });
        c.contact = ref(m.contacts, f.contact); c.rxList = ref(m.rxLists, f.rxList); c.aprs = ref(m.aprs, f.aprs);
        m.channels.push(c);
      } else if (op === "contact") m.contacts.push(newContact({ timeslot: 0, ...a[0] }));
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
        if (f.fields) Object.assign(s.fields, camel(f.fields));
        m.systems.push(s);
      } else if (op === "entry") {
        const [n, e] = a, s = sysOf(n), row = typeRow(s.type), cls = row?.module.classes.find((x) => x.cls === e.cls);
        const out = { cls: e.cls, group: e.group, control: !!e.control, flags: 0 };
        if (e.cls === 0) Object.assign(out, { chan: 0, rxHz: 0, txHz: 0 });
        if (cls) Object.assign(out, cls.decode(new Uint8Array(32)));
        out.raw = null;
        s.entries.push(out);
      } else if (op === "pad_entries") {
        const [n, count] = a, s = sysOf(n);
        for (let i = 0; i < count; i++) {
          const cls = typeRow(s.type).module.classes.find((x) => x.cls === 0);
          s.entries.push({ cls: 0, group: 0xFF, control: false, flags: 0, chan: 0, rxHz: 0, txHz: 0, ...cls.decode(new Uint8Array(32)), raw: null });
        }
      } else if (op === "setk") setKind(m, ch(a[0]), a[1], a[2] ?? "dmr");
      else if (op === "params") Object.assign(ch(a[0]).params, camel(Object.fromEntries(Object.entries(a[1]).filter(([k]) => k !== "kind"))));
      else if (op === "chsys") ch(a[0]).system = a[1] == null ? null : ref(m.systems, a[1]);
      else if (op === "chfb") ch(a[0]).fallback = a[1] == null ? null : a[1].channel != null ? ch(a[1].channel) : a[1].stale;
      else if (op === "sysfb") sysOf(a[0]).fallback = a[1] == null ? null : a[1].channel != null ? ch(a[1].channel) : a[1].stale;
      else if (op === "key") m.keyring.push({ slot: null, alg: algByToken(a[0]), id: a[1], flags: 0, key: a[2] });
      else if (op === "keys") {
        // a bulk of FAKE keys, ids 1.., for the settings area to overflow
        const [token, count, key] = a;
        for (let i = 1; i <= count; i++) m.keyring.push({ slot: null, alg: algByToken(token), id: i, flags: 0, key });
      } else if (op === "setting") m.modeSettings[a[0]] = { ...m.modeSettings[a[0]], ...camel(a[1]) };
      else if (op === "area_key") m.general[a[0]] = a[1];
      else if (op === "sig") m.general[a[0]] = a[1];
      else if (op === "boot_image") m.general.bootImage = new Uint8Array(1024);
      else throw new Error("op " + op);
    }
  }

  // ---- problems, normalised ----
  const numberOf = (table, it) => (table === "zones" ? it.slot ?? null : it.number || null);
  function normalise(m, problems) {
    return problems.map((p) => ({
      level: p.level, table: p.table, item: p.item == null ? null : numberOf(p.table, p.item), field: p.field, code: p.code, params: p.params,
      item_index: p.item == null ? null : m[p.table].indexOf(p.item),
      message: messageOf(p),
    }));
  }

  // ---- the cases ----
  const cases = [];
  const ID = ["general", "dmrId", 9990001];
  function C(name, desc, ops, o = {}) {
    cases.push({ name, desc, base: o.base ?? "blank", ops: o.noId ? ops : [ID, ...ops], opts: { bands: o.bands ?? null, features: o.features ?? null } });
  }
  const ch = (n, f = {}) => ["ch", { number: n, ...f }];
  const BANDS = [[136000000, 174000000], [400000000, 480000000]];
  const KEY = (n) => "A5".repeat(n);	// FAKE key bytes
  const t3 = (number, name, f = {}) => ["sys", { number, type: 1, name, ...f }];
  const p25s = (number, name, f = {}) => ["sys", { number, type: 3, name, ...f }];
  const sig = (o = {}) => ({ dmr: 0, fm: 0, hz: Array(10).fill(0), ms: Array(10).fill(0), ...o });

  // general
  C("no_dmr_id", "no DMR ID set: a warning", [], { noId: true });
  C("dmr_id_range", "DMR ID 0x1000000", [["general", "dmrId", 0x1000000]]);
  C("radio_name_too_long", "radio name of 9 characters", [["general", "radioName", "ABCDEFGHI"]]);
  C("area_key_range", "arsServer above the DMR ID maximum", [["area_key", "arsServer", 16776416]]);
  C("area_key_bool_range", "a bool key holding a number", [["area_key", "callEndTone", 1]]);
  C("area_key_ok", "valid scalar and record keys: no problem", [["area_key", "arsServer", 5], ["area_key", "txDenyTone", true], ["sig", "sigBegin", sig({ hz: [440, 0, 0, 0, 0, 0, 0, 0, 0, 0], ms: [100, 0, 0, 0, 0, 0, 0, 0, 0, 0] })]]);
  C("sig_range_hz", "a signaling tone of 3401 Hz", [["sig", "sigBegin", sig({ hz: [3401, 0, 0, 0, 0, 0, 0, 0, 0, 0] })]]);
  C("sig_range_air", "sigIdle (no on-air copy) set to output 3", [["sig", "sigIdle", sig({ dmr: 3 })]]);
  C("sig_range_ms", "a signaling length of 905 ms (not a multiple of 10)", [["sig", "sigEnd", sig({ ms: [905, 0, 0, 0, 0, 0, 0, 0, 0, 0] })]]);
  C("settings_area_newer_record", "newer area, record keys set: an error on the first", [["sig", "sigIdle", sig()], ["sig", "sigBegin", sig()]], { base: "newer" });
  C("settings_area_newer_scalar", "newer area, scalar keys set: a warning on the first", [["area_key", "callEndTone", true], ["area_key", "arsServer", 5]], { base: "newer" });
  C("settings_area_newer_both", "newer area, both: the error then the warning", [["sig", "sigEnd", sig()], ["area_key", "ipGateway", 7]], { base: "newer" });
  C("mode_area_newer_warn", "newer area, a system: mode_area_newer warning", [t3(1, "S1")], { base: "newer" });
  C("mode_area_newer_tagged", "newer area, a channel of a kind: mode_area_newer warning", [ch(1, { name: "A" }), ["setk", 1, 4]], { base: "newer" });
  C("mode_area_newer_boot", "newer area, a startup image: mode_area_newer error", [["boot_image"]], { base: "newer" });
  C("mode_area_newer_both", "newer area, a system and a startup image: the warning then the error", [t3(1, "S1"), ["boot_image"]], { base: "newer" });
  C("settings_area_full", "a system and 120 FAKE keys overflow the settings area", [t3(1, "S1"), ["keys", "dmr", 120, KEY(32)]]);
  C("settings_area_full_boot", "a startup image and 120 FAKE keys overflow it", [["boot_image"], ["keys", "dmr", 120, KEY(32)]]);
  const exact = [t3(1, "S1"), ["keys", "dmr", 96, KEY(32)], ["key", "nxdn_scrambler", 1, "3412"], ["key", "arc4", 1, KEY(5)], ["key", "arc4", 2, KEY(5)], ["key", "p25des", 1, KEY(8)], ["key", "p25des", 2, KEY(8)]];
  C("settings_area_exact", "the settings area filled to its last byte (4080 of 4080): fits", exact);
  C("settings_area_one_over", "one more key (11 bytes) than that: full", [...exact, ["key", "nxdn_scrambler", 2, "3412"]]);
  C("settings_area_short_keys", "short stored general keys keep their stored length: 4075 of 4080 with a system, no settings_area_full", [t3(1, "S1")], { base: "kv_short" });
  C("settings_area_short_keys_set", "the same, then the keys are set to other values: they are rewritten at full size and overflow", [t3(1, "S1"), ["area_key", "arsServer", 6], ["sig", "sigBegin", sig({ dmr: 1 })]], { base: "kv_short" });
  C("settings_area_fits", "a system and 20 FAKE keys fit", [t3(1, "S1"), ["keys", "dmr", 20, KEY(32)]]);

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
  C("ch_bad_freq_rx", "RX frequency 0", [ch(1, { rxHz: 0 })]);
  C("ch_bad_freq_tx", "TX frequency 1 GHz", [ch(1, { txHz: 1000000000 })]);
  C("ch_out_of_band", "300 MHz against the DM-32's bands", [ch(1, { rxHz: 300000000, txHz: 300000000 })], { bands: BANDS });
  C("ch_in_band", "inside the bands, and 70 MHz (low FM) exempt: only the low-FM tx warning", [ch(1, { rxHz: 146520000, txHz: 146520000 }), ch(2, { rxHz: 70000000, txHz: 70000000 })], { bands: BANDS });
  C("ch_no_bands", "300 MHz with no bands given: nothing", [ch(1, { rxHz: 300000000, txHz: 300000000 })]);
  C("ch_bad_tone_rx", "CTCSS 29.9 Hz", [ch(1, { rxTone: { ctcss: 299 } })]);
  C("ch_bad_tone_tx", "DCS code 01000 (four digits)", [ch(1, { txTone: { dcs: { code: 512, inverted: false } } })]);
  C("ch_tone_ok", "CTCSS 30.0 and 300.0 Hz, DCS 777I: no problem", [ch(1, { rxTone: { ctcss: 300 }, txTone: { ctcss: 3000 } }), ch(2, { rxTone: { dcs: { code: 511, inverted: true } } })]);
  C("ch_tone_high", "CTCSS 300.1 Hz", [ch(1, { rxTone: { ctcss: 3001 } })]);
  C("ch_color_code", "colour code 16", [ch(1, { colorCode: 16 })]);
  C("ch_no_contact", "a DMR channel with no contact", [ch(1, { mode: "dmr" })]);
  C("ch_no_contact_rxonly", "a receive-only DMR channel with no contact: nothing", [ch(1, { mode: "dmr", rxOnly: true })]);
  C("ch_listen_dmr_low_fm", "DMR at 70 MHz", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 70000000, txHz: 70000000 })]);
  C("ch_listen_dmr_air", "DMR at 120 MHz", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 120000000, txHz: 120000000 })]);
  C("ch_listen_dmr_bcast", "DMR at 100 MHz", [ch(1, { mode: "dmr", rxOnly: true, rxHz: 100000000, txHz: 100000000 })]);
  C("ch_listen_tx_low_fm", "FM at 70 MHz, may transmit", [ch(1, { rxHz: 70000000, txHz: 70000000 })]);
  C("ch_listen_tx_low_fm_tx_only", "RX 146 MHz, TX 70 MHz", [ch(1, { rxHz: 146000000, txHz: 70000000 })]);
  C("ch_listen_tx_air", "FM at 120 MHz, may transmit", [ch(1, { rxHz: 120000000, txHz: 120000000 })]);
  C("ch_listen_tx_bcast", "FM at 100 MHz, may transmit", [ch(1, { rxHz: 100000000, txHz: 100000000 })]);
  C("ch_listen_boundaries", "88 MHz (low FM), 108 MHz (air), 137 MHz (not a listen band), 66 MHz and 65.9999 MHz", [ch(1, { rxOnly: true, rxHz: 88000000, txHz: 88000000 }), ch(2, { rxOnly: true, rxHz: 108000000, txHz: 108000000 }), ch(3, { rxOnly: true, rxHz: 137000000, txHz: 137000000 }), ch(4, { rxOnly: true, rxHz: 66000000, txHz: 66000000 }), ch(5, { rxOnly: true, rxHz: 65999999, txHz: 65999999 })]);
  C("ch_dangling", "a contact, RX list and APRS configuration that do not exist", [ch(1, { contact: 9, rxList: 8, aprs: 7, rxOnly: true })]);
  C("ch_not_dangling", "references to records that exist: nothing", [["contact", { number: 9, name: "TG9", id: 9, type: "group" }], ["rxlist", { number: 8, name: "L8", contacts: [9] }], ["aprs", { number: 7, name: "AP7", comment: "" }], ch(1, { mode: "dmr", contact: 9, rxList: 8, aprs: 7 })]);
  C("ch_dmr_id_range", "a per-channel DMR ID of 0x1000000", [ch(1, { dmrId: 0x1000000 })]);
  C("ch_duplicate_names", "two channels share a name; a third is blank twice", [ch(1, { name: "SAME" }), ch(2, { name: "SAME" }), ch(3, { name: "" }), ch(4, { name: "" }), ch(5, { name: "ONE" })]);
  C("ch_everything", "one channel that breaks every per-channel check, in order", [ch(1, { name: "", rxHz: 0, txHz: 0, rxTone: { ctcss: 1 }, txTone: { ctcss: 1 }, colorCode: 99, dmrId: 0x2000000 })]);
  C("ch_everything_dmr", "a DMR channel at 70 MHz with a stale reference and a bad ID", [ch(1, { mode: "dmr", rxHz: 70000000, txHz: 70000000, colorCode: 16, contact: 5, dmrId: 0x1000001 })], { bands: BANDS });

  C("ch_listen_boundaries_dmr", "DMR channels on every band edge: 65999999 none, 66e6 and 88e6 low FM, 88000001 and 107999999 broadcast, 108e6 and 136999999 air, 137e6 none", [65999999, 66000000, 88000000, 88000001, 107999999, 108000000, 136999999, 137000000].map((hz, i) => ch(i + 1, { mode: "dmr", rxOnly: true, rxHz: hz, txHz: 146000000 })));
  C("limits_ok", "every name and list at exactly its limit: no problem", [["general", "radioName", "ABCDEFGH"], ch(1, { name: "ABCDEFGHIJKLMNOP" }), ["contact", { number: 1, name: "ABCDEFGHIJKLMNOP", id: 1, type: "group" }], ["zone", { slot: 0, name: "ABCDEFGHIJKLMNOP", channels: Array.from({ length: 80 }, (_, i) => i + 1) }], ["rxlist", { number: 1, name: "L", contacts: Array.from({ length: 32 }, (_, i) => i + 1) }], ["dtmf", { number: 1, name: "ABCDEFGHIJKLMNOP", code: "0123456789ABCD*#" }], ["aprs", { number: 1, name: "ABCDEFGH", comment: "ABCDEFGHIJKLMNOPQRSTUVW" }], t3(1, "ABCDEFGHIJKLMNOP", { fields: { sites: [0, 1, 2, 3, 4, 5, 6, 7] } }), ["entry", 1, { cls: 0, group: 255, control: true }]]);
  C("area_fits_unnumbered_system", "97 FAKE keys and a system fit; a second system with no number is not written, so it still fits", [t3(1, "S1"), ["entry", 1, { cls: 0, group: 255, control: true }], t3(null, "NONUM"), ["keys", "dmr", 97, KEY(32)]]);

  // zones, contacts, lists, DTMF, APRS
  C("zone_no_name", "a zone with no name", [["zone", { slot: 0, name: "", channels: [1] }]]);
  C("zone_name_too_long", "a 17-character zone name", [["zone", { slot: 0, name: "ABCDEFGHIJKLMNOPQ", channels: [1] }]]);
  C("zone_too_many", "81 channels in a zone", [["zone", { slot: 0, name: "Z", channels: Array.from({ length: 81 }, (_, i) => i + 1) }]]);
  C("zone_empty", "an empty zone", [["zone", { slot: 0, name: "Z", channels: [] }]]);
  C("zone_two_problems", "two zones, the second with no name and empty", [["zone", { slot: 0, name: "OK", channels: [1] }], ["zone", { slot: 1, name: "", channels: [] }]]);
  C("contact_no_name", "a contact with no name", [["contact", { number: 1, name: "", id: 1, type: "group" }]]);
  C("contact_name_too_long", "a 17-character contact name", [["contact", { number: 1, name: "ABCDEFGHIJKLMNOPQ", id: 1, type: "group" }]]);
  C("contact_private_id_zero", "a private contact with ID 0", [["contact", { number: 1, name: "P", id: 0, type: "private" }]]);
  C("contact_group_id_high", "a group contact with ID 0x1000000", [["contact", { number: 1, name: "G", id: 0x1000000, type: "group" }]]);
  C("contact_all_call", "an all call with ID 0: nothing", [["contact", { number: 1, name: "ALL", id: 0, type: "all" }]]);
  C("contact_id_edges", "IDs 1 and 0xFFFFFF are valid", [["contact", { number: 1, name: "A", id: 1, type: "group" }], ["contact", { number: 2, name: "B", id: 0xFFFFFF, type: "private" }]]);
  C("rxlist_no_name", "an RX list with no name", [["rxlist", { number: 1, name: "", contacts: [] }]]);
  C("rxlist_too_many", "33 members in an RX list", [["rxlist", { number: 1, name: "L", contacts: Array.from({ length: 33 }, (_, i) => i + 1) }]]);
  C("dtmf_bad", "a DTMF contact with no name and a bad code", [["dtmf", { number: 1, name: "", code: "XYZ" }]]);
  C("dtmf_ok", "a DTMF contact with a valid code: nothing", [["dtmf", { number: 1, name: "D", code: "123*#ABCD" }]]);
  C("dtmf_code_empty", "a DTMF contact with an empty code", [["dtmf", { number: 1, name: "D", code: "" }]]);
  C("aprs_bad", "an APRS configuration with no name", [["aprs", { number: 1, name: "", comment: "" }]]);
  C("aprs_too_long", "a 9-character APRS name and a 24-character comment", [["aprs", { number: 1, name: "ABCDEFGHI", comment: "ABCDEFGHIJKLMNOPQRSTUVWX" }]]);

  // systems
  // systems are numbered 1..255; the 256th has no number yet (a Rust u8 holds no more)
  C("systems_too_many", "256 systems", Array.from({ length: 256 }, (_, i) => t3(i < 255 ? i + 1 : null, `S${i + 1}`)));
  C("entries_too_many", "257 entries in one system", [t3(1, "S1"), ["pad_entries", 1, 257]]);
  C("system_type_unknown", "a stored system of type 9", [], { base: "unknown_system" });
  C("system_no_name", "a system with no name", [t3(1, "")]);
  C("system_name_too_long", "a 17-character system name", [t3(1, "ABCDEFGHIJKLMNOPQ")]);
  C("t3_own_id", "T3 own ID above the DMR ID maximum", [t3(1, "S1", { ownId: 16776416 })]);
  C("t3_own_id_max", "T3 own ID at the maximum: nothing but the control channel warning", [t3(1, "S1", { ownId: 16776415 })]);
  C("t3_net_range", "T3 NET 5000", [t3(1, "S1", { fields: { net: 5000 } })]);
  C("t3_sites", "9 T3 sites, one out of range", [t3(1, "S1", { fields: { sites: [1, 2, 3, 4, 5, 6, 7, 8, 5000] } })]);
  C("t3_sites_range", "a T3 site out of range", [t3(1, "S1", { fields: { sites: [5000] } })]);
  C("t3_ctrl_extra", "5 control channels", [t3(1, "S1"), ...Array.from({ length: 5 }, () => ["entry", 1, { cls: 0, group: 0xFF, control: true }])]);
  C("t3_ctrl_ok", "one control channel: no mode_no_control", [t3(1, "S1"), ["entry", 1, { cls: 0, group: 0xFF, control: true }]]);
  C("t3_everything", "a T3 system that breaks every system check", [t3(1, "", { ownId: 16776416, needsKey: true, fields: { net: 5000, sites: [1, 2, 3, 4, 5, 6, 7, 8, 9, 5000] } }), ...Array.from({ length: 5 }, () => ["entry", 1, { cls: 0, group: 0xFF, control: true }])]);
  C("p25_site_twice", "two P25 site entries with one site number", [p25s(1, "P1"), ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 1, group: 4, control: false }]]);
  C("p25_iden_twice", "two P25 identifier rows with one number", [p25s(1, "P1"), ["entry", 1, { cls: 2, group: 3, control: false }], ["entry", 1, { cls: 2, group: 3, control: false }]]);
  C("p25_ctl_no_site", "a P25 control channel for a site no site entry names", [p25s(1, "P1"), ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 0, group: 9, control: true }]]);
  C("p25_ctl_ok", "a P25 control channel of a known site, and one with no sites at all", [p25s(1, "P1"), ["entry", 1, { cls: 1, group: 4, control: false }], ["entry", 1, { cls: 0, group: 4, control: true }], p25s(2, "P2", { fields: { wacn: 5 } }), ["entry", 2, { cls: 0, group: 9, control: true }]]);
  C("mode_no_control", "a T3 and a P25 system with no control channel", [t3(1, "S1"), p25s(2, "P2", { fields: { wacn: 7 } })]);
  C("mode_no_secret", "a system that needs a key and has none", [t3(1, "S1", { needsKey: true })]);
  C("mode_fallback_stale", "a system fallback naming a number no channel has", [t3(1, "S1"), ["sysfb", 1, { stale: 77 }]]);
  C("mode_fallback_kind", "a system fallback naming a channel of a kind", [t3(1, "S1"), ch(1, { name: "K" }), ["setk", 1, 4], ["sysfb", 1, { channel: 1 }]]);
  C("mode_fallback_plain", "a system fallback naming a plain channel: nothing", [t3(1, "S1"), ch(1, { name: "K" }), ["sysfb", 1, { channel: 1 }]]);
  C("mode_same_identity", "two T3 systems with one identity, and a third differing", [t3(1, "FIRST"), t3(2, "SECOND"), t3(3, "THIRD", { fields: { net: 1 } })]);
  C("mode_same_identity_three", "three with one identity: both later ones name the first", [t3(1, "A"), t3(2, "B"), t3(3, "C")]);

  // channels of a kind
  C("mode_kind_unknown", "a live tag of unknown kind 0x42", [], { base: "unknown_kind" });
  C("mode_kind_unknown_features", "the same, with a radio's features given", [], { base: "unknown_kind", features: "FM,DMR" });
  C("mode_not_in_radio", "a P25 and a YSF channel, a radio with neither", [ch(1, { name: "A" }), ["setk", 1, 2], ch(2, { name: "B" }), ["setk", 2, 6]], { features: "FM,DMR,SIG_TONES" });
  C("mode_in_radio", "the same, a radio that has both: nothing", [ch(1, { name: "A" }), ["setk", 1, 2], ch(2, { name: "B" }), ["setk", 2, 6]], { features: "FM,DMR,P25,YSF" });
  C("mode_not_in_radio_all", "one channel of each kind, a radio with only FM and DMR", Array.from({ length: 9 }, (_, i) => [ch(i + 1, { name: `K${i + 1}` }), ["setk", i + 1, i + 1]]).flat(), { features: "FM,DMR" });
  C("mode_no_system", "a T3 and a P25T channel with no system in the model", [ch(1, { name: "A" }), ["setk", 1, 1], ch(2, { name: "B" }), ["setk", 2, 3]]);
  C("mode_system_missing", "a T3 channel naming system 9, which does not exist", [t3(1, "S1"), ch(1, { name: "A" }), ["setk", 1, 1], ["chsys", 1, 9]]);
  C("mode_system_type", "a P25T channel linked to a T3 system", [t3(1, "S1"), ch(1, { name: "A" }), ["setk", 1, 3], ["chsys", 1, 1]]);
  C("mode_system_ok", "a T3 channel on a T3 system and a P25T on a P25 system", [t3(1, "S1", { fields: { net: 3 } }), p25s(2, "P2", { fields: { wacn: 3 } }), ch(1, { name: "A" }), ["setk", 1, 1], ch(2, { name: "B" }), ["setk", 2, 3]]);
  C("mode_ch_fallback_stale", "a channel fallback naming a number no channel has", [ch(1, { name: "A" }), ["setk", 1, 4], ["chfb", 1, { stale: 55 }]]);
  C("mode_ch_fallback_kind", "a channel fallback naming a channel of a kind", [ch(1, { name: "A" }), ["setk", 1, 4], ch(2, { name: "B" }), ["setk", 2, 6], ["chfb", 1, { channel: 2 }]]);
  C("nxdn_scrambler_key_missing", "a transmitting NXDN scrambler channel with no key", [ch(1, { name: "A" }), ["setk", 1, 8], ["params", 1, { key_id: 5 }]]);
  C("nxdn_scrambler_key_bad", "a scrambler key of the wrong length", [ch(1, { name: "A" }), ["setk", 1, 8], ["params", 1, { key_id: 5 }], ["key", "nxdn_scrambler", 5, "A5"]]);
  C("nxdn_scrambler_key_zero_seed", "a scrambler key whose seed is 0", [ch(1, { name: "A" }), ["setk", 1, 8], ["params", 1, { key_id: 5 }], ["key", "nxdn_scrambler", 5, "0000"]]);
  C("nxdn_scrambler_key_ok", "a scrambler key of seed 0x1234", [ch(1, { name: "A" }), ["setk", 1, 8], ["params", 1, { key_id: 5 }], ["key", "nxdn_scrambler", 5, "3412"]]);
  C("nxdn_scrambler_key_other_id", "a key of another id does not satisfy it", [ch(1, { name: "A" }), ["setk", 1, 8], ["params", 1, { key_id: 5 }], ["key", "nxdn_scrambler", 6, "3412"]]);
  C("nxdn_scrambler_rx_only", "a receive-only scrambler channel needs no key", [ch(1, { name: "A", rxOnly: true }), ["setk", 1, 8], ["params", 1, { key_id: 5 }]]);
  C("p25_tg_range", "a P25 channel on a group contact above 16 bits", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 2]]);
  C("p25_tg_private", "a P25 channel on a private contact above 16 bits: nothing", [["contact", { number: 1, name: "BIG", id: 70000, type: "private" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 2]]);
  C("p25_tg_dangling", "a P25 channel on a contact that does not exist: nothing from the kind", [ch(1, { name: "A", contact: 5 }), ["setk", 1, 2]]);
  C("p25_trunk_tg_range", "a P25T channel on a group contact above 16 bits", [p25s(1, "P1"), ["contact", { number: 1, name: "BIG", id: 65536, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 3]]);
  C("p25_nac", "P25 RX NAC repeat-any and TX NAC any", [ch(1, { name: "A" }), ["setk", 1, 2], ["params", 1, { rx_nac: 0xF7F, tx_nac: 0xF7E }]]);
  C("p25_nac_tg_order", "a group contact above 16 bits and both NAC errors: the warning first", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 2], ["params", 1, { rx_nac: 0xF7F, tx_nac: 0xF7F }]]);
  C("nxdn_group_range", "an NXDN channel on a group contact above 16 bits", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 4]]);
  C("nxdn_unit_range_contact", "an NXDN channel on a private contact of 65520", [["contact", { number: 1, name: "BIG", id: 65520, type: "private" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 4]]);
  C("nxdn_unit_range_edge", "a private contact of 65519: nothing", [["contact", { number: 1, name: "OK", id: 65519, type: "private" }], ch(1, { name: "A", contact: 1 }), ["setk", 1, 4]]);
  C("nxdn_unit_range_channel", "an NXDN channel with a DMR ID of 65520", [ch(1, { name: "A", dmrId: 65520 }), ["setk", 1, 4]]);
  C("nxdn_s_contact_and_id", "an NXDN scrambler channel: group range, then its own ID", [["contact", { number: 1, name: "BIG", id: 70000, type: "group" }], ch(1, { name: "A", contact: 1, dmrId: 65520, rxOnly: true }), ["setk", 1, 8]]);
  C("ysf_dest_chars", "a YSF destination of 11 characters", [ch(1, { name: "A" }), ["setk", 1, 6], ["params", 1, { dest: "ABCDEFGHIJK" }]]);
  C("m17_call_chars", "an M17 destination with a character outside the alphabet", [ch(1, { name: "A" }), ["setk", 1, 7], ["params", 1, { dest: "AB%" }]]);
  C("dstar_ur_chars", "a D-STAR URCALL of nine characters", [ch(1, { name: "A" }), ["setk", 1, 9], ["params", 1, { ur: "ABCDEFGHI" }]]);
  C("dstar_route_pair", "a D-STAR RPT1 with no RPT2, and the reverse", [ch(1, { name: "A" }), ["setk", 1, 9], ["params", 1, { rpt1: "N0CALL B", rpt2: "" }], ch(2, { name: "B" }), ["setk", 2, 9], ["params", 2, { rpt1: "", rpt2: "N0CALL G" }]]);
  C("dstar_rpt_format", "D-STAR repeaters of the wrong shape", [ch(1, { name: "A" }), ["setk", 1, 9], ["params", 1, { rpt1: "N0CALL", rpt2: "N0CALL B" }]]);
  C("dstar_ok", "a D-STAR route that is fine", [ch(1, { name: "A" }), ["setk", 1, 9], ["params", 1, { ur: "CQCQCQ", rpt1: "N0CALL B", rpt2: "N0CALL G" }]]);

  // kind settings
  C("p25_unit_long", "a P25 unit ID of 10 million", [["setting", 2, { unit_id: 10000000 }]]);
  C("p25_unit_edge", "a P25 unit ID of 9999999: nothing", [["setting", 2, { unit_id: 9999999 }]]);
  C("m17_src_chars", "an M17 source with a character outside the alphabet", [["setting", 7, { src: "AB%" }]]);
  C("settings_all_ok", "NXDN and YSF settings: nothing", [["setting", 4, { unit_id: 5 }], ["setting", 6, { src: "anything" }]]);

  // keyring
  C("key_bad", "a P25 key of the wrong length", [["key", "p25", 1, "A5A5"]]);
  C("key_id_range_nxdn", "an NXDN key with id 64", [["key", "nxdn", 64, KEY(32)]]);
  C("key_id_range_dmr_zero", "a DMR key with id 0", [["key", "dmr", 0, KEY(32)]]);
  C("key_id_range_dmr_high", "a DMR key with id 256", [["key", "dmr", 256, KEY(32)]]);
  C("key_duplicate", "two keys of one algorithm and id", [["key", "dmr", 7, KEY(32)], ["key", "dmr", 7, KEY(32)], ["key", "arc4", 7, KEY(5)]]);
  C("key_ok", "keys of every algorithm: nothing", [["key", "p25", 1, KEY(32)], ["key", "p25des", 1, KEY(8)], ["key", "nxdn", 63, KEY(32)], ["key", "dmr", 255, KEY(32)], ["key", "dmr128", 1, KEY(16)], ["key", "arc4", 1, KEY(5)], ["key", "nxdn_scrambler", 63, "3412"]]);
  C("key_everything", "a key that breaks all three keyring checks, twice", [["key", "nxdn", 99, "ZZ"], ["key", "nxdn", 99, "ZZ"]]);

  // the two corpora, in full
  C("corpus_full", "the codeplug corpus, unedited", [], { base: "corpus", noId: true });
  C("modes_corpus_full", "the modes corpus, unedited", [], { base: "modes-corpus", noId: true });
  C("modes_corpus_features", "the modes corpus against a radio with only FM and DMR", [], { base: "modes-corpus", noId: true, features: "FM,DMR" });
  C("corpus_bands", "the codeplug corpus against the DM-32's bands", [], { base: "corpus", noId: true, bands: BANDS });
  C("modes_corpus_edit", "the modes corpus with a duplicate key, an extra system and a stale fallback", [t3(40, "EXTRA"), ["sysfb", 40, { stale: 999 }], ["key", "dmr", 3, KEY(32)], ["key", "dmr", 3, KEY(32)]], { base: "modes-corpus", noId: true });

  const out = [];
  for (const c of cases) {
    const m = decode(imageOf(c.base));
    apply(m, c.ops);
    const problems = validate(m, c.opts);
    const rec = { name: c.name, desc: c.desc, base: baseSpec(c.base), ops: c.ops, opts: c.opts, problems: normalise(m, problems) };
    // The image Save writes (app.js:720-724: validate, no errors, encode) for a model with none, as a patch over its
    // base: the Rust crate does not write the general settings' keys, the startup image, DTMF or APRS, so a case that
    // edits those carries none
    const unwritten = c.ops.some(([op, ...a]) => ["area_key", "sig", "boot_image", "dtmf", "aprs"].includes(op) || (op === "pad" && ["dtmfContacts", "aprs"].includes(a[0])));
    if (!problems.some((p) => p.level === "error") && !unwritten) {
      try { rec.encoded = runs(imageOf(c.base).bytes, encode(m).bytes); } catch { /* the web app's encode refuses it: no image */ }
    }
    out.push(rec);
  }
  const names = new Set();
  for (const c of out) { if (names.has(c.name)) throw new Error("duplicate case " + c.name); names.add(c.name); }
  // the English catalogue's problem and field strings, for the Rust messages table to be held to
  const catalogue = Object.fromEntries(Object.entries(strings).filter(([k]) => /^editor\.(problem|field)\./.test(k)));
  writeFileSync(join(outDir, "validate-cases.json"), JSON.stringify({ webapp_commit: commit, catalogue, cases: out }, null, 1) + "\n");
  return out;
}
