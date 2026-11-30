// The keyring key-ID cases (codeplug/keyid-cases.json), driven through the web app's own editor (called by regen.mjs):
// editor/modesview.js `keyringPart` renders the Radio tab's keyring rows with a stand-in `h` (no DOM: each element is
// a plain object that keeps its listeners), and each case types a new ID into a key's ID field and fires its
// `change` listener, which is the editor's code (:300-332): the range check, the duplicate check, the key's new ID,
// and every plain DMR channel of the key's privacy kind that named the old ID moving to the new one.
//
// Each case starts from a fresh decode of modes-corpus.bin, applies its `ops` (a channel's DMR privacy set, a key
// added) directly to the model, and records the keyring's (alg, id) and every channel's privacy afterwards, plus the
// error the field showed (the i18n key: `t` here returns the key itself).
//
// Deterministic; the keys are the corpus's fakes, and the one added here is fake too.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// A stand-in element: what keyringPart reads and writes on one (value, textContent, listeners).
function el(tag, attrs, children) {
	const e = { tag, attrs: attrs ?? {}, children, value: attrs?.value ?? "", textContent: "", listeners: {} };
	e.addEventListener = (type, f) => (e.listeners[type] ??= []).push(f);
	e.setAttribute = (k, v) => (e.attrs[k] = v);
	e.classList = { add() {} };
	return e;
}
const h = (tag, attrs, ...children) => el(tag, attrs, children.flat());

function find(nodes, id) {
	for (const n of nodes) {
		if (!n || typeof n !== "object") continue;
		if (n.attrs?.id === id) return n;
		const hit = find(n.children ?? [], id);
		if (hit) return hit;
	}
	return null;
}

export async function writeKeyIdCases(load, outDir, commit) {
	const { CodeplugImage } = await load("codeplug/image.js");
	const { decode } = await load("codeplug/model.js");
	const { KEY_ALGS } = await load("codeplug/channelmodes.js");
	const { DMR_PRIV } = await load("codeplug/records.js");
	const { keyringPart } = await load("editor/modesview.js");
	const corpus = readFileSync(join(outDir, "modes-corpus.bin"));
	const token = (alg) => KEY_ALGS.find((a) => a.alg === alg).token;
	const algOf = (tok) => KEY_ALGS.find((a) => a.token === tok).alg;

	const out = [];
	// ops: ["privacy", channel, kind token, key] | ["key", alg token, id, hex]; set: [key index, typed value]
	const C = (name, note, ops, set) => {
		const m = decode(new CodeplugImage(new Uint8Array(corpus)));
		for (const op of ops) {
			if (op[0] === "privacy") {
				const c = m.channels.find((x) => x.number === op[1]);
				c.dmrPrivacy = DMR_PRIV[op[2]];
				c.dmrPrivacyKey = op[3];
			} else if (op[0] === "key") {
				m.keyring = [...m.keyring, { slot: null, alg: algOf(op[1]), id: op[2], flags: 0, key: op[3] }];
			} else throw new Error("op " + op[0]);
		}
		const k = m.keyring[set[0]];
		const before = { alg: token(k.alg), id: k.id };
		const api = { model: m, t: (key) => key, h, button: (label, f) => h("button", {}, label), change: (_, f) => f() };
		const nodes = keyringPart(api, null);
		const input = find(nodes, `kr-id-${set[0]}`);
		input.value = set[1];
		for (const f of input.listeners.change) f();
		// the error span is the row's last child
		const row = nodes.find((n) => n?.children?.includes(input));
		const err = row.children[row.children.length - 1].textContent;
		out.push({
			name,
			note,
			ops,
			key: before,
			typed: set[1],
			error: err || null,
			keyring: m.keyring.map((x) => ({ alg: token(x.alg), id: x.id })),
			// a Basic Privacy key is a secret: never in a golden
			privacy: m.channels.filter((c) => c.dmrPrivacy)
				.map((c) => [c.number, c.dmrPrivacy, c.dmrPrivacy === DMR_PRIV.basic ? null : c.dmrPrivacyKey ?? null]),
		});
	};
	const DMR = 3, DMR128 = 4, ARC4 = 5, P25 = 0, NXDN = 2; // indices into the corpus keyring
	C("dmr_moves", "AES-256 key 7 to 42: the plain DMR channels of AES naming 7 follow",
		[["privacy", 13, "aes", 7]], [DMR, "42"]);
	C("dmr_not_fm_kind_or_other_kind", "AES-256 key 7 to 43: an FM channel, a channel of a kind and an AES-128 channel naming 7 stay",
		[["privacy", 1, "aes", 7], ["privacy", 3, "aes", 7], ["privacy", 13, "aes128", 7]], [DMR, "43"]);
	C("dmr128_moves", "AES-128 key 8 to 20; an AES-256 channel naming 8 stays",
		[["privacy", 13, "aes128", 8], ["privacy", 14, "aes", 8]], [DMR128, "20"]);
	C("arc4_moves", "ARC4 key 9 to 10: Enhanced Privacy channels follow",
		[["privacy", 13, "enhanced", 9]], [ARC4, "10"]);
	C("dmr_zero", "AES-256 key ID 0 is out of range (1..255)", [], [DMR, "0"]);
	C("dmr_256", "AES-256 key ID 256 is out of range", [], [DMR, "256"]);
	C("nxdn_64", "NXDN key ID 64 is out of range (0..63)", [], [NXDN, "64"]);
	C("nxdn_0", "NXDN key ID 0 is in range", [], [NXDN, "0"]);
	C("p25_hex", "P25 key IDs are typed in hex: FFFF", [], [P25, "FFFF"]);
	C("same", "the key's own ID: nothing changes", [["privacy", 13, "aes", 7]], [DMR, "7"]);
	C("duplicate", "another AES-256 key has ID 11", [["key", "dmr", 11, "3C".repeat(32)]], [DMR, "11"]);
	C("other_alg_same_id", "an AES-128 key has ID 7: not a duplicate of an AES-256 ID", [["privacy", 14, "aes", 7]], [DMR128, "7"]);
	C("invalid_key_no_move", "a key with invalid hex changes its ID but moves no channel",
		[["key", "dmr", 12, "00"], ["privacy", 13, "aes", 12]], [7, "13"]);
	writeFileSync(join(outDir, "keyid-cases.json"), JSON.stringify({ commit, cases: out }, null, 1) + "\n");
}
