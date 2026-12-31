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

Without the plugin, or for another server, name it in [languages.toml](examples/config/languages.toml), which always comes first. `:lsp` says what is running.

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
