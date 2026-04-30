# Working on MMTE

MMTE is a lean, MIT-licensed terminal IDE. Keep changes focused and preserve existing user edits.

## Design

- Prefer the standard library and existing crates. Justify any new dependency with a concrete benefit and check its license, transitive dependencies and binary size impact.
- Keep new code compatible with the MIT license. 
- Preserve syntax highlighting, Unicode handling and responsiveness on large files. Reuse the document buffer and visible-row caches. Avoid full-buffer work on each keystroke or redraw.
- Measure performance changes against the same workload and build profile. For editor speed, include a real editor interaction alongside any microbenchmark. Report the workload and limitations.
- Everything is one package: the plugin API is `src/api`, and the bundled plugins are in `src/plugins`, listed in `BUILT_IN` in `src/plugins.rs`. Test fixtures under `tests/fixtures` stay out of the installed binary.

## Workflow

1. Read the relevant implementation and tests. Update the user-facing docs and `runtime/config.toml` when behavior or defaults change.
2. Run focused regression tests while iterating, for example `cargo test --locked --test finder`. Run `make check` for formatting and Clippy. Use `make test` for shared behavior, broad changes and final integration checks.
3. After executable changes, run `make` to build and install locally. For an explicit rebuild, use `make rebuild PROFILE=local` or `make rebuild PROFILE=optimized`. Use the optimized profile for release performance measurements. Each command builds and installs in one step.
4. Verify the installed executable with `command -v mmte`, `mmte --version` and `mmte plugin check`. Mention anything unverified. Keep the user's config intact unless asked to change it.

Do not publish releases, create tags or bump versions unless explicitly requested.
