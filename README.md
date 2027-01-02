# MMTE

MMTE is a terminal IDE written in Rust. Edit with Vim motions or mouse and keyboard shortcuts, search across a project, review Git diffs, and run a shell or coding agent beside your files.

![MMTE editing its own Rust source with the file tree open, a shell in the Agent pane, and GUI test results in the terminal](docs/showcase/bvm-workspace.png)

## Install

With Rust 1.86 or newer, install [MMTE from crates.io](https://crates.io/crates/mmte)

```sh
cargo install mmte --locked
mmte path/to/file
```

Make sure Cargo’s binary directory (usually `~/.cargo/bin`) is on your `PATH`. Run the same install command again to update to a newer release.

To build from source instead, clone the repository and run `make install`

```sh
git clone https://github.com/Alexander-Brandon/mmte.git
cd mmte
make install
```

The Cargo equivalent is `cargo install --path . --locked --profile local`. To try the checkout without installing it, run `make run ARGS=README.md`.

Git powers project search and version control. For syntax highlighting, list your languages in [config.toml](runtime/config.toml) and run `mmte grammar sync` with a C compiler installed. Run `mmte health` to check your setup.

## First session

Press `i` to insert text and `Esc` to return to Normal mode. Type `:w` to save or `:q` to quit, then press Enter. For mouse editing and familiar Ctrl shortcuts, use `:set editorstyle=mouse`.

In Normal mode, press Space and pause to see available commands. The letters below are typed in sequence.

| Keys | Action |
| --- | --- |
| Space `ff` / `fb` | Find a file / switch buffers |
| Space `fg` / `fs` | Live Grep / open project search |
| Space `t` / `G` / `S` | File tree / Git / sessions |
| Space `ed` / `eh` | Go to definition / show hover information |
| Space `P` | Inspect plugins |
| `:terminal` / `:agent` | Open a shell / agent panel |

In Live Grep, use Ctrl-J and Ctrl-K to move between matches, Enter to open one, and Esc to cancel. In a control panel page, press `?` for its keys.

## Working with multiple Git repositories

Open a folder containing your projects and press Space then `G` (or run `:Git`).
The Git panel checks the workspace and its immediate subfolders for working
trees. Press `R` to rescan. To add another project for this session, click
`+ Add` or press `+`, type its folder, and press Enter. You can also run
`:Git ../other-project` directly.

Click a repository or select it with `j` and `k` and press Enter. The filled
circle and panel title identify the active project. Press `g` to return to the
list. Until you choose one, the panel opens on the current file's project; a
project you chose stays. Use `a` on a file or the Changes heading to stage, or on Staged to
unstage. You can also click the `+` and `-` marks. Press `c` to commit, then
`P` to push to that project's remote. Switch projects to work on the next one.

## Two ways to edit

### Mouse editing

Run `:set editorstyle=mouse` to try it. In this demo, we open `src/mouse.rs` from the dock, change `WHEEL_LINES` from 3 to 4, save with Ctrl-S, then use project search and review the change in Git.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/showcase/bvm-mouse.png">
  <img src="docs/showcase/bvm-mouse.gif" alt="Editing the wheel setting with the mouse, searching the project, and reviewing the Git diff">
</picture>

### Keyboard editing

Press Space `fg` in Normal mode to find `scroll_margin` with Live Grep. The demo shows how to rename all three occurrences with multiple cursors, undo and redo the edit, save, and split the view.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/showcase/bvm-keyboard.png">
  <img src="docs/showcase/bvm-keyboard.gif" alt="Finding scroll_margin, renaming three matches together, and opening a split view">
</picture>

### Search, edit, and review

| Project search | Live Grep |
| --- | --- |
| ![Project search results beside the source](docs/showcase/bvm-project-search.png) | ![Live Grep results for scroll_margin](docs/showcase/bvm-live-grep.png) |
| **Multiple cursors** | **Git diff** |
| ![Three occurrences selected for a single edit](docs/showcase/bvm-multicursor.png) | ![Git diff showing the change to the wheel setting](docs/showcase/bvm-git.png) |

## Language servers

Add the [mmte-lsp-config](https://github.com/Alexander-Brandon/mmte-lsp-config) plugin and MMTE starts the usual server for each language, like nvim-lspconfig does for Neovim. Its README has the steps. With it, `:LspInstall` installs the usual server for the current file.

Without the plugin, or for another server, name it in [languages.toml](examples/config/languages.toml), which always comes first. `:lsp` says what is running. A server must answer the initialize handshake within 30 seconds; if it does not, MMTE terminates it and tries the next configured offer, if any. Set `initialize_timeout_ms` in the language entry to override this. Indexing after initialization has no such deadline.

### Workspace trust

Before starting a language server in a new workspace, MMTE asks whether to trust
the project. Language servers may execute local project code with your
permissions. Press Tab and then Enter (or click Trust) to allow and remember it,
or Enter or Esc (Restricted) to keep editing without LSP. The answer covers the
whole Git repository, or the server's project directory outside one; a repository
inside it is asked about separately. The home folder never counts as one project,
even with a repository or a `package.json` in it. A file you reach through go to definition,
such as a dependency's source, stays with the server that is running already.
MMTE doesn't ask while you may be typing, such as when an install finishes: a
message says so instead, and `:lsp trust` asks.
Restricted decisions last for the editor session. Use `:lsp trust` to reconsider,
or `:lsp restrict` to revoke trust and stop language servers. Trust is stored in
the user's state directory, never read from a project. This is an automatic LSP
launch gate, not a sandbox: explicit terminal commands, plugins and separately
configured formatters are outside it.

### Saving

MMTE preserves whether an existing file ends in a newline, including when
formatting on save. New buffers default to a final newline. Writing a range
includes the last selected line's original terminator if it had one.

If another program moves or deletes an open file, an ordinary save stops.
Use `:w NAME` to save elsewhere or `:w!` to recreate the original path.
A first save to a new path still works with `:w`.

Persistent undo checks the exact path and saved contents before loading
history. Older undo files could conflate a literal percent sign with a
directory separator. MMTE leaves those files untouched and starts a new
history on the next save.

`:w` checks for external edits and read-only permissions after plugins and
formatters run. When replacing an ordinary file, MMTE locks the folder and
exchanges the staged file with the destination. It checks the displaced file
and syncs the folder before removing the old copy. A filesystem that cannot
lock the folder or safely exchange the files can cause a save to fail.

If saving fails, keep the buffer open. A failure after publication can mean
the new file is already visible. Compare the file, buffer and any recovery path
in the error before deciding which version to keep. `:e!` discards buffer edits.
`:w!` explicitly overwrites the disk version. MMTE follows symlinks and refuses
to replace a dangling link.

Files with other hard links, a different owner or an unwritable parent folder
may need an in-place write. MMTE syncs a backup before truncating and checks
the resulting bytes and file identity. If it cannot safely restore a failed
write, look for the backup beside the file as `.name.mmte-PID.old` or in
`saving/` under the state directory. Other programs that ignore locks can
still see partial data or modify the file during an in-place write.

If a formatter fails, leaves input unread or produces empty output for nonblank
text, MMTE warns and saves the unformatted buffer. A formatter can still read
all the input and return an incorrect result. A plugin that edits the buffer
after a save prevents `:wq` from quitting.

### Interrupted workspace edits

Before replacing multiple files on disk, MMTE checks the targets and records
both versions in a private JSON file in `edits/` under the state directory.
Each row contains the absolute path, original text and intended text. A failed
batch rolls back earlier writes only if those revisions still match.

A crash can interrupt a batch. If MMTE reports a pending plan, first check
whether another MMTE is still writing. Compare each current file with both
versions before restoring anything. MMTE never replays plans automatically.
Remove the plan after resolving the changes. It can contain sensitive text.

`:Rename` refuses an existing destination. On filesystems without exclusive
rename support, MMTE can move files using hard links and refuses directory moves.

## Configure

MMTE creates `~/.config/mmte/config.toml` on first launch and reloads it when saved. If you set `XDG_CONFIG_HOME`, look under `$XDG_CONFIG_HOME/mmte` instead. MMTE used to be called BVM: if you have a `bvm` folder there and no `mmte` one, it is still used, and so are its sessions and undo history.

- [Default config and keys](runtime/config.toml) covers themes, wrapping, scrollback, agents and shortcuts. Run `mmte config default` to see the defaults for your installed version.
- [Language settings](examples/config/languages.toml) shows how to set up other servers, server settings and formatters.
- Put custom themes in `themes/` inside the config directory and choose one with `:Themes`.

The bundled plugins are `changes` and `debug`. Enable either in the top-level `plugins` list. Custom Rust plugins live in the config directory under `plugins/<name>/`. Run `mmte plugin sync` to compile them into MMTE. Only use plugins you trust. They run with your permissions.

[Plugin examples](src/plugins) · [Plugin API](src/api/mod.rs)

A plugin depends on [`mmte`](https://crates.io/crates/mmte) from crates.io and uses `mmte::api`. Sync builds it against your copy of MMTE. Plugins that depend on `mmte = { git = "https://github.com/Alexander-Brandon/bvm" }`, or on the older `bvm-api` package there, still work.

## Development

| Command | What it does |
| --- | --- |
| `make` or `make install` | Build and install using the local profile by default |
| `make rebuild PROFILE=local` | Rebuild and install with incremental compilation |
| `make rebuild PROFILE=optimized` | Rebuild and install with full link-time optimization |
| `make run` | Run the local profile without replacing the installed binary |
| `make check` | Check formatting and run Clippy across the workspace |
| `make test` | Run workspace tests |
| `make clean` | Clear Cargo build artifacts for all profiles |
| `make help` | List the commands |

Choose a profile explicitly for `make rebuild`. Use `local` for faster iteration or `optimized` for a smaller executable and performance measurements. Both reuse Cargo’s cache. To start from scratch, run `make clean` first.

The same flag works with other build commands. For example, `make run PROFILE=optimized ARGS=README.md` runs the optimized binary without installing it.

Restart MMTE after installing. If you use custom plugins, run `mmte plugin sync` again after installing. Plugin sync uses its own `[build] lto` setting. No Make target publishes a release.

For focused tests, run a command such as `cargo test --locked --test finder`. See [AGENTS.md](AGENTS.md) for repository conventions and validation guidance.

## License

[MIT](LICENSE)
