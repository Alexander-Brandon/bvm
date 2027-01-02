# Working on MMTE

MMTE is a lean, MIT-licensed terminal IDE. Keep changes focused and preserve existing user edits.

## Design

- Prefer the standard library and existing crates. Justify any new dependency with a concrete benefit and check its license, transitive dependencies and binary size impact.
- Keep new code compatible with the MIT license. 
- Preserve syntax highlighting, Unicode handling and responsiveness on large files. Reuse the document buffer and visible-row caches. Avoid full-buffer work on each keystroke or redraw.
- Measure performance changes against the same workload and build profile. For editor speed, include a real editor interaction alongside any microbenchmark. Report the workload and limitations.
- Everything is one package: the plugin API is `src/api`, and the bundled plugins are in `src/plugins`, listed in `BUILT_IN` in `src/plugins.rs`. Test fixtures under `tests/fixtures` stay out of the installed binary.

## Data safety

**These rules are absolute.** They come before every other goal in this file, including speed, size and simplicity. A change that breaks one MUST NOT be merged, however unlikely the loss. If a task can't be done without breaking one, stop and ask.

"User data" is any file the user edits, text typed but not saved, and undo history.

### Never

- **Never lose text silently.** If MMTE can't keep it, MMTE says so before anything is lost.
- **Never write over a change MMTE has not read.** Without an explicit `!`, a save MUST refuse when the file on disk isn't the one the buffer came from.
- **Never truncate or remove the only copy of a file.** A full, flushed copy of the old or the new text MUST exist on disk first.
- **Never report a save that did not happen.** "Written" means flushed and in place. Every write, flush and rename error MUST reach the user.
- **Never treat missing output as an empty file.** Output from a formatter, plugin or language server that is empty, cut short, not UTF-8 or from a failed command MUST NOT replace text.
- **Never add a fallback that is less safe than the path it replaces.** When the safe way fails, stop and report it.
- **Never let input from outside end the editor.** Files, language servers, debug adapters, plugins and terminal programs can send anything. Check every length, offset and index before using it or allocating for it.

### Always

- Write files the user edits only through `write_with` or `replace_text` in `src/fsutil.rs`. `fs::write`, `File::create`, `set_len` and `truncate(true)` are forbidden for them everywhere else. `write_file` is only for MMTE's own files and for an explicit `!`.
- Pass `write_with` a check for changes on disk. `None` is allowed only for an explicit `!` or for MMTE's own files.
- Check for changes last, under the folder lock, right before the old file goes. A check made before formatters, plugins or prompts run does not count.
- Take the saved file's stamp from the handle that wrote it, never from its path afterwards.
- When an operation changes several files, change all or none. Putting a file back MUST NOT write over newer changes either.
- After any failure, the user's text MUST still be in the buffer, marked unsaved, with its undo history.
- Keep `!` explicit. Never add it for the user, and never make it the only way to do something ordinary: people who need it every day stop reading the warning.

### Proof

Any change to saving, loading, sessions, undo, formatting, multi-file edits or file operations MUST have tests that fail without it. They MUST cover each of these that applies:

- a write that fails halfway
- another program changing the file before and during the save
- another MMTE saving at the same time
- a file with the same time and size but other text
- symlinks, hard links, read-only files and folders that can't be written to

Check the bytes on disk, not only the message. Run `make test` as a normal user, as root ignores permissions. Never weaken, skip or delete a data safety test to make a change pass. Report any case you did not test.

## Workflow

1. Read the relevant implementation and tests. Update the user-facing docs and `runtime/config.toml` when behavior or defaults change.
2. Run focused regression tests while iterating, for example `cargo test --locked --test finder`. Run `make check` for formatting and Clippy. Use `make test` for shared behavior, broad changes and final integration checks.
3. After executable changes, run `make` to build and install locally. For an explicit rebuild, use `make rebuild PROFILE=local` or `make rebuild PROFILE=optimized`. Use the optimized profile for release performance measurements. Each command builds and installs in one step.
4. Verify the installed executable with `command -v mmte`, `mmte --version` and `mmte plugin check`. Mention anything unverified. Keep the user's config intact unless asked to change it.

Do not publish releases, create tags or bump versions unless explicitly requested.
