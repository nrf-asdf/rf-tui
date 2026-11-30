# Shared by regen.sh and codeplug/decode-local.sh: the pinned web app checkout, staged for Node.
# Source it; it sets $here (conformance/), $root (repo root), $webapp, $want.

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
webapp="${DM32_WEBAPP_DIR:-$HOME/Projects/github.com/donttellmeimcute/dm32-web-cps-flasher}"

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
