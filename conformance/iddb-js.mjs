// The web editor's DMR ID database code (site/static/js/codeplug/iddb.js, staged from the pinned firmware tree by
// iddb-js.sh) as an oracle. Reads a JSON list of {id, text} on stdin.
//   --clean    prints the list with each text through iddb.js `clean` (the text dm32_codeplug::iddb::clean gives)
//   --digest   prints {blocks_sha256, addresses} of `write(image, records, {format: "C", fresh: true})`: each page of
//              the database (database offset order, at its image address as 4 bytes LE, then 4096 bytes)
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";

const [jsDir, mode] = process.argv.slice(2);
const { write, clean, AREA1, AREA2, AREA1_SIZE } = await import(pathToFileURL(`${jsDir}/codeplug/iddb.js`).href);
const recs = JSON.parse(readFileSync(0, "utf8"));
if (mode === "--clean") {
	process.stdout.write(JSON.stringify(recs.map((r) => ({ id: r.id, text: clean(r.text) }))) + "\n");
} else if (mode === "--digest") {
	const image = {
		bytes: new Uint8Array(0x100000).fill(0xff),
		ensure(n) {
			if (n > this.bytes.length) {
				const b = new Uint8Array(n).fill(0xff);
				b.set(this.bytes);
				this.bytes = b;
			}
		},
	};
	write(image, recs, { format: "C", fresh: true });
	const b = image.bytes;
	const size = (b[AREA1 + 12] | (b[AREA1 + 13] << 8) | (b[AREA1 + 14] << 16) | (b[AREA1 + 15] << 24)) >>> 0;
	const h = createHash("sha256");
	const addresses = [];
	for (let o = 0; o < size; o += 4096) {
		const a = o < AREA1_SIZE ? AREA1 + o : AREA2 + o - AREA1_SIZE;
		const ab = Buffer.alloc(4);
		ab.writeUInt32LE(a);
		h.update(ab);
		h.update(b.subarray(a, a + 4096));
		addresses.push(a);
	}
	process.stdout.write(JSON.stringify({ blocks_sha256: h.digest("hex"), addresses }) + "\n");
} else {
	process.stderr.write("usage: iddb-js.mjs JS_DIR --clean|--digest < records.json\n");
	process.exit(2);
}
