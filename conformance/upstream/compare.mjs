// Compares two upstream-oracle golden trees (conformance/codeplug-upstream/ and a fresh regen.mjs output) the way the
// known-good job's behaviour check needs (spec 4.1 rule b): the same files, byte for byte, except in JSON:
//   - the top-level `upstream_commit` (the commit the goldens were made at) is ignored;
//   - a string under a `message` key is ignored when everything around it is equal: the problem's code (its key)
//     and its place in the list are compared as usual, so a message added, removed or moved is a difference and a
//     reworded one is not;
//   - `catalogue` (the English strings by key) is compared by its keys in order, not its wording.
// usage: node compare.mjs <committed dir> <fresh dir>
// Exits 0 when equal, 1 when not (the normalised differences on stdout, one per line), 2 on bad arguments.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const [a, b] = process.argv.slice(2);
if (!a || !b) {
	console.error("usage: node compare.mjs <committed dir> <fresh dir>");
	process.exit(2);
}

const files = (root) => {
	const out = [];
	const walk = (d) => {
		for (const n of readdirSync(d).sort()) {
			const p = join(d, n);
			if (statSync(p).isDirectory()) walk(p);
			else out.push(relative(root, p));
		}
	};
	walk(root);
	return out;
};

const diffs = [];
const show = (v) => {
	const s = JSON.stringify(v);
	return s === undefined ? "(absent)" : s.length > 80 ? s.slice(0, 77) + "..." : s;
};

const cmp = (x, y, path) => {
	if (Array.isArray(x) && Array.isArray(y)) {
		if (x.length !== y.length) diffs.push(`${path}: ${x.length} entries -> ${y.length}`);
		for (let i = 0; i < Math.min(x.length, y.length); i++) cmp(x[i], y[i], `${path}[${i}]`);
		return;
	}
	if (x && y && typeof x === "object" && typeof y === "object" && !Array.isArray(x) && !Array.isArray(y)) {
		const kx = Object.keys(x), ky = Object.keys(y);
		if (kx.join("\0") !== ky.join("\0")) diffs.push(`${path}: keys ${show(kx)} -> ${show(ky)}`);
		for (const k of kx) {
			if (!(k in y)) continue;
			if (k === "message" && typeof x[k] === "string" && typeof y[k] === "string") continue;
			if (k === "catalogue" && x[k] && y[k] && typeof x[k] === "object" && typeof y[k] === "object") {
				const cx = Object.keys(x[k]), cy = Object.keys(y[k]);
				if (cx.join("\0") !== cy.join("\0")) {
					const gone = cx.filter((c) => !cy.includes(c)), added = cy.filter((c) => !cx.includes(c));
					diffs.push(`${path}.catalogue: keys removed ${show(gone)}, added ${show(added)}${gone.length || added.length ? "" : " (reordered)"}`);
				}
				continue;
			}
			cmp(x[k], y[k], `${path}.${k}`);
		}
		return;
	}
	if (x !== y) diffs.push(`${path}: ${show(x)} -> ${show(y)}`);
};

const fa = files(a), fb = files(b);
for (const f of fa.filter((f) => !fb.includes(f))) diffs.push(`${f}: only in ${a}`);
for (const f of fb.filter((f) => !fa.includes(f))) diffs.push(`${f}: only in ${b}`);
for (const f of fa.filter((f) => fb.includes(f))) {
	const x = readFileSync(join(a, f)), y = readFileSync(join(b, f));
	if (f.endsWith(".json")) {
		const jx = JSON.parse(x), jy = JSON.parse(y);
		for (const j of [jx, jy]) if (j && typeof j === "object" && !Array.isArray(j)) delete j.upstream_commit;
		cmp(jx, jy, f);
	} else if (!x.equals(y)) {
		const n = Math.min(x.length, y.length);
		let i = 0;
		while (i < n && x[i] === y[i]) i++;
		diffs.push(`${f}: differs at byte ${i} (${x.length} bytes -> ${y.length})`);
	}
}
if (diffs.length) {
	console.log(diffs.join("\n"));
	process.exit(1);
}
