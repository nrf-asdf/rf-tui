// Writes the upstream oracle's goldens from upstream RadioFoundry's own editor modules (site/static/js at the commit
// UPSTREAM.lock [radiofoundry_site] pins), under <out dir>:
//   corpus.bin, decode.json, csv-export/   the upstream corpus, its decoded model and exportAll (corpus.mjs)
//   encode-cases.json                      decode, edit through the model API, encode: the bytes written
//                                          (encode-cases.mjs)
//   validate-cases.json                    validate() and its English Problems-tab lines (validate-cases.mjs)
//   csv-import-cases.json                  csv.js import, detect and parse (csv-import-cases.mjs)
//   kvmerge-cases.json                     kv.js areaForWrite, the settings-area merge of a write (kvmerge-cases.mjs)
// usage: node regen.mjs <static/js dir> <en.json> <out dir> <pinned commit>
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { join } from "node:path";

const [jsDir, enJson, outDir, commit] = process.argv.slice(2);
if (!jsDir || !enJson || !outDir || !commit) {
	console.error("usage: node regen.mjs <js dir> <en.json> <out dir> <pinned commit>");
	process.exit(2);
}
const load = (p) => import(pathToFileURL(join(jsDir, p)).href);
const strings = JSON.parse(readFileSync(enJson, "utf8"));

const { writeCorpus } = await import("./corpus.mjs");
const { writeEncodeCases } = await import("./encode-cases.mjs");
const { writeValidateCases } = await import("./validate-cases.mjs");
const { writeCsvCases } = await import("./csv-import-cases.mjs");
const { writeKvMergeCases } = await import("./kvmerge-cases.mjs");
// the corpus first: the others read it back from outDir
await writeCorpus(load, outDir, commit);
await writeEncodeCases(load, outDir, commit);
await writeValidateCases(load, outDir, commit, strings);
await writeCsvCases(load, outDir, commit);
await writeKvMergeCases(load, outDir, commit);
