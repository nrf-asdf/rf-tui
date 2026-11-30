# Conformance traces

`traces/fakecps-dm32.json` is a recording of every byte the web app's own `FakeCpsRadio`
(`static/js/codeplug/fakecps.js`) exchanged under Node, at the commit pinned in `UPSTREAM.lock`.

- `dm32-sim` must reproduce each `rx` for its `tx` (`crates/dm32-sim/tests/conformance.rs`).
- Our clients must send exactly the recorded requests (`crates/dm32-proto/tests/conformance_client.rs`).

Never edit the trace by hand. If the sim disagrees, fix the sim; a deliberate divergence belongs only in
`SimConfig::firmware_dm32()`.

    conformance/regen.sh           # rewrite the trace (needs Node and the web app checkout)
    conformance/regen.sh --check   # fail if the committed trace differs

`DM32_WEBAPP_DIR` points at the checkout (default `~/Projects/github.com/donttellmeimcute/dm32-web-cps-flasher`),
which must be at the commit in `UPSTREAM.lock`.
