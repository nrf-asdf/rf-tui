# Contributing to rf-tui

rf-tui programs and flashes real radios, so a mistake can cost someone a radio, a codeplug or the keys in
it. The rules below are short. Most of them exist because of that.

rf-tui is an independent, unofficial tool. It is not part of, and not endorsed by, the RadioFoundry
project. Bugs in RadioFoundry firmware or its web editor belong upstream
(https://github.com/RadioFoundry/RadioFoundry), not here.

## Before you start

- **A security problem** (a way to write something the plan didn't show, leak a key, or get round a typed
  confirmation): don't open a public issue. Use GitHub's private vulnerability reporting (Security tab, "Report a
  vulnerability").
- **A bug:** open an issue with what you ran, what you expected and what happened. Paste the command and its
  output. Leave out your chip UID, callsign and codeplug (see [What never goes in](#what-never-goes-in)).
- **Something new:** open an issue first and agree on the shape before writing a lot of code. A new command, flag,
  file format or change to what is written to a radio needs that conversation.
- **A small fix** (a typo, a wrong message, an obvious bug with a test): just send the pull request.

## Setting up

You need Rust (the version is pinned in `rust-toolchain.toml`; rustup picks it up) and git.

    git clone https://github.com/<you>/rf-tui.git     # your fork
    cd rf-tui
    cargo test --workspace
    cargo run -p rf-tui -- --sim     # the TUI against a simulated radio, no hardware needed

Run cargo **from inside the checkout**. `.cargo/config.toml` points `HOME` at `target/test-home` for everything
cargo runs, so no test can touch your real data dir (`~/.local/share/rf-tui`) or your radios' backups.
`cargo test --manifest-path …` from elsewhere does not get that protection.

## Branches, commits and pull requests

- Fork the repository on GitHub, then branch from an up to date `main` in your fork:
  `git switch main && git pull upstream main && git switch -c fix/zone-picker-filter`.
  Name it `<type>/<short-description>`, lower case, words joined by hyphens.
- Commit subjects follow the history: `<type>(<area>): <what changed>`, present tense, no full stop.
  Types: `feat`, `fix`, `test`, `docs`, `refactor`, `build`, `ci`. Areas are the crate or part touched:
  `codeplug`, `flash`, `proto`, `sim`, `tui`, `editor`, `cli`. Example: `fix(codeplug): refuse Kept beyond the
  dangling members held`.
- Say **why** in the commit body when it isn't obvious from the subject.
- One topic per pull request. Split unrelated changes.
- Open the pull request from your fork's branch into `main` here, and fill in the template. Nobody pushes to `main`
  directly except the maintainer, and pull requests are squash merged, so the pull request title becomes the commit
  subject: write it in the same `<type>(<area>): <what changed>` form.

## What a pull request must have

1. **Tests.** New behaviour gets a test. A bug fix gets the test that fails without the fix: say in the pull request
   that you saw it fail. Tests use synthetic images or the conformance corpus, never a real radio's data.
2. **A green build.** The same commands CI (GitHub Actions, on Linux and macOS) runs:

       cargo fmt --check
       cargo clippy --workspace --all-features -- -D warnings
       cargo test --workspace --all-features

   Zero warnings. If something is skipped or fails for a reason outside your change, say so in the pull request;
   don't hide it.
3. **The README updated** when a command, flag, message, exit code or key in the TUI changes. The README is the
   manual.
4. **The template filled in**, honestly. "Not tried on a radio" is a fine answer; a claim nobody checked is not.

## Radios, writes and transmitting

- **Tests never touch a real radio.** Use the simulated radio (`--sim`, `--port sim`, the `dm32-sim` crate). The
  real-terminal tests in `crates/rf-tui/tests/e2e_pty.rs` drive the real binary against the sim.
- **Nothing transmits without the licensed operator.** `test parrot` and anything else that keys the transmitter is
  run only by a licensed operator, at that time, on their own radio. Never put a transmit in a test, a script or CI.
- **Writes stay gated.** The typed confirmations (`write N`, `clear N`, `transmit`) and the plan hash
  (`--expect-plan`) are safety features. A change that weakens one, skips a backup or writes something the plan did
  not show needs an issue and the maintainer's agreement first.
- **Keys stay secret.** Traffic keys and the settings area that holds them never leave in a draft, an export or a
  log. If a change could let them, say so in the pull request.
- **Tried it on a radio?** Say which radio and firmware, what you did and what happened. Take a backup first.

## The web app and upstream pins

Much of the codeplug and flashing logic is ported from the MIT-licensed DM32 Web CPS & Flasher web app; see
`NOTICE`. The conformance tests (`conformance/`) hold rf-tui to the web app's behaviour byte for byte.

- Never edit a trace or golden file by hand. If the Rust side disagrees, fix the Rust side; regenerate a golden only
  with its script (`conformance/regen.sh` and friends), and only when the pinned upstream changed.
- Upstream revisions are pinned in `UPSTREAM.lock`. Moving a pin is its own pull request.
- Code ported from elsewhere must be under a licence compatible with MIT, credited in `NOTICE`. No vendor firmware,
  GPL code or disassembly.

## What never goes in

- A chip UID, a callsign, a real codeplug, a radio backup or a flash dump: not in code, tests, docs, issues or
  commit messages. Use the synthetic UIDs and images the tests already use.
- Secrets of any kind: keys, tokens, passwords.
- Generated build output (`target/`).

## Where CI runs, and releases

Pull requests always run on GitHub's own machines. Pushes to this repository (only the maintainer can push) may run
on the maintainer's own machines instead. Workflow runs for a pull request from anyone outside the repository
wait for the maintainer's approval, and a pull request that changes `.github/workflows/` is read before that
approval is given.

A release is published by pushing a version tag that matches `Cargo.toml` (`v0.1.0`). `.github/workflows/release.yml`
builds the five targets, packages them with `LICENSE`, `NOTICE` and the README, and publishes the release with a
`SHA256SUMS` file. It publishes nothing unless all five built.

## Licence

rf-tui is MIT licensed (see `LICENSE`). By sending a pull request you confirm that the work is yours, or
that you have the right to submit it, and that you license it under the MIT licence.
