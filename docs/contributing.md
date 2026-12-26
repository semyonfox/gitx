# Contributing to Nodget

Build and test requirements for working on the Nodget repository. You need Rust 1.89 or newer.

## Checks

Run the same checks that CI runs:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --locked
```

CI runs these on Linux, macOS and Windows with Rust 1.89, plus a RustSec audit.

## Git hooks and file size limit

Enable the repository hooks once per clone:

```bash
git config core.hooksPath .githooks
```

The pre-commit hook refuses text files over 20,000 bytes, roughly 5,000 tokens, because larger files are hard to read for both people and agents.

Older files that are still above the limit are listed in `.githooks/token-baseline` and may only shrink. After shrinking one, run:

```bash
.githooks/pre-commit --tighten
```

Then review and stage `.githooks/token-baseline`.
