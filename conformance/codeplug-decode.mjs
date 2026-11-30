// Decode one local codeplug image with the web app's own modules: decoded.json (the same normalize() as corpus.json,
// plus the image's sha256 and kv_state, the settings area's condition spelled as the Rust AreaState serde),
// encoded.bin (the web app's encode(decode(image))), redacted.bin (withoutSecrets of the image), redacted-encoded.bin
// (withoutSecrets of encoded.bin), validate.json (the web app's validate of the model, no messages) and the four CSVs
// of exportAll. Prints counts only, never contents.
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
const { decode, encode, validate } = await load("codeplug/model.js");
const { decodeArea } = await load("codeplug/kv.js");
const { exportAll } = await load("codeplug/csv.js");
const { withoutSecrets } = await load("codeplug/channelmodes.js");
const normalize = await loadNormalize(load);

const bytes = new Uint8Array(readFileSync(imagePath));
if (bytes.length !== CODEPLUG_SPAN) {
	console.error(`image is ${bytes.length} bytes, expected ${CODEPLUG_SPAN}`);
	process.exit(1);
}
const m = decode(new CodeplugImage(bytes.slice()));
const kvState = decodeArea(bytes).state;
if (!["valid", "empty", "bad", "newer"].includes(kvState)) throw new Error("unexpected settings area state");
const json = { corpus_sha256: createHash("sha256").update(bytes).digest("hex"), kv_state: kvState, codeplug: normalize(m, bytes) };
// validate.json: the web app's validate() of the live model with the options the editor passes for a DM-32 with no
// radio connected, items normalised as validate-cases.mjs does (the record's number, a zone's slot, and its index)
const problems = validate(m, { bands: null, features: null }).map((p) => ({
	level: p.level, table: p.table, item: p.item == null ? null : (p.table === "zones" ? p.item.slot ?? null : p.item.number || null),
	field: p.field, code: p.code, params: p.params, item_index: p.item == null ? null : m[p.table].indexOf(p.item),
}));
writeFileSync(join(outDir, "validate.json"), JSON.stringify(problems, null, 1) + "\n");
const encoded = encode(decode(new CodeplugImage(bytes.slice()))).bytes;
writeFileSync(join(outDir, "encoded.bin"), encoded);
const redacted = bytes.slice(), redactedEncoded = encoded.slice();
withoutSecrets(redacted);
withoutSecrets(redactedEncoded);
writeFileSync(join(outDir, "redacted.bin"), redacted);
writeFileSync(join(outDir, "redacted-encoded.bin"), redactedEncoded);
writeFileSync(join(outDir, "decoded.json"), JSON.stringify(json, null, 1) + "\n");
const names = ["contacts.csv", "rx-group-lists.csv", "zones.csv", "channels.csv"];
for (const f of exportAll(m).filter((f) => names.includes(f.name))) writeFileSync(join(outDir, f.name), f.data);
const c = json.codeplug;
console.log(`decoded: ${c.channels.length} channels, ${c.zones.length} zones, ${c.contacts.length} contacts, ${c.rx_lists.length} rx lists, ${problems.length} problems (${problems.filter((p) => p.level === "error").length} errors)`);
