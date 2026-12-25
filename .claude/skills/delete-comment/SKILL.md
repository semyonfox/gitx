---
name: delete-comment
description: Use when auditing or deleting comments in nodget, or when reviewing a change to the comment baseline.
---

# Audit comments

1. Review the repo's own source. Skip generated code, vendored code, fixtures and migration folders. Leave tool directives, licence headers, shebangs and ADR pointers alone. Keep the doc comments Clap reads as command help.
2. Delete comments that repeat the code and comments that describe behaviour that no longer exists. Delete comments that excuse a hack and file a GitHub issue for the fix when authorised. Group small related fixes.
3. Keep a short decision comment inline when it explains a local choice. Put longer or cross-file decisions in `docs/adr/` and leave at most a one-line `ADR-NNNN` pointer where the reason is needed. Avoid creating an ADR directory for a single entry. Keep security, deploy-safety, auth and data-safety reasoning inline.
4. Stage any new source files so the checker sees them. Run `python3 scripts/check-comments.py --update` after removing comments, and review the baseline diff. The baseline must record the current count exactly. A new file starts at zero and any increase needs an explicit baseline change in the same PR.
5. Run `python3 scripts/check-comments.py` and `git diff --check`. Report the number of comments per category, the lines removed and the count that remains.
