// The CSV conformance cases (stage 3b Task 8), run through the web app's own csv.js (called by regen.mjs).
//
// codeplug/csv-values.json: JS `Number(s)` on strings a CSV cell may hold (csv.js's asInt, asNum, asId and the
// RAN / DG-ID columns all go through it), each result spelled as JSON can carry it.
//
// Deterministic: no clock, no randomness. Every name, number and key below is invented.
import { writeFileSync } from "node:fs";
import { join } from "node:path";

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

export async function writeCsvCases(load, outDir, commit) {
  const values = { webapp_commit: commit, js_number: NUMBER_STRINGS.map((s) => ({ s, n: spell(Number(s)) })) };
  writeFileSync(join(outDir, "csv-values.json"), JSON.stringify(values, null, 1) + "\n");
}
