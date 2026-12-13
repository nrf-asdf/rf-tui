# Shared by regen.sh and codeplug/decode-local.sh: the pinned web app checkout, staged for Node.
# Source it; it sets $here (conformance/), $root (repo root), $user_home, $webapp, $firmware (and $want, $fw_want).

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
# The user's home from the account database, not $HOME: under `cargo test` HOME is a test home under target/
# (.cargo/config.toml), and the checkouts below are in the real one.
user_home="$(eval "printf %s ~$(id -un)" 2>/dev/null)"
[ -d "$user_home" ] || user_home="$HOME"
webapp="${DM32_WEBAPP_DIR:-$user_home/Projects/github.com/donttellmeimcute/dm32-web-cps-flasher}"

# Fails unless the checkout is at the commit UPSTREAM.lock pins. Sets $want.
require_pinned_webapp() {
	want="$(awk -F'"' '/^\[/{s=($0=="[web_app]")} s && /^commit *=/{print $2}' "$root/UPSTREAM.lock")"
	local have
	have="$(git -C "$webapp" rev-parse --short=7 HEAD)"
	if [ -z "$want" ] || [ "$want" != "$have" ]; then
		echo "web app at $webapp is $have, UPSTREAM.lock pins ${want:-?}" >&2
		return 1
	fi
}

# stage_js DIR: copy the web app's static/js to DIR and drop the cache-busting ?v= from imports, or Node loads one
# module under two URLs (as generator/test.sh does).
stage_js() {
	cp -R "$webapp/static/js" "$1"
	find "$1" -name '*.js' -exec sed -i.bak -E 's/(\.js)\?v=[0-9a-f]+"/\1"/g' {} +
	find "$1" -name '*.bak' -delete
}

# The RadioFoundry firmware tree (UPSTREAM.lock [radiofoundry]): its tools/iddb_write.py and tools/iddb_read.py are the
# DMR ID database oracle (iddb-oracle.py).
firmware="${DM32_FIRMWARE_DIR:-$user_home/Projects/github.com/donttellmeimcute/DM32-nxdn-p25/build/current}"

# Fails unless the tree is at the pinned commit with the oracle's files unmodified. Sets $fw_want.
require_pinned_firmware() {
	fw_want="$(awk -F'"' '/^\[/{s=($0=="[radiofoundry]")} s && /^commit *=/{print $2}' "$root/UPSTREAM.lock")"
	local have
	have="$(git -C "$firmware" rev-parse HEAD 2>/dev/null)" || { echo "no firmware tree at $firmware" >&2; return 1; }
	if [ -z "$fw_want" ] || [ "$fw_want" != "$have" ]; then
		echo "firmware tree at $firmware is $have, UPSTREAM.lock pins ${fw_want:-?}" >&2
		return 1
	fi
	if ! git -C "$firmware" diff --quiet HEAD -- tools/iddb_write.py tools/iddb_read.py; then
		echo "firmware tree at $firmware: tools/iddb_write.py or tools/iddb_read.py modified" >&2
		return 1
	fi
}

# stage_firmware_js DIR: the firmware tree's site/static/js at the pinned commit (never the working tree, which may
# be modified) into DIR/js, the cache-busting ?v= dropped from imports as stage_js does. Needs require_pinned_firmware.
stage_firmware_js() {
	mkdir -p "$1"
	git -C "$firmware" archive "$fw_want" site/static/js | tar -x -C "$1"
	mv "$1/site/static/js" "$1/js"
	rm -rf "$1/site"
	find "$1/js" -name '*.js' -exec sed -i.bak -E 's/(\.js)\?v=[0-9a-f]+"/\1"/g' {} +
	find "$1/js" -name '*.bak' -delete
}
