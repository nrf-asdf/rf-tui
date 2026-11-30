// The CSV conformance cases (stage 3b Task 8), run through the web app's own csv.js (called by regen.mjs).
//
// codeplug/csv-values.json: JS `Number(s)` on strings a CSV cell may hold (csv.js's asInt, asNum, asId and the
// RAN / DG-ID columns all go through it), each result spelled as JSON can carry it; `parse()` and `detect()` on
// texts that exercise the RFC 4180 reader and the header map.
//
// codeplug/csv-import-cases.json: each case is a base image (blank, corpus or modes-corpus), the CSV files given to
// the web app's importTable (one file, its table named or detected) or importAll (several), and what came back:
// the result (added, updated, removed, problems with row, column, code, params and the `skipped` flag, unknown
// headers), the web app's validate() of the model after the import (normalised as validate-cases.mjs does), the
// bytes its encode then writes (a patch over the base), and the sha256 of each file exportAll writes for the image
// read back (the full text too for some cases). Rust replays each on its own model (tests/csv_import.rs).
//
// Deterministic: no clock, no randomness. Every name, number and key below is invented.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const hex = (u) => [...u].map((x) => x.toString(16).padStart(2, "0")).join("");
const sha = (s) => createHash("sha256").update(s).digest("hex");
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

// Number(s) as JSON: a finite number, or one of "NaN", "Infinity", "-Infinity", "-0"
const spell = (n) => (Number.isNaN(n) ? "NaN" : n === Infinity ? "Infinity" : n === -Infinity ? "-Infinity" : Object.is(n, -0) ? "-0" : n);

const NUMBER_STRINGS = [
  "", " ", "\t", "0", "-0", "+0", "00", "007", "1", "-1", "+1", " 5 ", "\t5\n", " 5 ", "﻿5", " 5 ",
  "　5", "\u00855", "1.5", "1.", ".5", ".", "-.5", "+.5", "1e1", "1E1", "1e+1", "1e-1", "1e", "e1", "1e1.5", "1.5e2",
  "0x10", "0X1f", "0xg", "0x", "-0x10", "+0x10", "0o17", "0O8", "0b101", "0B2", "0b", "Infinity", "-Infinity", "+Infinity",
  "infinity", "inf", "NaN", "nan", "1_000", "1,5", "1 5", "12abc", "abc", "0.1", "123456789012345678901234567890",
  "0xFFFFFFFFFFFFFFFFFFFF", "1e400", "-1e400", "4.9e-324", "1e-400", "16777215", "16777216", "3825", "3826", "-5", "255",
  "256", "63", "64", "127", "128", "2.0", "2.5", "１", "٣", "0.30000000000000004", "9007199254740993",
];

const PARSE_TEXTS = [
  "a,b,c\r\n1,2,3\r\n", "﻿a;b\n1;2", "a\tb\n1\t2\n", "\"x,y\";z\n1;2", "a,b\n\n\n1,2\n\n", "a\n\"\"\n", "a,b\n,\n",
  "a,\"b\"\"c\",\"d\ne\"\r\n", "a\"b,c\n", "\"ab\"cd\"e\",f\n", "\"\"\"\",x\n", "a,b\r1,2\r", "a,b", "\"unterminated,x\n1,2",
  "  ,  \n x , y \n", "﻿﻿a,b\n", "", "\n\n", ";a,b\n", "\"a;b\",c;d\n", "a b,c\n",
];

const DETECT_TEXTS = [
  "Number,Name,ID,Call Type,Timeslot", "Name,Channels", "Name", "Name,Code", "Name,Contacts", "Name,RX Frequency",
  "Name,Type,TG", "Contact Name;DMR ID", "Name,Members", "Zone,Channel Members", "Foo,Bar", "", "Name,ID,Code",
  "name (the label),rx frequency [mhz]", "NAME,rx", "Name,RX,Channels", "Name,Contacts,Channels", "#,Name,DTMF",
  "Name,Name,ID", "Name,SSID,Path 1", "Channel,RX Freq,Type", "Name\t RX Frequency (MHz) ",
];

export async function writeCsvCases(load, outDir, commit) {
  const { parse, detect, importTable, importAll, exportAll, exportTable } = await load("codeplug/csv.js");
  const { CodeplugImage } = await load("codeplug/image.js");
  const { decode, encode, validate } = await load("codeplug/model.js");

  const values = {
    webapp_commit: commit,
    js_number: NUMBER_STRINGS.map((s) => ({ s, n: spell(Number(s)) })),
    parse: PARSE_TEXTS.map((text) => ({ text, rows: parse(text) })),
    detect: DETECT_TEXTS.map((text) => ({ text, table: detect(text) })),
  };
  writeFileSync(join(outDir, "csv-values.json"), JSON.stringify(values, null, 1) + "\n");

  // ---- bases ----
  const corpusImage = () => new CodeplugImage(readFileSync(join(outDir, "corpus.bin")));
  // the corpus with a zone member (#500) and an RX-list member (#900) that name no record, written by the web app's
  // own encode: decode keeps each as a number
  const danglingImage = () => {
    const m = decode(corpusImage());
    m.zones[0].channels.push(500);
    m.rxLists[0].contacts.push(900);
    return encode(m);
  };
  const imageOf = (base) => {
    if (base === "blank") return CodeplugImage.blank();
    if (base === "dangling") return danglingImage();
    return new CodeplugImage(readFileSync(join(outDir, `${base}.bin`)));
  };
  // what a case records as its base: a file the Rust test has, or a patch over the corpus
  const baseSpec = (base) => (base === "dangling" ? { from: "corpus", patch: runs(corpusImage().bytes, danglingImage().bytes) } : base);
  const exported = (base) => Object.fromEntries(exportAll(decode(imageOf(base))).map((f) => [f.name, f.data]));
  const CORPUS = exported("corpus"), MODES = exported("modes-corpus");
  const BOM = "﻿";
  // a file of the corpus export with each line passed through f (header first); null drops a line
  const edit = (text, f) => text.replace(/^﻿/, "").split("\r\n").filter((l) => l !== "").map(f).filter((l) => l != null).join("\r\n") + "\r\n";
  const csvRow = (cells) => cells.map((v) => (/[",\r\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v)).join(",");
  // set some cells of the corpus channels export, by channel number and header name
  const chanCells = (text, changes) => {
    const rows = parse(text);
    const head = rows[0];
    for (const [n, cells] of Object.entries(changes)) {
      const row = rows.find((r) => r[0] === n);
      for (const [h, v] of Object.entries(cells)) row[head.indexOf(h)] = v;
    }
    return rows.map(csvRow).join("\r\n") + "\r\n";
  };

  const cases = [];
  // C(name, desc, base, files, { table, all, full }): files [[name, text]]; table: the table importTable is told
  // (undefined: detected); all: importAll; full: carry the full export text too
  const C = (name, desc, base, files, o = {}) => cases.push({ name, desc, base, files, ...o });

  // ---- round trips ----
  C("rt_corpus", "the corpus's own export, all six files, back into the corpus: no change", "corpus", Object.entries(CORPUS), { all: true });
  C("rt_modes_corpus", "the modes corpus's own export back into it: no change", "modes-corpus", Object.entries(MODES), { all: true });
  C("rt_corpus_reversed_and_junk", "the corpus export in reverse order, with a file of no table: imported in ORDER, the junk skipped", "corpus",
    [["notes.csv", "Foo,Bar\n1,2\n"], ...Object.entries(CORPUS).reverse()], { all: true });
  C("rt_corpus_into_blank", "the corpus export into a blank codeplug", "blank", Object.entries(CORPUS), { all: true, full: true });
  C("rt_modes_into_blank", "the modes corpus export into a blank codeplug (no systems: P25T and T3 link none)", "blank", Object.entries(MODES), { all: true, full: true });

  // ---- contacts ----
  C("contacts_edit", "contacts renamed, re-typed and re-slotted, one added, TG91 World dropped (channel 7 and list World lose it)", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n2,TG9 Renamed,9,Group,2\n3,Test Private,9990002,private,\n4,All Call,16777215,ALL,\n5,TG530 NZ,530,Group,\n6,TG5300,5300,Private,1\n,New One,1234,group,1\n"]], { full: true });
  C("contacts_bad_values", "bad and quirky values: IDs abc / 0 / 16777216 / 0x10 / 1e1, a bad call type, time slot 3, Number 2000 and 0x2", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n1,TG91 World,abc,Group,\n2,TG9 Local,0,Group,1\n3,Test Private,16777216,Private,\n0x2,TG530 NZ,0x10,Group,2\n2000,TG5300,1e1,Broadcast,3\n4,All Call,16777215,All,\n,Fresh Bad,12345678,Group,\n,Fresh Type,77,Bogus,\n"]]);
  C("contacts_blank_number", "TG9 Local (2) matched by name with a blank Number, then TG91 World (1) given 2: TG91 World takes 2, TG9 Local gets 1, every reference follows", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n,TG9 Local,9,Group,1\n2,TG91 World,91,Group,\n3,Test Private,9990002,Private,\n4,All Call,16777215,All,\n5,TG530 NZ,530,Group,2\n6,TG5300,5300,Group,\n"]], { full: true });
  C("contacts_duplicate_numbers", "TG91 World and TG9 Local both given 7 (no record holds it): the first keeps 7, the second gets the lowest free (1); references follow each", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n7,TG91 World,91,Group,\n7,TG9 Local,9,Group,1\n3,Test Private,9990002,Private,\n4,All Call,16777215,All,\n5,TG530 NZ,530,Group,2\n6,TG5300,5300,Group,\n"]], { full: true });
  C("contacts_number_match_wins", "a row whose Number another record holds takes that record (TG91 World's row with 3 becomes contact 3); the record it named is removed", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type,Timeslot\n3,TG91 World,91,Group,\n3,Test Private,9990002,Private,\n2,TG9 Local,9,Group,1\n4,All Call,16777215,All,\n5,TG530 NZ,530,Group,2\n6,TG5300,5300,Group,\n"]], { full: true });
  C("contacts_fresh_required", "new rows missing a name or with a bad ID are skipped; an existing row with a bad ID is not", "corpus",
    [["contacts.csv", "Number,Name,ID,Call Type\n1,TG91 World,x,Group\n,,55,Group\n,Has Bad Id,0,Group\n,  ,56,Group\n9,Ok New,57,Group\n"]]);
  C("contacts_semicolon_aliases", "a semicolon file with alias headers and decimal-comma locale", "corpus",
    [["Kontakte.csv", "﻿No;Contact Name;DMR ID;Type;TS\r\n1;TG91 World;91;Group;\r\n2;TG9 Local;9;Group;2\r\n7;Semi New;777;Private;0\r\n"]]);
  C("contacts_tab_no_bom", "a tab-separated file without a byte order mark, LF line ends", "corpus",
    [["contacts.tsv", "Number\tName\tID\tCall Type\tTimeslot\n1\tTG91 World\t92\tGroup\t\n2\tTG9 Local\t9\tGroup\t1\n"]]);
  C("contacts_quotes", "quoted fields with commas, doubled quotes and a line break, a stray quote, blank and whitespace rows, a lone \"\" row", "corpus",
    [["contacts.csv", "Number,Name,ID\r\n1,\"TG91, World\",91\r\n2,\"TG9 \"\"Local\"\"\",9\r\n\r\n   ,  ,  \r\n\"\"\r\n3,Test\"Private,9990002\r\n,\"Two\nLines\",42\r\n"]]);
  C("contacts_unknown_headers", "unknown headers, a header in parentheses only, a blank header and Name twice", "corpus",
    [["contacts.csv", "Number,Name,ID,Foo,(ignored),,Name,Bar (x)\n1,TG91 World,91,a,b,c,Second,d\n"]]);
  C("contacts_number_quirks", "Number cells that JS reads as numbers but do not match a record's String(number)", "corpus",
    [["contacts.csv", "Number,Name,ID\n 1 ,TG91 World,91\n2.0,TG9 Local,9\n1e0,Test Private,9990002\n+4,All Call,16777215\n"]]);

  // ---- rx lists ----
  C("rxlists_refs", "members by name, #n, a case-insensitive name, an unknown name and a dangling #n; empty parts skipped", "corpus",
    [["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net,TG9 Local||#5| tg5300 |Nobody|#99\n2,World,#1\n,New List,test private|ALL CALL\n"]]);
  C("rxlists_ambiguous", "contacts with a shared name (two exact, a case pair): exact and loose ambiguity, #n still works", "corpus",
    [["contacts.csv", "Number,Name,ID\n1,Dup,91\n2,Dup,9\n3,Case,9990002\n4,CASE,16777215\n5,TG530 NZ,530\n6,TG5300,5300\n"],
     ["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net,Dup|dup|case|Case|#2\n2,World,TG530 NZ\n"]], { all: true });
  C("rxlists_too_many", "a list of 33 members: the 33rd is dropped with too_many", "corpus",
    [["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net," + Array.from({ length: 33 }, (_, i) => "#" + ((i % 6) + 1)).join("|") + "\n"]]);
  C("rxlists_removed", "list World dropped: channel 7 loses its RX group list", "corpus",
    [["rx-group-lists.csv", "Number,Name,Contacts\n1,Local Net,TG9 Local\n"]]);

  // ---- DTMF ----
  C("dtmf_add", "DTMF contacts added: a lower-case code made upper, a blank Number, a bad code, a 17-digit code, a new row with no code", "corpus",
    [["dtmf-contacts.csv", "Number,Name,Code\n1,Home,123#\n,Office,abcd*0\n5,Bad,12E\n6,Long,12345678901234567\n,NoCode,\n3,Third,9\n"]], { full: true });
  C("dtmf_too_many", "64 DTMF contacts: too_many, and the 64th gets no number", "corpus",
    [["dtmf-contacts.csv", "Name,Code\n" + Array.from({ length: 64 }, (_, i) => `D${i + 1},${i % 10}`).join("\n") + "\n"]]);
  C("dtmf_null_number", "64 DTMF contacts (the 64th gets no number), then a file whose row Number reads \"null\": JS String(null) matches it", "corpus",
    [["a.csv", "Name,Code\n" + Array.from({ length: 64 }, (_, i) => `D${i + 1},${i % 10}`).join("\n") + "\n"],
     ["b.csv", "Number,Name,Code\nnull,Renamed,7\n1,D1,1\n"]], { all: true });
  C("dtmf_aliases_then_remove", "DTMF by alias headers, then a second file that keeps one", "corpus",
    [["a.csv", "#;Name;DTMF Code\n1;Alpha;1\n2;Beta;2\n"], ["b.csv", "Name,Number String\nBeta,22\n"]], { all: true });

  // ---- APRS ----
  C("aprs_edit", "APRS One edited in every column; APRS Old (the 0x4152 layout) touched and so upgraded", "corpus",
    [["aprs.csv", CORPUS["aprs.csv"].replace(/^﻿/, "").replace("1,APRS One,7,WIDE1-1,,/,>,fake,144.390,No,No,,,No,No,0", "1,APRS Uno,9,wide2-2,RELAY,\\,k,new comment,144.800,Yes,Yes,\"-41,2865\",174.7762,Yes,Yes,3").replace("4,APRS Old,7,WIDE1-1,,/,>,fake,144.390,Yes,No,,,No,No,2", "4,APRS Old,7,WIDE1-1,,/,>,fake,144.390,Yes,No,,,No,No,1")]], { full: true });
  C("aprs_bad", "bad APRS values: paths, symbols, SSID 16, latitude 91, ambiguity 5, a long name and comment", "corpus",
    [["aprs.csv", "Number,Name,SSID,Path 1,Path 2,Symbol Table,Symbol,Comment,Latitude,Longitude,Ambiguity,TX Frequency (MHz)\n1,APRS One,16,WIDE1-16,TOOLONGCALL,ab,é,ok,91,1,5,x\n3,APRS Thr,0,-1,A-,/,>,123456789012345678901234,0,-181,0,\n,TooLongName,0,,,,,,,,,\n"]]);
  C("aprs_dangling_alias", "a new configuration with no number takes 2, the number channel 28's dangling reference holds (JS writes it as 2)", "corpus",
    [["aprs.csv", CORPUS["aprs.csv"].replace(/^﻿/, "") + ",APRS New,1,,,,,,,,,,,,,\n"]], { full: true });
  C("aprs_removed", "APRS One dropped: channel 1 loses it; APRS Thr renumbered to 2 (channel 27 follows; 28 still names 2)", "corpus",
    [["aprs.csv", "Number,Name\n2,APRS Thr\n4,APRS Old\n"]], { full: true });

  // ---- channels ----
  const CH = CORPUS["channels.csv"];
  C("channels_plain_values", "plain-channel values: comma frequencies, Hz, power words and numbers, a 20 s timeout, bandwidth, tones, time slot words, flags, location", "corpus",
    [["channels.csv", chanCells(CH, {
      1: { "RX Frequency (MHz)": "146,52", "TX Frequency (MHz)": "146520000", Power: "High", "Timeout (s)": "20", "Bandwidth (kHz)": "25 kHz", "RX Tone": "88,5", "TX Tone": "D23" },
      2: { Power: "middle", "Timeout (s)": "3825", "Bandwidth (kHz)": "12,5", "RX Tone": "023i", "TX Tone": "none", Squelch: "22", "Color Code": "", Timeslot: "Slot 2" },
      3: { Power: "7", "RX Tone": "-", "TX Tone": "67", "Talker Alias TS1": "3", Latitude: "-45.1234", Longitude: "170,5", "Use Location": "y", SFR: "on", "SFR A": "255", "SFR B": "64" },
      4: { "All Skip": "TRUE", "Zone Skip": "x", VOX: "1", "Tone Burst": "Yes", "No Beep": "off", "No Eco": "", DMO: "n", Roaming: "false", "DMR ID": "123", Timeslot: "slot1" },
    })]], { full: true });
  C("channels_bad_values", "bad channel values on existing rows (kept) and new rows (skipped when the value is required)", "corpus",
    [["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX Frequency (MHz),Power,Timeout (s),Bandwidth (kHz),RX Tone,TX Tone,Squelch,Color Code,Timeslot,DMR ID,All Skip,Latitude,SFR A\n"
      + "1,Simplex 1,FM,1000.5,abc,11,3826,20,D8N,29.9,23,16,3,0x1000000,maybe,90.5,256\n"
      + ",Fresh Bad RX,FM,abc,146.5,,,,,,,,,,,,\n"
      + ",Fresh Bad TX,FM,146.5,abc,Max,15,25,100.0,D777I,0,0,2,16777215,yes,-90,0\n"
      + ",Fresh Bad Mode,Smoke,146.5,146.5,,,,,,,,,,,,\n"
      + "2,CTCSS Rpt,Smoke,147.000,147.600,Default,0,12.5,88.5,88.5,0,1,1,,No,,0\n"
      + ",Zero Hz,FM,0,0,,,,,,,,,,,,\n"
      + ",Giga,FM,1000000000,999999990,,,,,,,,,,,,\n"]]);
  C("channels_modes", "Mode set on plain channels and cleared on kinds: every kind word, NXDN rates and scrambler words, Analog/Digital", "corpus",
    [["channels.csv", "Number,Name,Mode,RX Frequency (MHz)\n1,Simplex 1,NXDN 4800,146.520\n2,CTCSS Rpt,c4fm,147.000\n3,DCS Normal,P25,147.025\n4,DCS Inverted,P25T,147.050\n5,Wide 25k,T3,146.550\n6,RX Only,AM,162.550\n7,DMR TS1,M17,438.100\n8,DMR TS2,d-star,438.200\n9,Café 1,nxdn 4800 scrambler,145.600\n10,SIXTEENCHARNAME!,NXDN-S,145.700\n11,Pos Skip,nxdn96,145.800\n20,NXDN Live,FM,440.000\n21,YSF New,Digital,440.100\n22,AM Live,analog,125.000\n23,NXDN Scr RX,NXDN 9600,440.200\n24,NXDN Scr TX,DMR,440.300\n25,YSF Tx,System Fusion,440.400\n26,YSF Rx,YSF,440.500\n30,Unknown Kind 12,FM,440.600\n,New Fusion,fusion,439.000\n"]], { full: true });
  C("channels_mode_columns", "each kind's columns: RANs (a blank TX RAN follows RX), M17 CAN/destination, YSF DT/deviation/DG-IDs (TX DG-ID before RX DG-ID in the file)/destination, D-STAR calls, scrambler key and TX, T3 CRC; and each on a channel of another kind", "corpus",
    [["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX DG-ID,RX RAN,TX RAN,M17 CAN,M17 Destination,YSF DT,Deviation,RX DG-ID,Destination,D-STAR URCALL,D-STAR RPT1,D-STAR RPT2,NXDN Scrambler Key ID,NXDN Scrambler TX,Accept Invalid CRC\n"
      + "20,NXDN Live,,440.000,,9,,,,,,,,,,,,,\n"
      + "23,NXDN Scr RX,,440.200,,63,64,,,,,,,,,,12,Yes,\n"
      + "24,NXDN Scr TX,,440.300,,0,,,,,,,,,,,64,maybe,\n"
      + "25,YSF Tx,,440.400,,,,,,data,Wide,5,n0call,,,,,,\n"
      + "26,YSF Rx,,440.500,7,,,,,VW,narrow,128,ABCDEFGHIJK,,,,,,\n"
      + "1,Simplex 1,M17,146.520,,,,15, ab/1.- ,,,,,,,,,,\n"
      + "2,CTCSS Rpt,M17,147.000,,,,16,AB%,,,,,,,,,,\n"
      + "3,DCS Normal,D-STAR,147.025,,,,,,,,,,cqcqcq,N0CALL B,n0call g,,,\n"
      + "4,DCS Inverted,D-STAR,147.050,,,,,,,,,,TOOLONGUR,N0CALL,X,,,\n"
      + "5,Wide 25k,T3,146.550,,,,,,,,,,,,,,,yes\n"
      + "6,RX Only,FM,162.550,1,1,2,3,X,DN,Wide,4,DEST,UR,R1,R2,5,Yes,No\n"]], { full: true });
  C("channels_rx_only", "RX Only on kinds whose column is the tag TX flag (blank keeps it), on kinds whose record holds it, and on plain channels", "corpus",
    [["channels.csv", "Number,Name,RX Frequency (MHz),RX Only,NXDN Scrambler TX\n20,NXDN Live,440.000,No,\n23,NXDN Scr RX,440.200,No,\n24,NXDN Scr TX,440.300,,No\n25,YSF Tx,440.400,Yes,\n26,YSF Rx,440.500,,\n22,AM Live,125.000,No,\n6,RX Only,162.550,No,\n1,Simplex 1,146.520,Yes,\n"]], { full: true });
  C("channels_order_of_columns", "the Mode column last and Scrambler TX before RX Only: Mode is read first, Scrambler TX last", "corpus",
    [["channels.csv", "Name,NXDN Scrambler TX,RX Only,RX RAN,RX Frequency (MHz),Mode\nSimplex 1,Yes,Yes,5,146.520,NXDN Scrambler\nCTCSS Rpt,,No,6,147.000,NXDN 9600\n"]], { full: true });
  C("channels_refs", "TX Contact, RX Group List and APRS by name, #n, a loose name, an unknown name, 0 / none / -, and #2 for the empty APRS slot", "corpus",
    [["channels.csv", "Number,Name,RX Frequency (MHz),TX Contact,RX Group List,APRS\n1,Simplex 1,146.520,tg91 world,#2,#2\n7,DMR TS1,438.100,Nobody,none,APRS Thr\n8,DMR TS2,438.200,#3,local net,-\n27,APRS Slot 3,144.800,0,Nowhere,aprs old\n28,APRS Empty 2,144.810,#4,0,#3\n"]], { full: true });
  C("channels_refs_ambiguous", "references to names two records share, exactly and loosely, in one importAll", "corpus",
    [["contacts.csv", "Number,Name,ID\n1,Same,91\n2,Same,9\n3,Mixed,9990002\n4,mixed,16777215\n"],
     ["channels.csv", "Number,Name,RX Frequency (MHz),TX Contact\n7,DMR TS1,438.100,Same\n8,DMR TS2,438.200,MIXED\n1,Simplex 1,146.520,#2\n"]], { all: true });
  C("channels_low_fm", "low-band FM: plain channels at 66, 70, 88 MHz become FM receive-only with TX = RX; 88.00001 and a YSF channel at 70 do not", "corpus",
    [["channels.csv", "Number,Name,Mode,RX Frequency (MHz),TX Frequency (MHz),RX Only\n1,Simplex 1,FM,66,146.520,No\n7,DMR TS1,DMR,70.0125,431.500,No\n2,CTCSS Rpt,FM,88.000,147.600,No\n3,DCS Normal,FM,88.00001,147.625,No\n25,YSF Tx,YSF,70,70,No\n,New Low,DMR,87.5,145,No\n"]], { full: true });
  C("channels_blank_number", "Bank One (200) matched by name with a blank Number: it takes 17, its zone membership follows", "corpus",
    [["channels.csv", edit(CH, (l) => (l.startsWith("200,Bank One,") ? l.replace(/^200,/, ",") : l))]], { full: true });
  C("channels_duplicate_numbers", "Simplex 1 (1) and CTCSS Rpt (2) both given 17, which no channel holds: Simplex 1 keeps 17, CTCSS Rpt gets 1; the zones follow each", "corpus",
    [["channels.csv", edit(CH, (l) => (l.startsWith("1,Simplex 1,") ? l.replace(/^1,/, "17,") : l.startsWith("2,CTCSS Rpt,") ? l.replace(/^2,/, "17,") : l))]], { full: true });
  C("channels_number_match_wins", "Simplex 1's row given 5 takes channel 5 (Wide 25k), whose own row then makes a new channel; Simplex 1 (1) is removed", "corpus",
    [["channels.csv", edit(CH, (l) => (l.startsWith("1,Simplex 1,") ? l.replace(/^1,/, "5,") : l.startsWith("2,CTCSS Rpt,") ? l.replace(/^2,/, "5,") : l.startsWith("5,Wide 25k,") ? l.replace(/^5,/, ",") : l))]], { full: true });
  C("channels_remove_takes_number", "DCS Normal (3) dropped; Simplex 1, CTCSS Rpt and DCS Inverted given no Number: they take 1, 2 and 3, so DCS Inverted takes the removed channel's number; the zones drop DCS Normal and keep DCS Inverted", "corpus",
    [["channels.csv", edit(CH, (l) => (l.startsWith("3,DCS Normal,") ? null : /^[124],(Simplex 1|CTCSS Rpt|DCS Inverted),/.test(l) ? l.replace(/^\d+,/, ",") : l))]], { full: true });
  C("channels_removed_fallbacks", "modes corpus: FB Analog and FB Second dropped, so the systems' fallbacks to them go", "modes-corpus",
    [["channels.csv", edit(MODES["channels.csv"], (l) => (/^[12],FB /.test(l) ? null : l))]], { full: true });
  C("channels_modes_corpus_renumber", "modes corpus: every channel renumbered +100 through the file; tags, fallbacks and systems follow", "modes-corpus",
    [["channels.csv", edit(MODES["channels.csv"], (l) => (/^\d+,/.test(l) ? l.replace(/^(\d+),/, (_, n) => `${Number(n) + 100},`) : l))]], { full: true });
  C("channels_not_a_table", "a channels file with no RX Frequency, its table named: not_a_table", "corpus",
    [["channels.csv", "Number,Name,Mode\n1,Simplex 1,FM\n"]], { table: "channels" });
  C("no_table", "headers no table knows: not_a_table", "corpus", [["x.csv", "Foo,Bar\n1,2\n"]]);
  C("name_only_is_aprs", "a file of names only is detected as APRS (its only required column), and replaces the configurations", "corpus",
    [["names.csv", "Name\nAlpha\nBeta\n"]]);
  C("type_alias_detect", "\"Type\" names both the contacts' Call Type and the channels' Mode; detect picks by score", "corpus",
    [["c.csv", "Name,Type,TG\nTG91 World,Private,91\n"], ["d.csv", "Name,RX,Type\nSimplex 1,146.52,DMR\n"]], { all: true });

  // ---- zones ----
  C("zones_refs", "zones by name and #n, unknown and loose names, a new zone of only bad members (empty), one zone dropped", "corpus",
    [["zones.csv", "Name,Channels\nLocal FM,simplex 1|#2|Nowhere|#999\nEverything,#200|Bank One|wide 25K\nBad Only,Nope|#0\n"]], { full: true });
  C("zones_too_many_members", "a zone of 81 members: too_many, 80 kept", "corpus",
    [["zones.csv", "Name,Channels\nBig," + Array.from({ length: 81 }, () => "#1").join("|") + "\n"]]);
  C("zones_too_many_zones", "69 zones: too_many for the table", "corpus",
    [["zones.csv", "Name,Channels\n" + Array.from({ length: 69 }, (_, i) => `Z${i + 1},#1`).join("\n") + "\n"]]);
  C("zones_after_channels", "channels renamed to share a name in the same importAll: a zone naming it is ambiguous", "corpus",
    [["zones.csv", "Name,Channels\nLocal FM,Twin|#2\n"], ["channels.csv", edit(CH, (l) => (l.startsWith("1,Simplex 1,") ? l.replace("Simplex 1", "Twin") : l.startsWith("3,DCS Normal,") ? l.replace("DCS Normal", "Twin") : l))]], { all: true });

  // ---- members that name no record (carry-over (a)): JS keeps them as numbers ----
  {
    const D = exported("dangling");
    const strip = (t) => t.replace(/^\ufeff/, "");
    const rowOf = (text, n) => strip(text).split("\r\n").find((l) => l.startsWith(n + ","));
    const ch500 = strip(D["channels.csv"]) + rowOf(D["channels.csv"], 1).replace(/^1,Simplex 1,/, "500,New500,") + "\r\n";
    const ct900 = strip(D["contacts.csv"]) + "900,New900,12345,Group,\r\n";
    C("dangling_member_takes_new_channel", "a zone member #500 that names no channel; a channel 500 is added: the member stays a number (written 500, exported #500)", "dangling",
      [["channels.csv", ch500]], { table: "channels", full: true });
    C("dangling_add_then_drop_one_import", "in one importAll, a channels file adds 500 and a second drops it: the zone keeps #500", "dangling",
      [["a.csv", ch500], ["b.csv", D["channels.csv"]]], { all: true, full: true });
    C("dangling_add_then_drop", "channel 500 added, then dropped by a second import: the zone keeps #500", "dangling",
      [["channels.csv", ch500]], { table: "channels", full: true, then: [{ files: [["channels.csv", D["channels.csv"]]], table: "channels" }] });
    C("dangling_add_then_renumber", "channel 500 added, then renumbered to 501: the zone member stays 500", "dangling",
      [["channels.csv", ch500]], { table: "channels", full: true, then: [{ files: [["channels.csv", ch500.replace("500,New500,", "501,New500,")]], table: "channels" }] });
    C("dangling_contact_add_then_remove", "contact 900 added, then dropped: the RX list keeps #900", "dangling",
      [["contacts.csv", ct900]], { table: "contacts", full: true, then: [{ files: [["contacts.csv", D["contacts.csv"]]], table: "contacts" }] });
    C("dangling_web_export_round_trip", "the image's own six-file export imported back: no change", "dangling",
      Object.entries(D), { all: true, full: true });
    C("dangling_web_export_plus_row", "the image's own export with channel 500 added", "dangling",
      Object.entries({ ...D, "channels.csv": ch500 }), { all: true, full: true });
  }

  // ---- the web app's own tests ----
  C("webtest_ysf_deviation_wide", "tests/ysf-deviation: DN, Wide, DG-ID 0/7 into a blank codeplug", "blank",
    [["channels.csv", "Name,Mode,RX Frequency,TX Frequency,YSF DT,Deviation,RX DG-ID,TX DG-ID\nFusion,YSF,435.000,435.000,DN,Wide,0,7\n"]], { table: "channels", full: true });
  C("webtest_ysf_deviation_narrow", "tests/ysf-deviation: DN, Narrow", "blank",
    [["channels.csv", "Name,Mode,RX Frequency,TX Frequency,YSF DT,Deviation,RX DG-ID,TX DG-ID\nFusion,YSF,435.000,435.000,DN,Narrow,0,7\n"]], { table: "channels", full: true });
  C("webtest_low_band_fm", "tests/low-band-fm: a low-band channel gets its TX placeholder", "blank",
    [["channels.csv", "Name,RX Frequency,Mode,Bandwidth\nLow band,66,FM,25\n"]], { table: "channels", full: true });
  C("webtest_nxdn_scrambler", "generator/nxdn-scrambler case 2: rate, RAN, key ID and tag TX with a receive-only stand-in", "blank",
    [["channels.csv", "NXDN Scrambler TX,NXDN Scrambler Key ID,Name,RX,RX Only,Mode,RX RAN,TX RAN\nYes,0,Scrambler,433,Yes,NXDN 4800 Scrambler,4,7\n"]], { table: "channels", full: true });
  for (const name of ["webtest_ysf_deviation_wide", "webtest_ysf_deviation_narrow", "webtest_nxdn_scrambler"]) {
    // and the round trip: the export of the image read back, into a blank codeplug
    const c = cases.find((x) => x.name === name);
    const m = decode(imageOf("blank"));
    importTable(m, c.files[0][1], "channels");
    const text = exportTable(decode(encode(m)), "channels");
    C(name + "_round", c.desc + ", exported from the image and imported again", "blank", [["channels.csv", text]], { table: "channels", full: true });
  }
  {
    // tests/fm-squelch: squelch 22 (open) survives export and import
    const { newChannel } = await load("codeplug/model.js");
    const m = decode(imageOf("blank"));
    m.channels.push(newChannel({ number: 1, name: "Local FM", rxHz: 146520000, txHz: 146520000, squelch: 22 }));
    C("webtest_fm_squelch", "tests/fm-squelch: an open squelch (22) exported and imported", "blank", [["channels.csv", exportTable(m, "channels")]], { table: "channels", full: true });
  }

  // ---- run them ----
  const out = [];
  for (const c of cases) {
    const m = decode(imageOf(c.base));
    const rec = { name: c.name, desc: c.desc, base: baseSpec(c.base), files: c.files.map(([name, text]) => ({ name, text })), all: !!c.all, table: c.table ?? null };
    try {
      if (c.all) rec.result = importAll(m, c.files.map(([name, text]) => ({ name, text })));
      else rec.result = importTable(m, c.files[0][1], c.table ?? undefined);
      // later imports into the same live model, as the editor does (no encode between)
      if (c.then) {
        rec.then = c.then.map((t) => ({
          files: t.files.map(([name, text]) => ({ name, text })), all: !!t.all, table: t.table ?? null,
          result: t.all ? importAll(m, t.files.map(([name, text]) => ({ name, text }))) : importTable(m, t.files[0][1], t.table ?? undefined),
        }));
      }
    } catch (e) {
      if (e.code !== "not_a_table") throw e;
      rec.error = e.code;
      out.push(rec);
      continue;
    }
    // the export of the model as the import left it (before encode numbers and syncs it)
    rec.model_export_sha256 = Object.fromEntries(exportAll(m).map((f) => [f.name, sha(f.data)]));
    rec.validate = validate(m, { bands: null, features: null }).map((p) => ({
      level: p.level, table: p.table, item: p.item == null ? null : (p.table === "zones" ? p.item.slot ?? null : p.item.number || null),
      field: p.field, code: p.code, params: p.params, item_index: p.item == null ? null : m[p.table].indexOf(p.item),
    }));
    let img = null;
    try { img = encode(m); } catch { /* the settings area is full: the web app writes nothing */ }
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
  writeFileSync(join(outDir, "csv-import-cases.json"), JSON.stringify({ webapp_commit: commit, cases: out }, null, 1) + "\n");
}
