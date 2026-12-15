<!-- Read CONTRIBUTING.md first. Delete what doesn't apply. -->

## What and why

<!-- What changes, and the reason. Link the issue: "Closes #12". The title is the squash commit's subject:
     `<type>(<area>): <what changed>`. -->

## Testing

| Check | Result |
|---|---|
| `cargo fmt --check`, `cargo clippy --workspace --all-features -- -D warnings`, `cargo test --workspace --all-features` | <!-- passed; list anything skipped or failing and why --> |
| Tests added or changed | <!-- test names; for a bug fix: "fails without the fix" --> |
| Simulated radio (`--sim`) | <!-- what you did, or "not needed" --> |
| On a real radio | <!-- radio, firmware, what you did and what happened; or "not tried" --> |

## Checklist

- [ ] Branch `<type>/<short-description>`; commit subjects `<type>(<area>): <what changed>`.
- [ ] Tests cover the change; a bug fix includes the test that fails without it.
- [ ] Zero warnings; fmt, clippy and the tests pass.
- [ ] The README is updated if a command, flag, message, exit code or TUI key changed.
- [ ] No chip UID, callsign, codeplug, backup, dump or secret anywhere in the diff or this description.
- [ ] Nothing transmits, and no test or script touches a real radio.
- [ ] Write gates (typed confirmations, plan hash, backups) are not weakened, or the issue where that was agreed is
      linked.
- [ ] Traces and goldens under `conformance/` are unchanged, or were regenerated with their script against the
      pinned upstream.
- [ ] This is my own work, or I have the right to submit it, and I license it under the MIT licence.
