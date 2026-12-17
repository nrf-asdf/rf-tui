# Reviewing a held upstream commit

rf-tui writes to a radio running upstream RadioFoundry only when the radio's build is on the **known-good list**, per
area: `codeplug` (codeplug writes), `iddb` (DMR ID database writes) and `live` (live control and `test`; `live
status`, `live watch` and `live tx-fence status` only read and need no list entry). This note is for the maintainer.
It covers what the daily job does and the two ways to answer a held commit.

## What the job does

`.github/workflows/known-good.yml` runs daily (05:17 UTC) and by hand. It reads upstream's new commits and, for each
area, walks them in order:

- A commit that touches nothing rf-tui depends on is added to the area's current epoch, so a radio on that build stays
  read & write.
- A commit that touches something rf-tui depends on (the codeplug editor's files, the debug-link protocol, the flash
  map and so on) **holds** that area at that commit. Nothing after it is added to the area until a person decides.
- For `codeplug` the job also re-runs upstream's editor at the newest admitted commit and compares it with rf-tui's
  committed goldens. A difference holds the area at the first commit that causes it, with the reason `behaviour`.

The list is `known-good.toml` on the `known-good` branch. The job commits only there, as `github-actions[bot]`, and
never pushes to `main`. Each hold opens one issue titled `known-good: <area> held at <sha8>`, with the reasons, the
upstream commit link and the waiver to paste. A hold that already has an open issue gets no second one.

The run is two jobs. `check` does the walk above, which runs upstream's editor, so it has no write access and its
output is not trusted. `publish` holds the write token and runs nothing from upstream: it builds main's `known-good`
crate itself and runs `known-good-job --validate-update`, which refuses anything the walk cannot produce. The epochs'
ids, areas, `from` and `closed_by` must be unchanged, and a closed epoch (one with `closed_by` set) must be exactly as
it was. Each open epoch's `gits` may only grow, and only by commits on upstream's main line that the walk examined.
`upstream_head` may only move forward along upstream main's first-parent line, from where the last run stopped. The
epochs are placed as the walk places them, against upstream's history up to the new `upstream_head`: every `from`
must be on that line (or before where the walk starts), in the order of the ids' numbers, so a head cut short cannot
leave a newer epoch's start out of reach and stretch its span back over an older epoch's commits. A new hold must be at an examined commit, and an existing
hold may be cleared or moved on only when the list already has a waiver for that area naming the held commit that you
added (the same rule the walk uses: the full hash or a prefix of at least 8 hex characters, and the same author
check, read from the `known-good` branch's history). Until it has one, the held epoch
may not gain the held commit or any later one, whatever `held_at` says. The waivers must be exactly as they
were, and `updated` may not go back or be more than 10 minutes in the future. `publish` also re-checks the holds
itself rather than trusting `check` to have set them. For each epoch `check` added to, it goes through every commit in
that epoch's span (after its `from`, before the next epoch of the area), oldest first, and reads again, from git
alone, the paths, flash map values and debug-link sections and functions each changed against its first parent. The
first commit that hits the area and has no waiver for that area and commit that you added (the same author check the
walk makes, read from the `known-good` branch's history) is where the walk holds: no commit at or after it, and none
outside the span, may be added. A hold outside its epoch's span stays as it is and the epoch gains nothing, waiver or not, as in the
walk. So a tampered `check` cannot leave a hold out, skip a hit and add a commit after it, carry on past a later hit
once your waiver has released an earlier one, or move a commit into another epoch. Each held line must name a real
hold,
with short reasons, and there are at most 20 of them. On any violation the run fails, nothing is committed and no
issue is opened. What `publish` commits is not `check`'s file itself but the list the validator read, written out
again by main's code (`known-good-job --canonical`), so a comment or an unknown key in `check`'s file never reaches
the branch.

The one thing `publish` cannot re-check is the behaviour check: it runs upstream's editor, which is code from
upstream, and that runs only in `check`. This is the one accepted residual risk: a tampered `check` could hide a
change that alters behaviour only, one with no path, flash map or debug-link hit, and admit it. Every other way onto
the list is re-derived by `publish` from git and the `known-good` branch alone. What `check` can still do is admit fewer
commits than the walk would (stop early, or cut `upstream_head` short), or hold where the walk would not, which costs
only availability.

`check` also records the `known-good` commit it read. That record is untrusted like the rest, so `publish` fetches
`known-good` from origin and goes on only when the branch's tip is exactly that commit; it then validates against the
tip, commits on top of it and pushes without force. If you push a waiver while a run is in progress, that run fails
(the run shows red), at the tip check or at the push; your waiver is kept, and the next run starts from it. Run the
job by hand if you do not want to wait a day.

If the job cannot be sure (an epoch it cannot place, a diff it cannot read, a behaviour check that cannot run) it exits
3, the run fails and the list is left as it was. Look at the run's log; do not edit the list to make it pass.

## Answer 1: a waiver (the change does not alter the format)

Read the upstream commit. If rf-tui's reads and writes are unaffected, add this to `known-good.toml` on the
`known-good` branch, commit it yourself and push:

```toml
[[waiver]]
area = "iddb"
commit = "59fa5a15"
by = "maintainer"
note = "reviewed: no format change"
```

`commit` is the full hash or at least 8 hex characters. The job admits the commit and carries on at its next run (or
run it by hand). A waiver counts **only if the commit that added it is authored by the maintainer's GitHub noreply
address**; one added by the job, or by anyone else, is ignored and the area stays held. Close the issue only after the
waiver has been pushed to the `known-good` branch (a closed issue is opened again by the next run if the hold is still
there).

## Answer 2: a port (the change alters the format)

Port rf-tui to the new behaviour first, in a normal change to `main`. Then:

1. In `crates/rf-tui/src/compat.rs` add the new epoch id (for example `codeplug-2`) to `SUPPORTED_EPOCHS`. A build
   is known-good for an area only through an epoch id its rf-tui release supports, so older releases keep treating
   the new epoch as unknown and stay read-only on it.
2. In `known-good.toml` on the `known-good` branch, close the old epoch by setting its `closed_by` to the commit that
   changed the format, and add the next epoch of the area, starting at that commit:

   ```toml
   [[epoch]]
   area = "codeplug"
   id = "codeplug-2"
   from = "<full hash of the format-changing commit>"
   gits = []
   held_at = ""
   closed_by = ""
   ```

   Epoch ids are `<area>-<n>`; a later port has the higher number, and each `from` must come at or after the
   previous epoch's `from` on `upstream/main`.
3. Release rf-tui. Radios on builds from that commit on become read & write once the release is installed and the list
   is refreshed.

## The committed seed and releases

`crates/rf-tui/known-good.toml` is the list a build starts with (an offline first run decides from it). It is
regenerated by running the job locally (`known-good-job --upstream <clone> --list crates/rf-tui/known-good.toml
--regen conformance/upstream/regen.sh`). The clone needs an `upstream/main` remote-tracking ref: name the upstream
remote `upstream` and fetch it first.

A release build also tries to fetch the `known-good` branch's file. `crates/rf-tui/build.rs` embeds it in place of the
seed only when it parses, its `updated` is newer and it is not more than a day ahead of the build machine's clock (the
rule clients apply below); a missing branch, no network, a bad file or a future-dated one means the committed seed is
used, with a build warning, and the build does not fail. A client always uses whichever of its cached list and its
embedded list has the newer `updated`, and ignores a list whose `updated` is more than a day ahead of its clock. It
fetches again when it last fetched more than 24 hours ago (any response counts, an HTTP error status or a refused
list included; a network failure or a timeout does not), not when `updated` is old: the job commits only when the list changes, so on a quiet upstream day
`updated` does not move.
