# Contributing

Run the checks CI runs before you open a pull request: `cargo fmt --check`,
`cargo clippy --all-targets -- -D warnings`, `cargo check --lib`, `cargo test` and
`RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`. The tests need no services: they fake Klaviyo's API, and
the queue tests use SQLite in a temporary directory. No test calls the live Klaviyo API.

- Each `rust` block in the README is a doctest. Mark a block `no_run` when it needs an application.
- Behaviour that differs from the PHP packages goes in the README's differences table, with a test.
- The package never assumes consent and never queues a consent change. Keep it so.
- Add a line to `CHANGELOG.md` under `## Unreleased`.
