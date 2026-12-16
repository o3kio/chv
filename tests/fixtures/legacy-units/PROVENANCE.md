# Legacy unit fixture provenance

These files are the frozen byte corpus that `chv_remove_legacy_etc_units` may
remove from `/etc/systemd/system`. Each filename is
`<unit>.<sha256-of-the-file-bytes>`; the helper allowlist contains the same
`(sha256, unit)` pairs.

## How the corpus was built

`tests/scripts/validate-legacy-unit-allowlist.py` rebuilds it from the full
local git history (`git log --all`, not a shallow checkout):

1. every historical `packaging/systemd/<unit>` and
   `docs/examples/systemd/<unit>` blob, plus the current worktree copies;
2. every standalone source file copied into `/etc/systemd/system` by a
   historical installer. The validator discovers `cp`/`install`/`mv`/`ln`
   commands in historical `install.sh`, `quick-install.sh`, and
   `bootstrap.sh` files anywhere in the repository, then resolves their
   source paths at that commit. This includes the root `chv-agent.service`
   files copied by the pre-`scripts/` root installer;
3. every pre-#334 `cat > /etc/systemd/system/<unit> <<'EOF'` heredoc body in
   the historical root `install.sh` and `scripts/install.sh`.

The current result is **70 distinct `(unit, sha256)` entries**:

- **44** are discovered through the validator's file-history sources: 42 from
  the two canonical unit directories plus two standalone root
  `chv-agent.service` copies. Three of the 44 also appear as embedded
  installer heredocs.
- **26** are not found through those file-history sources. All 26 are validated
  as exact embedded heredoc outputs from the root `install.sh` or
  `scripts/install.sh`; together with the three dual-source entries, the
  installer heredoc corpus is 29 entries.

The validator's final `git cat-file --batch` hash-presence sweep is a
cross-check over every blob reachable from `--all`, not an independent source
classification. Because the frozen fixture files themselves are tracked in git,
that sweep matches all fixture blobs once committed (currently 70/0) and
therefore cannot distinguish provenance classes; provenance remains the 44
file-history plus 26 embedded-only classification above.

`chv-monitor-agent.service` is deliberately excluded: it belongs to the
separate monitor-agent package and was never installed by `install.sh` or
`quick-install.sh`.

## Repeatable validation

```sh
python3 -B tests/scripts/validate-legacy-unit-allowlist.py
```

The script verifies fixture filename hashes, exact fixture/allowlist set
equality, and (in a full clone) exact allowlist/history equality. In a
shallow clone or exported source tree it still verifies the fixture corpus
and skips only the history sweep.