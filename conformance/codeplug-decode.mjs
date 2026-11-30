// Decode one local codeplug image with the web app's own modules: decoded.json (the same normalize() as corpus.json,
// plus the image's sha256) and the four CSVs of exportAll. Prints counts only, never contents.
// usage: node codeplug-decode.mjs <static/js dir, ?v= stripped> <image> <out dir>
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { join } from "node:path";
import { loadNormalize } from "./codeplug.mjs";

const [jsDir, imagePath, outDir] = process.argv.slice(2);
if (!jsDir || !imagePath || !outDir) {
	console.error("usage: node codeplug-decode.mjs <js dir> <image> <out dir>");
	process.exit(2);
}
const load = (p) => import(pathToFileURL(join(jsDir, p)).href);
const { CodeplugImage, CODEPLUG_SPAN } = await load("codeplug/image.js");
const { decode } = await load("codeplug/model.js");
const { exportAll } = await load("codeplug/csv.js");
const normalize = await loadNormalize(load);

const bytes = new Uint8Array(readFileSync(imagePath));
if (bytes.length !== CODEPLUG_SPAN) {
	console.error(`image is ${bytes.length} bytes, expected ${CODEPLUG_SPAN}`);
	process.exit(1);
}
const m = decode(new CodeplugImage(bytes.slice()));
const json = { corpus_sha256: createHash("sha256").update(bytes).digest("hex"), codeplug: normalize(m, bytes) };
writeFileSync(join(outDir, "decoded.json"), JSON.stringify(json, null, 1) + "\n");
const names = ["contacts.csv", "rx-group-lists.csv", "zones.csv", "channels.csv"];
for (const f of exportAll(m).filter((f) => names.includes(f.name))) writeFileSync(join(outDir, f.name), f.data);
const c = json.codeplug;
console.log(`decoded: ${c.channels.length} channels, ${c.zones.length} zones, ${c.contacts.length} contacts, ${c.rx_lists.length} rx lists`);
