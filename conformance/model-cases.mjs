// The model conformance cases: 68 scenarios run through the web app's own model.js (called by regen.mjs, written to
// codeplug/model-cases.json). Each case is an input image given as a patch against CodeplugImage.blank() (a list of
// [offset, hex] runs), a named edit applied after decode(), and the bytes encode() then changed, again as runs against
// the input. The Rust tests (crates/dm32-codeplug/tests/model.rs) rebuild the image, apply the same edit by name and
// compare. Deterministic: no clock, no randomness. Every name and number is invented.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadNormalize } from "./codeplug.mjs";

const hex = (u) => [...u].map((x) => x.toString(16).padStart(2, "0")).join("");

// What each edit does, in words; the Rust test of the same name performs it on the Rust model.
const EDITS = {
  blank: "none",
  rich_unedited: "none",
  settled_unedited: "none",
  rename5: "channel 5 renamed RENAMED5",
  rename1_fallback_target: "channel 1 renamed SIMPLEX2 (the P25T tag on channel 4 falls back to it)",
  rename3_tagged: "tagged channel 3 renamed NXDN3",
  edit_many: "contact 2 renamed, contact 1 id 92, contact 4 deleted, zone 1 renamed ZAA, zone 2 gains channel 6, rx list 1 loses its last member, callsign AB1CDE, DMR ID 7654321, group hang 9, boot line 2 BYE, channel 1 rx 146.58 MHz and tx tone D023N, channel 10 renamed OWNB",
  dmrid_cleared: "general DMR ID cleared",
  drop_zone_and_channel: "channel 5 removed from the channels and from every zone",
  zone16_upgrade: "none (a 16-channel zone table)",
  zone16_empty_model: "zones cleared (a 16-channel zone table)",
  kv_dup_unedited: "none (settings area with an unknown and a duplicate key)",
  kv_dup_edit: "arsServer (settings key 1) set to 5",
  kv_newer_unedited: "none (settings area of a newer version)",
  kv_newer_edit: "arsServer set to 5 and channel 1 renamed TWO (the newer area is never written)",
  standin_unedited: "none (T3 and P25T stand-in channels)",
  standin_edit: "channel 1 rx/tx set to 100 MHz, channel 2 rx set to 99 MHz",
  sys_entry_gap: "none (system entries with a gap and an orphan)",
  sys_entry_canon: "none (a canonical entry family stored after its system)",
  sys_idlen: "none (system headers with a wrong ID length)",
  sys_fbcheck: "none (a system fallback with a stale name check)",
  sys_fallback_unedited: "none (system fallbacks naming channels)",
  sys_fallback_renamed: "channel 1, a system's fallback, renamed FBCH2",
  rxlist_deleted: "rx list 1 deleted",
  number_zero_lowest_free: "a new contact, a clone of channel 1 and a new rx list, each without a number",
  fallback_target_removed: "channel 1, a fallback target, removed",
  unknown_kind_baseown: "none (a live base-own tag of kind 0x42)",
  banks_unedited: "none (channels in every bank and 1024)",
  banks_edit: "channel 1024 renamed LAST, channel 385 rx 146 MHz, channel 641 removed",
  // ---- stage 3b Task 6: kinds, removal and renumbering, through the web app's own API ----
  kind_set_plain: "channel 5 (plain FM) setKind NXDN",
  kind_set_then_clear: "channel 5 (plain FM) setKind NXDN, then setKind 0 (mode dmr, the default)",
  kind_clear_fm: "channel 3 (NXDN, transmit) setKind 0 with mode fm",
  kind_switch: "channel 3 (NXDN) setKind YSF",
  kind_from_unknown: "channel 7 (a live tag of unknown kind 0x42) setKind NXDN",
  kind_each_1: "channel 5 (plain FM) setKind 1 (T3: links T3 system 1, its control channel's frequencies)",
  kind_each_2: "channel 5 (plain FM) setKind 2 (P25)",
  kind_each_3: "channel 5 (plain FM) setKind 3 (P25T: links P25 system 2, not transmitting by default)",
  kind_each_4: "channel 5 (plain FM) setKind 4 (NXDN)",
  kind_each_5: "channel 5 (plain FM) setKind 5 (AM, not transmitting by default)",
  kind_each_6: "channel 5 (plain FM) setKind 6 (YSF)",
  kind_each_7: "channel 5 (plain FM) setKind 7 (M17)",
  kind_each_8: "channel 5 (plain FM) setKind 8 (NXDN scrambler)",
  kind_each_9: "channel 5 (plain FM) setKind 9 (D-STAR)",
  kind_set_rxonly: "channel 6 (plain FM, receive only) setKind NXDN",
  kind_clear_t3: "channel 1 (T3, transmit, no frequencies of its own) setKind 0",
  params_p25t_keyed: "channel 2 (P25T, transmit) params.aes set true",
  remove_contact_used: "remove contact 1 (channel 2's TX contact, a member of rx list 1)",
  remove_rxlist: "remove rx list 1 (channel 2's)",
  remove_system: "remove system 1 (T3: channels 1 and 3 become plain DMR, receive only)",
  sys_fallback_target_removed: "remove channel 1 (system 1's fallback)",
  remove_aprs: "remove APRS configuration 1 (channel 1's)",
  renumber_fallback_target: "channel 1 (zone ZA, channel 4's fallback) number 12",
  renumber_tagged: "channel 4 (P25T tag, zone ZB) number 14",
  renumber_sys_fallback: "channel 1 (system 1's fallback) number 5",
  renumber_lucz: "channel 2 (zone Z1, the All Channels last used) number 9",
  renumber_contact: "contact 1 (channel 2's TX contact, in rx list 1) number 9",
  renumber_rxlist: "rx list 1 (channel 2's) number 5",
  renumber_system: "system 1 (T3: channels 1 and 3) number 7",
  swap_channels: "channels 1 and 2 swap numbers (the editor's move)",
  assign_blank_number: "channel 130 (zone ZB) number null, then assignNumbers",
  vfo_remove_contact: "remove contact 1 (VFO A's contact and channel 2's)",
  vfo_renumber_refs: "contact 1 number 9, rx list 1 number 5, contact 2 number 3 (the VFOs' references follow)",
  stale_tags: "channel 2 renamed NEWNAME: its tag (the check of OLDNAME, the image's name there) goes; channel 1's stale tag stays",
  renumber_tagged_fb_zone: "channel 1 (NXDN tag, zone Z1, channel 2's fallback) number 20",
  encode_syncs_standin: "channel 1 (T3) rx/tx set to 145.5 MHz, encode (syncModes puts the control channel back in the model), setKind 0, encode",
  encode_numbers_model: "channel 130 number null, encode (numberAll gives it 8 in the model), the channel numbered 8 renamed EIGHT, encode",
  encode_slots_model: "a DMR key (FAKE) with no slot added, encode (it takes slot 0; zone ZB takes slot 1), zone ZB renamed ZB2, encode",
  assign_blank_tagged: "channel 10 (NXDN tag, its base its own) number null, then assignNumbers (it takes 8)",
};

export async function writeModelCases(load, outDir, commit) {
  const { CodeplugImage } = await load("codeplug/image.js");
  const { decode, encode, remove, newContact, assignNumbers } = await load("codeplug/model.js");
  const { blankChannel, encodeChannel, channelAddr, bankBitmap, CH_SIZE, encodeZone, ZONE_DATA, ZONE_BITMAP, ZONE_RECORD, encodeContact, CONTACTS, CONTACT_SIZE, encodeList, LISTS, LIST_SIZE, LIST_COUNTS, LUCZ, GENERAL, BOOT_TEXT, encodeAprs, APRS_BASE, APRS_SIZE, LIMITS, VFO } = await load("codeplug/records.js");
  const { putName, putBcdId } = await load("codeplug/fields.js");
  const { encodeArea, KV_ADDR, KV_SIZE } = await load("codeplug/kv.js");
  const { encodeTag, setKind } = await load("codeplug/channelmodes.js");
  const { nameCheck } = await load("codeplug/modebytes.js");
  const { crc32 } = await load("flasher/bytes.js");
  const { t3System } = await load("codeplug/mode_t3.js");
  const { p25System } = await load("codeplug/mode_p25.js");
  const blank = () => CodeplugImage.blank();
  const normalize = await loadNormalize(load);
  function runs(a, b) { // contiguous differing bytes of b vs a
    const out = [];
    const n = Math.max(a.length, b.length);
    for (let i = 0; i < n;) {
      if ((a[i] ?? 0xFF) !== (b[i] ?? 0xFF)) {
        let j = i; while (j < n && (a[j] ?? 0xFF) !== (b[j] ?? 0xFF)) j++;
        out.push([i, hex(b.subarray(i, j))]); i = j;
      } else i++;
    }
    return out;
  }

  function setChan(img, n, f) {
    const at = channelAddr(n);
    const r = img.bytes.subarray(at, at + CH_SIZE);
    r.set(blankChannel());
    encodeChannel({ name: "", rxHz: 446006250, txHz: 446006250, mode: "fm", power: 0, tot: 0, rxTone: "", txTone: "", bw: 12.5,
      rxOnly: false, allSkip: false, zoneSkip: false, vox: false, squelch: 0, colorCode: 1, timeslot: 1, contact: 0, rxList: 0, aprs: 0,
      dmrId: 0, noBeep: false, noEco: false, dmo: false, roam: false, aliasTs1: 0, aliasTs2: 0, useLocation: false, lat: 0, lon: 0,
      sfr: false, sfrA: 0, sfrB: 0, toneBurst: false, acceptBadCrc: false, ...f }, r, true);
    const bank = Math.floor((n - 1) / 128), k = (n - 1) % 128;
    img.bytes[bankBitmap(bank) + (k >> 3)] |= 1 << (k & 7);
    return r;
  }
  const tagKey = (n) => 0x0400 + n - 1;
  const mkTag = (kind, name, flags, params, system = 0xFF, fb = null) =>
    encodeTag({ kind, system, check: nameCheck(name), flags: flags | (fb ? 4 : 0), fbChan: fb?.chan ?? 0, fbCheck: fb?.check ?? 0, params: Uint8Array.from(params) });

  function rich() {
    const img = blank(), b = img.bytes;
    setChan(img, 1, { name: "SIMPLEX", rxHz: 146520000, txHz: 146520000, rxTone: "88.5" });
    setChan(img, 2, { name: "TG91", rxHz: 438100000, txHz: 431500000, mode: "dmr", contact: 1, rxList: 1, dmrId: 3100001, timeslot: 2, colorCode: 3, dmrPrivacy: 5, dmrPrivacyKey: 3 });
    const r3 = setChan(img, 3, { name: "NXDNLIVE", rxHz: 439000000, txHz: 439000000, mode: "dmr", rxOnly: true });
    r3[0x34] = 0xA6; r3[0x35] = 0x5A; r3[0x36] = 5;	// a stale Basic Privacy marker under a tagged channel
    setChan(img, 4, { name: "P25TKEY", rxHz: 440000000, txHz: 440000000, mode: "dmr", rxOnly: true });
    setChan(img, 5, { name: "RENAMEME", rxHz: 145500000, txHz: 145500000 });
    setChan(img, 6, { name: "STALE", rxHz: 145600000, txHz: 145600000 });
    setChan(img, 7, { name: "UNKKIND", rxHz: 440100000, txHz: 440100000, mode: "dmr", rxOnly: true });
    // channel 8: bit set over an erased record
    b[bankBitmap(0)] |= 0x80;
    setChan(img, 9, { name: "FBZERO", rxHz: 440200000, txHz: 440200000, mode: "dmr", rxOnly: true });
    setChan(img, 10, { name: "OWNBASE", rxHz: 145700000, txHz: 145700000, power: 3 });
    setChan(img, 130, { name: "BANK1", rxHz: 145800000, txHz: 145800000, squelch: 5 });
    // a channel record with a squelch the model clamps (0x30 reads as 10), left alone
    const r11 = setChan(img, 11, { name: "ODDSQL", rxHz: 145900000, txHz: 145900000 }); r11[0x37] = 0x30;
    // contacts
    const c = (n, f) => encodeContact(f, b.subarray(CONTACTS + (n - 1) * CONTACT_SIZE, CONTACTS + n * CONTACT_SIZE).fill(0xFF));
    c(1, { name: "TG91", id: 91, type: "group", timeslot: 0 });
    c(2, { name: "Private", id: 3100001, type: "private", timeslot: 2 });
    c(4, { name: "AllCall", id: 0, type: "all", timeslot: 0 });
    b.subarray(CONTACTS + 4 * CONTACT_SIZE, CONTACTS + 5 * CONTACT_SIZE).fill(0xAB);	// slot 5: undecodable (type 0xAB)
    // rx list
    encodeList({ name: "LIST1", contacts: [1, 2] }, b.subarray(LISTS, LISTS + LIST_SIZE)); b[LIST_COUNTS] = 3;
    encodeList({ name: "LIST3", contacts: [2] }, b.subarray(LISTS + 2 * LIST_SIZE, LISTS + 3 * LIST_SIZE)); b[LIST_COUNTS + 2] = 2;
    // zones: slots 0, 3, 7 (7 is bit-set but erased: skipped)
    const z = (slot, f) => encodeZone(f, b.subarray(ZONE_DATA + slot * ZONE_RECORD, ZONE_DATA + (slot + 1) * ZONE_RECORD));
    z(0, { name: "ZA", channels: [1, 2] });
    z(3, { name: "ZB", channels: [4, 5, 130] });
    b[ZONE_BITMAP] |= 1 | 8 | 0x80;
    // LUCZ
    b.set([0x4C, 0x55, 0x43, 0x5A], LUCZ);
    b[LUCZ + 4] = 5; b[LUCZ + 5] = 1; b[LUCZ + 6] = 9;
    b[LUCZ + 72] = 0; b[LUCZ + 73] = 2;
    // general
    putName(b, GENERAL, 8, "N0CALL"); putBcdId(b, GENERAL + 8, 1234567); b[GENERAL + 0x18] = 5; b[GENERAL + 0x19] = 6;
    putName(b, BOOT_TEXT, 16, "HELLO"); putName(b, BOOT_TEXT + 16, 16, "WORLD");
    // kv area
    const nxdnParams = [0x04, 0x01, 0x02];
    const entries = [
      { key: 0x0001, value: Uint8Array.of(1, 2, 3, 4) },
      { key: 0x9999, value: Uint8Array.of(9) },
      { key: tagKey(3), value: mkTag(4, "NXDNLIVE", 0x01 | 0x20, nxdnParams) },
      { key: tagKey(4), value: mkTag(3, "P25TKEY", 0x01 | 0x10, [0x02, 0x34, 0x12], 1, { chan: 1, check: nameCheck("SIMPLEX") }) },
      { key: tagKey(6), value: mkTag(4, "STALE", 0x01, nxdnParams) },
      { key: tagKey(7), value: mkTag(0x42, "UNKKIND", 0x01, [1, 2, 3]) },
      { key: tagKey(9), value: (() => { const t = mkTag(4, "FBZERO", 0x01, nxdnParams, 0xFF, null); t[4] |= 4; return Uint8Array.from([...t.subarray(0, 5), 0, 0, 0, 0, ...t.subarray(5)]); })() },
      { key: tagKey(10), value: mkTag(4, "OWNBASE", 0x01 | 0x02, nxdnParams) },
      { key: tagKey(20), value: mkTag(4, "NOCHAN", 0x01, nxdnParams) },
    ];
    b.set(encodeArea(entries), KV_ADDR);
    return img;
  }

  function z16() {
    const img = blank(), b = img.bytes;
    b.fill(0, ZONE_DATA, ZONE_DATA + 68 * ZONE_RECORD);
    const put16 = (o, v) => { b[o] = v & 255; b[o + 1] = v >> 8; };
    putName(b, ZONE_DATA, 16, "A16"); [1, 2, 3].forEach((n, i) => put16(ZONE_DATA + 16 + 2 * i, n));
    putName(b, ZONE_DATA + 0x30, 16, "SIXTEENCHARNAME!"); [7, 8].forEach((n, i) => put16(ZONE_DATA + 0x30 + 16 + 2 * i, n));
    b[ZONE_BITMAP] = 3;
    setChan(img, 1, { name: "ONE" }); setChan(img, 2, { name: "TWO" }); setChan(img, 3, { name: "THREE" });
    return img;
  }

  function kvDup() {
    const img = blank(), b = img.bytes;
    const ents = [[0x0001, [1, 2, 3, 4]], [0x7777, [5, 6]], [0x0001, [9, 9, 9, 9]], [0x0003, [1]]];
    const data = []; for (const [k, v] of ents) data.push(k & 255, k >> 8, v.length, 0, ...v);
    const s = new Uint8Array(KV_SIZE).fill(0xFF); const hdr = 20;
    s.set([0x52, 0x46, 0x4B, 0x56, 1, hdr, data.length & 255, data.length >> 8]); s.set(data, hdr);
    const crc = crc32(Uint8Array.from(data)); s.set([crc & 255, (crc >>> 8) & 255, (crc >>> 16) & 255, (crc >>> 24) & 255], 8);
    s.set([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x11, 0x22], 12);
    b.set(s, KV_ADDR);
    return img;
  }
  function kvNewer() { const img = blank(); img.bytes.set([0x52, 0x46, 0x4B, 0x56, 9, 16, 0, 0], KV_ADDR); setChan(img, 1, { name: "ONE" }); return img; }

  const out = [];
  const B = blank().bytes;
  function scenario(name, img, edit) {
    if (!(name in EDITS)) throw new Error("no description for " + name);
    const inp = img.bytes.slice();
    const m = decode(img);
    if (edit) edit(m);
    const o = encode(m).bytes;
    out.push({ name, edit: EDITS[name], input: runs(B, inp), expect_patch: runs(inp, o) });
    return o;
  }

  scenario("blank", blank());
  const R = rich();
  const settled = scenario("rich_unedited", R);
  const S = new CodeplugImage(settled);
  const chan = (m, n) => m.channels.find((c) => c.number === n);
  scenario("settled_unedited", S);
  scenario("rename5", S, (m) => { chan(m, 5).name = "RENAMED5"; });
  scenario("rename1_fallback_target", S, (m) => { chan(m, 1).name = "SIMPLEX2"; });
  scenario("rename3_tagged", S, (m) => { chan(m, 3).name = "NXDN3"; });
  scenario("edit_many", S, (m) => {
    m.contacts.find((c) => c.number === 2).name = "Priv2";
    m.contacts.find((c) => c.number === 1).id = 92;
    m.contacts = m.contacts.filter((c) => c.number !== 4);
    m.zones[0].name = "ZAA";
    m.zones[1].channels.push(m.channels.find((c) => c.number === 6));
    m.rxLists[0].contacts.pop();
    m.general.radioName = "AB1CDE"; m.general.dmrId = 7654321; m.general.groupHang = 9; m.general.bootLine2 = "BYE";
    chan(m, 1).rxHz = 146580000; chan(m, 1).txTone = "D023N"; chan(m, 10).name = "OWNB";
  });
  scenario("dmrid_cleared", S, (m) => { m.general.dmrId = 0; });
  scenario("drop_zone_and_channel", S, (m) => {
    const dead = chan(m, 5); m.channels = m.channels.filter((c) => c !== dead);
    for (const z of m.zones) z.channels = z.channels.filter((c) => c !== dead);
  });
  scenario("zone16_upgrade", z16());
  scenario("zone16_empty_model", (() => { const i = z16(); return i; })(), (m) => { m.zones = []; });
  scenario("kv_dup_unedited", kvDup());
  scenario("kv_dup_edit", kvDup(), (m) => { m.general.arsServer = 5; });
  scenario("kv_newer_unedited", kvNewer());
  scenario("kv_newer_edit", kvNewer(), (m) => { m.general.arsServer = 5; chan(m, 1).name = "TWO"; });

  // ---- fix wave: systems, stand-ins, normalisation, extras ----
  const u32 = (v) => [v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255];
  function sysRec(mod, type, name, fbChan = 0, fbCheck = 0, idLen = mod.idLen) {
    const block = mod.encode(mod.newFields(), null);
    const v = new Uint8Array(28 + block.length); v[0] = type; v[1] = 2; v[2] = 1; v[3] = idLen; v.set(u32(1234), 4);
    v[8] = fbChan & 255; v[9] = fbChan >> 8; v[10] = fbCheck & 255; v[11] = fbCheck >> 8;
    for (let i = 0; i < 16; i++) v[12 + i] = i < name.length ? name.charCodeAt(i) : 0xFF; v.set(block, 28); return v;
  }
  const t3rec = (name, ...r) => sysRec(t3System, 1, name, ...r), p25rec = (name, ...r) => sysRec(p25System, 3, name, ...r);
  const ent = (sys, rx, tx, ctl = 1, cls = 0) => Uint8Array.from([sys, cls, 0xFF, ctl, 0, 0, ...u32(rx), ...u32(tx)]);
  function sysImage(entries) { const img = blank(); img.bytes.set(encodeArea(entries), KV_ADDR); return img; }
  function standIn() {
    const img = blank();
    setChan(img, 1, { name: "T3CH", rxHz: 440000000, txHz: 445000000, mode: "dmr", rxOnly: true });
    setChan(img, 2, { name: "P25CH", rxHz: 441000000, txHz: 441000000, mode: "dmr", rxOnly: true });
    setChan(img, 3, { name: "OWNT3", rxHz: 442000000, txHz: 443000000 });
    setChan(img, 4, { name: "NOSYS", rxHz: 444000000, txHz: 444000000, mode: "dmr", rxOnly: true });
    img.bytes.set(encodeArea([
      { key: 0x0100, value: t3rec("SYS0") }, { key: 0x0101, value: p25rec("SYS1") },
      { key: 0x0200, value: ent(0, 450000000, 0, 0) }, { key: 0x0201, value: ent(0, 451000000, 456000000) },
      { key: 0x0202, value: ent(1, 462000000, 0) },
      { key: 0x0400, value: mkTag(1, "T3CH", 1, [], 0) }, { key: 0x0401, value: mkTag(3, "P25CH", 1, [0], 1) },
      { key: 0x0402, value: mkTag(1, "OWNT3", 3, [], 0) }, { key: 0x0403, value: mkTag(1, "NOSYS", 1, [], 0xFF) },
    ]), KV_ADDR);
    return img;
  }
  scenario("standin_unedited", standIn());
  scenario("standin_edit", standIn(), (m) => { chan(m, 1).rxHz = 100000000; chan(m, 1).txHz = 100000000; chan(m, 2).rxHz = 99000000; });
  scenario("sys_entry_gap", sysImage([
    { key: 0x0100, value: t3rec("SYS0") }, { key: 0x0101, value: p25rec("SYS1") },
    { key: 0x0205, value: ent(1, 462000000, 467000000) }, { key: 0x0203, value: ent(0, 451000000, 456000000) },
    { key: 0x0201, value: ent(7, 1, 2) }, { key: 0x0210, value: Uint8Array.of(0, 0, 0) }, { key: 0x0211, value: Uint8Array.of(1, 0, 0) }]));
  scenario("sys_entry_canon", sysImage([
    { key: 0x0200, value: ent(0, 451000000, 456000000) }, { key: 0x0100, value: t3rec("SYS0") }]));
  scenario("sys_idlen", sysImage([{ key: 0x0100, value: t3rec("SYS0", 0, 0, 2) }, { key: 0x0101, value: p25rec("SYS1", 0, 0, 9) }]));
  scenario("sys_fbcheck", sysImage([{ key: 0x0100, value: t3rec("SYS0", 0, 0x1234) }]));
  { // a system fallback whose channel is in the model, then removed
    const mk = () => { const img = blank(); setChan(img, 1, { name: "FBCH" }); setChan(img, 2, { name: "OTHER" });
      img.bytes.set(encodeArea([{ key: 0x0100, value: t3rec("SYS0", 1, nameCheck("FBCH")) }, { key: 0x0101, value: p25rec("SYS1", 2, 0x4242) }]), KV_ADDR); return img; };
    scenario("sys_fallback_unedited", mk());
    scenario("sys_fallback_renamed", mk(), (m) => { chan(m, 1).name = "FBCH2"; });
  }
  // extras
  scenario("rxlist_deleted", S, (m) => { m.rxLists = m.rxLists.filter((l) => l.number !== 1); });
  scenario("number_zero_lowest_free", S, (m) => {
    m.contacts.push(newContact({ name: "NEWC", id: 5 }));
    m.channels.push({ ...chan(m, 1), number: null, name: "CLONE" });
    m.rxLists.push({ number: null, name: "NEWL", contacts: [m.contacts[0]] });
  });
  scenario("fallback_target_removed", S, (m) => { remove(m, "channels", [chan(m, 1)]); });
  scenario("unknown_kind_baseown", (() => { const img = blank(); setChan(img, 1, { name: "PLAIN", rxHz: 145000000, txHz: 145000000 });
    img.bytes.set(encodeArea([{ key: 0x0400, value: mkTag(0x42, "PLAIN", 0x03, [7, 8]) }]), KV_ADDR); return img; })());
  function banks() { const img = blank(); for (const n of [129, 257, 385, 513, 641, 769, 897, 1024]) setChan(img, n, { name: "CH" + n, rxHz: 145000000 + n * 5000, txHz: 145000000 + n * 5000 }); return img; }
  scenario("banks_unedited", banks());
  scenario("banks_edit", banks(), (m) => { chan(m, 1024).name = "LAST"; chan(m, 385).rxHz = 146000000; m.channels = m.channels.filter((c) => c.number !== 641); });

  // ---- stage 3b Task 6: kinds, removal and renumbering, through the web app's own API ----
  const sysN = (m, n) => m.systems.find((x) => x.number === n);
  scenario("kind_set_plain", S, (m) => { setKind(m, chan(m, 5), 4); });
  scenario("kind_set_then_clear", S, (m) => { setKind(m, chan(m, 5), 4); setKind(m, chan(m, 5), 0); });
  scenario("kind_clear_fm", S, (m) => { setKind(m, chan(m, 3), 0, "fm"); });
  scenario("kind_switch", S, (m) => { setKind(m, chan(m, 3), 6); });
  scenario("kind_from_unknown", S, (m) => { setKind(m, chan(m, 7), 4); });
  function kinds() { // the stand-in image (T3 system 1, P25 system 2, each with a control channel) and two plain channels
    const img = standIn();
    setChan(img, 5, { name: "PLAINFM", rxHz: 145000000, txHz: 145600000 });
    setChan(img, 6, { name: "RXONLY", rxHz: 145100000, txHz: 145100000, rxOnly: true });
    return img;
  }
  for (let k = 1; k <= 9; k++) scenario(`kind_each_${k}`, kinds(), (m) => { setKind(m, chan(m, 5), k); });
  scenario("kind_set_rxonly", kinds(), (m) => { setKind(m, chan(m, 6), 4); });
  scenario("kind_clear_t3", kinds(), (m) => { setKind(m, chan(m, 1), 0); });
  scenario("params_p25t_keyed", kinds(), (m) => { chan(m, 2).params.aes = true; });
  scenario("remove_contact_used", S, (m) => { remove(m, "contacts", [m.contacts.find((c) => c.number === 1)]); });
  scenario("remove_rxlist", S, (m) => { remove(m, "rxLists", [m.rxLists.find((l) => l.number === 1)]); });
  scenario("remove_system", kinds(), (m) => { remove(m, "systems", [sysN(m, 1)]); });
  { const mk = () => { const img = blank(); setChan(img, 1, { name: "FBCH" }); setChan(img, 2, { name: "OTHER" });
      img.bytes.set(encodeArea([{ key: 0x0100, value: t3rec("SYS0", 1, nameCheck("FBCH")) }, { key: 0x0101, value: p25rec("SYS1", 2, 0x4242) }]), KV_ADDR); return img; };
    scenario("sys_fallback_target_removed", mk(), (m) => { remove(m, "channels", [chan(m, 1)]); });
    scenario("renumber_sys_fallback", mk(), (m) => { chan(m, 1).number = 5; });
  }
  scenario("remove_aprs", (() => {
    const img = blank();
    setChan(img, 1, { name: "APRSCH", rxHz: 144390000, txHz: 144390000, aprs: 1 });
    setChan(img, 2, { name: "OTHERAP", rxHz: 144800000, txHz: 144800000, aprs: 2 });
    const a = (n, name) => encodeAprs({ name, ssid: 9, lat: 0, lon: 0, path1: "WIDE1-1", path2: "", symTable: "/", symCode: ">",
      comment: "FAKE", txHz: 144390000, baud300: false, useFixed: false, qsy: false, silent: false, ambiguity: 0 },
      img.bytes.subarray(APRS_BASE + (n - 1) * APRS_SIZE, APRS_BASE + n * APRS_SIZE));
    a(1, "APRS1"); a(2, "APRS2");
    return img;
  })(), (m) => { remove(m, "aprs", [m.aprs.find((x) => x.number === 1)]); });
  scenario("renumber_fallback_target", S, (m) => { chan(m, 1).number = 12; });
  scenario("renumber_tagged", S, (m) => { chan(m, 4).number = 14; });
  scenario("renumber_lucz", (() => {
    const img = blank(), b = img.bytes;
    setChan(img, 1, { name: "L1" }); setChan(img, 2, { name: "L2" }); setChan(img, 3, { name: "L3" });
    encodeZone({ name: "Z1", channels: [1, 2, 3] }, b.subarray(ZONE_DATA, ZONE_DATA + ZONE_RECORD));
    b[ZONE_BITMAP] |= 1;
    b.set([0x4C, 0x55, 0x43, 0x5A], LUCZ);
    b[LUCZ + 4] = 1; b[LUCZ + 72] = 1; b[LUCZ + 73] = 0;
    return img;
  })(), (m) => { chan(m, 2).number = 9; });
  scenario("renumber_contact", S, (m) => { m.contacts.find((c) => c.number === 1).number = 9; });
  scenario("renumber_rxlist", S, (m) => { m.rxLists.find((l) => l.number === 1).number = 5; });
  scenario("renumber_system", kinds(), (m) => { sysN(m, 1).number = 7; });
  scenario("swap_channels", S, (m) => { const a = chan(m, 1), c = chan(m, 2); [a.number, c.number] = [c.number, a.number]; });
  function vfos() { // the settled rich image with both VFOs referring to contacts and rx lists
    const img = new CodeplugImage(settled.slice()), b = img.bytes;
    const v = (i, f) => {
      const r = b.subarray(VFO[i], VFO[i] + CH_SIZE);
      r.set(blankChannel());
      encodeChannel({ name: "", rxHz: 438100000, txHz: 431500000, mode: "dmr", power: 0, tot: 0, rxTone: "", txTone: "", bw: 12.5,
        rxOnly: false, allSkip: false, zoneSkip: false, vox: false, squelch: 0, colorCode: 1, timeslot: 1, contact: 0, rxList: 0, aprs: 0,
        dmrId: 0, noBeep: false, noEco: false, dmo: false, roam: false, aliasTs1: 0, aliasTs2: 0, useLocation: false, lat: 0, lon: 0,
        sfr: false, sfrA: 0, sfrB: 0, toneBurst: false, acceptBadCrc: false, ...f }, r);
      return r;
    };
    const a = v(0, { contact: 1, rxList: 1 });
    a[0x34] = 0xA6; a[0x35] = 0x5A; a[0x36] = 5;	// VFO offset / step bytes that look like a privacy marker
    v(1, { contact: 2, rxList: 3, mode: "fm", rxHz: 145500000, txHz: 145500000 });
    return img;
  }
  scenario("vfo_remove_contact", vfos(), (m) => { remove(m, "contacts", [m.contacts.find((c) => c.number === 1)]); });
  scenario("vfo_renumber_refs", vfos(), (m) => {
    m.contacts.find((c) => c.number === 1).number = 9;
    m.rxLists.find((l) => l.number === 1).number = 5;
    m.contacts.find((c) => c.number === 2).number = 3;
  });
  scenario("stale_tags", (() => {
    const img = blank();
    setChan(img, 1, { name: "KEEPME" }); setChan(img, 2, { name: "OLDNAME" });
    img.bytes.set(encodeArea([{ key: tagKey(1), value: mkTag(4, "OTHER", 1, [0x04, 0, 0]) }, { key: tagKey(2), value: mkTag(4, "OLDNAME", 1, [0x04, 0, 0]) }]), KV_ADDR);
    return img;
  })(), (m) => { chan(m, 2).name = "NEWNAME"; });
  scenario("renumber_tagged_fb_zone", (() => {
    const img = blank(), b = img.bytes;
    setChan(img, 1, { name: "NXFB", rxHz: 439100000, txHz: 439100000, mode: "dmr", rxOnly: true });
    setChan(img, 2, { name: "P25TFB", rxHz: 439200000, txHz: 439200000, mode: "dmr", rxOnly: true });
    setChan(img, 3, { name: "PLAIN3" });
    encodeZone({ name: "Z1", channels: [3, 1, 2] }, b.subarray(ZONE_DATA, ZONE_DATA + ZONE_RECORD));
    b[ZONE_BITMAP] |= 1;
    b.set(encodeArea([
      { key: tagKey(1), value: mkTag(4, "NXFB", 1, [0x04, 0, 0]) },
      { key: tagKey(2), value: mkTag(3, "P25TFB", 1, [0], 0xFF, { chan: 1, check: nameCheck("NXFB") }) },
    ]), KV_ADDR);
    return img;
  })(), (m) => { chan(m, 1).number = 20; });
  // the web app's encode changes the live model (numberAll, syncModes, zone slots, key slots): a session encodes, edits
  // on and encodes again. Each records the model after the last encode too.
  function sequence(name, img, steps) {
    if (!(name in EDITS)) throw new Error("no description for " + name);
    const inp = img.bytes.slice();
    const m = decode(img);
    let o = null;
    for (const step of steps) { step(m); o = encode(m).bytes; }
    out.push({ name, edit: EDITS[name], input: runs(B, inp), expect_patch: runs(inp, o), model_after: normalize(m, o) });
  }
  sequence("encode_syncs_standin", kinds(), [
    (m) => { chan(m, 1).rxHz = 145500000; chan(m, 1).txHz = 145500000; },
    (m) => { setKind(m, chan(m, 1), 0); },
  ]);
  sequence("encode_numbers_model", S, [
    (m) => { chan(m, 130).number = null; },
    (m) => { chan(m, 8).name = "EIGHT"; },
  ]);
  sequence("encode_slots_model", rich(), [
    (m) => { m.keyring.push({ slot: null, alg: 0x25, id: 20, flags: 0, key: "3CC3".repeat(16) }); },
    (m) => { m.zones[1].name = "ZB2"; },
  ]);
  scenario("assign_blank_number", S, (m) => { chan(m, 130).number = null; assignNumbers(m.channels, LIMITS.channels); });
  scenario("assign_blank_tagged", S, (m) => { chan(m, 10).number = null; assignNumbers(m.channels, LIMITS.channels); });

  if (out.length !== Object.keys(EDITS).length) throw new Error("scenario count differs from EDITS");
  writeFileSync(join(outDir, "model-cases.json"), JSON.stringify({ webapp_commit: commit, cases: out }, null, 1) + "\n");
  return out;
}
